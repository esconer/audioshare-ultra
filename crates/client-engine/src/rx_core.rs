//! Unified zero-allocation RX state machine shared by `audioshare-client-engine`
//! (production) and `audioshare-sim-tests` (deterministic closed-loop simulator).
//!
//! All methods take an explicit `now: Instant` and avoid `Mutex`, sockets,
//! `Atomic*`, and heap allocations on the hot path. Platform I/O, audio hooks
//! (EQ/crossfeed/night/limiter/volume/tone/snapshot), Group Sync dither padding,
//! and telemetry publication remain in the callers.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Minimum spacing between consecutive live-edge PLC emissions by link type.
#[inline]
pub const fn plc_pace_min_for_link(usb_link: bool) -> Duration {
    if usb_link {
        Duration::from_micros(2_000)
    } else {
        Duration::from_micros(2_500)
    }
}

use audioshare_protocol::dsp::{
    soft_limit_post_resample, BurstDecouplerRing, ClockDriftResampler,
};
use audioshare_protocol::opus_codec::{
    OpusStreamDecoder, MAX_OPUS_NATIVE_FRAME_BYTES, MAX_OPUS_SUBFRAME_BYTES, TAG_OPUS_RLD,
};
use audioshare_protocol::sequencer::{
    ZeroJitterSequencer, RING_SLOTS, STATUS_EMPTY, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
};
use audioshare_protocol::wire::CodecMode;
use audioshare_protocol::{SAMPLE_RATE, SUBFRAME_STEREO_SAMPLES};

use super::clock_sync::{
    arm_clean_recovery_trim_on_target_drop, base_wifi_ceiling, clock_anchor_floor_subframes,
    clock_loop_observation, decay_adaptive_cushion_synced, decay_expired_scan_shield,
    disarm_bt_scan_shield_on_clean_windows, disarm_non_bt_scan_shield_on_clean_windows,
    effective_link_ceiling, effective_usb_ceiling,
    fifo_target_subframes, record_scan_shield_burst,
    gaming_base_target_subframes, hal_burst_margin_for_link,
    in_flight_wait_for_cushion, is_contiguous_clump_continuation, is_link_jittering,
    late_drop_cushion_lift_subframes, live_jump_scan_shield_span,
    medium_blackout_relock_cushion,
    plc_emergency_watermark_samples, resync_ahead_subframes, resync_behind_subframes,
    should_advance_client_playhead, should_arm_medium_blackout_relock,
    should_escalate_scan_shield, should_hold_missing_slot,
    should_jump_live_edge_blackout, should_relock_medium_blackout,
    spike_cushion_subframes_with_hal, spike_hold_duration, trim_clean_recovery_backlog_with_hal,
    trim_post_stall_backlog_with_hal_and_loss, update_pkt_subframe_count, update_scan_shield,
    update_scan_shield_from_spike, update_usb_repeat_stall,
    usb_clean_floor_subframes, ClockAnchorSample, ClockLoopPauseTracker, ClockSetpointAnchor,
    LateDropCushionTracker, LossWindow, OwdTracker, ADAPTIVE_DECAY_MAX_FEC_PERMILLE,
    MEDIUM_BLACKOUT_RELOCK_COOLDOWN, MEDIUM_BLACKOUT_RELOCK_WINDOW,
    PLC_EMERGENCY_WATERMARK_SUBFRAMES, SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
    USB_CLEAN_FLOOR_SUBFRAMES, USB_CLEAN_STEPDOWN_WINDOWS,
};

/// Whether an arrival spike should extend `cushion_hold_until` (and reset
/// `clean_recovery_windows` on non-USB links).
///
/// Inside the normal link ceiling (`<= ceiling + 2.0`), preserves baseline hold
/// behavior so harsh/clumpy Wi-Fi links stay 100% protected. Above the link
/// ceiling (latched in the 120-275 ms scan-shield zone), only extends the hold
/// when the spike actually threatens the elevated cushion.
#[inline]
pub(crate) fn should_extend_cushion_hold(
    adaptive_sf: f32,
    spike_floor: f32,
    ceiling: f32,
    raw_spike_us: f32,
) -> bool {
    if !(raw_spike_us.is_finite()
        && adaptive_sf.is_finite()
        && spike_floor.is_finite()
        && ceiling.is_finite())
        || raw_spike_us < 18_000.0
    {
        return false;
    }
    adaptive_sf <= ceiling + 2.0 || spike_floor + 4.0 >= adaptive_sf
}

/// Whether a backwards out-of-window sequence streak should trigger a full
/// RX resync (FIFO wipe) rather than dropping the packet as late.
#[inline]
pub(crate) fn should_trigger_backwards_resync(
    consecutive_empty_ticks: u16,
    next_streak: u8,
    fifo_now_sf: i16,
    silence_ok: bool,
) -> bool {
    consecutive_empty_ticks >= 40
        || (silence_ok
            && ((fifo_now_sf <= 0 && next_streak >= 2)
                || (fifo_now_sf > 0 && next_streak >= 3)))
}

/// Convert fractional FIFO occupancy (in subframes) to `i16`, rounding up
/// any positive fractional occupancy so `(0.0, 1.0)` never truncates to `0`.
#[inline]
pub(crate) fn fifo_subframes_ceil_i16(fifo_sf: f32) -> i16 {
    if !fifo_sf.is_finite() || fifo_sf <= 0.0 {
        0
    } else {
        fifo_sf.ceil().min(i16::MAX as f32) as i16
    }
}

/// Mean queued-packet bundle offset (in subframes) for the clock-drift setpoint.
/// On `usb_link` with `sf=1` packets arriving in `< 1.5 ms` host bursts, tracks
/// the burst length (`1..=4`) to eliminate sawtooth setpoint bias.
#[inline]
pub(crate) fn effective_bundle_mean_sf(
    usb_link: bool,
    pkt_sf: u8,
    usb_sf1_burst_pkts: u8,
) -> f32 {
    if usb_link && pkt_sf == 1 {
        let burst = usb_sf1_burst_pkts.clamp(1, 4);
        (burst.saturating_sub(1) as f32) * 0.5
    } else {
        (pkt_sf.saturating_sub(1) as f32) * 0.5
    }
}
use super::codec_dsp::{
    clear_opus_ring_and_modes, clear_skipped_playhead_slots, decode_opus_ring_slot,
    detect_playhead_codec_switch, opus_post_plc_rail_blowup, should_hold_opus_red_slot,
    snap_trim_target_to_packet_boundary, OpusDecodedTail, OpusPacketSlot,
};
use super::rebind::{
    adaptive_hold_duration, bt_coex_floor_for_link, configured_wifi_floor, is_usb_link,
    wifi_floor_for_packet, wifi_jitter_p95_floor,
};

/// Maximum resampled output buffer size (stereo f32 samples), sized for up to ~384 kHz DACs.
pub const RX_RESAMPLED_OUT_SAMPLES: usize = 4096;

/// Parameterized configuration for [`RxCore`].
///
/// Calibrated differences between the live production client (`lib.rs`) and
/// the deterministic simulator (`engine_sim.rs`) are explicitly represented
/// here so both callers share one state machine with zero silent threshold drift.
#[derive(Debug, Clone, Copy)]
pub struct RxCoreConfig {
    /// Configured target buffer in 2.5 ms subframes (may encode USB mode).
    pub target_buffer_subframes: f32,
    /// Whether this link uses USB tethering (no Wi-Fi/BT contention).
    pub usb_link: bool,
    /// Whether Bluetooth A2DP coexistence floor/ceiling is active on startup.
    pub bt_active: bool,
    /// Initial RFC 3550 inter-arrival jitter estimate in microseconds.
    /// Production starts warm at `2500.0`; simulation starts cold at `0.0`.
    pub initial_jitter_estimate_us: f32,
    /// Spike threshold (µs) that arms scan shield on non-BT `<4 sf` Wi-Fi links.
    /// Production uses `82_500.0` (exact boundary where `ceil(us / 2500.0) >= 34`
    /// starts passing `update_scan_shield_from_spike`); simulation uses `50_000.0`.
    pub non_bt_short_pkt_spike_shield_us: f32,
    /// Minimum silence since last live audio RX required before a backwards
    /// resync triggers (when `consecutive_empty_ticks < 40`).
    /// Production uses `500 ms`; simulation uses `20 ms`.
    pub backwards_resync_min_silence: Duration,
    /// Optional cap on the base floor used for the initial prebuffer gate.
    /// Production uses `None`; simulation uses `Some(12)`.
    pub prebuffer_base_floor_cap_subframes: Option<usize>,
    /// Whether backlog trims snap to a packet boundary when slots are queued.
    /// Production uses `true`; simulation uses `false`.
    pub snap_trim_to_packet_boundary: bool,
    /// Whether `clock_anchor` computes its base setpoint via
    /// `clock_anchor_floor_subframes` (production `true`) or
    /// `initial_wifi_floor.max(hal_burst_sf + hal_margin_sf)` (simulation `false`).
    pub clock_anchor_uses_floor_helper: bool,
    /// Whether RFC 3550 OWD/jitter updates skip reordered packets behind `latest_rx_seq`.
    /// Production uses `true`; simulation uses `false`.
    pub owd_skip_reordered_behind_head: bool,
    /// Whether `clock_pause_tracker` pauses on wall-clock radio stall detection
    /// (production `true`) vs `consecutive_empty_ticks > 0` (simulation `false`).
    pub clock_pause_uses_radio_stall: bool,
    /// Whether `enter_dtx_silence` immediately clears `burst_fifo` when quiescent
    /// and resets the clock controller (simulation `true`) vs preserving them
    /// until DTX wake (production `false`).
    pub reset_fifo_on_dtx: bool,
    /// Whether out-of-order `SilenceHeartbeat` packets behind `latest_rx_seq` are ignored.
    /// Both production and simulation use `true`.
    pub ignore_stale_dtx_heartbeat: bool,
    /// Whether `opus_ring` accepts native multi-subframe Opus frames up to
    /// `MAX_OPUS_NATIVE_FRAME_BYTES` and uses `OpusDecodedTail`.
    /// Production uses `true`; simulation uses `false`.
    pub enable_native_opus_span: bool,
}

impl RxCoreConfig {
    /// Production preset matching `audioshare-client-engine`'s live RX thresholds.
    pub fn production(target_buffer_subframes: f32, bt_active: bool) -> Self {
        let usb_link = is_usb_link(target_buffer_subframes);
        Self {
            target_buffer_subframes,
            usb_link,
            bt_active: !usb_link && bt_active,
            initial_jitter_estimate_us: 2500.0,
            non_bt_short_pkt_spike_shield_us: 82_500.0,
            backwards_resync_min_silence: Duration::from_millis(500),
            prebuffer_base_floor_cap_subframes: None,
            snap_trim_to_packet_boundary: true,
            clock_anchor_uses_floor_helper: true,
            owd_skip_reordered_behind_head: true,
            clock_pause_uses_radio_stall: true,
            reset_fifo_on_dtx: false,
            ignore_stale_dtx_heartbeat: true,
            enable_native_opus_span: true,
        }
    }

    /// Simulation preset matching `audioshare-sim-tests`'s calibrated thresholds.
    pub fn simulation(target_buffer_subframes: f32, bt_active: bool) -> Self {
        let usb_link = is_usb_link(target_buffer_subframes);
        Self {
            target_buffer_subframes,
            usb_link,
            bt_active: !usb_link && bt_active,
            initial_jitter_estimate_us: 0.0,
            non_bt_short_pkt_spike_shield_us: 50_000.0,
            backwards_resync_min_silence: Duration::from_millis(20),
            prebuffer_base_floor_cap_subframes: Some(12),
            snap_trim_to_packet_boundary: false,
            clock_anchor_uses_floor_helper: false,
            owd_skip_reordered_behind_head: false,
            clock_pause_uses_radio_stall: false,
            reset_fifo_on_dtx: true,
            ignore_stale_dtx_heartbeat: true,
            enable_native_opus_span: false,
        }
    }

    /// Maximum single Opus payload size accepted into `opus_ring`.
    #[inline]
    pub fn max_opus_slot_bytes(&self) -> usize {
        if self.enable_native_opus_span {
            MAX_OPUS_NATIVE_FRAME_BYTES
        } else {
            MAX_OPUS_SUBFRAME_BYTES
        }
    }
}

/// Outcome of evaluating a packet's sequence number for resync / backwards-drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResyncDecision {
    /// Normal in-window packet.
    Continue,
    /// Single backwards out-of-window packet dropped as late.
    DropLate,
    /// Resynced stream state to the new packet epoch.
    Resynced {
        was_dtx: bool,
        seq_delta: i16,
        fifo_now_subframes: i16,
    },
}

/// Outcome of a batch-end live-edge jump / medium-blackout relock evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BatchJumpOutcome {
    None,
    Jumped {
        skipped_subframes: i16,
        medium_relock: bool,
        shield_armed: bool,
        shield_subframes: f32,
    },
}

/// Computed watermark and target depth plan for one RX refill pass.
#[derive(Debug, Clone, Copy)]
pub struct RxTargetPlan {
    pub hal_burst_sf: f32,
    pub hal_margin_sf: f32,
    pub base_target: f32,
    pub base_fifo_subframes: usize,
    pub target_buf: f32,
    pub target_fifo_subframes: usize,
    pub fifo_watermark: usize,
    pub plc_emergency_watermark: usize,
    pub one_subframe_samples: usize,
}

/// Outcome of a backlog trim check.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimOutcome {
    pub old_play_seq: u16,
    pub skipped_subframes: i16,
    pub fifo_sf: f32,
}

/// Outcome of popping and decoding one subframe from `RxCore`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PopDecodeOutcome {
    /// Slot held back waiting for in-flight primary or live-edge PLC pacing.
    Hold,
    /// One subframe decoded or concealed into caller-provided `raw_subframe`.
    Popped {
        popped_seq: u16,
        status: u32,
        was_live_edge: bool,
        is_fec: bool,
        shield_armed: bool,
        shield_subframes: f32,
        consecutive_empty_ticks: u16,
        plc_burst_resynced: bool,
    },
}

/// Outcome of closing one periodic feedback/loss window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackWindowOutcome {
    pub fec_permille: u16,
    pub true_loss_permille: u16,
    pub late_drop_permille: u16,
    pub jitter_p95_us: u16,
    pub owd_gradient_ms_x10: i16,
    pub echo_tx_timestamp_us: u32,
}

/// Outcome of one clock-sync observation step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockSampleOutcome {
    Skipped,
    Paused,
    Updated { ratio_ppm: i32 },
}

/// Unified RX jitter-buffer, sequencer, Opus decode-at-pop, adaptive cushion,
/// scan-shield, PLC, and clock-sync state machine.
pub struct RxCore {
    pub config: RxCoreConfig,
    pub sequencer: ZeroJitterSequencer,
    pub opus_ring: Vec<OpusPacketSlot>,
    pub slot_codec_mode: Vec<Option<(u16, CodecMode)>>,
    pub last_played_codec_mode: Option<CodecMode>,
    pub opus_decoder: Option<OpusStreamDecoder>,
    pub opus_tail: OpusDecodedTail,
    pub resampler: ClockDriftResampler,
    pub burst_fifo: Arc<BurstDecouplerRing>,
    pub resampled_out: Vec<f32>,

    pub usb_link: bool,
    pub gaming_lock: bool,
    pub configured_floor: f32,
    pub initial_wifi_floor: f32,
    pub adaptive_wifi_subframes: f32,
    pub last_hal_burst_sf: f32,
    pub usb_clean_boot: bool,
    pub last_pkt_subframe_count: u8,
    pub smaller_pkt_run: u8,
    pub usb_sf1_burst_cur: u8,
    pub usb_sf1_burst_pkts: u8,
    pub usb_sf1_burst_below_ticks: u16,
    pub jitter_estimate_us: f32,

    pub scan_shield_until: Option<Instant>,
    pub scan_shield_subframes: f32,
    pub scan_shield_clean_windows: u16,
    pub last_scan_shield_burst_instant: Option<Instant>,
    pub scan_shield_repeat_burst_until: Option<Instant>,
    scan_shield_burst_recorded_this_stall: bool,
    pub last_usb_heavy_stall_instant: Option<Instant>,
    pub usb_repeat_stall_until: Option<Instant>,
    pub medium_blackout_relock_until: Option<Instant>,
    pub medium_blackout_relock_cooldown_until: Option<Instant>,
    pub pre_blackout_scan_shield_active: bool,
    pub cushion_hold_until: Instant,
    pub last_spike_instant: Option<Instant>,

    pub prev_clock_target_subframes: usize,
    pub clock_anchor: ClockSetpointAnchor,
    pub clock_pause_tracker: ClockLoopPauseTracker,
    pub clean_recovery_windows: u16,
    pub clean_recovery_trim_until: Option<Instant>,
    pub pll_freeze_until: Option<Instant>,
    pll_freeze_tier_ms: u64,
    pub backwards_resync_candidate: Option<(u16, u16)>,

    pub stream_initialized: bool,
    pub prebuffer_ready: bool,
    pub server_dtx_silent: bool,
    pub next_play_seq: u16,
    pub latest_rx_seq: u16,
    pub consecutive_empty_ticks: u16,
    live_edge_hold_applied_this_stall: bool,
    pub consecutive_fec_heals: u32,
    pub last_audio_rx_instant: Option<Instant>,
    pub last_usb_packet_instant: Option<Instant>,
    pub last_plc_emit: Option<Instant>,
    pub last_observed_ring_underruns: u32,

    pub loss_window: LossWindow,
    pub late_drop_tracker: LateDropCushionTracker,
    pub owd_tracker: OwdTracker,
}

impl RxCore {
    /// Construct a new `RxCore` with a freshly allocated `BurstDecouplerRing`.
    pub fn new(config: RxCoreConfig, out_rate_hz: u32, now: Instant) -> Self {
        Self::with_burst_fifo(
            config,
            out_rate_hz,
            Arc::new(BurstDecouplerRing::new()),
            now,
        )
    }

    /// Construct a new `RxCore` sharing an existing `Arc<BurstDecouplerRing>`
    /// (used by the live production engine to share the SPSC ring with AAudio/CPAL).
    pub fn with_burst_fifo(
        config: RxCoreConfig,
        out_rate_hz: u32,
        burst_fifo: Arc<BurstDecouplerRing>,
        now: Instant,
    ) -> Self {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(SAMPLE_RATE, out_rate_hz);
        let configured_floor = configured_wifi_floor(config.target_buffer_subframes);
        let initial_wifi_floor = bt_coex_floor_for_link(configured_floor, config.bt_active);
        let prev_clock_target_subframes = fifo_target_subframes(initial_wifi_floor);
        Self {
            config,
            sequencer: ZeroJitterSequencer::new(),
            opus_ring: vec![OpusPacketSlot::default(); RING_SLOTS],
            slot_codec_mode: vec![None; RING_SLOTS],
            last_played_codec_mode: None,
            opus_decoder: None,
            opus_tail: OpusDecodedTail::new(),
            resampler,
            burst_fifo,
            resampled_out: vec![0.0f32; RX_RESAMPLED_OUT_SAMPLES],

            usb_link: config.usb_link,
            gaming_lock: false,
            configured_floor,
            initial_wifi_floor,
            adaptive_wifi_subframes: initial_wifi_floor,
            last_hal_burst_sf: f32::NAN,
            usb_clean_boot: config.usb_link,
            last_pkt_subframe_count: 1,
            smaller_pkt_run: 0,
            usb_sf1_burst_cur: 1,
            usb_sf1_burst_pkts: 1,
            usb_sf1_burst_below_ticks: 0,
            jitter_estimate_us: config.initial_jitter_estimate_us,

            scan_shield_until: None,
            scan_shield_subframes: 0.0,
            scan_shield_clean_windows: 0,
            last_scan_shield_burst_instant: None,
            scan_shield_repeat_burst_until: None,
            scan_shield_burst_recorded_this_stall: false,
            last_usb_heavy_stall_instant: None,
            usb_repeat_stall_until: None,
            medium_blackout_relock_until: None,
            medium_blackout_relock_cooldown_until: None,
            pre_blackout_scan_shield_active: false,
            cushion_hold_until: now,
            last_spike_instant: None,

            prev_clock_target_subframes,
            clock_anchor: ClockSetpointAnchor::default(),
            clock_pause_tracker: ClockLoopPauseTracker::default(),
            clean_recovery_windows: 0,
            clean_recovery_trim_until: None,
            pll_freeze_until: None,
            pll_freeze_tier_ms: 0,
            backwards_resync_candidate: None,

            stream_initialized: false,
            prebuffer_ready: false,
            server_dtx_silent: false,
            next_play_seq: 0,
            latest_rx_seq: 0,
            consecutive_empty_ticks: 0,
            live_edge_hold_applied_this_stall: false,
            consecutive_fec_heals: 0,
            last_audio_rx_instant: None,
            last_usb_packet_instant: None,
            last_plc_emit: None,
            last_observed_ring_underruns: 0,

            loss_window: LossWindow::default(),
            late_drop_tracker: LateDropCushionTracker::new(),
            owd_tracker: OwdTracker::new(),
        }
    }

    /// Clear stream pipeline buffers and reset the clock controller (sim / resync helper).
    pub fn reset_stream_pipeline(&mut self) {
        self.prebuffer_ready = false;
        self.sequencer.reset();
        self.opus_decoder = None;
        self.opus_tail.clear();
        clear_opus_ring_and_modes(&mut self.opus_ring, &mut self.slot_codec_mode);
        self.burst_fifo.clear_when_quiescent();
        self.resampler.reset_clock_controller();
        self.clock_anchor.reset();
        self.clock_pause_tracker.reset();
        self.clear_pll_freeze();
        self.clear_usb_packet_timing();
        self.clear_scan_shield_repeat_burst();
        self.live_edge_hold_applied_this_stall = false;
    }

    /// Prepare stream state immediately before reopening an audio output device.
    pub fn prepare_output_reopen(&mut self) {
        self.burst_fifo.clear_when_quiescent();
        self.prebuffer_ready = false;
        self.last_plc_emit = None;
        self.sequencer.arm_fade_in();
        self.last_observed_ring_underruns = 0;
    }

    /// Clear USB packet inter-arrival timestamp and burst-latch state.
    #[inline]
    fn clear_usb_packet_timing(&mut self) {
        self.last_usb_packet_instant = None;
        self.usb_sf1_burst_cur = 1;
        self.usb_sf1_burst_pkts = 1;
        self.usb_sf1_burst_below_ticks = 0;
        self.last_usb_heavy_stall_instant = None;
        self.usb_repeat_stall_until = None;
    }

    /// Clear scan-shield repeat-burst history and per-stall recording latch.
    #[inline]
    fn clear_scan_shield_repeat_burst(&mut self) {
        self.last_scan_shield_burst_instant = None;
        self.scan_shield_repeat_burst_until = None;
        self.scan_shield_burst_recorded_this_stall = false;
    }

    /// Record at most one scan-shield burst per continuous stall/spike episode
    /// so a single >= 620 ms stall (or its recovery packet / LiveJump) cannot
    /// self-promote into the 6 s repeat-burst hold.
    #[inline]
    fn record_scan_shield_burst_once(&mut self, now: Instant) {
        if !self.scan_shield_burst_recorded_this_stall {
            record_scan_shield_burst(
                now,
                &mut self.last_scan_shield_burst_instant,
                &mut self.scan_shield_repeat_burst_until,
            );
            self.scan_shield_burst_recorded_this_stall = true;
        }
    }

    /// Finish resetting RX state after an output device reopen completes.
    /// Returns whether an active stream was reset (so caller can drain stale UDP).
    pub fn finish_output_reopen(&mut self) -> bool {
        self.clock_anchor.reset();
        self.clock_pause_tracker.reset();
        self.clear_pll_freeze();
        self.clear_usb_packet_timing();
        self.clear_scan_shield_repeat_burst();
        self.loss_window.reset();
        self.owd_tracker.reset();
        self.live_edge_hold_applied_this_stall = false;
        let was_initialized = self.stream_initialized;
        if self.stream_initialized {
            self.stream_initialized = false;
            self.sequencer.reset();
            self.opus_decoder = None;
            self.opus_tail.clear();
            self.consecutive_empty_ticks = 0;
            self.clean_recovery_trim_until = None;
            self.backwards_resync_candidate = None;
            self.last_played_codec_mode = None;
            clear_opus_ring_and_modes(&mut self.opus_ring, &mut self.slot_codec_mode);
        }
        was_initialized
    }

    /// Reset all stream state when the host enters DTX silence.
    /// Returns `true` if the heartbeat was accepted (false if ignored as stale).
    pub fn enter_dtx_silence(&mut self, base_seq: u16) -> bool {
        if self.config.ignore_stale_dtx_heartbeat
            && self.stream_initialized
            && !self.server_dtx_silent
            && (base_seq.wrapping_sub(self.latest_rx_seq) as i16) < 0
        {
            return false;
        }
        if self.config.reset_fifo_on_dtx {
            if !self.server_dtx_silent {
                self.server_dtx_silent = true;
                self.stream_initialized = false;
                self.reset_stream_pipeline();
                self.consecutive_empty_ticks = 0;
                self.live_edge_hold_applied_this_stall = false;
                self.scan_shield_until = None;
                self.scan_shield_subframes = 0.0;
                self.scan_shield_clean_windows = 0;
                self.clear_scan_shield_repeat_burst();
                self.last_spike_instant = None;
                self.clean_recovery_trim_until = None;
                self.clear_pll_freeze();
                self.medium_blackout_relock_until = None;
                self.medium_blackout_relock_cooldown_until = None;
                self.pre_blackout_scan_shield_active = false;
                self.last_audio_rx_instant = None;
                self.clear_usb_packet_timing();
                self.last_plc_emit = None;
                self.owd_tracker.reset();
            }
            return true;
        }

        self.server_dtx_silent = true;
        self.last_audio_rx_instant = None;
        self.clear_usb_packet_timing();
        self.scan_shield_until = None;
        self.scan_shield_subframes = 0.0;
        self.scan_shield_clean_windows = 0;
        self.clear_scan_shield_repeat_burst();
        self.last_spike_instant = None;
        self.clean_recovery_trim_until = None;
        self.clear_pll_freeze();
        self.medium_blackout_relock_until = None;
        self.medium_blackout_relock_cooldown_until = None;
        self.pre_blackout_scan_shield_active = false;
        self.prebuffer_ready = false;
        self.next_play_seq = base_seq;
        self.latest_rx_seq = base_seq;
        self.owd_tracker.reset();
        self.sequencer.reset();
        self.opus_decoder = None;
        self.opus_tail.clear();
        self.last_plc_emit = None;
        self.consecutive_empty_ticks = 0;
        self.live_edge_hold_applied_this_stall = false;
        self.backwards_resync_candidate = None;
        self.consecutive_fec_heals = 0;
        self.late_drop_tracker.reset();
        self.last_played_codec_mode = None;
        self.clock_anchor.reset();
        self.clock_pause_tracker.reset();
        clear_opus_ring_and_modes(&mut self.opus_ring, &mut self.slot_codec_mode);
        true
    }

    /// Update the rolling packet subframe-count estimate.
    #[inline]
    pub fn observe_pkt_subframe_count(&mut self, subframe_count: u8) {
        update_pkt_subframe_count(
            &mut self.last_pkt_subframe_count,
            &mut self.smaller_pkt_run,
            subframe_count,
        );
        if !self.usb_link || self.last_pkt_subframe_count != 1 {
            self.usb_sf1_burst_cur = 1;
            self.usb_sf1_burst_pkts = 1;
            self.usb_sf1_burst_below_ticks = 0;
        }
    }

    /// Return the route-aware adaptive cushion ceiling in subframes.
    #[inline]
    pub fn link_ceiling(
        &mut self,
        bt_active: bool,
        now: Instant,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
    ) -> f32 {
        if self.usb_link {
            self.scan_shield_until = None;
            self.scan_shield_subframes = 0.0;
            self.clear_scan_shield_repeat_burst();
            let repeat_stall = self.usb_repeat_stall_until.is_some_and(|u| now < u);
            if !repeat_stall {
                self.usb_repeat_stall_until = None;
            }
            return effective_usb_ceiling(hal_burst_sf, hal_margin_sf, repeat_stall);
        }
        effective_link_ceiling(
            false,
            bt_active,
            self.last_pkt_subframe_count,
            now,
            &mut self.scan_shield_until,
            &mut self.scan_shield_subframes,
            hal_burst_sf,
            hal_margin_sf,
        )
    }

    /// Current network sequencer depth in subframes.
    #[inline]
    pub fn net_subframes(&self) -> f32 {
        (self.latest_rx_seq.wrapping_add(1).wrapping_sub(self.next_play_seq) as i16).max(0) as f32
    }

    /// Current decoupler FIFO depth in subframes.
    #[inline]
    pub fn fifo_subframes(&self) -> f32 {
        self.resampler
            .samples_to_subframes(self.burst_fifo.available_samples())
    }

    /// Current clock-drift resampler ratio offset in PPM.
    #[inline]
    pub fn effective_ratio_ppm(&self) -> i32 {
        (((self.resampler.ratio / self.resampler.base_ratio) - 1.0) * 1.0e6).round() as i32
    }

    /// Effective adaptive cushion respecting `gaming_lock` and any active
    /// `medium_blackout_relock_until` cap so playhead hold, expansion, resync,
    /// jump, and jitter checks stay consistent with `compute_base_target`.
    #[inline]
    pub fn effective_cushion_subframes(&self, gaming_lock: bool, now: Instant) -> f32 {
        let mut eff = self.adaptive_wifi_subframes;
        if self.medium_blackout_relock_until.is_some_and(|u| now < u) {
            let hal_burst_sf = if self.last_hal_burst_sf.is_finite() {
                self.last_hal_burst_sf.max(0.0)
            } else {
                0.0
            };
            let hal_margin_sf = self.effective_hal_margin_sf(
                hal_burst_sf,
                hal_burst_margin_for_link(hal_burst_sf, self.usb_link),
                now,
            );
            eff = eff.min(medium_blackout_relock_cushion(
                self.initial_wifi_floor,
                hal_burst_sf,
                hal_margin_sf,
            ));
        }
        if gaming_lock {
            eff = eff.min(gaming_base_target_subframes(
                self.last_pkt_subframe_count,
                self.jitter_estimate_us,
            ));
        }
        eff
    }

    /// Evaluate stream initialization, DTX wake-up, backwards out-of-window
    /// protection, and forward stream resync for an arriving audio packet.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_packet_resync(
        &mut self,
        base_seq: u16,
        subframe_count: u8,
        batch_packets: usize,
        batch_max_end_seq: u16,
        now: Instant,
    ) -> ResyncDecision {
        let was_dtx = self.server_dtx_silent;
        self.server_dtx_silent = false;

        if !self.stream_initialized {
            self.next_play_seq = base_seq;
            self.latest_rx_seq = base_seq;
            self.stream_initialized = true;
            if was_dtx {
                self.reset_on_resync_internal(base_seq, true);
                return ResyncDecision::Resynced {
                    was_dtx: true,
                    seq_delta: 0,
                    fifo_now_subframes: 0,
                };
            }
            self.consecutive_empty_ticks = 0;
            self.last_plc_emit = None;
            self.live_edge_hold_applied_this_stall = false;
            self.scan_shield_burst_recorded_this_stall = false;
            self.backwards_resync_candidate = None;
            return ResyncDecision::Continue;
        }

        let seq_delta = base_seq.wrapping_sub(self.next_play_seq) as i16;
        let fifo_now_sf = fifo_subframes_ceil_i16(self.fifo_subframes());
        let resync_ahead = resync_ahead_subframes(fifo_now_sf);
        let eff_cushion = self.effective_cushion_subframes(self.gaming_lock, now);
        let resync_behind = resync_behind_subframes(eff_cushion, self.consecutive_empty_ticks);
        let backwards_out_of_window = !was_dtx && seq_delta < resync_behind;
        let mut trigger_backwards_resync = false;
        if backwards_out_of_window {
            if should_trigger_backwards_resync(self.consecutive_empty_ticks, 0, fifo_now_sf, false) {
                trigger_backwards_resync = true;
            } else {
                let next_streak = match self.backwards_resync_candidate {
                    Some((prev_b, count))
                        if (base_seq.wrapping_sub(prev_b) as i16) > 0
                            && (base_seq.wrapping_sub(prev_b) as i16) <= 16 =>
                    {
                        count.saturating_add(1)
                    }
                    _ => 1,
                };
                self.backwards_resync_candidate = Some((base_seq, next_streak));
                let silence_ok = if self.config.backwards_resync_min_silence.is_zero() {
                    true
                } else {
                    self.last_audio_rx_instant
                        .map_or(Duration::MAX, |last| now.saturating_duration_since(last))
                        >= self.config.backwards_resync_min_silence
                };
                if should_trigger_backwards_resync(
                    self.consecutive_empty_ticks,
                    next_streak.min(u8::MAX as u16) as u8,
                    fifo_now_sf,
                    silence_ok,
                ) {
                    trigger_backwards_resync = true;
                } else {
                    self.loss_window.record_late_drop(subframe_count as u32);
                    return ResyncDecision::DropLate;
                }
            }
        } else {
            self.backwards_resync_candidate = None;
        }

        let is_contiguous_clump = is_contiguous_clump_continuation(
            batch_packets,
            batch_max_end_seq,
            base_seq,
            seq_delta,
        );
        if was_dtx
            || (seq_delta > resync_ahead && !is_contiguous_clump)
            || trigger_backwards_resync
        {
            self.reset_on_resync_internal(base_seq, was_dtx);
            ResyncDecision::Resynced {
                was_dtx,
                seq_delta,
                fifo_now_subframes: fifo_now_sf,
            }
        } else {
            ResyncDecision::Continue
        }
    }

    fn reset_on_resync_internal(&mut self, base_seq: u16, was_dtx: bool) {
        self.sequencer.reset();
        if self.config.reset_fifo_on_dtx {
            self.burst_fifo.clear_when_quiescent();
        } else if !was_dtx || self.burst_fifo.available_samples() > 0 {
            self.burst_fifo.request_clear();
        }
        self.next_play_seq = base_seq;
        self.latest_rx_seq = base_seq;
        self.prebuffer_ready = false;
        self.last_plc_emit = None;
        self.consecutive_empty_ticks = 0;
        self.live_edge_hold_applied_this_stall = false;
        self.clean_recovery_trim_until = None;
        self.clear_pll_freeze();
        self.medium_blackout_relock_until = None;
        self.pre_blackout_scan_shield_active = false;
        self.scan_shield_until = None;
        self.scan_shield_subframes = 0.0;
        self.scan_shield_clean_windows = 0;
        self.backwards_resync_candidate = None;
        self.consecutive_fec_heals = 0;
        self.owd_tracker.reset();
        self.late_drop_tracker.reset();
        self.last_audio_rx_instant = None;
        self.clear_usb_packet_timing();
        self.clear_scan_shield_repeat_burst();
        self.opus_decoder = None;
        self.opus_tail.clear();
        self.last_played_codec_mode = None;
        if self.config.reset_fifo_on_dtx {
            self.resampler.reset_clock_controller();
        } else if was_dtx {
            self.resampler.reset_clock_window();
            self.resampler.reset_filter_state();
        } else {
            self.resampler.reset_clock_controller();
            self.resampler.reset_filter_state();
        }
        self.clock_anchor.reset();
        self.clock_pause_tracker.reset();
        clear_opus_ring_and_modes(&mut self.opus_ring, &mut self.slot_codec_mode);
    }

    /// Update RFC 3550 jitter, OWD tracker, proactive cushion, and (in production)
    /// immediate per-packet spike shield arming. Returns the observed `raw_spike_us`.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_packet_timing(
        &mut self,
        rx_now_us: u32,
        tx_now_us: u32,
        is_first_in_batch: bool,
        bt_active: bool,
        hal_burst_sf: f32,
        now: Instant,
        apply_per_packet_cushion: bool,
    ) -> f32 {
        let mut raw_spike_us = 0.0f32;
        if let Some(raw_delta) = self
            .owd_tracker
            .observe(rx_now_us, tx_now_us, is_first_in_batch)
        {
            raw_spike_us = raw_delta.min(150_000) as f32;
            let transit_delta = raw_delta.min(50_000) as f32;
            self.jitter_estimate_us += (transit_delta - self.jitter_estimate_us) * (1.0 / 16.0);
        }
        let usb_gap_stall = if self.usb_link {
            let usb_gap_threshold = Duration::from_micros(
                ((self.last_pkt_subframe_count.max(1) as u64) * 2_500 + 9_500).max(12_000),
            );
            let gap = self
                .last_usb_packet_instant
                .map(|prev| now.saturating_duration_since(prev));
            let stall = gap.is_some_and(|d| d > usb_gap_threshold);
            if self.last_pkt_subframe_count == 1 {
                if gap.is_some_and(|d| d < Duration::from_micros(1_500)) {
                    self.usb_sf1_burst_cur = self.usb_sf1_burst_cur.saturating_add(1).min(4);
                } else {
                    self.usb_sf1_burst_cur = 1;
                }
                if self.usb_sf1_burst_cur > self.usb_sf1_burst_pkts {
                    self.usb_sf1_burst_pkts = self.usb_sf1_burst_cur;
                    self.usb_sf1_burst_below_ticks = 0;
                } else if self.usb_sf1_burst_cur < self.usb_sf1_burst_pkts {
                    self.usb_sf1_burst_below_ticks =
                        self.usb_sf1_burst_below_ticks.saturating_add(1);
                    if self.usb_sf1_burst_below_ticks >= 200 {
                        self.usb_sf1_burst_pkts = self.usb_sf1_burst_pkts.saturating_sub(1).max(1);
                        self.usb_sf1_burst_below_ticks = 0;
                    }
                } else {
                    self.usb_sf1_burst_below_ticks = 0;
                }
            } else {
                self.usb_sf1_burst_cur = 1;
                self.usb_sf1_burst_pkts = 1;
                self.usb_sf1_burst_below_ticks = 0;
            }
            self.last_usb_packet_instant = Some(now);
            stall
        } else {
            self.clear_usb_packet_timing();
            false
        };
        if !apply_per_packet_cushion {
            if usb_gap_stall && self.usb_clean_boot {
                self.usb_clean_boot = false;
                self.clean_recovery_windows = 0;
            }
            return raw_spike_us;
        }
        self.observe_hal_burst_sf(hal_burst_sf);
        if raw_spike_us >= 18_000.0 || usb_gap_stall {
            self.usb_clean_boot = false;
            if self.usb_link || usb_gap_stall {
                self.clean_recovery_windows = 0;
            }
        }
        let bt_now = !self.usb_link && bt_active;
        let link_base_floor = if self.usb_link {
            let clean_w = if self.usb_clean_boot {
                USB_CLEAN_STEPDOWN_WINDOWS
            } else {
                self.clean_recovery_windows
            };
            usb_clean_floor_subframes(hal_burst_sf, clean_w, self.gaming_lock)
        } else {
            self.configured_floor
        };
        let bt_coex_floor = bt_coex_floor_for_link(link_base_floor, bt_now);
        self.initial_wifi_floor = wifi_floor_for_packet(bt_coex_floor, self.last_pkt_subframe_count);
        let hal_margin_now = self.effective_hal_margin_sf(
            hal_burst_sf,
            hal_burst_margin_for_link(hal_burst_sf, self.usb_link),
            now,
        );
        let hal_floor_now = hal_burst_sf + hal_margin_now;
        if self.usb_link
            && update_usb_repeat_stall(
                raw_spike_us,
                now,
                &mut self.last_usb_heavy_stall_instant,
                &mut self.usb_repeat_stall_until,
            )
        {
            self.cushion_hold_until = self.cushion_hold_until.max(now + Duration::from_secs(6));
        }
        let wifi_ceiling = self
            .link_ceiling(bt_now, now, hal_burst_sf, hal_margin_now)
            .max(self.initial_wifi_floor);
        let proactive_floor = ((self.jitter_estimate_us / 2500.0) * 2.6)
            .clamp(self.initial_wifi_floor, wifi_ceiling);
        let spike_floor = if raw_spike_us >= 18_000.0 {
            spike_cushion_subframes_with_hal(
                self.initial_wifi_floor.max(hal_floor_now),
                raw_spike_us,
                hal_burst_sf,
                wifi_ceiling,
            )
        } else {
            self.initial_wifi_floor
        };
        let hal_extra = if bt_now {
            0.0
        } else {
            (hal_floor_now - 6.0).max(0.0)
        };
        let normal_ceiling = if self.usb_link {
            wifi_ceiling
        } else {
            (base_wifi_ceiling(bt_now, self.last_pkt_subframe_count) + hal_extra)
                .max(self.initial_wifi_floor)
        };
        let spike_triggers_shield = !self.usb_link
            && if bt_now || self.last_pkt_subframe_count >= 4 {
                raw_spike_us >= 50_000.0
            } else {
                raw_spike_us >= self.config.non_bt_short_pkt_spike_shield_us
            };
        let mut shield_armed = false;
        if spike_triggers_shield {
            let was_unarmed = self.scan_shield_until.is_none_or(|u| now >= u);
            let prev_sf = self.scan_shield_subframes;
            shield_armed = update_scan_shield_from_spike(
                bt_now,
                normal_ceiling,
                ((raw_spike_us / 2500.0).ceil() as u16).max(20),
                now,
                &mut self.scan_shield_until,
                &mut self.scan_shield_subframes,
            );
            if shield_armed {
                if !bt_now {
                    self.record_scan_shield_burst_once(now);
                }
                self.adaptive_wifi_subframes =
                    self.adaptive_wifi_subframes.max(self.scan_shield_subframes);
                self.scan_shield_clean_windows = 0;
                if was_unarmed || self.scan_shield_subframes > prev_sf + 0.5 {
                    self.resampler.reset_clock_window();
                    self.arm_pll_freeze(now, if bt_now { 600 } else { 150 });
                }
            }
        }
        if !shield_armed && self.consecutive_empty_ticks == 0 {
            self.scan_shield_burst_recorded_this_stall = false;
        }
        let raw_spike_sf = if raw_spike_us.is_finite() {
            (raw_spike_us / 2500.0 + 1.0 + hal_burst_sf.max(0.0)).max(spike_floor)
        } else {
            spike_floor
        };
        let extend_hold = shield_armed
            || should_extend_cushion_hold(
                self.adaptive_wifi_subframes,
                raw_spike_sf,
                normal_ceiling,
                raw_spike_us,
            )
            || (!self.usb_link
                && self.loss_window.last_permille() > 0
                && raw_spike_us.is_finite()
                && raw_spike_us >= 18_000.0);
        if extend_hold {
            if !self.usb_link {
                self.clean_recovery_windows = 0;
            }
            let hold_dur = spike_hold_duration(self.usb_link, now, &mut self.last_spike_instant);
            self.cushion_hold_until = self.cushion_hold_until.max(now + hold_dur);
        }
        self.adaptive_wifi_subframes = self
            .adaptive_wifi_subframes
            .max(proactive_floor)
            .max(spike_floor);
        raw_spike_us
    }

    /// Apply cushion expansion when a late primary packet arrived past the playhead.
    pub fn apply_late_drop_lift(
        &mut self,
        pkt_max_late_sf: u16,
        bt_active: bool,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        now: Instant,
    ) {
        self.observe_hal_burst_sf(hal_burst_sf);
        let late_lift = late_drop_cushion_lift_subframes(pkt_max_late_sf, self.usb_link);
        if late_lift > 0.0 {
            self.usb_clean_boot = false;
            self.clean_recovery_windows = 0;
            self.late_drop_tracker
                .credit_expand_from_late_packet(pkt_max_late_sf, self.usb_link);
            let late_ceiling = self
                .link_ceiling(bt_active, now, hal_burst_sf, hal_margin_sf)
                .max(self.initial_wifi_floor);
            self.adaptive_wifi_subframes =
                (self.adaptive_wifi_subframes + late_lift).min(late_ceiling);
            self.cushion_hold_until = self
                .cushion_hold_until
                .max(now + adaptive_hold_duration(self.usb_link, 4_000));
        }
    }

    /// Update batch-end spike cushion/shield (used by simulator batch processing).
    pub fn apply_batch_arrival_spike(
        &mut self,
        raw_arrival_spike_us: f32,
        bt_active: bool,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        now: Instant,
    ) -> (bool, f32) {
        // Sanitize non-finite spike inputs (NaN / ±Inf) to 0.0 so regular batch
        // housekeeping (HAL burst observation, floor refresh, expired-shield decay,
        // proactive floor clamp) still runs while preventing bogus shield arming.
        let raw_arrival_spike_us = if raw_arrival_spike_us.is_finite() {
            raw_arrival_spike_us
        } else {
            0.0
        };
        self.observe_hal_burst_sf(hal_burst_sf);
        if raw_arrival_spike_us >= 18_000.0 {
            self.usb_clean_boot = false;
            if self.usb_link {
                self.clean_recovery_windows = 0;
            }
        }
        let link_base_floor = if self.usb_link {
            let clean_w = if self.usb_clean_boot {
                USB_CLEAN_STEPDOWN_WINDOWS
            } else {
                self.clean_recovery_windows
            };
            usb_clean_floor_subframes(hal_burst_sf, clean_w, self.gaming_lock)
        } else {
            self.configured_floor
        };
        let bt_now = !self.usb_link && bt_active;
        let bt_coex_floor = bt_coex_floor_for_link(link_base_floor, bt_now);
        self.initial_wifi_floor = wifi_floor_for_packet(bt_coex_floor, self.last_pkt_subframe_count);
        if self.usb_link
            && update_usb_repeat_stall(
                raw_arrival_spike_us,
                now,
                &mut self.last_usb_heavy_stall_instant,
                &mut self.usb_repeat_stall_until,
            )
        {
            self.cushion_hold_until = self.cushion_hold_until.max(now + Duration::from_secs(6));
        }
        let ceiling = self
            .link_ceiling(bt_active, now, hal_burst_sf, hal_margin_sf)
            .max(self.initial_wifi_floor);
        let proactive_floor = ((self.jitter_estimate_us / 2500.0) * 2.6)
            .clamp(self.initial_wifi_floor, ceiling);
        let spike_floor = if raw_arrival_spike_us >= 18_000.0 {
            spike_cushion_subframes_with_hal(
                self.initial_wifi_floor.max(hal_burst_sf + hal_margin_sf),
                raw_arrival_spike_us,
                hal_burst_sf,
                ceiling,
            )
        } else {
            self.initial_wifi_floor
        };
        let hal_floor_now = hal_burst_sf + hal_margin_sf;
        let hal_extra = if bt_now {
            0.0
        } else {
            (hal_floor_now - 6.0).max(0.0)
        };
        let normal_ceiling = if self.usb_link {
            ceiling
        } else {
            (base_wifi_ceiling(bt_now, self.last_pkt_subframe_count) + hal_extra)
                .max(self.initial_wifi_floor)
        };
        let threshold = if bt_active || self.last_pkt_subframe_count >= 4 {
            50_000.0
        } else {
            self.config.non_bt_short_pkt_spike_shield_us
        };
        let mut shield_armed = false;
        let mut shield_newly_armed = false;
        let mut armed_sf = 0.0f32;
        if !self.usb_link && raw_arrival_spike_us > 0.0 && raw_arrival_spike_us >= threshold {
            let empty_equiv = ((raw_arrival_spike_us / 2500.0).ceil() as u16).max(20);
            let was_unarmed = self.scan_shield_until.is_none_or(|u| now >= u);
            let prev_sf = self.scan_shield_subframes;
            if update_scan_shield_from_spike(
                bt_active,
                normal_ceiling,
                empty_equiv,
                now,
                &mut self.scan_shield_until,
                &mut self.scan_shield_subframes,
            ) {
                shield_armed = true;
                if !bt_active {
                    self.record_scan_shield_burst_once(now);
                }
                self.scan_shield_clean_windows = 0;
                self.adaptive_wifi_subframes =
                    self.adaptive_wifi_subframes.max(self.scan_shield_subframes);
                if was_unarmed || self.scan_shield_subframes > prev_sf + 0.5 {
                    shield_newly_armed = true;
                    armed_sf = self.scan_shield_subframes;
                    self.resampler.reset_clock_window();
                    self.arm_pll_freeze(now, if bt_active { 600 } else { 150 });
                }
            }
        }
        if !shield_armed && self.consecutive_empty_ticks == 0 {
            self.scan_shield_burst_recorded_this_stall = false;
        }
        let raw_spike_sf = (raw_arrival_spike_us / 2500.0 + 1.0 + hal_burst_sf.max(0.0)).max(spike_floor);
        let extend_hold = shield_armed
            || should_extend_cushion_hold(
                self.adaptive_wifi_subframes,
                raw_spike_sf,
                normal_ceiling,
                raw_arrival_spike_us,
            )
            || (!self.usb_link
                && self.loss_window.last_permille() > 0
                && raw_arrival_spike_us >= 18_000.0);
        if extend_hold {
            if !self.usb_link {
                self.clean_recovery_windows = 0;
            }
            let hold_dur = spike_hold_duration(self.usb_link, now, &mut self.last_spike_instant);
            self.cushion_hold_until = self.cushion_hold_until.max(now + hold_dur);
        }
        self.adaptive_wifi_subframes = self
            .adaptive_wifi_subframes
            .max(proactive_floor)
            .max(spike_floor)
            .min(ceiling.max(self.scan_shield_subframes));
        (shield_newly_armed, armed_sf)
    }

    /// Evaluate live-edge blackout jump and medium-blackout relock after draining a batch.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_batch_jump(
        &mut self,
        pre_batch_empty_ticks: u16,
        pre_batch_latest_rx_seq: u16,
        pre_batch_audio_rx_instant: Option<Instant>,
        batch_min_seq: u16,
        batch_max_end_seq: u16,
        bt_active: bool,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        now: Instant,
    ) -> BatchJumpOutcome {
        let relock_window_active = self.medium_blackout_relock_until.is_some_and(|u| now < u);
        if pre_batch_empty_ticks < 16 && !relock_window_active {
            return BatchJumpOutcome::None;
        }
        let scan_shield_active = self.scan_shield_until.is_some_and(|u| now < u);
        let cur_target_fifo_sf = fifo_target_subframes(
            self.effective_cushion_subframes(self.gaming_lock, now)
                .max(hal_burst_sf + hal_margin_sf),
        ) as i16;
        let relock_cushion = medium_blackout_relock_cushion(
            self.initial_wifi_floor,
            hal_burst_sf,
            hal_margin_sf,
        );
        let relock_target_sf = fifo_target_subframes(relock_cushion) as i16;
        let fifo_now_sf = fifo_subframes_ceil_i16(self.fifo_subframes());
        let ahead = resync_ahead_subframes(fifo_now_sf);
        let d_min = batch_min_seq.wrapping_sub(self.next_play_seq) as i16;
        let d_max = batch_max_end_seq.wrapping_sub(self.next_play_seq) as i16;
        let pre_batch_rx_silence = pre_batch_audio_rx_instant
            .map_or(Duration::ZERO, |rx_at| now.saturating_duration_since(rx_at));
        let relock_cooldown_active = self
            .medium_blackout_relock_cooldown_until
            .is_some_and(|u| now < u);
        let medium_relock = should_relock_medium_blackout(
            pre_batch_empty_ticks,
            pre_batch_rx_silence,
            relock_window_active,
            self.pre_blackout_scan_shield_active,
            relock_cooldown_active,
            d_max,
            relock_target_sf,
            ahead,
        );
        let standard_jump = !medium_relock
            && should_jump_live_edge_blackout(
                pre_batch_empty_ticks,
                pre_batch_latest_rx_seq.wrapping_sub(self.next_play_seq) as i16,
                d_min.max(d_max),
                cur_target_fifo_sf,
                ahead,
                scan_shield_active,
            );
        if !medium_relock && !standard_jump {
            return BatchJumpOutcome::None;
        }
        let mut shield_newly_armed = false;
        let mut shield_sf = 0.0f32;
        if medium_relock {
            self.scan_shield_until = None;
            self.scan_shield_subframes = 0.0;
            self.clear_scan_shield_repeat_burst();
            self.adaptive_wifi_subframes = relock_cushion;
            self.late_drop_tracker.reset();
            self.cushion_hold_until = now + adaptive_hold_duration(self.usb_link, 2_000);
            self.medium_blackout_relock_until = None;
            self.medium_blackout_relock_cooldown_until =
                Some(now + MEDIUM_BLACKOUT_RELOCK_COOLDOWN);
            self.pre_blackout_scan_shield_active = false;
        } else if !self.usb_link {
            let shield_span = live_jump_scan_shield_span(
                bt_active,
                pre_batch_empty_ticks,
                d_max,
                self.loss_window.last_permille(),
                self.loss_window.last_late_drop_permille(),
                self.loss_window.elevated_loss_windows(),
            );
            let was_unarmed = self.scan_shield_until.is_none_or(|u| now >= u);
            let prev_sf = self.scan_shield_subframes;
            if update_scan_shield(
                bt_active,
                self.last_pkt_subframe_count,
                shield_span,
                now,
                &mut self.scan_shield_until,
                &mut self.scan_shield_subframes,
            ) {
                if !bt_active {
                    self.record_scan_shield_burst_once(now);
                }
                let ceil = self.link_ceiling(bt_active, now, hal_burst_sf, hal_margin_sf);
                self.adaptive_wifi_subframes = self
                    .adaptive_wifi_subframes
                    .max(self.scan_shield_subframes)
                    .min(ceil);
                if was_unarmed || self.scan_shield_subframes > prev_sf + 0.5 {
                    shield_newly_armed = true;
                    shield_sf = self.scan_shield_subframes;
                    self.scan_shield_clean_windows = 0;
                    self.resampler.reset_clock_window();
                    self.arm_pll_freeze(now, if bt_active { 600 } else { 150 });
                }
            }
        }
        let eff_target = fifo_target_subframes(
            self.effective_cushion_subframes(self.gaming_lock, now)
                .max(hal_burst_sf + hal_margin_sf),
        ) as u16;
        let win_start = batch_max_end_seq.wrapping_sub(eff_target);
        let mut target = if (win_start.wrapping_sub(batch_min_seq) as i16) > 0 {
            win_start
        } else {
            batch_min_seq
        };
        let mut probe = target;
        loop {
            let idx = (probe as usize) & (RING_SLOTS - 1);
            let has_slot =
                !self.sequencer.is_slot_missing(probe) || self.opus_ring[idx].seq == Some(probe);
            if has_slot || probe == batch_max_end_seq {
                target = probe;
                break;
            }
            probe = probe.wrapping_add(1);
        }
        let skipped = target.wrapping_sub(self.next_play_seq) as i16;
        if skipped > 0 {
            self.opus_tail.clear();
            clear_skipped_playhead_slots(
                self.next_play_seq,
                target,
                &self.sequencer,
                &mut self.opus_ring,
                &mut self.slot_codec_mode,
                &mut self.opus_decoder,
            );
            self.next_play_seq = target;
            self.sequencer.arm_declick();
            self.consecutive_empty_ticks = 0;
            if self.config.reset_fifo_on_dtx {
                self.medium_blackout_relock_until = None;
            }
            self.pre_blackout_scan_shield_active = false;
            self.late_drop_tracker.reset();
            self.last_plc_emit = None;
            self.live_edge_hold_applied_this_stall = false;
            self.clock_anchor.on_backlog_trim(skipped as f32);
            self.resampler.reset_clock_window();
            self.arm_pll_freeze(now, 150);
            BatchJumpOutcome::Jumped {
                skipped_subframes: skipped,
                medium_relock,
                shield_armed: shield_newly_armed,
                shield_subframes: shield_sf,
            }
        } else {
            BatchJumpOutcome::None
        }
    }

    /// Record the observed HAL burst size and seed clean USB links directly at
    /// [`USB_CLEAN_FLOOR_SUBFRAMES`] (`4.0 sf` / `10.0 ms`) before stream init
    /// so there is zero mid-stream clock-drift slew on clean lossless USB.
    #[inline]
    pub(crate) fn observe_hal_burst_sf(&mut self, hal_burst_sf: f32) {
        let first_obs = self.last_hal_burst_sf.is_nan();
        self.last_hal_burst_sf = hal_burst_sf;
        if self.usb_link && self.usb_clean_boot && !self.prebuffer_ready {
            if hal_burst_sf.is_finite() && (0.0..=2.0).contains(&hal_burst_sf) {
                if first_obs {
                    self.initial_wifi_floor = USB_CLEAN_FLOOR_SUBFRAMES;
                    self.adaptive_wifi_subframes = USB_CLEAN_FLOOR_SUBFRAMES;
                    self.prev_clock_target_subframes =
                        fifo_target_subframes(USB_CLEAN_FLOOR_SUBFRAMES);
                }
            } else {
                self.usb_clean_boot = false;
                let restored_floor =
                    bt_coex_floor_for_link(self.configured_floor, self.config.bt_active);
                let restored_floor =
                    wifi_floor_for_packet(restored_floor, self.last_pkt_subframe_count);
                if self.initial_wifi_floor < restored_floor {
                    self.initial_wifi_floor = restored_floor;
                    self.adaptive_wifi_subframes =
                        self.adaptive_wifi_subframes.max(restored_floor);
                    self.prev_clock_target_subframes =
                        fifo_target_subframes(self.adaptive_wifi_subframes);
                }
            }
        }
    }

    /// Effective HAL burst margin, allowing clean USB links (`usb_clean_boot`,
    /// `0.0 <= hal_burst_sf <= 2.0`, no active hold, and no empty ticks) to use
    /// `+2.0 sf` (`10.0 ms` total with a `5.0 ms` HAL burst). Reverts immediately
    /// to the full `hal_margin_sf` (`+3.0 sf`) after any stall/spike/loss.
    #[inline]
    pub fn effective_hal_margin_sf(
        &self,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        now: Instant,
    ) -> f32 {
        if self.usb_link
            && self.usb_clean_boot
            && hal_burst_sf.is_finite()
            && (0.0..=2.0).contains(&hal_burst_sf)
            && now >= self.cushion_hold_until
            && self.consecutive_empty_ticks == 0
        {
            hal_margin_sf.min(2.0)
        } else {
            hal_margin_sf
        }
    }

    /// Account for any silent `BurstDecouplerRing` underruns observed since the last pass.
    pub fn observe_ring_underruns(
        &mut self,
        cur_ring_underruns: u32,
        bt_active: bool,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        now: Instant,
    ) {
        self.observe_hal_burst_sf(hal_burst_sf);
        let dtx_or_unready = !self.stream_initialized || !self.prebuffer_ready || self.server_dtx_silent;
        let delta = if dtx_or_unready {
            0
        } else {
            cur_ring_underruns.wrapping_sub(self.last_observed_ring_underruns)
        };
        self.last_observed_ring_underruns = cur_ring_underruns;
        if delta > 0 {
            self.usb_clean_boot = false;
            self.clean_recovery_windows = 0;
            let ceil = self
                .link_ceiling(bt_active, now, hal_burst_sf, hal_margin_sf)
                .max(self.initial_wifi_floor);
            let growth_base = self.adaptive_wifi_subframes.max(hal_burst_sf + hal_margin_sf);
            self.adaptive_wifi_subframes = (growth_base + 2.0).min(ceil);
            self.cushion_hold_until = now + adaptive_hold_duration(self.usb_link, 6_000);
        }
    }

    /// Compute the base target depth (before optional Group Sync alignment).
    pub fn compute_base_target(
        &self,
        gaming_lock: bool,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        now: Instant,
    ) -> (f32, usize) {
        let eff_hal_margin_sf = self.effective_hal_margin_sf(hal_burst_sf, hal_margin_sf, now);
        let relock_cap_active = self.medium_blackout_relock_until.is_some_and(|u| now < u);
        let effective_adaptive = if relock_cap_active {
            self.adaptive_wifi_subframes
                .min(medium_blackout_relock_cushion(
                    self.initial_wifi_floor,
                    hal_burst_sf,
                    eff_hal_margin_sf,
                ))
        } else {
            self.adaptive_wifi_subframes
        };
        let base_target = if gaming_lock {
            gaming_base_target_subframes(self.last_pkt_subframe_count, self.jitter_estimate_us)
        } else {
            effective_adaptive
        }
        .max(hal_burst_sf + eff_hal_margin_sf);
        (base_target, fifo_target_subframes(base_target))
    }

    /// Finalize FIFO/PLC watermarks and detect target-drop transitions.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_target_plan(
        &mut self,
        hal_burst_samples: usize,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        base_target: f32,
        base_fifo_subframes: usize,
        target_buf: f32,
        target_fifo_subframes: usize,
        now: Instant,
        arm_clean_trim_on_drop: bool,
    ) -> RxTargetPlan {
        self.observe_hal_burst_sf(hal_burst_sf);
        let eff_hal_margin_sf = self.effective_hal_margin_sf(hal_burst_sf, hal_margin_sf, now);
        if target_fifo_subframes + 2 <= self.prev_clock_target_subframes {
            self.resampler.reset_clock_window();
            if arm_clean_trim_on_drop {
                arm_clean_recovery_trim_on_target_drop(
                    self.prev_clock_target_subframes,
                    target_fifo_subframes,
                    now,
                    &mut self.clean_recovery_trim_until,
                );
            }
        }
        self.prev_clock_target_subframes = target_fifo_subframes;

        let one_subframe_samples = self.resampler.subframes_to_samples(1);
        let fifo_capacity = self
            .burst_fifo
            .capacity_samples()
            .saturating_sub(one_subframe_samples.saturating_add(16).max(2));
        let fifo_watermark = self
            .resampler
            .subframes_to_samples(target_fifo_subframes)
            .max(hal_burst_samples + one_subframe_samples * (eff_hal_margin_sf as usize))
            .min(fifo_capacity);
        let link_jittering = is_link_jittering(
            self.effective_cushion_subframes(self.gaming_lock, now),
            self.initial_wifi_floor,
            hal_burst_sf,
            eff_hal_margin_sf,
        );
        let plc_emergency_watermark = plc_emergency_watermark_samples(
            self.resampler
                .subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES),
            hal_burst_samples,
            one_subframe_samples,
            fifo_watermark,
            self.consecutive_empty_ticks,
            link_jittering,
        );
        RxTargetPlan {
            hal_burst_sf,
            hal_margin_sf,
            base_target,
            base_fifo_subframes,
            target_buf,
            target_fifo_subframes,
            fifo_watermark,
            plc_emergency_watermark,
            one_subframe_samples,
        }
    }

    /// Evaluate the initial prebuffer readiness gate. Returns `true` on transition to ready.
    pub fn maybe_become_prebuffer_ready(
        &mut self,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        base_fifo_subframes: usize,
        cur_ring_underruns: u32,
    ) -> bool {
        if !self.stream_initialized || self.server_dtx_silent || self.prebuffer_ready {
            return false;
        }
        let net_now = self.net_subframes();
        let fifo_now = self.fifo_subframes();
        let eff_hal_margin_sf = if self.usb_link
            && self.usb_clean_boot
            && hal_burst_sf.is_finite()
            && (0.0..=2.0).contains(&hal_burst_sf)
            && self.consecutive_empty_ticks == 0
        {
            hal_margin_sf.min(2.0)
        } else {
            hal_margin_sf
        };
        let gate_sf = match self.config.prebuffer_base_floor_cap_subframes {
            Some(cap) => {
                fifo_target_subframes(self.initial_wifi_floor.max(hal_burst_sf + eff_hal_margin_sf))
                    .min(cap)
            }
            None => base_fifo_subframes,
        };
        if net_now + fifo_now >= gate_sf as f32 {
            self.prebuffer_ready = true;
            self.last_observed_ring_underruns = cur_ring_underruns;
            if self.burst_fifo.available_samples() == 0 {
                self.sequencer.arm_fade_in();
            } else {
                self.sequencer.arm_declick();
            }
            true
        } else {
            false
        }
    }

    /// Arm a bounded, non-sliding transient PLL freeze across `ScanShield`,
    /// `BacklogTrim`, and `LiveJump` transitions so step changes in buffer
    /// occupancy never yank the resampler's `locked_ppm`.
    ///
    /// Uses `600 ms` on `BacklogTrim` and BT-coex `ScanShield` arms (where
    /// sustained backlog/TDD churn needs a full settling window) and `150 ms`
    /// on non-BT `ScanShield` / `LiveJump` transitions so the PLL re-locks
    /// quickly after transient Wi-Fi spikes.
    #[inline]
    pub(crate) fn clear_pll_freeze(&mut self) {
        self.pll_freeze_until = None;
        self.pll_freeze_tier_ms = 0;
    }

    /// Clear link-scoped timing and PLL freeze state after a UDP socket rebind
    /// or USB/Wi-Fi handoff so pre-rebind timestamps never trip `usb_gap_stall`
    /// and a prior link's freeze window never leaks onto the new transport.
    #[inline]
    pub(crate) fn on_udp_rebind(&mut self) {
        self.clear_usb_packet_timing();
        self.clear_pll_freeze();
        self.clear_scan_shield_repeat_burst();
    }

    /// Clear link-scoped timing and PLL freeze state after a UDP socket rebind.
    /// When the rebind follows an audio RX silence blackout (`>= 1 s`), also
    /// reset the clock controller, setpoint anchor, pause tracker, and
    /// `last_plc_emit`, returning `true` so callers can zero telemetry ppm.
    pub(crate) fn on_udp_rebind_checked(&mut self, now: Instant) -> bool {
        self.on_udp_rebind();
        let silence_blackout = self
            .last_audio_rx_instant
            .is_some_and(|rx_at| now.saturating_duration_since(rx_at) >= Duration::from_secs(1));
        if silence_blackout {
            self.resampler.reset_clock_controller();
            self.clock_anchor.reset();
            self.clock_pause_tracker.reset();
            self.last_plc_emit = None;
            true
        } else {
            false
        }
    }

    #[inline]
    fn arm_pll_freeze(&mut self, now: Instant, duration_ms: u64) {
        let expired_or_none = self.pll_freeze_until.is_none_or(|u| now >= u);
        if expired_or_none || duration_ms > self.pll_freeze_tier_ms {
            self.pll_freeze_until = Some(now + Duration::from_millis(duration_ms));
            self.pll_freeze_tier_ms = duration_ms;
        }
    }

    /// Attempt to trim excess post-stall or clean-recovery backlog.
    pub fn try_trim_backlog(
        &mut self,
        plan: &RxTargetPlan,
        now: Instant,
        allow_clean_recovery_trim: bool,
    ) -> Option<TrimOutcome> {
        if !self.stream_initialized || !self.prebuffer_ready || self.server_dtx_silent {
            return None;
        }
        let fifo_sf = self.fifo_subframes();
        let mut net_sf = self.net_subframes();
        let old_play_seq = self.next_play_seq;
        let effective_trim_target = plan
            .target_buf
            .max(self.resampler.samples_to_subframes(plan.fifo_watermark));
        let trimmed_now = if let Some(deadline) = self.clean_recovery_trim_until {
            if !allow_clean_recovery_trim {
                false
            } else if fifo_sf <= effective_trim_target + 1.0 || now >= deadline {
                self.clean_recovery_trim_until = None;
                trim_clean_recovery_backlog_with_hal(
                    self.latest_rx_seq,
                    &mut self.next_play_seq,
                    &mut net_sf,
                    fifo_sf,
                    effective_trim_target,
                    self.last_pkt_subframe_count,
                )
            } else {
                false
            }
        } else {
            trim_post_stall_backlog_with_hal_and_loss(
                self.latest_rx_seq,
                &mut self.next_play_seq,
                &mut net_sf,
                fifo_sf,
                effective_trim_target,
                self.last_pkt_subframe_count,
                plan.hal_burst_sf,
                self.loss_window.last_permille(),
            )
        };
        if !trimmed_now {
            return None;
        }
        if self.config.snap_trim_to_packet_boundary {
            self.next_play_seq = snap_trim_target_to_packet_boundary(
                old_play_seq,
                self.next_play_seq,
                self.latest_rx_seq,
                &self.sequencer,
                &self.opus_ring,
            );
        }
        let skipped = self.next_play_seq.wrapping_sub(old_play_seq) as i16;
        if skipped > 0 {
            self.clock_anchor.on_backlog_trim(skipped as f32);
        }
        self.resampler.reset_clock_window();
        self.arm_pll_freeze(now, 600);
        self.opus_tail.clear();
        clear_skipped_playhead_slots(
            old_play_seq,
            self.next_play_seq,
            &self.sequencer,
            &mut self.opus_ring,
            &mut self.slot_codec_mode,
            &mut self.opus_decoder,
        );
        self.sequencer.arm_declick();
        Some(TrimOutcome {
            old_play_seq,
            skipped_subframes: skipped,
            fifo_sf,
        })
    }

    /// Pop and decode (or conceal) one subframe at `next_play_seq` into `raw_subframe`.
    /// Callers run platform DSP hooks on `raw_subframe` and then call [`Self::resample_and_push`].
    pub fn pop_and_decode_subframe(
        &mut self,
        plan: &RxTargetPlan,
        bt_active: bool,
        plc_pace_ok: bool,
        now: Instant,
        raw_subframe: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    ) -> PopDecodeOutcome {
        let missing_delta = self.latest_rx_seq.wrapping_sub(self.next_play_seq) as i16;
        // Use the observed adaptive cushion (still respecting medium_blackout_relock_until)
        // for the in-flight reordering hold: should_hold_missing_slot only holds when FIFO is
        // already above plc_emergency_watermark, so clamping this window to the Gaming Lock
        // target floor forces premature PLC/ADPCM FEC and PLL wind-up on moderate Wi-Fi.
        let eff_cushion = self.effective_cushion_subframes(false, now);
        let in_flight_wait = in_flight_wait_for_cushion(self.last_pkt_subframe_count, eff_cushion);
        let opus_slot_idx = (self.next_play_seq as usize) & (RING_SLOTS - 1);
        let has_opus_tail = self.config.enable_native_opus_span
            && self.opus_tail.has_seq(self.next_play_seq);
        let has_opus_ring = self.opus_ring[opus_slot_idx].seq == Some(self.next_play_seq);
        let has_opus_slot = has_opus_tail || has_opus_ring;
        let hold_opus_red = should_hold_opus_red_slot(
            has_opus_tail,
            has_opus_ring,
            self.opus_ring[opus_slot_idx].from_red,
            self.owd_tracker.last_owd_gradient_ms_x10(),
        );
        let has_primary_slot =
            self.sequencer.has_primary(self.next_play_seq) || (has_opus_slot && !hold_opus_red);
        let slot_missing = self.sequencer.is_slot_missing(self.next_play_seq) && !has_opus_slot;
        let live_edge_miss = slot_missing && missing_delta < 0;
        if !plc_pace_ok && live_edge_miss {
            return PopDecodeOutcome::Hold;
        }
        if should_hold_missing_slot(
            !has_primary_slot,
            self.burst_fifo.available_samples(),
            plan.plc_emergency_watermark,
            missing_delta,
            in_flight_wait,
        ) {
            return PopDecodeOutcome::Hold;
        }

        let popped_seq = self.next_play_seq;
        let play_slot_mode = if has_opus_slot {
            Some(CodecMode::OpusRld)
        } else if !slot_missing {
            match self.slot_codec_mode[opus_slot_idx] {
                Some((seq_tag, mode)) if seq_tag == self.next_play_seq => Some(mode),
                _ => self.last_played_codec_mode,
            }
        } else {
            None
        };
        if detect_playhead_codec_switch(&mut self.last_played_codec_mode, play_slot_mode) {
            self.sequencer.arm_declick();
        }
        if self.slot_codec_mode[opus_slot_idx].is_some_and(|(s, _)| s == self.next_play_seq) {
            self.slot_codec_mode[opus_slot_idx] = None;
        }

        let mut played_from_red = false;
        let status = if has_opus_tail {
            if let Some(from_red) = self.opus_tail.pop_seq(self.next_play_seq, raw_subframe) {
                played_from_red = from_red;
                self.sequencer.finalize_external_frame(raw_subframe, false);
                STATUS_PRIMARY_LOSSLESS
            } else {
                self.sequencer.pop_next(self.next_play_seq, raw_subframe)
            }
        } else if has_opus_ring {
            let slot = &mut self.opus_ring[opus_slot_idx];
            let len = slot.len as usize;
            let from_red = slot.from_red;
            slot.seq = None;
            if self.opus_decoder.is_none() {
                self.opus_decoder = OpusStreamDecoder::new();
            }
            let enable_tail = self.config.enable_native_opus_span;
            let mut decoded_ok = self
                .opus_decoder
                .as_mut()
                .map(|d| {
                    if enable_tail {
                        decode_opus_ring_slot(
                            d,
                            self.next_play_seq,
                            &slot.data[..len],
                            from_red,
                            &mut self.opus_tail,
                            raw_subframe,
                        )
                    } else {
                        d.decode_subframe_at_seq(
                            self.next_play_seq,
                            &slot.data[..len],
                            raw_subframe,
                        )
                    }
                })
                .unwrap_or(false);
            if decoded_ok
                && self.consecutive_empty_ticks > 0
                && opus_post_plc_rail_blowup(raw_subframe)
            {
                if let Some(d) = self.opus_decoder.as_mut() {
                    let _ = d.reset();
                    self.opus_tail.clear();
                    decoded_ok = if enable_tail {
                        decode_opus_ring_slot(
                            d,
                            self.next_play_seq,
                            &slot.data[..len],
                            from_red,
                            &mut self.opus_tail,
                            raw_subframe,
                        )
                    } else {
                        d.decode_subframe_at_seq(
                            self.next_play_seq,
                            &slot.data[..len],
                            raw_subframe,
                        )
                    };
                    if decoded_ok && opus_post_plc_rail_blowup(raw_subframe) {
                        let _ = d.reset();
                        self.opus_tail.clear();
                        decoded_ok = false;
                    }
                    if decoded_ok {
                        self.sequencer.arm_declick();
                    }
                }
            }
            if decoded_ok {
                played_from_red = from_red;
                self.sequencer.finalize_external_frame(raw_subframe, false);
                STATUS_PRIMARY_LOSSLESS
            } else {
                self.sequencer.pop_next(self.next_play_seq, raw_subframe)
            }
        } else if self.sequencer.is_slot_missing(self.next_play_seq)
            && self.last_played_codec_mode == Some(CodecMode::OpusRld)
            && self.opus_decoder.is_some()
            && should_advance_client_playhead(
                STATUS_EMPTY,
                self.latest_rx_seq,
                self.next_play_seq,
            )
        {
            if self
                .opus_decoder
                .as_mut()
                .map(|d| d.decode_plc(self.next_play_seq, raw_subframe))
                .unwrap_or(false)
            {
                if self.config.enable_native_opus_span && self.opus_tail.last_native_end_seq.is_some()
                {
                    self.opus_tail.last_native_end_seq = Some(self.next_play_seq);
                }
                self.sequencer.finalize_external_frame(raw_subframe, true);
                STATUS_EMPTY
            } else {
                self.sequencer.pop_next(self.next_play_seq, raw_subframe)
            }
        } else {
            let fifo_sf_now = self.fifo_subframes();
            let plc_probe_seq = self.next_play_seq.wrapping_add(128);
            let expand_hold = !self.usb_link
                && !has_primary_slot
                && !slot_missing
                && plc_pace_ok
                && missing_delta < in_flight_wait
                && self.sequencer.is_slot_missing(plc_probe_seq)
                && self
                    .late_drop_tracker
                    .take_expand_step(fifo_sf_now, eff_cushion);
            if expand_hold {
                self.sequencer.pop_next(plc_probe_seq, raw_subframe);
                self.opus_decoder = None;
                self.opus_tail.clear();
                u32::MAX
            } else {
                let st = self.sequencer.pop_next(self.next_play_seq, raw_subframe);
                if st != STATUS_EMPTY {
                    self.opus_decoder = None;
                    self.opus_tail.clear();
                }
                st
            }
        };

        let mut was_live_edge = false;
        let mut is_fec = false;
        let mut shield_newly_armed = false;
        let mut shield_sf = 0.0f32;
        let mut plc_burst_resynced = false;
        let adaptive_ceiling = self
            .link_ceiling(bt_active, now, plan.hal_burst_sf, plan.hal_margin_sf)
            .max(self.initial_wifi_floor);

        match status {
            STATUS_PRIMARY_LOSSLESS | STATUS_HEALED_BY_FEC => {
                is_fec = status == STATUS_HEALED_BY_FEC || played_from_red;
                let played_seq = self.next_play_seq;
                if self.consecutive_empty_ticks > 0 {
                    self.resampler.reset_clock_window();
                }
                self.next_play_seq = self.next_play_seq.wrapping_add(1);
                self.consecutive_empty_ticks = 0;
                self.live_edge_hold_applied_this_stall = false;
                self.scan_shield_burst_recorded_this_stall = false;
                self.pre_blackout_scan_shield_active = false;
                self.last_plc_emit = if self.config.reset_fifo_on_dtx {
                    None
                } else {
                    (self.burst_fifo.available_samples() < plan.plc_emergency_watermark)
                        .then_some(now)
                };
                if is_fec {
                    self.late_drop_tracker.record_played_concealed(played_seq);
                    self.loss_window.record_fec();
                    self.consecutive_fec_heals = self.consecutive_fec_heals.saturating_add(1);
                    let elevated_loss =
                        self.loss_window.last_permille() > ADAPTIVE_DECAY_MAX_FEC_PERMILLE;
                    if self.consecutive_fec_heals >= 2 || elevated_loss {
                        self.adaptive_wifi_subframes =
                            (self.adaptive_wifi_subframes + 0.45).min(adaptive_ceiling);
                        self.cushion_hold_until = now + adaptive_hold_duration(self.usb_link, 6_000);
                    } else {
                        self.adaptive_wifi_subframes =
                            (self.adaptive_wifi_subframes + 0.15).min(adaptive_ceiling);
                    }
                } else {
                    self.late_drop_tracker.record_played_primary(played_seq);
                    self.consecutive_fec_heals = 0;
                    self.loss_window.record_primary();
                }
            }
            STATUS_EMPTY => {
                if should_advance_client_playhead(
                    STATUS_EMPTY,
                    self.latest_rx_seq,
                    self.next_play_seq,
                ) {
                    self.late_drop_tracker
                        .record_played_concealed(self.next_play_seq);
                    self.next_play_seq = self.next_play_seq.wrapping_add(1);
                } else {
                    was_live_edge = true;
                    if self.consecutive_empty_ticks == 0 {
                        self.live_edge_hold_applied_this_stall = false;
                        if self.scan_shield_until.is_none_or(|u| now >= u)
                            && self.effective_cushion_subframes(self.gaming_lock, now) <= 8.0
                            && self.clock_anchor.on_live_edge_plc_hold(1.0)
                        {
                            self.live_edge_hold_applied_this_stall = true;
                            self.resampler.reset_clock_window();
                        }
                    } else if self.consecutive_empty_ticks == 1
                        && std::mem::take(&mut self.live_edge_hold_applied_this_stall)
                        && self.clock_anchor.on_backlog_trim(1.0)
                    {
                        self.resampler.reset_clock_window();
                    }
                }
                self.consecutive_empty_ticks = self.consecutive_empty_ticks.saturating_add(1);
                self.last_plc_emit = if was_live_edge { Some(now) } else { None };
                self.loss_window.record_plc_event(was_live_edge);
                self.usb_clean_boot = false;
                self.clean_recovery_windows = 0;
                self.cushion_hold_until = now + adaptive_hold_duration(self.usb_link, 4_000);
                if self.consecutive_empty_ticks == 1 {
                    self.pre_blackout_scan_shield_active =
                        self.scan_shield_until.is_some_and(|u| now < u);
                }
                let rx_silence = self
                    .last_audio_rx_instant
                    .map_or(Duration::ZERO, |rx_at| now.saturating_duration_since(rx_at));
                let relock_cooldown_active = self
                    .medium_blackout_relock_cooldown_until
                    .is_some_and(|u| now < u);
                if should_arm_medium_blackout_relock(
                    self.consecutive_empty_ticks,
                    rx_silence,
                    self.pre_blackout_scan_shield_active,
                    relock_cooldown_active,
                ) {
                    self.medium_blackout_relock_until = Some(now + MEDIUM_BLACKOUT_RELOCK_WINDOW);
                }
                let bt_now = !self.usb_link && bt_active;
                let was_unarmed = self.scan_shield_until.is_none_or(|u| now >= u);
                let prev_sf = self.scan_shield_subframes;
                let shield_armed = if self.usb_link
                    || !should_escalate_scan_shield(
                        bt_now,
                        self.consecutive_empty_ticks,
                        rx_silence,
                    )
                {
                    false
                } else {
                    update_scan_shield(
                        bt_now,
                        self.last_pkt_subframe_count,
                        self.consecutive_empty_ticks,
                        now,
                        &mut self.scan_shield_until,
                        &mut self.scan_shield_subframes,
                    )
                };
                if shield_armed {
                    if !bt_now {
                        self.record_scan_shield_burst_once(now);
                    }
                    self.scan_shield_clean_windows = 0;
                    if was_unarmed || self.scan_shield_subframes > prev_sf + 0.5 {
                        shield_newly_armed = true;
                        shield_sf = self.scan_shield_subframes;
                        self.resampler.reset_clock_window();
                        self.arm_pll_freeze(now, if bt_now { 600 } else { 150 });
                    }
                }
                let wifi_ceiling = self
                    .link_ceiling(bt_now, now, plan.hal_burst_sf, plan.hal_margin_sf)
                    .max(self.initial_wifi_floor);
                let step = if !self.config.reset_fifo_on_dtx || self.consecutive_empty_ticks >= 4 {
                    1.0
                } else {
                    0.45
                };
                let growth_base = if self.config.reset_fifo_on_dtx {
                    self.adaptive_wifi_subframes
                } else {
                    self.adaptive_wifi_subframes
                        .max(plan.hal_burst_sf + plan.hal_margin_sf)
                };
                self.adaptive_wifi_subframes = (growth_base + step).min(wifi_ceiling);
                if shield_armed {
                    self.adaptive_wifi_subframes = self
                        .adaptive_wifi_subframes
                        .max(self.scan_shield_subframes)
                        .min(wifi_ceiling);
                }
                if self.consecutive_empty_ticks >= 400 {
                    plc_burst_resynced = true;
                }
            }
            u32::MAX => {
                self.last_plc_emit = Some(now);
            }
            _ => {
                self.next_play_seq = self.next_play_seq.wrapping_add(1);
                self.consecutive_empty_ticks = 0;
                self.live_edge_hold_applied_this_stall = false;
                self.scan_shield_burst_recorded_this_stall = false;
            }
        }

        PopDecodeOutcome::Popped {
            popped_seq,
            status,
            was_live_edge,
            is_fec,
            shield_armed: shield_newly_armed,
            shield_subframes: shield_sf,
            consecutive_empty_ticks: self.consecutive_empty_ticks,
            plc_burst_resynced,
        }
    }

    /// Finish a 400-tick PLC burst resync inside `RxCore`.
    pub fn complete_plc_burst_resync(&mut self) {
        self.stream_initialized = false;
        self.prebuffer_ready = false;
        self.consecutive_empty_ticks = 0;
        self.live_edge_hold_applied_this_stall = false;
        self.usb_clean_boot = false;
        self.clean_recovery_windows = 0;
        self.clean_recovery_trim_until = None;
        self.clear_pll_freeze();
        self.clear_scan_shield_repeat_burst();
        self.medium_blackout_relock_until = None;
        self.pre_blackout_scan_shield_active = false;
        self.last_audio_rx_instant = None;
        self.clear_usb_packet_timing();
        self.last_plc_emit = None;
        self.last_played_codec_mode = None;
        self.opus_tail.clear();
        self.owd_tracker.reset();
        self.late_drop_tracker.reset();
        self.clock_anchor.reset();
        self.clock_pause_tracker.reset();
    }

    /// Resample `raw_subframe`, soft-limit inter-sample peaks, and push to `burst_fifo`.
    /// Returns `(written_frames, pushed_samples)`.
    #[inline]
    pub fn resample_and_push(&mut self, raw_subframe: &[f32; SUBFRAME_STEREO_SAMPLES]) -> (usize, usize) {
        let written_frames = self.resampler.process(raw_subframe, &mut self.resampled_out);
        if written_frames == 0 {
            return (0, 0);
        }
        soft_limit_post_resample(&mut self.resampled_out[..written_frames * 2]);
        let pushed = self
            .burst_fifo
            .push_samples(&self.resampled_out[..written_frames * 2]);
        (written_frames, pushed)
    }

    /// Close one periodic feedback/loss window and decay scan shield & adaptive cushion.
    pub fn close_feedback_window(&mut self, now: Instant, bt_active: bool) -> FeedbackWindowOutcome {
        let closed = self.loss_window.close();
        self.owd_tracker.close_window();
        let dtx_or_unready = !self.prebuffer_ready || self.server_dtx_silent;
        let repeat_burst_hold_active = !self.usb_link
            && !self.server_dtx_silent
            && self.scan_shield_repeat_burst_until.is_some_and(|u| now < u);
        if !repeat_burst_hold_active {
            self.scan_shield_repeat_burst_until = None;
        }
        if self.server_dtx_silent {
            self.scan_shield_until = None;
            self.scan_shield_subframes = 0.0;
            self.scan_shield_clean_windows = 0;
            self.clear_scan_shield_repeat_burst();
        } else if !self.usb_link && self.prebuffer_ready {
            if !repeat_burst_hold_active
                && now >= self.cushion_hold_until
                && closed == 0
                && self.consecutive_empty_ticks == 0
            {
                self.scan_shield_clean_windows = self.scan_shield_clean_windows.saturating_add(1);
            } else {
                self.scan_shield_clean_windows = 0;
            }
            let disarmed = !repeat_burst_hold_active
                && (disarm_non_bt_scan_shield_on_clean_windows(
                    bt_active,
                    self.scan_shield_clean_windows,
                    &mut self.scan_shield_until,
                    &mut self.scan_shield_subframes,
                ) || disarm_bt_scan_shield_on_clean_windows(
                    bt_active,
                    self.scan_shield_clean_windows,
                    &mut self.scan_shield_until,
                    &mut self.scan_shield_subframes,
                ));
            if disarmed {
                self.scan_shield_clean_windows = 0;
                self.clean_recovery_trim_until = Some(now + Duration::from_millis(400));
            }
            decay_expired_scan_shield(
                bt_active,
                self.last_pkt_subframe_count,
                now,
                &mut self.scan_shield_until,
                &mut self.scan_shield_subframes,
                SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
            );
        } else {
            self.scan_shield_clean_windows = 0;
        }
        if closed > ADAPTIVE_DECAY_MAX_FEC_PERMILLE {
            self.cushion_hold_until = now + adaptive_hold_duration(self.usb_link, 6_000);
            self.usb_clean_boot = false;
            self.clean_recovery_windows = 0;
        } else if !dtx_or_unready && now >= self.cushion_hold_until && !repeat_burst_hold_active {
            if closed == 0 && self.consecutive_empty_ticks == 0 {
                self.clean_recovery_windows = self.clean_recovery_windows.saturating_add(1);
            } else {
                self.clean_recovery_windows = 0;
            }
            let base_floor = if self.config.reset_fifo_on_dtx {
                let link_base_floor = if self.usb_link {
                    let clean_w = if self.usb_clean_boot {
                        USB_CLEAN_STEPDOWN_WINDOWS
                    } else {
                        self.clean_recovery_windows
                    };
                    usb_clean_floor_subframes(self.last_hal_burst_sf, clean_w, self.gaming_lock)
                } else {
                    self.configured_floor
                };
                let bt_now = !self.usb_link && bt_active;
                let bt_floor = bt_coex_floor_for_link(link_base_floor, bt_now);
                wifi_floor_for_packet(bt_floor, self.last_pkt_subframe_count)
            } else {
                self.initial_wifi_floor
            };
            let decay_floor = if self.usb_link {
                base_floor
            } else {
                wifi_jitter_p95_floor(
                    base_floor,
                    self.owd_tracker.last_jitter_p95_us(),
                    self.last_pkt_subframe_count,
                )
            };
            let (next_adaptive, consolidate_trim) = decay_adaptive_cushion_synced(
                self.adaptive_wifi_subframes,
                decay_floor,
                closed,
                self.usb_link,
                self.scan_shield_subframes,
                self.clean_recovery_windows,
            );
            self.adaptive_wifi_subframes = next_adaptive;
            if consolidate_trim {
                self.clean_recovery_trim_until = Some(now + Duration::from_millis(400));
                self.resampler.reset_clock_window();
                if !self.usb_link && !bt_active && self.scan_shield_subframes > next_adaptive {
                    self.scan_shield_until = None;
                    self.scan_shield_subframes = 0.0;
                    self.scan_shield_clean_windows = 0;
                }
            }
        } else {
            self.clean_recovery_windows = 0;
        }
        FeedbackWindowOutcome {
            fec_permille: closed,
            true_loss_permille: self.loss_window.last_true_loss_permille(),
            late_drop_permille: self.loss_window.last_late_drop_permille(),
            jitter_p95_us: self.owd_tracker.last_jitter_p95_us(),
            owd_gradient_ms_x10: self.owd_tracker.last_owd_gradient_ms_x10(),
            echo_tx_timestamp_us: self.owd_tracker.last_tx_timestamp_us(),
        }
    }

    /// Execute one clock-drift observation step on the fixed 2.5 ms cadence.
    #[allow(clippy::too_many_arguments)]
    pub fn step_clock_sample(
        &mut self,
        gaming_lock: bool,
        base_target: f32,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        wm_subframes: f32,
        now: Instant,
    ) -> ClockSampleOutcome {
        self.step_clock_sample_with_group_sync(
            gaming_lock,
            base_target,
            hal_burst_sf,
            hal_margin_sf,
            wm_subframes,
            wm_subframes,
            false,
            now,
        )
    }

    /// Execute one clock-drift observation step with optional fractional Group Sync
    /// setpoint tracking. Keeps `physical_wm_sf` for pause/overflow checks and guards
    /// USB clean-link floor relaxation while `group_sync_active` is `true`.
    #[allow(clippy::too_many_arguments)]
    pub fn step_clock_sample_with_group_sync(
        &mut self,
        gaming_lock: bool,
        base_target: f32,
        hal_burst_sf: f32,
        hal_margin_sf: f32,
        physical_wm_sf: f32,
        clock_target_sf: f32,
        group_sync_active: bool,
        now: Instant,
    ) -> ClockSampleOutcome {
        if !self.stream_initialized || !self.prebuffer_ready || self.server_dtx_silent {
            return ClockSampleOutcome::Skipped;
        }
        self.observe_hal_burst_sf(hal_burst_sf);
        let eff_hal_margin_sf = self.effective_hal_margin_sf(hal_burst_sf, hal_margin_sf, now);
        let eff_base_target =
            if self.usb_link && !group_sync_active && eff_hal_margin_sf < hal_margin_sf {
                self.effective_cushion_subframes(gaming_lock, now)
                    .max(hal_burst_sf + eff_hal_margin_sf)
            } else {
                base_target
            };
        let eff_wm_subframes =
            if self.usb_link && !group_sync_active && eff_hal_margin_sf < hal_margin_sf {
                fifo_target_subframes(eff_base_target) as f32
            } else {
                physical_wm_sf
            };
        let base_fifo_floor = fifo_target_subframes(eff_base_target) as f32;
        let eff_clock_target_sf = if group_sync_active {
            clock_target_sf.clamp(base_fifo_floor, 120.0)
        } else {
            eff_wm_subframes
        };
        let net_subframes = self.net_subframes();
        let fifo_subframes = self.fifo_subframes();
        let stalled = if self.config.clock_pause_uses_radio_stall {
            let pkt_interval_ms = (self.last_pkt_subframe_count.max(1) as f32) * 2.5;
            let stall_thresh = Duration::from_secs_f32((pkt_interval_ms + 20.0).max(20.0) / 1000.0);
            !self.usb_link
                && self
                    .last_audio_rx_instant
                    .is_some_and(|rx_at| now.saturating_duration_since(rx_at) >= stall_thresh)
        } else {
            self.consecutive_empty_ticks > 0
        };
        let pll_frozen = if let Some(freeze_until) = self.pll_freeze_until {
            if now < freeze_until {
                true
            } else {
                self.clear_pll_freeze();
                false
            }
        } else {
            false
        };
        if self.clean_recovery_trim_until.is_some()
            || pll_frozen
            || self.clock_pause_tracker.should_pause(
                fifo_subframes,
                eff_wm_subframes,
                net_subframes,
                self.last_pkt_subframe_count,
                stalled,
            )
        {
            self.resampler.reset_clock_window();
            return ClockSampleOutcome::Paused;
        }
        let bundle_mean_sf = effective_bundle_mean_sf(
            self.usb_link,
            self.last_pkt_subframe_count,
            self.usb_sf1_burst_pkts,
        );
        let raw_setpoint = (eff_clock_target_sf - 0.5 * hal_burst_sf + bundle_mean_sf).max(1.0);
        let anchor_floor = if self.config.clock_anchor_uses_floor_helper {
            clock_anchor_floor_subframes(
                gaming_lock,
                eff_base_target,
                self.initial_wifi_floor,
                hal_burst_sf,
                eff_hal_margin_sf,
                eff_wm_subframes,
            )
        } else {
            fifo_target_subframes(self.initial_wifi_floor.max(hal_burst_sf + eff_hal_margin_sf))
                as f32
        };
        let base_setpoint = (anchor_floor - 0.5 * hal_burst_sf + bundle_mean_sf).max(1.0);
        let obs = clock_loop_observation(net_subframes, fifo_subframes);
        self.resampler.set_low_jitter_fast_acq(
            self.jitter_estimate_us < 2000.0
                && self.owd_tracker.last_jitter_p95_us() < 4_000
                && self.consecutive_empty_ticks == 0,
        );
        if let Some(clock_setpoint) = self.clock_anchor.update(
            ClockAnchorSample {
                obs,
                raw_setpoint,
                base_setpoint,
                wm_sf: eff_wm_subframes,
                hal_burst_sf,
                pkt_subframes: self.last_pkt_subframe_count,
                group_sync_active,
            },
            &mut self.resampler,
        ) {
            self.resampler.update_clock_loop(obs, clock_setpoint);
        }
        ClockSampleOutcome::Updated {
            ratio_ppm: self.effective_ratio_ppm(),
        }
    }

    /// Copy the exact `Slot` decoding helper limit for Opus RED unpacking.
    #[inline]
    pub fn store_opus_primary(&mut self, seq: u16, payload: &[u8], subframe_count: u8, single_native_span: bool) {
        let delta = seq.wrapping_sub(self.next_play_seq) as i16;
        let span = if single_native_span {
            subframe_count.max(1) as u16
        } else {
            1
        };
        if delta < 0
            || i32::from(delta) + i32::from(span) > RING_SLOTS as i32
            || payload.len() > self.config.max_opus_slot_bytes()
        {
            return;
        }
        let ring_idx = (seq as usize) & (RING_SLOTS - 1);
        let slot = &mut self.opus_ring[ring_idx];
        if slot.seq != Some(seq) || slot.from_red {
            slot.data[..payload.len()].copy_from_slice(payload);
            slot.len = payload.len() as u16;
            slot.seq = Some(seq);
            slot.from_red = false;
            self.slot_codec_mode[ring_idx] = Some((seq, CodecMode::OpusRld));
            self.sequencer.clear_slot(seq);
        }
        let end_seq = if single_native_span {
            for k in 1..span {
                let sk = seq.wrapping_add(k);
                let kidx = (sk as usize) & (RING_SLOTS - 1);
                if self.opus_ring[kidx].seq == Some(sk) {
                    self.opus_ring[kidx].seq = None;
                    self.opus_ring[kidx].from_red = false;
                }
                self.slot_codec_mode[kidx] = Some((sk, CodecMode::OpusRld));
                self.sequencer.clear_slot(sk);
            }
            seq.wrapping_add(span - 1)
        } else {
            seq
        };
        if (end_seq.wrapping_sub(self.latest_rx_seq) as i16) > 0 {
            self.latest_rx_seq = end_seq;
        }
    }

    /// Store an Opus RED recovery payload into `opus_ring` if the slot is ahead
    /// of the playhead and not already populated by primary or earlier RED.
    #[inline]
    pub fn store_opus_red(&mut self, red_seq: u16, red_payload: &[u8]) {
        let delta = red_seq.wrapping_sub(self.next_play_seq) as i16;
        if delta >= 0
            && delta < RING_SLOTS as i16
            && !self.sequencer.has_primary(red_seq)
            && red_payload.len() <= self.config.max_opus_slot_bytes()
        {
            let ring_idx = (red_seq as usize) & (RING_SLOTS - 1);
            let slot = &mut self.opus_ring[ring_idx];
            if slot.seq != Some(red_seq)
                && self.slot_codec_mode[ring_idx] != Some((red_seq, CodecMode::OpusRld))
            {
                slot.data[..red_payload.len()].copy_from_slice(red_payload);
                slot.len = red_payload.len() as u16;
                slot.seq = Some(red_seq);
                slot.from_red = true;
                self.slot_codec_mode[ring_idx] = Some((red_seq, CodecMode::OpusRld));
            }
        }
    }

    /// Check if `payload` is a valid Opus RLD subframe for `opus_ring`.
    #[inline]
    pub fn is_valid_opus_payload(&self, payload: &[u8]) -> bool {
        payload.first() == Some(&TAG_OPUS_RLD) && payload.len() <= self.config.max_opus_slot_bytes()
    }
}

#[cfg(test)]
mod store_opus_primary_guard_tests {
    use super::*;

    #[test]
    fn store_opus_primary_rejects_oversized_payload_and_ring_wrap() {
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, Instant::now());
        rx.next_play_seq = 100;
        rx.latest_rx_seq = 100;

        // Oversized payload must be ignored without panicking.
        let huge = vec![0xAA; rx.config.max_opus_slot_bytes() + 16];
        rx.store_opus_primary(101, &huge, 1, false);
        assert_ne!(rx.opus_ring[101 & (RING_SLOTS - 1)].seq, Some(101));

        // Span wrapping past RING_SLOTS onto playhead slot 100 must be rejected.
        rx.store_opus_primary(100, &[TAG_OPUS_RLD, 1, 2], 1, false);
        rx.store_opus_primary(100 + (RING_SLOTS as u16) - 2, &[TAG_OPUS_RLD, 9, 9], 4, true);
        assert_eq!(rx.opus_ring[100 & (RING_SLOTS - 1)].seq, Some(100));

        // Zero subframe_count with single_native_span=true must not underflow.
        rx.store_opus_primary(102, &[TAG_OPUS_RLD, 3, 4], 0, true);
        assert_eq!(rx.opus_ring[102 & (RING_SLOTS - 1)].seq, Some(102));
    }

    #[test]
    fn p1_f3_1_store_opus_red_does_not_overwrite_interior_native_span() {
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, Instant::now());
        rx.next_play_seq = 200;
        rx.latest_rx_seq = 200;

        // Native 4-subframe Opus frame occupies seq 200..=203; interior slots 201..=203
        // have opus_ring.seq == None and slot_codec_mode == Some((sk, OpusRld)).
        rx.store_opus_primary(200, &[TAG_OPUS_RLD, 0x11, 0x22], 4, true);
        assert_eq!(rx.opus_ring[200 & (RING_SLOTS - 1)].seq, Some(200));
        for sk in 201u16..=203 {
            let idx = (sk as usize) & (RING_SLOTS - 1);
            assert_eq!(rx.opus_ring[idx].seq, None);
            assert_eq!(rx.slot_codec_mode[idx], Some((sk, CodecMode::OpusRld)));
        }

        // Late RED for interior subframe 202 must be ignored so snap_trim_target
        // cannot land inside the multi-subframe native Opus packet.
        rx.store_opus_red(202, &[TAG_OPUS_RLD, 0xAA, 0xBB]);
        assert_eq!(rx.opus_ring[202 & (RING_SLOTS - 1)].seq, None);

        // RED for an unpopulated seq outside the span (204) still populates normally.
        rx.store_opus_red(204, &[TAG_OPUS_RLD, 0xCC, 0xDD]);
        assert_eq!(rx.opus_ring[204 & (RING_SLOTS - 1)].seq, Some(204));
        assert!(rx.opus_ring[204 & (RING_SLOTS - 1)].from_red);

        // After consuming seq 202 and wrapping a full u16 cycle back to 202,
        // slot_codec_mode must be cleared so a fresh RED packet is accepted.
        let now = Instant::now();
        let plan = RxTargetPlan {
            hal_burst_sf: 1.0,
            hal_margin_sf: 1.0,
            base_target: 4.0,
            base_fifo_subframes: 4,
            target_buf: 4.0,
            target_fifo_subframes: 4,
            fifo_watermark: 960,
            plc_emergency_watermark: 240,
            one_subframe_samples: SUBFRAME_STEREO_SAMPLES,
        };
        let mut raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        rx.next_play_seq = 202;
        let _ = rx.pop_and_decode_subframe(&plan, false, true, now, &mut raw);
        assert_eq!(rx.slot_codec_mode[202 & (RING_SLOTS - 1)], None);
        rx.next_play_seq = 202;
        rx.store_opus_red(202, &[TAG_OPUS_RLD, 0xEE, 0xFF]);
        assert_eq!(rx.opus_ring[202 & (RING_SLOTS - 1)].seq, Some(202));
    }

    #[test]
    fn p1_f3_2_clean_recovery_trim_until_cleared_on_all_reset_paths() {
        let now = Instant::now();
        let deadline = now + Duration::from_millis(400);

        let mut rx0 = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, now);
        rx0.pll_freeze_until = Some(deadline);
        rx0.reset_stream_pipeline();
        assert_eq!(rx0.pll_freeze_until, None);

        let mut rx1 = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, now);
        rx1.stream_initialized = true;
        rx1.clean_recovery_trim_until = Some(deadline);
        rx1.pll_freeze_until = Some(deadline);
        assert!(rx1.finish_output_reopen());
        assert_eq!(rx1.clean_recovery_trim_until, None);
        assert_eq!(rx1.pll_freeze_until, None);

        let mut rx2 = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, now);
        rx2.clean_recovery_trim_until = Some(deadline);
        rx2.pll_freeze_until = Some(deadline);
        assert!(rx2.enter_dtx_silence(10));
        assert_eq!(rx2.clean_recovery_trim_until, None);
        assert_eq!(rx2.pll_freeze_until, None);

        let mut rx3 = RxCore::new(RxCoreConfig::simulation(4.0, false), 48_000, now);
        rx3.clean_recovery_trim_until = Some(deadline);
        rx3.pll_freeze_until = Some(deadline);
        assert!(rx3.enter_dtx_silence(10));
        assert_eq!(rx3.clean_recovery_trim_until, None);
        assert_eq!(rx3.pll_freeze_until, None);

        let mut rx4 = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, now);
        rx4.clean_recovery_trim_until = Some(deadline);
        rx4.pll_freeze_until = Some(deadline);
        rx4.reset_on_resync_internal(20, false);
        assert_eq!(rx4.clean_recovery_trim_until, None);
        assert_eq!(rx4.pll_freeze_until, None);

        let mut rx5 = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, now);
        rx5.clean_recovery_trim_until = Some(deadline);
        rx5.pll_freeze_until = Some(deadline);
        rx5.complete_plc_burst_resync();
        assert_eq!(rx5.clean_recovery_trim_until, None);
        assert_eq!(rx5.pll_freeze_until, None);
    }

    #[test]
    fn arm_pll_freeze_upgrades_shorter_tier_without_sliding_same_tier() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);

        // Arm 150 ms tier.
        rx.arm_pll_freeze(t0, 150);
        let d150 = t0 + Duration::from_millis(150);
        assert_eq!(rx.pll_freeze_until, Some(d150));

        // Repeated 150 ms call inside window must not slide.
        rx.arm_pll_freeze(t0 + Duration::from_millis(40), 150);
        assert_eq!(rx.pll_freeze_until, Some(d150));

        // Higher 600 ms tier (e.g. BacklogTrim) must upgrade active 150 ms freeze.
        let t1 = t0 + Duration::from_millis(50);
        rx.arm_pll_freeze(t1, 600);
        let d600 = t1 + Duration::from_millis(600);
        assert_eq!(rx.pll_freeze_until, Some(d600));

        // Repeated 600 ms call must not slide.
        rx.arm_pll_freeze(t1 + Duration::from_millis(80), 600);
        assert_eq!(rx.pll_freeze_until, Some(d600));

        // Shorter 150 ms call must never shrink an active 600 ms freeze.
        rx.arm_pll_freeze(t1 + Duration::from_millis(90), 150);
        assert_eq!(rx.pll_freeze_until, Some(d600));

        // After expiry, 150 ms can arm again cleanly.
        let t2 = d600 + Duration::from_millis(1);
        rx.arm_pll_freeze(t2, 150);
        assert_eq!(rx.pll_freeze_until, Some(t2 + Duration::from_millis(150)));
    }

    #[test]
    fn udp_rebind_and_wifi_switch_clear_stale_usb_instant_and_pll_freeze() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, true), 48_000, t0);
        rx.usb_link = true;
        rx.usb_clean_boot = true;
        let _ = rx.observe_packet_timing(0, 0, true, false, 1.0, t0, true);
        assert_eq!(rx.last_usb_packet_instant, Some(t0));
        rx.arm_pll_freeze(t0, 600);
        assert!(rx.pll_freeze_until.is_some());

        // Rebind clears both link-scoped fields.
        rx.on_udp_rebind();
        assert_eq!(rx.last_usb_packet_instant, None);
        assert_eq!(rx.pll_freeze_until, None);
        assert_eq!(rx.pll_freeze_tier_ms, 0);

        // USB -> Wi-Fi -> USB handoff must not trip spurious usb_gap_stall.
        let _ = rx.observe_packet_timing(0, 0, true, false, 1.0, t0, true);
        assert_eq!(rx.last_usb_packet_instant, Some(t0));
        rx.usb_link = false;
        let _ = rx.observe_packet_timing(
            2_500,
            2_500,
            true,
            false,
            1.0,
            t0 + Duration::from_millis(5),
            false,
        );
        assert_eq!(rx.last_usb_packet_instant, None);
        rx.usb_link = true;
        let _ = rx.observe_packet_timing(
            50_000,
            50_000,
            true,
            false,
            1.0,
            t0 + Duration::from_millis(50),
            true,
        );
        assert!(rx.usb_clean_boot);
    }

    #[test]
    fn udp_rebind_checked_resets_clock_state_after_silence_blackout() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.last_audio_rx_instant = Some(t0);
        rx.last_plc_emit = Some(t0 + Duration::from_millis(200));
        rx.resampler.ratio = 1.00025;
        rx.clock_anchor.on_live_edge_plc_hold(1.0);

        // Short gap (< 1 s) does NOT reset clock controller.
        let did_reset_short = rx.on_udp_rebind_checked(t0 + Duration::from_millis(999));
        assert!(!did_reset_short);
        assert!(rx.last_plc_emit.is_some());
        assert!((rx.resampler.ratio - 1.00025).abs() < 1e-7);

        // Silence blackout (>= 1 s) resets clock controller, anchor, pause tracker, and last_plc_emit.
        let did_reset_long = rx.on_udp_rebind_checked(t0 + Duration::from_secs(1));
        assert!(did_reset_long);
        assert_eq!(rx.last_plc_emit, None);
        assert!((rx.resampler.ratio - 1.0).abs() < 1e-7);
    }

    #[test]
    fn finish_output_reopen_clears_last_usb_packet_instant() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, true), 48_000, t0);
        rx.usb_link = true;
        rx.stream_initialized = true;
        rx.usb_clean_boot = true;
        rx.last_usb_packet_instant = Some(t0);

        assert!(rx.finish_output_reopen());
        assert_eq!(rx.last_usb_packet_instant, None);

        // A 20 ms gap before the first post-reopen USB packet must NOT trip usb_gap_stall.
        let t1 = t0 + Duration::from_millis(20);
        let _ = rx.observe_packet_timing(20_000, 20_000, true, false, 1.0, t1, true);
        assert!(
            rx.usb_clean_boot,
            "usb_clean_boot must remain true after output reopen gap"
        );
        assert_eq!(rx.last_usb_packet_instant, Some(t1));
    }

    #[test]
    fn plc_pace_min_for_link_and_usb_gap_threshold_cadence() {
        assert_eq!(plc_pace_min_for_link(true), Duration::from_micros(2_000));
        assert_eq!(plc_pace_min_for_link(false), Duration::from_micros(2_500));

        // 4-sf USB cadence: threshold = 4 * 2500 + 9500 = 19.5 ms.
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, true), 48_000, t0);
        rx.usb_link = true;
        rx.usb_clean_boot = true;
        rx.last_pkt_subframe_count = 4;
        rx.last_usb_packet_instant = Some(t0);
        let _ = rx.observe_packet_timing(
            18_000,
            18_000,
            true,
            false,
            1.0,
            t0 + Duration::from_millis(18),
            false,
        );
        assert!(rx.usb_clean_boot, "18 ms gap on 4-sf USB must not stall");
        let _ = rx.observe_packet_timing(
            38_000,
            38_000,
            true,
            false,
            1.0,
            t0 + Duration::from_millis(38),
            false,
        );
        assert!(
            !rx.usb_clean_boot,
            "20 ms gap on 4-sf USB must trip usb_gap_stall"
        );
    }

    #[test]
    fn observe_packet_timing_arms_pll_freeze_and_resets_clean_windows_on_spike() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        // Prime steady Wi-Fi timing baseline (2.5 ms packets).
        for i in 0..8u32 {
            let us = i * 2_500;
            let _ = rx.observe_packet_timing(
                us,
                us,
                true,
                false,
                1.0,
                t0 + Duration::from_micros(us as u64),
                true,
            );
        }
        rx.scan_shield_clean_windows = 3;
        assert!(rx.pll_freeze_until.is_none());

        // Inject a 180 ms Wi-Fi arrival spike (sender advances 2.5 ms, local clock jumps +180 ms).
        let t_spike = t0 + Duration::from_micros(7 * 2_500 + 180_000);
        let _ = rx.observe_packet_timing(
            7 * 2_500 + 180_000,
            8 * 2_500,
            true,
            false,
            1.0,
            t_spike,
            true,
        );
        assert!(
            rx.scan_shield_until.is_some(),
            "180 ms Wi-Fi spike must arm scan shield"
        );
        assert_eq!(rx.scan_shield_clean_windows, 0);
        assert_eq!(rx.pll_freeze_until, Some(t_spike + Duration::from_millis(150)));

        // BT active arms the 600 ms freeze tier on a Wi-Fi arrival spike.
        let mut rx_bt = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        for i in 0..8u32 {
            let us = i * 2_500;
            let _ = rx_bt.observe_packet_timing(
                us,
                us,
                true,
                true,
                1.0,
                t0 + Duration::from_micros(us as u64),
                true,
            );
        }
        let t_bt = t0 + Duration::from_micros(7 * 2_500 + 90_000);
        let _ = rx_bt.observe_packet_timing(
            7 * 2_500 + 90_000,
            8 * 2_500,
            true,
            true,
            1.0,
            t_bt,
            true,
        );
        assert_eq!(rx_bt.pll_freeze_until, Some(t_bt + Duration::from_millis(600)));

        // USB link must never arm scan shield or PLL freeze on arrival gaps.
        let mut rx_usb = RxCore::new(RxCoreConfig::production(4.0, true), 48_000, t0);
        rx_usb.usb_link = true;
        let _ = rx_usb.observe_packet_timing(0, 0, true, false, 1.0, t0, true);
        let _ = rx_usb.observe_packet_timing(
            200_000,
            2_500,
            true,
            false,
            1.0,
            t0 + Duration::from_micros(200_000),
            true,
        );
        assert!(rx_usb.scan_shield_until.is_none());
        assert!(rx_usb.pll_freeze_until.is_none());
    }

    #[test]
    fn t04_usb_floor_recovers_after_clean_windows() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::simulation(4.0, false), 48_000, t0);
        rx.usb_link = true;
        rx.usb_clean_boot = false; // Simulate transient stall clearing clean boot.
        rx.prebuffer_ready = true;
        rx.adaptive_wifi_subframes = 8.0;
        rx.initial_wifi_floor = 6.0;
        rx.last_hal_burst_sf = 1.0;
        rx.cushion_hold_until = t0;
        rx.consecutive_empty_ticks = 0;
        rx.clean_recovery_windows = USB_CLEAN_STEPDOWN_WINDOWS;

        let t1 = t0 + Duration::from_secs(1);
        let _ = rx.observe_packet_timing(0, 0, true, false, 1.0, t1, true);
        assert_eq!(
            rx.initial_wifi_floor, USB_CLEAN_FLOOR_SUBFRAMES,
            "USB floor must step down to 4.0 sf once clean_recovery_windows >= USB_CLEAN_STEPDOWN_WINDOWS"
        );

        let _ = rx.apply_batch_arrival_spike(0.0, false, 1.0, 3.0, t1 + Duration::from_millis(5));
        assert_eq!(
            rx.initial_wifi_floor, USB_CLEAN_FLOOR_SUBFRAMES,
            "apply_batch_arrival_spike must preserve stepped-down 4.0 sf USB floor"
        );

        // close_feedback_window must also decay down toward 4.0 sf using clean_recovery_windows.
        rx.adaptive_wifi_subframes = 5.0;
        rx.clean_recovery_windows = USB_CLEAN_STEPDOWN_WINDOWS;
        rx.close_feedback_window(t1 + Duration::from_millis(500), false);
        assert!(
            rx.adaptive_wifi_subframes < 5.0,
            "close_feedback_window must decay USB cushion below 5.0 sf toward 4.0 sf, got {}",
            rx.adaptive_wifi_subframes
        );
    }

    #[test]
    fn t04_live_edge_plc_does_not_pollute_loss_window() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.next_play_seq = 10;
        rx.latest_rx_seq = 9; // Live edge: latest_rx_seq < next_play_seq.

        let plan = RxTargetPlan {
            hal_burst_sf: 1.0,
            hal_margin_sf: 2.0,
            base_target: 4.0,
            base_fifo_subframes: 4,
            target_buf: 4.0,
            target_fifo_subframes: 4,
            fifo_watermark: 960,
            plc_emergency_watermark: 960,
            one_subframe_samples: SUBFRAME_STEREO_SAMPLES,
        };
        let mut raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Emit 5 live-edge PLC ticks (0% wire loss / clump stall).
        for i in 0..5u64 {
            let out = rx.pop_and_decode_subframe(
                &plan,
                false,
                true,
                t0 + Duration::from_millis(i * 3),
                &mut raw,
            );
            match out {
                PopDecodeOutcome::Popped {
                    status,
                    was_live_edge,
                    ..
                } => {
                    assert_eq!(status, STATUS_EMPTY);
                    assert!(was_live_edge);
                }
                PopDecodeOutcome::Hold => panic!("expected live-edge PLC pop"),
            }
        }
        // Record 10 normal primary frames so denominator is non-zero.
        for _ in 0..10 {
            rx.loss_window.record_primary();
        }
        let outcome = rx.close_feedback_window(t0 + Duration::from_millis(500), false);
        assert_eq!(
            outcome.fec_permille, 0,
            "live-edge PLC stalls must not inflate fec_rate_permille"
        );
        assert_eq!(
            outcome.true_loss_permille, 0,
            "live-edge PLC stalls must not inflate true_loss_permille"
        );

        // True gap loss (latest_rx_seq >= next_play_seq) MUST still be counted.
        rx.next_play_seq = 20;
        rx.latest_rx_seq = 25;
        let out_gap = rx.pop_and_decode_subframe(
            &plan,
            false,
            true,
            t0 + Duration::from_millis(600),
            &mut raw,
        );
        match out_gap {
            PopDecodeOutcome::Popped {
                status,
                was_live_edge,
                ..
            } => {
                assert_eq!(status, STATUS_EMPTY);
                assert!(!was_live_edge);
            }
            PopDecodeOutcome::Hold => panic!("expected gap PLC pop"),
        }
        rx.loss_window.record_primary();
        let outcome_gap = rx.close_feedback_window(t0 + Duration::from_millis(1000), false);
        assert!(outcome_gap.fec_permille > 0);
        assert!(outcome_gap.true_loss_permille > 0);
    }

    #[test]
    fn t04_effective_cushion_subframes_clamps_gaming_and_relock() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        assert!(!rx.gaming_lock);
        rx.adaptive_wifi_subframes = 40.0;
        rx.initial_wifi_floor = 6.0;
        rx.last_hal_burst_sf = 1.0;
        rx.last_pkt_subframe_count = 1;
        rx.jitter_estimate_us = 0.0;

        // No lock, no relock -> raw adaptive cushion.
        assert_eq!(rx.effective_cushion_subframes(false, t0), 40.0);

        // Gaming Lock caps effective cushion to gaming_base_target_subframes (4.0 sf for 1-sf, 0 jitter).
        rx.gaming_lock = true;
        assert_eq!(rx.effective_cushion_subframes(true, t0), 4.0);

        // Active medium_blackout_relock_until caps effective cushion to initial_wifi_floor + 4.0 = 10.0 sf.
        rx.gaming_lock = false;
        rx.medium_blackout_relock_until = Some(t0 + Duration::from_millis(250));
        assert_eq!(rx.effective_cushion_subframes(false, t0), 10.0);

        // After relock window expires, raw cushion is visible again.
        assert_eq!(
            rx.effective_cushion_subframes(false, t0 + Duration::from_millis(300)),
            40.0
        );
    }

    #[test]
    fn gaming_lock_uses_effective_cushion_for_live_edge_plc_hold() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.next_play_seq = 10;
        rx.latest_rx_seq = 9; // Live edge.
        rx.gaming_lock = true;
        rx.adaptive_wifi_subframes = 40.0; // Raw > 8.0, but Gaming Lock effective cushion <= 8.0.
        rx.last_pkt_subframe_count = 1;
        rx.jitter_estimate_us = 0.0;
        assert!(rx.effective_cushion_subframes(true, t0) <= 8.0);

        // Seed clock anchor so on_live_edge_plc_hold shifts it by +1.0 sf.
        let sample = ClockAnchorSample {
            obs: 4.0,
            raw_setpoint: 4.0,
            base_setpoint: 4.0,
            wm_sf: 4.0,
            hal_burst_sf: 1.0,
            pkt_subframes: 1,
            group_sync_active: false,
        };
        let mut seeded = None;
        for _ in 0..230 {
            seeded = rx.clock_anchor.update(sample, &mut rx.resampler);
        }
        let seeded = seeded.expect("anchor should be seeded");
        assert!((seeded - 4.0).abs() < 0.01);

        let plan = RxTargetPlan {
            hal_burst_sf: 1.0,
            hal_margin_sf: 2.0,
            base_target: 4.0,
            base_fifo_subframes: 4,
            target_buf: 4.0,
            target_fifo_subframes: 4,
            fifo_watermark: 960,
            plc_emergency_watermark: 960,
            one_subframe_samples: SUBFRAME_STEREO_SAMPLES,
        };
        let mut raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Tick 0 must apply live-edge PLC hold even though raw adaptive_wifi_subframes = 40.0.
        rx.pop_and_decode_subframe(&plan, false, true, t0, &mut raw);
        assert!(rx.live_edge_hold_applied_this_stall);
        let after_hold = rx
            .clock_anchor
            .update(sample, &mut rx.resampler)
            .expect("anchor should remain set");
        assert!(
            after_hold > seeded + 0.5,
            "expected tick 0 live-edge hold to shift anchor (before={seeded:.2}, after={after_hold:.2})"
        );
    }

    #[test]
    fn tick_1_does_not_trim_when_tick_0_skipped_hold() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.next_play_seq = 10;
        rx.latest_rx_seq = 9; // Live edge.
        rx.gaming_lock = false;
        rx.adaptive_wifi_subframes = 40.0; // Effective cushion > 8.0 -> tick 0 MUST skip hold.

        // Seed clock anchor and pre-load a 1.0 sf hold offset from an earlier stall.
        let sample = ClockAnchorSample {
            obs: 10.0,
            raw_setpoint: 10.0,
            base_setpoint: 10.0,
            wm_sf: 10.0,
            hal_burst_sf: 1.0,
            pkt_subframes: 1,
            group_sync_active: false,
        };
        for _ in 0..230 {
            let _ = rx.clock_anchor.update(sample, &mut rx.resampler);
        }
        rx.clock_anchor.on_live_edge_plc_hold(1.0);
        let before = rx
            .clock_anchor
            .update(sample, &mut rx.resampler)
            .expect("anchor should be seeded");

        let plan = RxTargetPlan {
            hal_burst_sf: 1.0,
            hal_margin_sf: 2.0,
            base_target: 40.0,
            base_fifo_subframes: 40,
            target_buf: 40.0,
            target_fifo_subframes: 40,
            fifo_watermark: 960,
            plc_emergency_watermark: 960,
            one_subframe_samples: SUBFRAME_STEREO_SAMPLES,
        };
        let mut raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Tick 0 skips hold (effective cushion > 8.0).
        rx.pop_and_decode_subframe(&plan, false, true, t0, &mut raw);
        assert!(!rx.live_edge_hold_applied_this_stall);

        // Tick 1 MUST NOT steal 1.0 sf from the earlier stall's hold offset.
        rx.pop_and_decode_subframe(&plan, false, true, t0 + Duration::from_millis(3), &mut raw);
        let after = rx
            .clock_anchor
            .update(sample, &mut rx.resampler)
            .expect("anchor should remain set");
        assert!(
            (after - before).abs() < 0.1,
            "tick 1 must not trim earlier stall hold offset when tick 0 skipped (before={before:.2}, after={after:.2})"
        );
    }

    #[test]
    fn b4_should_extend_cushion_hold_respects_ceiling_and_non_finite() {
        // Below 18 ms or non-finite -> false.
        assert!(!should_extend_cushion_hold(20.0, 10.0, 36.0, 17_999.0));
        assert!(!should_extend_cushion_hold(f32::NAN, 10.0, 36.0, 30_000.0));
        assert!(!should_extend_cushion_hold(20.0, f32::INFINITY, 36.0, 30_000.0));
        assert!(!should_extend_cushion_hold(20.0, 10.0, f32::NEG_INFINITY, 30_000.0));

        // Inside normal ceiling (<= ceiling + 2.0) -> true (preserves baseline protection).
        assert!(should_extend_cushion_hold(36.0, 10.0, 36.0, 20_000.0));
        assert!(should_extend_cushion_hold(38.0, 10.0, 36.0, 20_000.0));

        // Above normal ceiling (latched scan-shield zone): capped 41sf spike misses 64sf cushion,
        // while uncapped 150ms demand (150_000/2500 + 1.0 + hal = 61.0 + hal) extends hold.
        assert!(!should_extend_cushion_hold(64.0, 20.0, 36.0, 25_000.0));
        assert!(!should_extend_cushion_hold(64.0, 41.0, 36.0, 150_000.0));
        assert!(should_extend_cushion_hold(64.0, 61.0, 36.0, 150_000.0));

        // Non-BT large-HAL (e.g. Dolby ~26.7ms => hal_burst_sf=10.68, hal_floor_now=12.68):
        // normal_ceiling includes hal_extra=(12.68-6.0)=6.68, extending hold in the elevated band.
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.usb_link = false;
        rx.last_pkt_subframe_count = 4;
        rx.adaptive_wifi_subframes = 41.0;
        rx.clean_recovery_windows = 12;
        rx.cushion_hold_until = t0;
        let t1 = t0 + Duration::from_secs(1);
        let _ = rx.apply_batch_arrival_spike(25_000.0, false, 10.68, 2.0, t1);
        assert_eq!(rx.clean_recovery_windows, 0);
        assert!(rx.cushion_hold_until > t1);

        // Uncapped 150ms spike in 64sf scan-shield zone extends hold & resets clean_recovery_windows.
        rx.adaptive_wifi_subframes = 64.0;
        rx.scan_shield_subframes = 64.0;
        rx.scan_shield_until = Some(t1 + Duration::from_secs(10));
        rx.clean_recovery_windows = 7;
        rx.cushion_hold_until = t1;
        let t2 = t1 + Duration::from_secs(1);
        let _ = rx.apply_batch_arrival_spike(150_000.0, false, 1.0, 1.0, t2);
        assert_eq!(rx.clean_recovery_windows, 0);
        assert!(rx.cushion_hold_until > t2);
    }

    #[test]
    fn b4_should_trigger_backwards_resync_and_prod_silence() {
        let cfg = RxCoreConfig::production(4.0, false);
        assert_eq!(cfg.backwards_resync_min_silence, Duration::from_millis(500));

        // >= 40 empty ticks always resyncs.
        assert!(should_trigger_backwards_resync(40, 0, 10, false));
        // Without silence_ok (< 40 empty ticks) never resyncs.
        assert!(!should_trigger_backwards_resync(10, 5, 0, false));
        // With silence_ok: empty FIFO needs streak >= 2; non-empty FIFO needs streak >= 3.
        assert!(!should_trigger_backwards_resync(0, 1, 0, true));
        assert!(should_trigger_backwards_resync(0, 2, 0, true));
        assert!(!should_trigger_backwards_resync(0, 2, 1, true));
        assert!(should_trigger_backwards_resync(0, 3, 1, true));
    }

    #[test]
    fn b4_usb_sf1_burst_tracking_and_effective_bundle_mean_sf() {
        assert_eq!(effective_bundle_mean_sf(false, 4, 4), 1.5);
        assert_eq!(effective_bundle_mean_sf(false, 1, 4), 0.0);
        assert_eq!(effective_bundle_mean_sf(true, 1, 1), 0.0);
        assert_eq!(effective_bundle_mean_sf(true, 1, 3), 1.0);
        assert_eq!(effective_bundle_mean_sf(true, 1, 9), 1.5);

        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(2.0, false), 48_000, t0);
        assert!(rx.usb_link);
        rx.last_pkt_subframe_count = 1;
        for i in 0..5u64 {
            let t = t0 + Duration::from_micros(i * 500);
            let _ = rx.observe_packet_timing((i * 500) as u32, (i * 2500) as u32, true, false, 1.0, t, false);
        }
        assert_eq!(rx.usb_sf1_burst_cur, 4);
        assert_eq!(rx.usb_sf1_burst_pkts, 4);

        // Single gap >= 1.5 ms resets instantaneous cur to 1, but keeps latched pkts at 4
        // so alternating bursts never oscillate the clock setpoint.
        let mut t = t0 + Duration::from_micros(4 * 500 + 2_000);
        let _ = rx.observe_packet_timing(4_000, 12_500, true, false, 1.0, t, false);
        assert_eq!(rx.usb_sf1_burst_cur, 1);
        assert_eq!(rx.usb_sf1_burst_pkts, 4);

        // Sustained non-burst packets step down by 1 only after 200 consecutive below-latch packets.
        for i in 1..200u64 {
            t += Duration::from_micros(2_500);
            let _ = rx.observe_packet_timing(
                (4_000 + i * 2_500) as u32,
                (12_500 + i * 2_500) as u32,
                true,
                false,
                1.0,
                t,
                false,
            );
        }
        assert_eq!(rx.usb_sf1_burst_pkts, 3);

        // clear_usb_packet_timing resets instant, cur, latch, and below-ticks counter.
        rx.clear_usb_packet_timing();
        assert_eq!(rx.last_usb_packet_instant, None);
        assert_eq!(rx.usb_sf1_burst_cur, 1);
        assert_eq!(rx.usb_sf1_burst_pkts, 1);
        assert_eq!(rx.usb_sf1_burst_below_ticks, 0);

        // reset_stream_pipeline also clears USB packet timing state.
        rx.last_usb_packet_instant = Some(t);
        rx.usb_sf1_burst_cur = 3;
        rx.usb_sf1_burst_pkts = 3;
        rx.usb_sf1_burst_below_ticks = 42;
        rx.reset_stream_pipeline();
        assert_eq!(rx.last_usb_packet_instant, None);
        assert_eq!(rx.usb_sf1_burst_cur, 1);
        assert_eq!(rx.usb_sf1_burst_pkts, 1);
        assert_eq!(rx.usb_sf1_burst_below_ticks, 0);
    }

    #[test]
    fn apply_batch_arrival_spike_ignores_non_finite_inputs() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        // Use Wi-Fi link so scan shield could otherwise arm on large spikes.
        rx.usb_link = false;
        rx.usb_clean_boot = true;
        rx.last_pkt_subframe_count = 2;
        let initial_hold = rx.cushion_hold_until;
        assert_eq!(rx.scan_shield_until, None);

        let t1 = t0 + Duration::from_secs(1);
        for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            let (armed, armed_sf) = rx.apply_batch_arrival_spike(bad, true, 1.0, 1.0, t1);
            assert!(!armed);
            assert_eq!(armed_sf, 0.0);
            assert_eq!(rx.scan_shield_until, None);
            assert_eq!(rx.cushion_hold_until, initial_hold);
            assert!(rx.usb_clean_boot);
            // Regular batch housekeeping still refreshes initial_wifi_floor and clamps adaptive floor.
            assert!(rx.adaptive_wifi_subframes >= rx.initial_wifi_floor);
        }
    }

    #[test]
    fn fifo_subframes_ceil_i16_preserves_fractional_occupancy() {
        assert_eq!(fifo_subframes_ceil_i16(f32::NAN), 0);
        assert_eq!(fifo_subframes_ceil_i16(f32::NEG_INFINITY), 0);
        assert_eq!(fifo_subframes_ceil_i16(f32::INFINITY), 0);
        assert_eq!(fifo_subframes_ceil_i16(-1.5), 0);
        assert_eq!(fifo_subframes_ceil_i16(0.0), 0);
        assert_eq!(fifo_subframes_ceil_i16(0.001), 1);
        assert_eq!(fifo_subframes_ceil_i16(0.5), 1);
        assert_eq!(fifo_subframes_ceil_i16(0.999), 1);
        assert_eq!(fifo_subframes_ceil_i16(1.0), 1);
        assert_eq!(fifo_subframes_ceil_i16(1.1), 2);
        assert_eq!(fifo_subframes_ceil_i16(1e9), i16::MAX);
    }
}


#[cfg(kani)]
mod kani_pll_freeze_proofs {
    use super::{
        effective_bundle_mean_sf, fifo_subframes_ceil_i16, should_extend_cushion_hold,
        should_trigger_backwards_resync,
    };

    #[kani::proof]
    fn kani_should_extend_cushion_hold_bounds_and_non_finite() {
        let adaptive: f32 = kani::any();
        let spike_floor: f32 = kani::any();
        let ceiling: f32 = kani::any();
        let raw_spike_us: f32 = kani::any();

        let extend = should_extend_cushion_hold(adaptive, spike_floor, ceiling, raw_spike_us);
        if !(raw_spike_us.is_finite()
            && adaptive.is_finite()
            && spike_floor.is_finite()
            && ceiling.is_finite())
        {
            assert!(!extend);
        } else if raw_spike_us < 18_000.0 {
            assert!(!extend);
        } else if adaptive <= ceiling + 2.0 {
            assert!(extend);
        } else {
            assert!(extend == (spike_floor + 4.0 >= adaptive));
        }
    }

    #[kani::proof]
    fn kani_fifo_subframes_ceil_i16_preserves_fractional_occupancy() {
        let x: f32 = kani::any();
        let out = fifo_subframes_ceil_i16(x);

        kani::cover!(!x.is_finite());
        kani::cover!(x.is_finite() && x <= 0.0);
        kani::cover!(x > 0.0 && x < 1.0);
        kani::cover!(x.is_finite() && x >= 1.0);

        if !x.is_finite() || x <= 0.0 {
            assert_eq!(out, 0);
        } else if x < 1.0 {
            assert_eq!(out, 1);
        } else if x <= i16::MAX as f32 {
            assert!(out >= 1);
            assert!(out <= i16::MAX);
            assert!((out as f32) >= x);
            assert!(((out - 1) as f32) < x);
        } else {
            assert_eq!(out, i16::MAX);
        }
    }

    #[kani::proof]
    fn kani_should_trigger_backwards_resync_contract() {
        let empty: u16 = kani::any();
        let streak: u8 = kani::any();
        let fifo: i16 = kani::any();
        let silence_ok: bool = kani::any();

        let trig = should_trigger_backwards_resync(empty, streak, fifo, silence_ok);
        if empty >= 40 {
            assert!(trig);
        } else if !silence_ok {
            assert!(!trig);
        } else if fifo <= 0 {
            assert!(trig == (streak >= 2));
        } else {
            assert!(trig == (streak >= 3));
        }
    }

    #[kani::proof]
    fn kani_effective_bundle_mean_sf_bounds() {
        let usb_link: bool = kani::any();
        let pkt_sf: u8 = kani::any();
        let burst: u8 = kani::any();

        let mean = effective_bundle_mean_sf(usb_link, pkt_sf, burst);
        assert!(mean.is_finite());
        assert!(mean >= 0.0);
        if usb_link && pkt_sf == 1 {
            assert!(mean <= 1.5);
        }
    }

    /// Pure `u64`-ms model mirroring `RxCore::arm_pll_freeze` / `clear_pll_freeze` /
    /// `on_udp_rebind` (since `std::time::Instant` has no symbolic constructor in CBMC).
    #[derive(Clone, Copy)]
    struct PllFreezeModel {
        until_ms: Option<u64>,
        tier_ms: u64,
        last_usb_ms: Option<u64>,
    }

    impl PllFreezeModel {
        fn clear(&mut self) {
            self.until_ms = None;
            self.tier_ms = 0;
        }
        fn on_udp_rebind(&mut self) {
            self.last_usb_ms = None;
            self.clear();
        }
        fn arm(&mut self, now_ms: u64, duration_ms: u64) {
            let expired_or_none = self.until_ms.is_none_or(|u| now_ms >= u);
            if expired_or_none || duration_ms > self.tier_ms {
                self.until_ms = Some(now_ms.saturating_add(duration_ms));
                self.tier_ms = duration_ms;
            }
        }
    }

    #[kani::proof]
    fn kani_pll_freeze_tier_upgrade_no_slide_and_rebind_clear() {
        let t0: u64 = kani::any();
        let d1: u64 = kani::any();
        let dt: u64 = kani::any();
        let d2: u64 = kani::any();
        kani::assume(t0 <= 1_000_000_000);
        kani::assume(d1 >= 1 && d1 <= 60_000);
        kani::assume(dt <= 120_000);
        kani::assume(d2 >= 1 && d2 <= 60_000);

        let mut m = PllFreezeModel {
            until_ms: None,
            tier_ms: 0,
            last_usb_ms: Some(t0),
        };

        m.arm(t0, d1);
        assert!(m.until_ms == Some(t0 + d1));
        assert!(m.tier_ms == d1);

        let t1 = t0 + dt;
        let was_active = t1 < t0 + d1;
        m.arm(t1, d2);

        if was_active && d2 <= d1 {
            assert!(m.until_ms == Some(t0 + d1));
            assert!(m.tier_ms == d1);
        } else if was_active && d2 > d1 {
            assert!(m.until_ms == Some(t1 + d2));
            assert!(m.tier_ms == d2);
            assert!(t1 + d2 > t0 + d1);
        } else {
            assert!(m.until_ms == Some(t1 + d2));
            assert!(m.tier_ms == d2);
        }

        m.on_udp_rebind();
        assert!(m.until_ms.is_none());
        assert!(m.tier_ms == 0);
        assert!(m.last_usb_ms.is_none());
    }

    #[test]
    fn test_cb04_reset_on_resync_clears_scan_shield() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.scan_shield_until = Some(t0 + Duration::from_secs(20));
        rx.scan_shield_subframes = 48.0;
        rx.scan_shield_clean_windows = 5;

        rx.reset_on_resync_internal(42, false);

        assert!(rx.scan_shield_until.is_none());
        assert_eq!(rx.scan_shield_subframes, 0.0);
        assert_eq!(rx.scan_shield_clean_windows, 0);
    }

    #[test]
    fn test_cb01_bt_scan_shield_disarms_after_extended_clean_windows() {
        let t0 = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(4.0, false), 48_000, t0);
        rx.prebuffer_ready = true;
        rx.cushion_hold_until = t0;
        rx.scan_shield_until = Some(t0 + Duration::from_secs(25));
        rx.scan_shield_subframes = 64.0;

        // Must stay shielded through 12 clean windows (BT TDD clump protection).
        for i in 1..=12u32 {
            let _ = rx.close_feedback_window(t0 + Duration::from_millis(500 * i as u64), true);
        }
        assert!(rx.scan_shield_until.is_some());
        assert!(rx.scan_shield_subframes > 0.0);

        // Must disarm cleanly by 24 clean windows (12.0 s) on BT.
        for i in 13..=24u32 {
            let _ = rx.close_feedback_window(t0 + Duration::from_millis(500 * i as u64), true);
        }
        assert!(rx.scan_shield_until.is_none());
        assert_eq!(rx.scan_shield_subframes, 0.0);
        assert_eq!(rx.scan_shield_clean_windows, 0);
    }
}
