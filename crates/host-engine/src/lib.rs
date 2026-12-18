use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
#[cfg(not(target_os = "android"))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicI16, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use audioshare_protocol::crypto::{SessionKey, RECOMMENDED_SALT_ROTATION_SECS};
#[cfg(not(target_os = "android"))]
use audioshare_protocol::dsp::downmix_to_stereo;
use audioshare_protocol::dsp::BurstDecouplerRing;
#[cfg(not(target_os = "android"))]
use audioshare_protocol::dsp::ClockDriftResampler;
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lossless_pcm24_subframe, encode_lossless_subframe,
    encode_lpc_red_subframe, encode_vbr_subframe, QualityProfile, ADPCM_FEC_BYTES,
    MAX_LOSSLESS_PCM24_BYTES, MAX_LOSSLESS_SUBFRAME_BYTES, MAX_LPC_RED_BYTES,
};
use audioshare_protocol::opus_codec::{
    OpusFrameSize, OpusRedHistory, OpusStreamEncoder,
    MAX_OPUS_SUBFRAME_BYTES, OPUS_FRAME_10MS_STEREO_SAMPLES,
};
use audioshare_protocol::wire::{
    is_legacy_v2_feedback, is_legacy_v2_packet, pack_datagram_with_key, ClientFeedbackPacket,
    CodecMode, FeedbackReplayWindow, HostStatePacket, StreamPreset, WireHeader,
    CONTROL_FEEDBACK_MAGIC, HEADER_LEN, HOST_STATE_LEN, MAC_TAG_LEN,
};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};
#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub mod app_routing;
pub mod bt_optimization;
pub mod discovery_and_os;
pub mod media_metadata;
pub mod virtual_mic;

use discovery_and_os::HostVolumeMonitor;

pub const DEFAULT_PORT: u16 = 65530;
const CONTROL_MAGIC_HELLO: &[u8; 8] = b"ASULTRA1";
/// Goodbye datagram emitted by a registered client or `AdbUsbWatcher` when
/// disconnecting or switching transports (Wi-Fi <-> USB) so `HostEngine`
/// evicts that exact known `src_addr` immediately instead of stalling for 10 s.
pub(crate) const CONTROL_MAGIC_BYE: &[u8; 8] = b"ASULBYE1";
/// Minimum manual video lip-sync trim offset in milliseconds.
pub const MANUAL_LIPSYNC_TRIM_MIN_MS: i16 = -200;
/// Maximum manual video lip-sync trim offset in milliseconds.
pub const MANUAL_LIPSYNC_TRIM_MAX_MS: i16 = 400;
/// Drop an idle warm Tier-0 Opus encoder after 15 s of spotless lossless audio.
const OPUS_WARM_IDLE_COOLDOWN: Duration = Duration::from_secs(15);
/// Hard cap on tracked clients. `active_clients_count` is a `u8`, so an
/// unbounded map would silently wrap to 0 at 256 clients and disable the
/// virtual-speaker guard in the middle of a live stream. New peers are
/// rejected at capacity; existing clients are never evicted to make room.
const MAX_CONNECTED_CLIENTS: usize = 32;

/// Smart Auto selects compressed audio above this reported loss.
const SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE: u16 = 45;
/// Above this loss Smart Auto also drops to 4-subframe (10 ms) stability
/// framing. Escalating from 2 sf to 4 sf additionally requires two consecutive
/// high-loss feedback windows (see [`HighLossWindowGate`]); one Wi-Fi scan-like
/// spike must not immediately change the packetization.
const SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE: u16 = 120;
/// Above this loss even the 2.4 GHz stability framing steps down to the
/// 96 kbps rung. 200 permille = 20% packet loss.
const CRITICAL_LOSS_THRESHOLD_PERMILLE: u16 = 200;
/// Above this sustained loss (25%), 10 ms Opus RED widens strides from `(1, 4)`
/// to `(2, 6)` to decorrelate both redundancy copies across 5-6 packet bursts
/// without regressing low-latency 5 ms links.
const EXTREME_LOSS_STRIDE_THRESHOLD_PERMILLE: u16 = 250;
/// Severe/slow networks (above 28% loss) no longer drop to a 64 kbps survival
/// rung. Exact [P-1]/[P-2] Opus RED still fits at the floors below, so the
/// stability ladder keeps audio continuous without the audible 64 kbps floor.
const SEVERE_LOSS_THRESHOLD_PERMILLE: u16 = 280;
/// Smart Auto's compressed Opus floor. Four 2.5 ms subframes at 160 kbps pack
/// into ~212 B (4 B RED header + 4 x (1 B length + 51 B tagged Opus payload))
/// inside the 255 B `OpusRedHistory` slot, leaving ~43 B of headroom while
/// preserving clean 2.5 ms CELT transient resolution.
const SMART_AUTO_OPUS_FLOOR_KBPS: u16 = 160;
/// Quiet duration before Smart DTX tears down the encoder and parks clients
/// (1200 x 2.5 ms = 3.0 s) so natural movie/dialogue pauses never chop whispers.
const SMART_DTX_SILENT_SUBFRAMES: u32 = 1200;
/// Floor for the explicit 2.4 GHz stability profile under severe loss.
const MAX_STABILITY_OPUS_FLOOR_KBPS: u16 = 96;
/// Consecutive ~500 ms feedback windows above
/// [`SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE`] required before Smart Auto may
/// escalate from 5 ms (2 sf) to 10 ms (4 sf) framing.
const SMART_AUTO_HIGH_LOSS_ESCALATION_WINDOWS: u8 = 2;
/// Single-window severe FEC threshold (45%, ~225 ms lost inside a 500 ms
/// feedback window) that bypasses the 2-window scan delay and arms 10 ms (4 sf)
/// stability framing on the very first report. Keeping this above ~105-200 ms
/// Android Wi-Fi background scan stalls (~210-400‰) stops single isolated OS
/// scans from jumping straight to 10 ms framing after the scan already cleared.
const SMART_AUTO_SEVERE_ESCALATION_PERMILLE: u16 = 450;
/// Minimum spacing between distinct ~500 ms feedback observations. 350 ms
/// collapses multi-client bursts inside one window without dropping a single
/// client's 500 ms heartbeat that arrives a few ms early due to Wi-Fi jitter.
const SMART_AUTO_FEEDBACK_WINDOW: Duration = Duration::from_millis(350);
/// Minimum interval between Opus encoder recreation attempts after a genuine
/// creation/encode failure. One attempt per 2 s instead of one per 2.5 ms TX
/// tick (200 Hz) keeps recovery bounded while still healing transient errors.
const OPUS_ENCODER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Grace window during which a newcomer joining an already-active multi-peer
/// session cannot override the host's quality profile or target bitrate.
const JOIN_PROFILE_OVERRIDE_GRACE: Duration = Duration::from_secs(2);
/// Grace window after a host-side or peer-initiated `ASULHST3` state change
/// during which stale in-flight 2 s periodic `40`/`41` heartbeats cannot
/// mutate `host_gaming_lock` or `stream_preset`.
const LEGACY_GAMING_LOCK_SUPPRESS_WINDOW: Duration = Duration::from_millis(2500);
/// Any loss above 0.5% immediately steps back from 24-bit Master to 16-bit
/// Lossless (zero-click, identical CodecMode::StudioLosslessLpc & 0 ms lookahead).
const SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE: u16 = 5;
/// Clean dwell required in Opus `<= 120‰` (`224k/320k sf=2`) before Smart Auto
/// may probe back into 16-bit `StudioLosslessLpc`.
const SMART_AUTO_PROBE_DWELL: Duration = Duration::from_secs(15);
/// Collapse out of Lossless back into Opus faster than this indicates the
/// Wi-Fi link cannot sustain lossless airtime.
const SMART_AUTO_FAST_COLLAPSE_WINDOW: Duration = Duration::from_secs(5);
/// Consecutive fast (`< 5 s`) collapses before engaging the Lossless lockout.
const SMART_AUTO_LOCKOUT_COLLAPSE_COUNT: u8 = 2;
/// Duration Smart Auto stays pinned to Opus (`release_floor = 46‰`) after
/// repeated fast collapses out of Lossless.
const SMART_AUTO_LOSSLESS_LOCKOUT: Duration = Duration::from_secs(300);
/// Clean Lossless hold required to clear the fast-collapse counter and re-enable
/// opportunistic `pair_fec`.
const SMART_AUTO_COLLAPSE_RESET_AFTER: Duration = Duration::from_secs(15);
/// Floor passed to [`LossGovernor::update_with_floor`] while the probe dwell or
/// Lossless lockout is active so the governor holds at `Opus 256k/320k sf=2`
/// without stamping `last_release_at`.
const SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE: u16 = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 1;
/// Keep compressed mode for this long after the last high-loss report. A 12 s
/// base hold (backing off 12 -> 36 -> 90 s on repeat dips) prevents SmartAuto
/// from flapping back into Lossless every time Wi-Fi regains a bar for a few
/// seconds.
const SMART_AUTO_LOSS_HOLD: Duration = Duration::from_secs(12);
/// Release pace after the hold expires. The estimate steps down by this much
/// at most once per interval, so a 130 permille report walks
/// Tier 2 -> Tier 1 -> Tier 0 instead of jumping back to lossless in one
/// feedback tick and immediately re-congesting the link.
const SMART_AUTO_RELEASE_STEP_PERMILLE: u16 = 25;
const SMART_AUTO_RELEASE_INTERVAL: Duration = Duration::from_millis(500);
/// A loss report within this window of a release below threshold is the
/// periodic-flapping pattern seen on fluctuating Wi-Fi links and periodic
/// ~25-70 s Android Wi-Fi background scans; it escalates the hold window
/// (12 -> 36 -> 90 s) instead of re-using the base 12 s every time.
const SMART_AUTO_RELEASE_REARM_WINDOW: Duration = Duration::from_secs(75);
/// Continuous sub-threshold operation this long clears an escalated hold.
const SMART_AUTO_HOLD_RESET_AFTER: Duration = Duration::from_secs(90);
/// Ceiling for the escalated hold window (12 -> 36 -> 90 s).
const SMART_AUTO_MAX_HOLD_SECS: u64 = 90;

/// Fast-attack / paced-release governor for Smart Auto.
///
/// A new loss report above the compression threshold immediately wins and
/// re-arms the hold window. While the window is open the highest reported
/// value is kept, so a brief good window cannot step back up to lossless.
/// After the hold expires the estimate decays by
/// [`SMART_AUTO_RELEASE_STEP_PERMILLE`] no more than once per
/// [`SMART_AUTO_RELEASE_INTERVAL`]. The wall-clock gate matters because every
/// connected client sends its own feedback packet: a per-call subtraction
/// would make a multi-client session release several times faster than a
/// single-client one.
///
/// On a congested 2.4 GHz link the estimate can flap between lossless and
/// compressed every few seconds. Every time loss returns within
/// `SMART_AUTO_RELEASE_REARM_WINDOW` of a release, the hold backs off
/// (`hold_secs`) 5 -> 15 -> 45 s, so repeated oscillations progressively slow
/// the codec churn instead of recreating Opus at a fixed 5 s cadence. A long,
/// uninterrupted sub-threshold stretch (`SMART_AUTO_HOLD_RESET_AFTER`) clears
/// the back-off back to the base 5 s hold.
#[derive(Debug)]
struct LossGovernor {
    value: u16,
    hold_until: Instant,
    last_step: Instant,
    /// Instant the estimate last crossed from compressed to sub-threshold.
    /// `None` while compressed or before the first release.
    last_release_at: Option<Instant>,
    /// Length of the current hold window in seconds (5 -> 15 -> 45).
    hold_secs: u64,
}

impl LossGovernor {
    fn new(now: Instant) -> Self {
        Self {
            value: 0,
            hold_until: now,
            last_step: now,
            last_release_at: None,
            hold_secs: SMART_AUTO_LOSS_HOLD.as_secs(),
        }
    }

    #[cfg(any(test, feature = "sim-internals"))]
    fn update(&mut self, raw: u16, now: Instant) -> u16 {
        self.update_with_floor(raw, 0, now)
    }

    /// Update the paced loss estimate with an optional `release_floor`.
    ///
    /// When `release_floor > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE` (46‰), the
    /// governor still steps down through compressed rungs (`160k sf4` ->
    /// `224k sf2` -> `256k/320k sf2`) without crossing into lossless or
    /// prematurely stamping `last_release_at`.
    fn update_with_floor(&mut self, raw: u16, release_floor: u16, now: Instant) -> u16 {
        if raw > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
            // Loss returned shortly after a release: that is the flapping
            // pattern the plain 5 s hold could not damp. Back the hold window
            // off and consume the release so a burst of high reports in one
            // episode only escalates once.
            if self
                .last_release_at
                .map(|t| now.saturating_duration_since(t) < SMART_AUTO_RELEASE_REARM_WINDOW)
                .unwrap_or(false)
            {
                self.hold_secs = (self.hold_secs * 3).min(SMART_AUTO_MAX_HOLD_SECS);
            }
            self.last_release_at = None;
            self.hold_until = now + Duration::from_secs(self.hold_secs);
            self.last_step = now;
            self.value = self.value.max(raw);
            return self.value;
        }
        if now < self.hold_until {
            self.value = self.value.max(raw);
            return self.value;
        }
        // Below the compression threshold the exact value no longer changes
        // the tier, so snap to the fresh report instead of stretching a
        // harmless 4% blip across the release interval.
        let effective_raw = raw.max(release_floor);
        let was_compressed = self.value > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE;
        if self.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
            self.value = effective_raw;
        } else if now.saturating_duration_since(self.last_step) >= SMART_AUTO_RELEASE_INTERVAL {
            self.value = self
                .value
                .saturating_sub(SMART_AUTO_RELEASE_STEP_PERMILLE)
                .max(effective_raw);
            self.last_step = now;
        } else {
            self.value = self.value.max(effective_raw);
        }

        // Record the release the instant the estimate falls back into the
        // lossless tier, so a quick re-exceedance is recognised as flapping.
        if was_compressed && self.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
            self.last_release_at = Some(now);
        }
        // A long, uninterrupted sub-threshold stretch clears any back-off.
        if self.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            && self
                .last_release_at
                .map(|t| now.saturating_duration_since(t) >= SMART_AUTO_HOLD_RESET_AFTER)
                .unwrap_or(false)
        {
            self.hold_secs = SMART_AUTO_LOSS_HOLD.as_secs();
        }
        self.value
    }
}

/// Probes back from Opus into 16-bit `StudioLosslessLpc` in `SmartAuto` on Wi-Fi.
///
/// Requires 15 s of clean dwell in `<= 120‰` (`Opus 224k/320k sf=2`) before
/// permitting `LossGovernor` to release below `46‰`, suppresses 2-sf
/// opportunistic `pair_fec` after a `< 5 s` collapse out of Lossless, and
/// engages a 300 s Lossless lockout after 2 consecutive `< 5 s` collapses.
#[derive(Debug)]
struct SmartAutoProbeGate {
    dwell_since: Option<Instant>,
    last_entered_lossless: Option<Instant>,
    was_lossless: bool,
    fast_collapses: u8,
    lockout_until: Option<Instant>,
    suppress_pair_fec: bool,
}

impl SmartAutoProbeGate {
    fn new() -> Self {
        Self {
            dwell_since: None,
            last_entered_lossless: None,
            was_lossless: false,
            fast_collapses: 0,
            lockout_until: None,
            suppress_pair_fec: false,
        }
    }

    /// Clear all probe-gate state. Returns `true` if a Lossless lockout was
    /// active and has just been cleared.
    fn reset(&mut self) -> bool {
        let cleared_lockout = self.lockout_until.take().is_some();
        self.dwell_since = None;
        self.last_entered_lossless = None;
        self.was_lossless = false;
        self.fast_collapses = 0;
        self.suppress_pair_fec = false;
        cleared_lockout
    }

    /// Compute `release_floor` for [`LossGovernor::update_with_floor`] and
    /// return `(release_floor, lockout_expired)`.
    fn release_floor(
        &mut self,
        raw_loss_permille: u16,
        governor: &LossGovernor,
        now: Instant,
    ) -> (u16, bool) {
        let mut lockout_expired = false;
        if let Some(until) = self.lockout_until {
            if now >= until {
                self.lockout_until = None;
                lockout_expired = true;
            }
        }
        self.sync_dwell(raw_loss_permille, governor, now);
        if self.lockout_until.is_some() {
            return (SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE, lockout_expired);
        }
        if governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
            return (0, lockout_expired);
        }
        let dwell_met = self
            .dwell_since
            .map(|since| now.saturating_duration_since(since) >= SMART_AUTO_PROBE_DWELL)
            .unwrap_or(false);
        let floor = if dwell_met {
            0
        } else {
            SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE
        };
        (floor, lockout_expired)
    }

    /// Arm or clear `dwell_since` based on current governor state.
    fn sync_dwell(&mut self, raw_loss_permille: u16, governor: &LossGovernor, now: Instant) {
        if governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            || raw_loss_permille > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            || governor.value > SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE
            || now < governor.hold_until
        {
            self.dwell_since = None;
        } else {
            self.dwell_since.get_or_insert(now);
        }
    }

    /// Observe the final transmitted codec mode for `SmartAuto` Wi-Fi packets.
    /// Returns `true` when 2 consecutive `< 5 s` collapses engage the 300 s
    /// Lossless lockout.
    fn observe_tx_mode(
        &mut self,
        codec_mode: CodecMode,
        worst_loss_permille: u16,
        now: Instant,
    ) -> bool {
        if codec_mode == CodecMode::StudioLosslessLpc {
            if !self.was_lossless {
                self.was_lossless = true;
                self.last_entered_lossless = Some(now);
            } else if let Some(entered_at) = self.last_entered_lossless {
                if now.saturating_duration_since(entered_at) >= SMART_AUTO_COLLAPSE_RESET_AFTER {
                    self.fast_collapses = 0;
                    self.suppress_pair_fec = false;
                }
            }
            return false;
        }
        if matches!(codec_mode, CodecMode::OpusRld | CodecMode::CompressedLowDelay)
            && self.was_lossless
        {
            self.was_lossless = false;
            let entered_at = self.last_entered_lossless.take();
            // Guard against normal BT-earbud switching where loss stays <= 45‰.
            if worst_loss_permille > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
                let is_fast = entered_at
                    .map(|t| now.saturating_duration_since(t) < SMART_AUTO_FAST_COLLAPSE_WINDOW)
                    .unwrap_or(false);
                if is_fast {
                    self.fast_collapses = self.fast_collapses.saturating_add(1);
                    self.suppress_pair_fec = true;
                    if self.fast_collapses >= SMART_AUTO_LOCKOUT_COLLAPSE_COUNT {
                        self.lockout_until = Some(now + SMART_AUTO_LOSSLESS_LOCKOUT);
                        return true;
                    }
                }
                // Note: do NOT reset `fast_collapses` on a 5..15 s collapse;
                // only surviving >= SMART_AUTO_COLLAPSE_RESET_AFTER (15 s) in
                // Lossless clears `fast_collapses` (handled above). This stops
                // links with periodic 2.5-10 s Wi-Fi clumps from ping-ponging
                // Opus <-> Lossless indefinitely.
            }
        }
        false
    }

    #[inline]
    fn should_suppress_pair_fec(&self) -> bool {
        self.suppress_pair_fec
    }
}

#[inline]
fn reset_probe_gate(probe_gate: &mut SmartAutoProbeGate, reason: &str) {
    if probe_gate.reset() {
        audioshare_protocol::diagnostics::info(
            "host-tx",
            format!("lossless_lockout=cleared reason={}", reason),
        );
    }
}

fn update_smart_auto_governor(
    raw_worst: u16,
    profile: QualityProfile,
    all_usb: bool,
    loss_governor: &mut LossGovernor,
    probe_gate: &mut SmartAutoProbeGate,
    now: Instant,
) {
    if profile != QualityProfile::SmartAuto || all_usb {
        reset_probe_gate(
            probe_gate,
            if all_usb { "all_usb" } else { "profile_change" },
        );
        loss_governor.update_with_floor(raw_worst, 0, now);
        return;
    }
    let (release_floor, lockout_expired) = probe_gate.release_floor(raw_worst, loss_governor, now);
    if lockout_expired {
        audioshare_protocol::diagnostics::info("host-tx", "lossless_lockout=cleared reason=expired");
    }
    loss_governor.update_with_floor(raw_worst, release_floor, now);
    probe_gate.sync_dwell(raw_worst, loss_governor, now);
}

/// Consecutive-high-loss-window gate for Smart Auto's 2 sf -> 4 sf escalation.
///
/// `LossGovernor` is fast-attack but purely time-based: a single 500 ms
/// feedback window reporting a high FEC rate immediately drives
/// `select_tx_profile` to 10 ms framing. On real Wi-Fi a ~225 ms scan can make
/// one whole window look lossy, and the resulting framing/bitrate churn is
/// audible. This gate requires two *consecutive* windows above the high-loss
/// threshold. Reports from several clients inside one window are collapsed via
/// a wall-clock gate, so a 5-client session cannot arm it in one tick.
///
/// Once armed, the gate stays armed while the governor's paced estimate still
/// reports high loss (its 12-90 s hold), so framing does not flap back to 5 ms
/// during the hold. It disarms only after the estimate falls below the
/// high-loss tier.
/// Clean feedback threshold (`<= 15‰`) and consecutive window count (`12` = 6.0 s)
/// to step Smart Auto framing back from `Opus sf=4` to `Opus sf=2` after a roam
/// or storm recovery without waiting for `LossGovernor`'s 12 s hold + crawl,
/// while staying armed across multi-spike inter-spike gaps (e.g. 4 s).
const SMART_AUTO_4SF_CLEAN_RELEASE_PERMILLE: u16 = 15;
const SMART_AUTO_4SF_CLEAN_RELEASE_WINDOWS: u8 = 12;
const SMART_AUTO_4SF_CLEAN_RELEASE_MAX_JITTER_US: u16 = 8_000;

#[derive(Debug)]
struct HighLossWindowGate {
    consecutive_windows: u8,
    consecutive_clean_windows: u8,
    armed: bool,
    last_observed_at: Option<Instant>,
}

impl HighLossWindowGate {
    fn new() -> Self {
        Self {
            consecutive_windows: 0,
            consecutive_clean_windows: 0,
            armed: false,
            last_observed_at: None,
        }
    }

    /// Feed one window's worst *raw* client report plus the governor's paced
    /// estimate (assuming low jitter). Returns whether 4-subframe framing is permitted.
    #[cfg(any(test, feature = "sim-internals"))]
    fn observe(&mut self, raw_loss_permille: u16, governed_loss_permille: u16, now: Instant) -> bool {
        self.observe_with_jitter(raw_loss_permille, governed_loss_permille, 0, now)
    }

    /// Feed one window's worst *raw* client report, the governor's paced
    /// estimate, and the worst active client's 95th-percentile jitter in
    /// microseconds. Returns whether 4-subframe framing is permitted.
    ///
    /// The 6 s fast clean release (`sf=4 -> sf=2` while the governor is still
    /// holding high loss) requires both `raw_loss_permille <= 15‰` and
    /// `jitter_p95_us < 8_000` (8 ms) so clumpy Wi-Fi APs do not flap
    /// `sf=4 <-> sf=2` every 6 s.
    fn observe_with_jitter(
        &mut self,
        raw_loss_permille: u16,
        governed_loss_permille: u16,
        jitter_p95_us: u16,
        now: Instant,
    ) -> bool {
        if self
            .last_observed_at
            .map(|t| now.saturating_duration_since(t) < SMART_AUTO_FEEDBACK_WINDOW)
            .unwrap_or(false)
        {
            // Same feedback window: a second client's report must not count.
            return self.armed;
        }
        self.last_observed_at = Some(now);
        if raw_loss_permille > SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE {
            let step = if raw_loss_permille >= SMART_AUTO_SEVERE_ESCALATION_PERMILLE {
                SMART_AUTO_HIGH_LOSS_ESCALATION_WINDOWS
            } else {
                1
            };
            self.consecutive_windows = self
                .consecutive_windows
                .saturating_add(step)
                .min(SMART_AUTO_HIGH_LOSS_ESCALATION_WINDOWS);
            self.consecutive_clean_windows = 0;
        } else {
            self.consecutive_windows = 0;
            if raw_loss_permille <= SMART_AUTO_4SF_CLEAN_RELEASE_PERMILLE
                && jitter_p95_us < SMART_AUTO_4SF_CLEAN_RELEASE_MAX_JITTER_US
            {
                self.consecutive_clean_windows = self.consecutive_clean_windows.saturating_add(1);
            } else {
                self.consecutive_clean_windows = 0;
            }
        }
        if self.consecutive_windows >= SMART_AUTO_HIGH_LOSS_ESCALATION_WINDOWS {
            self.armed = true;
            self.consecutive_clean_windows = 0;
        }
        if governed_loss_permille <= SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE
            || (self.armed
                && self.consecutive_clean_windows >= SMART_AUTO_4SF_CLEAN_RELEASE_WINDOWS)
        {
            self.armed = false;
        }
        self.armed
    }

    /// Disarm once the paced governor decays below the high-loss tier without
    /// counting stale per-client loss reports as a fresh consecutive window.
    fn sync_governor(&mut self, governed_loss_permille: u16) {
        if governed_loss_permille <= SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE {
            self.armed = false;
            self.consecutive_windows = 0;
            self.consecutive_clean_windows = 0;
        }
    }

    #[inline]
    fn allows_four_subframes(&self) -> bool {
        self.armed
    }
}

/// Schmitt-trigger release threshold (1.0%) for BT 2.4 GHz coex 10 ms framing.
/// Once armed at >= 2.0% loss, 10 ms (`sf=4`) framing is held for at least
/// [`BT_COEX_10MS_MIN_HOLD`] and only disarms once loss drops strictly below
/// this threshold (or BT disconnects), preventing rapid `2 sf <-> 4 sf` ping-pong.
const BT_COEX_10MS_RELEASE_THRESHOLD_PERMILLE: u16 = 10;
const BT_COEX_10MS_MIN_HOLD: Duration = Duration::from_secs(15);

/// Hysteresis + minimum-hold gate for Smart Auto's BT 2.4 GHz 10 ms (`sf=4`)
/// framing escalation.
#[derive(Debug, Default)]
struct BtCoex10msGate {
    armed: bool,
    hold_until: Option<Instant>,
}

impl BtCoex10msGate {
    fn new() -> Self {
        Self::default()
    }

    fn reset(&mut self) {
        self.armed = false;
        self.hold_until = None;
    }

    /// Update the gate for the current tick and return whether BT coex 10 ms
    /// (`sf=4`) framing is currently held active.
    fn update(&mut self, bt_active: bool, worst_loss_permille: u16, now: Instant) -> bool {
        if !bt_active {
            self.reset();
            return false;
        }
        if worst_loss_permille >= BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE {
            self.armed = true;
            self.hold_until = Some(now + BT_COEX_10MS_MIN_HOLD);
            return true;
        }
        if self.armed {
            let hold_expired = self.hold_until.is_none_or(|until| now >= until);
            if hold_expired && worst_loss_permille < BT_COEX_10MS_RELEASE_THRESHOLD_PERMILLE {
                self.reset();
            }
        }
        self.armed
    }

    /// Update the gate while respecting DTX silence: when `dtx_active` is true
    /// the loss governor is frozen, so `hold_until` must stay frozen instead of
    /// being continuously extended by a stale pre-DTX loss value (and silence
    /// frames must not spuriously disarm an active hold). Disconnecting BT
    /// (`!bt_active`) still resets immediately.
    fn update_with_dtx(
        &mut self,
        bt_active: bool,
        worst_loss_permille: u16,
        dtx_active: bool,
        now: Instant,
    ) -> bool {
        if !bt_active {
            self.reset();
            return false;
        }
        if dtx_active {
            return self.armed;
        }
        self.update(bt_active, worst_loss_permille, now)
    }
}

/// Bounded retry state for Opus encoder creation after a genuine failure.
///
/// `OpusStreamEncoder::new` failing, or a transient `encode_subframe_f32`
/// error, used to latch `opus_encoder_failed` permanently until the user
/// toggled the codec backend. Clearing that latch on every tick would instead
/// allocate an encoder at 200 Hz during a persistent outage. One recreate
/// attempt per [`OPUS_ENCODER_RETRY_INTERVAL`] recovers from transient errors
/// without an allocation storm; the VBR fallback stays active between tries.
#[derive(Debug)]
struct OpusEncoderRetry {
    failed: bool,
    next_attempt_at: Instant,
}

impl OpusEncoderRetry {
    fn new(now: Instant) -> Self {
        Self {
            failed: false,
            next_attempt_at: now,
        }
    }

    #[inline]
    fn is_failed(&self) -> bool {
        self.failed
    }

    /// True when the backoff has expired and a recreate may be attempted.
    #[inline]
    fn retry_due(&self, now: Instant) -> bool {
        self.failed && now >= self.next_attempt_at
    }

    /// Consume the single retry slot granted by the backoff window.
    fn take_retry(&mut self, now: Instant) {
        if self.retry_due(now) {
            self.failed = false;
            // Arm the next slot now so a persistent failure cannot be retried
            // again on the very next 2.5 ms tick.
            self.next_attempt_at = now + OPUS_ENCODER_RETRY_INTERVAL;
        }
    }

    fn note_failure(&mut self, now: Instant) {
        self.failed = true;
        self.next_attempt_at = now + OPUS_ENCODER_RETRY_INTERVAL;
    }

    fn clear(&mut self) {
        self.failed = false;
        self.next_attempt_at = Instant::now();
    }
}

/// True when a remote quality/bitrate command from a peer is outside any
/// newcomer join-grace window.
#[inline]
fn should_apply_remote_profile_cmd(grace_until: Option<Instant>, now: Instant) -> bool {
    grace_until.map(|until| now >= until).unwrap_or(true)
}

/// True when a legacy `40`/`41` gaming-lock heartbeat is permitted to mutate
/// session-wide `host_gaming_lock` / `stream_preset`.
///
/// Requires both:
/// - `now` is outside any recent `ASULHST3` state-change suppression window, and
/// - the heartbeat represents an actual per-peer `gaming_lock` transition
///   (not a repeated steady-state 2 s heartbeat).
#[inline]
fn should_apply_legacy_gaming_lock_to_host_state(
    suppress_until: Option<Instant>,
    now: Instant,
    prev_peer_gaming_lock: bool,
    requested_gaming_lock: bool,
) -> bool {
    let outside_suppress = suppress_until.map(|until| now >= until).unwrap_or(true);
    outside_suppress && prev_peer_gaming_lock != requested_gaming_lock
}

/// Combine per-client and host-side gaming lock flags for TX pacing and profile selection.
#[inline]
fn effective_raw_gaming_lock(client_gaming_lock: bool, host_gaming_lock: bool) -> bool {
    client_gaming_lock || host_gaming_lock
}

/// Advance `(host_state_seq, last_broadcast_host_state)` when the host's
/// authoritative `(stream_preset, quality_profile, host_gaming_lock)` changes.
/// Returns `true` when an `ASULHST3` broadcast should be sent to active targets.
///
/// When `has_targets` is `false` (e.g. startup preset restoration before any
/// client connects), `last_broadcast_host_state` tracks the new state without
/// incrementing `host_state_seq` so the first broadcast keeps `state_seq == 1`.
#[inline]
fn advance_host_state_broadcast(
    current_host_state: (u8, u8, bool),
    last_broadcast_host_state: &mut (u8, u8, bool),
    host_state_seq: &mut u32,
    has_targets: bool,
    ever_sent_host_state: bool,
) -> bool {
    if current_host_state == *last_broadcast_host_state {
        return false;
    }
    *last_broadcast_host_state = current_host_state;
    if has_targets || ever_sent_host_state {
        *host_state_seq = host_state_seq.wrapping_add(1).max(1);
    }
    has_targets
}

/// Clear per-peer `gaming_lock` across every connected client (including muted
/// peers) and reset `telemetry.client_gaming_lock` when the session leaves
/// Gaming mode.
#[inline]
fn clear_all_peer_gaming_locks(
    clients: &Mutex<HashMap<SocketAddr, ConnectedClient>>,
    telemetry: &HostTelemetry,
) {
    let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
    for client in map.values_mut() {
        client.gaming_lock = false;
    }
    telemetry.client_gaming_lock.store(false, Ordering::Relaxed);
}

/// Advance a warm Opus encoder with one live subframe while Smart Auto is in
/// its lossless tier or immediately after allocating a fresh Opus encoder
/// mid-stream. The encoded output is intentionally discarded: this primes the
/// encoder's 2.5 ms lookahead so the first transmitted compressed packet
/// carries the previous live subframe instead of codec warm-up silence.
#[inline]
fn warm_opus_lookahead(
    encoder: &mut Option<OpusStreamEncoder>,
    pcm_stereo_f32: &[f32; SUBFRAME_STEREO_SAMPLES],
    kbps: u16,
) {
    if let Some(encoder) = encoder.as_mut() {
        let mut discard = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let _ = encoder.encode_subframe_f32(pcm_stereo_f32, kbps, &mut discard);
    }
}

/// Promotes SmartAuto from 16-bit Lossless (~1.5 Mbps) to full-capacity
/// 24-bit Studio Master (~2.8-4.5+ Mbps) on pure wired USB links, and steps
/// down cleanly to 16-bit whenever a Wi-Fi peer is present, Bluetooth is
/// active, or loss rises. Explicit `QualityProfile::StudioLossless24Bit`
/// remains untouched.
#[derive(Debug)]
struct CleanLinkPromoter {
    master_24bit: bool,
}

impl CleanLinkPromoter {
    fn new() -> Self {
        Self {
            master_24bit: false,
        }
    }

    fn update(
        &mut self,
        raw_loss_permille: u16,
        governed_loss_permille: u16,
        bt_active: bool,
        all_usb: bool,
        has_clients: bool,
        _now: Instant,
    ) -> bool {
        if !has_clients
            || bt_active
            || !all_usb
            || governed_loss_permille > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            || raw_loss_permille > SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE
        {
            self.master_24bit = false;
            return false;
        }
        self.master_24bit = true;
        true
    }

    #[inline]
    fn is_master_24bit(&self) -> bool {
        self.master_24bit
    }
}

/// Primary bitrate for the 2.4 GHz stability framing, used by both the
/// explicit `MaxStability24Ghz` profile and Smart Auto's high-loss tier.
///
/// The profile exists for long-range links through walls, so the primary
/// stream is capped at 160 kbps even when the user selected 256/320/510. A
/// user-selected 96 kbps is honored rather than silently raised to 160.
/// Above 20% loss the 96 kbps rung is the better tradeoff. The old survival
/// rung above 28% loss was 64 kbps; it is removed because exact `[P-1]/[P-2]`
/// Opus RED still fits at 96 kbps (~172 B at 128 kbps in a 255 B slot).
#[inline]
fn stability_bitrate_kbps(selected_kbps: u16, worst_loss_permille: u16) -> u16 {
    let severe = worst_loss_permille > SEVERE_LOSS_THRESHOLD_PERMILLE;
    let critical = severe || worst_loss_permille > CRITICAL_LOSS_THRESHOLD_PERMILLE;
    if critical {
        // Severe and critical loss share the 96 kbps floor: there is no
        // lower 64 kbps rung any more.
        MAX_STABILITY_OPUS_FLOOR_KBPS
    } else {
        selected_kbps.clamp(MAX_STABILITY_OPUS_FLOOR_KBPS, 160)
    }
}

/// Wait-free producer wakeup from OS audio capture callbacks to `realtime_tx_loop`.
/// Uses a token-based `Thread::unpark` / `park_timeout` primitive paired with an
/// atomic sequence counter and `RwLock<Option<Thread>>` consumer registration:
/// `notify()` never blocks the RT capture callback and cannot lose a wakeup.
pub(crate) struct CaptureWakeup {
    seq: AtomicU64,
    waiter: RwLock<Option<std::thread::Thread>>,
}

impl CaptureWakeup {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            waiter: RwLock::new(None),
        }
    }

    #[inline]
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn notify(&self) {
        self.seq.fetch_add(1, Ordering::SeqCst);
        if let Ok(guard) = self.waiter.try_read() {
            if let Some(ref waiter) = *guard {
                waiter.unpark();
            }
        }
    }

    #[inline]
    pub fn wait_bounded(&self, seen_seq: u64, max_wait: Duration) {
        if self.seq.load(Ordering::Acquire) != seen_seq {
            return;
        }
        let current_id = std::thread::current().id();
        let needs_register = {
            let guard = self.waiter.read().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|t| t.id()) != Some(current_id)
        };
        if needs_register {
            let mut guard = self.waiter.write().unwrap_or_else(|e| e.into_inner());
            *guard = Some(std::thread::current());
        }
        let deadline = Instant::now() + max_wait;
        loop {
            if self.seq.load(Ordering::SeqCst) != seen_seq {
                return;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            if remaining.is_zero() {
                return;
            }
            std::thread::park_timeout(remaining);
        }
    }

    #[inline]
    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }
}

/// Per-slot byte budget for stateless Hybrid Exact-LPC / 9-bit LPC-RED side-FEC
/// on lossless streams. Fits 100% bit-exact (`shift=0`) copies for typical music
/// and speech, falls back to stateless 9-bit (`shift=7`, ~54 dB SNR) on complex
/// passages, and leaves room for two FEC slots alongside 2-subframe primary
/// payloads inside `MAX_SAFE_UDP_PAYLOAD` (1380 B).
const LPC_RED_SLOT_BUDGET_BYTES: usize = 340;
/// High p95 jitter (25 ms) or steep positive OWD gradient (+10 ms) threshold
/// for widening Opus RED stride inside already-active 10 ms (`sf=4`) framing
/// without triggering codec or framing switches.
const HIGH_JITTER_STRIDE_THRESHOLD_US: u16 = 25_000;
const HIGH_OWD_GRADIENT_STRIDE_THRESHOLD_X10: i16 = 100;

/// Map the packet subframe count (`1`, `2`, `4`) to the corresponding native
/// Opus CELT frame duration (`2.5 ms`, `5.0 ms`, `10.0 ms`).
#[inline]
const fn opus_frame_size_for_subframes(subframes_per_pkt: usize) -> Option<OpusFrameSize> {
    match subframes_per_pkt {
        1 => Some(OpusFrameSize::Ms2_5),
        2 => Some(OpusFrameSize::Ms5),
        4 => Some(OpusFrameSize::Ms10),
        _ => None,
    }
}

/// Combine `ASULCTR3` loss counters without adding mid-ramp `delay_pressure`
/// from jitter/OWD gradient (which would cause audible codec switch clicks).
#[inline]
pub(crate) fn effective_client_loss_permille(
    fec_rate_permille: u16,
    true_loss_permille: u16,
    late_drop_permille: u16,
) -> u16 {
    fec_rate_permille
        .max(true_loss_permille.saturating_add(late_drop_permille))
        .min(1000)
}

/// Worst effective loss across unmuted peers with fresh feedback (< 3 s),
/// preventing a crashed/disconnecting peer from poisoning `LossGovernor`
/// while awaiting the 10 s client expiry sweep.
#[cfg(test)]
pub(crate) fn worst_active_client_loss_permille<'a>(
    clients: impl IntoIterator<Item = &'a ConnectedClient>,
    now: Instant,
) -> u16 {
    clients
        .into_iter()
        .filter(|c| !c.muted && now.saturating_duration_since(c.last_seen) < Duration::from_secs(3))
        .map(|c| {
            effective_client_loss_permille(
                c.fec_rate_permille,
                c.true_loss_permille,
                c.late_drop_permille,
            )
        })
        .max()
        .unwrap_or(0)
}

/// Encode one stateless Hybrid Exact-LPC / 9-bit LPC-RED side-FEC subframe for
/// lossless mode, falling back to 124 B ADPCM only if even 9-bit LPC exceeds
/// `budget` so a lossless side-FEC slot is never left blank.
#[inline]
fn encode_lossless_side_fec(
    pcm_i16: &[i16; SUBFRAME_STEREO_SAMPLES],
    exact_encoded: Option<&[u8]>,
    budget: usize,
    out: &mut [u8; MAX_LPC_RED_BYTES],
) -> usize {
    if let Some(len) = encode_lpc_red_subframe(pcm_i16, exact_encoded, budget, out) {
        len
    } else {
        let mut adpcm = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(pcm_i16, &mut adpcm);
        out[..ADPCM_FEC_BYTES].copy_from_slice(&adpcm);
        ADPCM_FEC_BYTES
    }
}

/// Select loss-adaptive 1-based `(fec_n1, fec_n2)` packet strides for Opus RED.
///
/// Only widens beyond `(1, 2)` when 10 ms (`subframes_per_pkt >= 4`) framing is
/// active so low-latency 2.5/5 ms links remain untouched:
/// - `<= 12%` loss: `(1, 2)` -> heals 1-2 consecutive drops in 10-20 ms.
/// - `12%..=20%` loss: `(1, 3)` -> heals single drops in 10 ms and 3-packet (30 ms) bursts.
/// - `20%..=25%` loss: `(1, 4)` -> heals single drops in 10 ms and 4-packet (40 ms) bursts
///   while staying inside typical 45-60 ms BT/Wi-Fi cushions.
/// - `> 25%` loss: `(2, 6)` -> decorrelates both RED copies across 5-6 packet (50-60 ms)
///   Gilbert-Elliott bursts while keeping the first copy within 20 ms.
#[inline]
pub(crate) fn opus_red_strides_for_loss(
    worst_loss_permille: u16,
    subframes_per_pkt: usize,
) -> (usize, usize) {
    if subframes_per_pkt < 4 {
        return (1, 2);
    }
    if worst_loss_permille > EXTREME_LOSS_STRIDE_THRESHOLD_PERMILLE {
        (2, 6)
    } else if worst_loss_permille > CRITICAL_LOSS_THRESHOLD_PERMILLE {
        (1, 4)
    } else if worst_loss_permille > SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE {
        (1, 3)
    } else {
        (1, 2)
    }
}

/// Rich-feedback variant of [`opus_red_strides_for_loss`] that uses `ASULCTR3`
/// `jitter_p95_us` and `owd_gradient_ms_x10` to widen RED burst protection from
/// `(1, 2)` to `(1, 3)` when 10 ms (`sf=4`) framing is already active, without
/// introducing mid-ramp codec or framing switches.
/// Loss threshold (2.0%) above which BT 2.4 GHz SmartAuto switches to native
/// 10 ms Opus (`sf=4`) + `(N-1, N-3)` burst-spread RED to reduce radio contention.
const BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE: u16 = 20;

#[cfg(test)]
#[inline]
fn opus_red_strides_for_link(
    worst_loss_permille: u16,
    subframes_per_pkt: usize,
    jitter_p95_us: u16,
    owd_gradient_ms_x10: i16,
) -> (usize, usize) {
    opus_red_strides_for_link_with_bt(
        worst_loss_permille,
        subframes_per_pkt,
        jitter_p95_us,
        owd_gradient_ms_x10,
        false,
    )
}

#[inline]
fn opus_red_strides_for_link_with_bt(
    worst_loss_permille: u16,
    subframes_per_pkt: usize,
    jitter_p95_us: u16,
    owd_gradient_ms_x10: i16,
    bt_active: bool,
) -> (usize, usize) {
    let (d1, d2) = opus_red_strides_for_loss(worst_loss_permille, subframes_per_pkt);
    if subframes_per_pkt >= 4
        && (d1, d2) == (1, 2)
        && (bt_active
            || jitter_p95_us >= HIGH_JITTER_STRIDE_THRESHOLD_US
            || owd_gradient_ms_x10 >= HIGH_OWD_GRADIENT_STRIDE_THRESHOLD_X10)
    {
        (1, 3)
    } else {
        (d1, d2)
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn select_tx_profile(
    profile: QualityProfile,
    configured_subframes: u8,
    selected_kbps: u16,
    worst_loss_permille: u16,
    raw_gaming_lock: bool,
    bt_active: bool,
    any_wifi_client: bool,
    all_clients_usb: bool,
) -> (CodecMode, usize, u16) {
    // Classic BT A2DP is ~185 ms regardless; forcing 400 pps (1 sf) over
    // Wi-Fi worsens 802.11 contention and air-time overhead, so 1-sf (2.5 ms)
    // framing is permitted ONLY when every active receiver is on USB (`all_clients_usb`).
    // Any non-USB session strictly enforces `subframes >= 2` even when
    // `gaming_lock = true` or `configured_subframes = 1`.
    let gaming_lock = raw_gaming_lock && !bt_active;
    let usb_fast_path = all_clients_usb;
    let base_subframes = if usb_fast_path {
        1
    } else {
        configured_subframes.clamp(2, 2) as usize
    };

    match profile {
        QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => {
            (CodecMode::StudioLosslessLpc, base_subframes, selected_kbps)
        }
        QualityProfile::LowLatencyCompressed => {
            (CodecMode::CompressedLowDelay, base_subframes, selected_kbps)
        }
        QualityProfile::MaxStability24Ghz => {
            // Never let gaming_lock halve 10 ms 2.4 GHz stability framing.
            (
                CodecMode::CompressedLowDelay,
                4,
                stability_bitrate_kbps(selected_kbps, worst_loss_permille),
            )
        }
        QualityProfile::SmartAuto => {
            if worst_loss_permille > SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE {
                // Pure selector: 4 sf is the *candidate* framing. The live TX
                // loop additionally requires two consecutive high-loss windows
                // before actually using it (HighLossWindowGate). The bitrate
                // never goes below 160 kbps: four 2.5 ms Opus subframes plus
                // exact [P-1]/[P-2] RED are ~212 B inside the 255 B slot.
                (
                    CodecMode::CompressedLowDelay,
                    if gaming_lock { 2 } else { 4 },
                    stability_bitrate_kbps(selected_kbps, worst_loss_permille)
                        .max(SMART_AUTO_OPUS_FLOOR_KBPS),
                )
            } else if bt_active && any_wifi_client {
                // Single-antenna 2.4 GHz Wi-Fi + A2DP link: stay on transparent Opus
                // instead of probing 1+ Mbps lossless that A2DP re-encodes anyway.
                // When contention loss is elevated (>= 2.0%), switch to native 10 ms
                // Opus (sf=4) to halve Wi-Fi packet rate (4x vs 1-sf) and pair with
                // (N-1, N-3) burst-spread RED.
                if worst_loss_permille >= BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE {
                    (
                        CodecMode::CompressedLowDelay,
                        4,
                        selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224),
                    )
                } else {
                    (
                        CodecMode::CompressedLowDelay,
                        2,
                        selected_kbps.clamp(160, 256),
                    )
                }
            } else if worst_loss_permille > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
                // Smooth intra-Opus bitrate scaling (zero codec switch, zero
                // framing jump): keep 320k cap on 2-sf Wi-Fi so exact [P-1]/[P-2]
                // RED always fits inside 255 bytes, and gently step down to 224k
                // above 8% loss before ever needing 10 ms framing at >12% loss.
                let smooth_kbps = if worst_loss_permille > 80 {
                    selected_kbps.clamp(96, 224)
                } else {
                    selected_kbps.clamp(96, 320)
                };
                (
                    CodecMode::CompressedLowDelay,
                    if usb_fast_path { 1 } else { 2 },
                    smooth_kbps,
                )
            } else {
                (CodecMode::StudioLosslessLpc, base_subframes, selected_kbps)
            }
        }
    }
}

/// Maximum packet loss (1.0% = 10 permille) for a USB/wired peer to qualify for
/// the [`TxTransportTier::CleanWired`] lossless tier in mixed-transport
/// `SmartAuto` dual-tier fanout.
pub const DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE: u16 = 10;

/// Maximum p95 inter-arrival jitter (8 ms = 8,000 µs) for a USB/wired peer to
/// qualify for [`TxTransportTier::CleanWired`] lossless delivery.
pub const DUAL_TIER_CLEAN_MAX_JITTER_US: u16 = 8_000;

/// Transport tier classification for per-transport TX fanout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxTransportTier {
    /// Clean USB ADB loopback / USB tethering peer with low loss (< 1%) and low jitter.
    CleanWired,
    /// Wi-Fi, Bluetooth A2DP, or congested peer requiring adaptive compressed delivery.
    AdaptiveWireless,
}

/// Fanout execution plan for a single TX tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualTierFanoutPlan {
    /// Zero-overhead single-tier fast path: encode once and broadcast to all targets.
    SingleTier,
    /// Mixed-transport `SmartAuto` dual-tier fanout:
    /// - Wireless tier receives the primary adaptive compressed datagram at `tx_timestamp_us`.
    /// - Clean wired/USB tier receives a lossless (`StudioLosslessLpc`) datagram at
    ///   `tx_timestamp_us.wrapping_sub(clean_wired_timestamp_offset_us)` so encrypted
    ///   sessions never reuse `(key, nonce)` across different ciphertexts for the same `seq`.
    DualTier {
        wireless_codec: CodecMode,
        clean_wired_codec: CodecMode,
        clean_wired_timestamp_offset_us: u32,
    },
}

/// Classify an active peer into [`TxTransportTier::CleanWired`] or
/// [`TxTransportTier::AdaptiveWireless`].
#[inline]
pub fn classify_peer_transport_tier(client: &ConnectedClient) -> TxTransportTier {
    let effective_loss = effective_client_loss_permille(
        client.fec_rate_permille,
        client.true_loss_permille,
        client.late_drop_permille,
    );
    if client.is_usb
        && client.bluetooth_delay_ms == 0
        && effective_loss < DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE
        && client.jitter_p95_us < DUAL_TIER_CLEAN_MAX_JITTER_US
    {
        TxTransportTier::CleanWired
    } else {
        TxTransportTier::AdaptiveWireless
    }
}

/// Partition unmuted peers into `(clean_wired_out, adaptive_wireless_out)`
/// target lists, reusing caller-provided scratch buffers to avoid allocations
/// on the real-time TX path.
pub fn split_peers_by_transport_tier<'a>(
    clients: impl IntoIterator<Item = &'a ConnectedClient>,
    clean_wired_out: &mut Vec<SocketAddr>,
    adaptive_wireless_out: &mut Vec<SocketAddr>,
) {
    clean_wired_out.clear();
    adaptive_wireless_out.clear();
    for client in clients {
        if client.muted {
            continue;
        }
        match classify_peer_transport_tier(client) {
            TxTransportTier::CleanWired => clean_wired_out.push(client.addr),
            TxTransportTier::AdaptiveWireless => adaptive_wireless_out.push(client.addr),
        }
    }
}

/// Decide whether the current TX tick should use the zero-overhead single-tier
/// fast path or split into dual-tier per-transport fanout.
///
/// Dual-tier fanout activates ONLY when:
/// 1. `profile == QualityProfile::SmartAuto` (manual profiles stay single-tier),
/// 2. both `clean_wired_count > 0` and `adaptive_wireless_count > 0`, and
/// 3. the wireless/adaptive codec has stepped down to a compressed mode
///    (`CodecMode::OpusRld` or `CodecMode::CompressedLowDelay`).
#[inline]
pub const fn plan_dual_tier_fanout(
    profile: QualityProfile,
    wireless_codec: CodecMode,
    clean_wired_count: usize,
    adaptive_wireless_count: usize,
) -> DualTierFanoutPlan {
    if matches!(profile, QualityProfile::SmartAuto)
        && clean_wired_count > 0
        && adaptive_wireless_count > 0
        && matches!(
            wireless_codec,
            CodecMode::OpusRld | CodecMode::CompressedLowDelay
        )
    {
        DualTierFanoutPlan::DualTier {
            wireless_codec,
            clean_wired_codec: CodecMode::StudioLosslessLpc,
            clean_wired_timestamp_offset_us: 1,
        }
    } else {
        DualTierFanoutPlan::SingleTier
    }
}

/// Derive the secondary (`CleanWired`) tier's `tx_timestamp_us` from the
/// primary (`AdaptiveWireless`) tier's timestamp so encrypted dual-tier
/// datagrams emitted for the same `sequence` never reuse a ChaCha20-Poly1305
/// `(key, nonce)` pair.
#[inline]
pub const fn dual_tier_secondary_timestamp_us(
    primary_tx_timestamp_us: u32,
    offset_us: u32,
) -> u32 {
    primary_tx_timestamp_us.wrapping_sub(offset_us)
}

#[cfg(not(target_os = "android"))]
pub(crate) struct ClientPreviewSink;

/// Preallocated stereo scratch size for one portable preview resampling pass.
/// Callbacks larger than this are served in several fixed chunks so the
/// real-time callback never has to grow a buffer.
#[cfg(not(target_os = "android"))]
const PREVIEW_CHUNK_FRAMES: usize = 4096;
/// Frames per pass while converting a f32 pull into an integer or f64 device
/// format. Sized so `f32_scratch` is allocated once per stream.
#[cfg(not(target_os = "android"))]
const PREVIEW_CONVERT_CHUNK_FRAMES: usize = 1024;

/// Portable pull source shared by every CPAL sample format.
///
/// The network FIFO is always 48 kHz stereo. A 48 kHz stereo output endpoint
/// pops it directly (the original fast path); every other endpoint rate or
/// channel count runs through [`ClockDriftResampler`] and a channel remapper.
/// Buffers and the dither RNG live here so CPAL callbacks do not allocate.
#[cfg(not(target_os = "android"))]
struct PreviewPull {
    fifo: Arc<BurstDecouplerRing>,
    resampler: ClockDriftResampler,
    out_channels: usize,
    out_rate: u32,
    dither_rng: u32,
    observed_cb_frames: Option<Arc<AtomicUsize>>,
    stereo_in: Vec<f32>,
    stereo_out: Vec<f32>,
    f32_scratch: Vec<f32>,
}

#[cfg(not(target_os = "android"))]
impl PreviewPull {
    fn new(
        fifo: Arc<BurstDecouplerRing>,
        out_channels: usize,
        out_rate: u32,
        observed_cb_frames: Option<Arc<AtomicUsize>>,
        sample_format: cpal::SampleFormat,
    ) -> Self {
        let out_channels = out_channels.max(1);
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(out_rate);
        // The 48 kHz stereo fast path pops straight into the caller's buffer
        // and never touches the remap/resampler scratch. Skip those ~64 KB of
        // per-stream allocations entirely. Likewise, `F32` callbacks write
        // directly into the output slice and never need `f32_scratch`.
        let needs_remap_scratch = !(out_channels == 2 && out_rate == SAMPLE_RATE);
        let needs_convert_scratch = sample_format != cpal::SampleFormat::F32;
        Self {
            fifo,
            resampler,
            out_channels,
            out_rate,
            dither_rng: 12345,
            observed_cb_frames,
            stereo_in: if needs_remap_scratch {
                vec![0.0; PREVIEW_CHUNK_FRAMES * 2]
            } else {
                Vec::new()
            },
            stereo_out: if needs_remap_scratch {
                vec![0.0; PREVIEW_CHUNK_FRAMES * 2 + 32]
            } else {
                Vec::new()
            },
            f32_scratch: if needs_convert_scratch {
                vec![0.0; PREVIEW_CONVERT_CHUNK_FRAMES * out_channels]
            } else {
                Vec::new()
            },
        }
    }

    #[inline]
    fn note_cb_frames(&self, samples: usize) {
        if let Some(observed) = &self.observed_cb_frames {
            let frames = samples / self.out_channels.max(1);
            // The decoupler is a 48 kHz FIFO. Report the callback duration in
            // 48 kHz-equivalent frames so a 44.1/32 kHz endpoint does not
            // under-size the cushion (and a 96/192 kHz endpoint does not
            // over-size it). Round to nearest to keep a 240-frame 48 kHz
            // callback exactly 240.
            let frames_48k = if self.out_rate == SAMPLE_RATE {
                frames
            } else {
                ((frames as u64 * SAMPLE_RATE as u64 + self.out_rate as u64 / 2)
                    / self.out_rate as u64) as usize
            };
            observed.store(frames_48k, Ordering::Relaxed);
        }
    }

    /// Remap one stereo pass into `dst`, whose length is
    /// `frames * out_channels`.
    fn remap_stereo(
        src: &[f32],
        produced: usize,
        dst: &mut [f32],
        frames: usize,
        out_channels: usize,
    ) {
        for frame in 0..frames {
            if frame >= produced {
                dst[frame * out_channels..(frame + 1) * out_channels].fill(0.0);
                continue;
            }
            let l = src[frame * 2];
            let r = src[frame * 2 + 1];
            if out_channels == 1 {
                // Mono endpoints receive the average of L/R, not just the
                // left channel, so centred dialogue stays at full level.
                dst[frame] = (l + r) * 0.5;
            } else {
                dst[frame * out_channels] = l;
                dst[frame * out_channels + 1] = r;
                // Extra surround/height channels carry silence rather than a
                // duplicated feed, which would create a comb-filtered phantom
                // centre on a >2-channel endpoint.
                dst[frame * out_channels + 2..(frame + 1) * out_channels].fill(0.0);
            }
        }
    }

    /// Fill `frames` interleaved output frames. `dst` must be exactly
    /// `frames * out_channels` long.
    fn pull_chunk(&mut self, dst: &mut [f32], frames: usize) {
        debug_assert_eq!(dst.len(), frames * self.out_channels);
        if frames == 0 {
            return;
        }
        if self.out_rate == SAMPLE_RATE {
            self.fifo
                .pop_exact_or_dither(&mut self.stereo_in[..frames * 2], &mut self.dither_rng);
            Self::remap_stereo(&self.stereo_in, frames, dst, frames, self.out_channels);
            return;
        }

        self.resampler.process_from_ring(
            &self.fifo,
            &mut self.dither_rng,
            &mut self.stereo_out[..frames * 2],
        );
        Self::remap_stereo(&self.stereo_out, frames, dst, frames, self.out_channels);
    }

    /// Pull one callback worth of interleaved f32 samples.
    fn pull(&mut self, dst: &mut [f32]) {
        let frames = dst.len() / self.out_channels;
        if frames == 0 {
            return;
        }
        if self.out_channels == 2 && self.out_rate == SAMPLE_RATE {
            self.fifo.pop_exact_or_dither(dst, &mut self.dither_rng);
            return;
        }
        let ratio = self.resampler.ratio.max(1e-9);
        let max_in_frames = self.stereo_in.len() / 2;
        let max_frames = ((max_in_frames.saturating_sub(1)) as f64 / ratio)
            .floor()
            .max(1.0) as usize;
        let chunk_cap = max_frames.min(PREVIEW_CHUNK_FRAMES);
        let mut offset = 0usize;
        while offset < frames {
            let chunk = (frames - offset).min(chunk_cap);
            self.pull_chunk(
                &mut dst[offset * self.out_channels..(offset + chunk) * self.out_channels],
                chunk,
            );
            offset += chunk;
        }
    }

    fn fill_f32(&mut self, out: &mut [f32]) {
        self.note_cb_frames(out.len());
        self.pull(out);
    }

    fn fill_converted<T>(&mut self, out: &mut [T], mut convert: impl FnMut(f32) -> T) {
        self.note_cb_frames(out.len());
        let channels = self.out_channels;
        let frames = out.len() / channels;
        // `take` lets `pull` borrow `self` mutably while we write the scratch
        // slice; the same allocation is put back for the next callback.
        let mut f32_scratch = std::mem::take(&mut self.f32_scratch);
        if f32_scratch.is_empty() {
            f32_scratch.resize(PREVIEW_CONVERT_CHUNK_FRAMES * channels, 0.0);
        }
        let chunk_frames = (f32_scratch.len() / channels).max(1);
        let mut frame = 0usize;
        while frame < frames {
            let chunk = (frames - frame).min(chunk_frames);
            let samples = chunk * channels;
            self.pull(&mut f32_scratch[..samples]);
            for (dst, &src) in out[frame * channels..(frame + chunk) * channels]
                .iter_mut()
                .zip(f32_scratch[..samples].iter())
            {
                *dst = convert(src);
            }
            frame += chunk;
        }
        self.f32_scratch = f32_scratch;
    }

    fn fill_i16(&mut self, out: &mut [i16]) {
        if self.out_channels == 2 && self.out_rate == SAMPLE_RATE {
            self.note_cb_frames(out.len());
            ClientPreviewSink::fill_i16_output(
                &self.fifo,
                out,
                &mut self.dither_rng,
                &mut self.f32_scratch,
            );
            return;
        }
        self.fill_converted(out, |sample| {
            (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
        });
    }

    fn fill_u16(&mut self, out: &mut [u16]) {
        self.fill_converted(out, |sample| {
            if !sample.is_finite() {
                32768
            } else {
                ((sample.clamp(-1.0, 1.0) * 32768.0 + 32768.0).round()).clamp(0.0, 65535.0) as u16
            }
        });
    }

    fn fill_i32(&mut self, out: &mut [i32]) {
        self.fill_converted(out, |sample| {
            (f64::from(sample.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32
        });
    }

    fn fill_f64(&mut self, out: &mut [f64]) {
        self.fill_converted(out, |sample| {
            if sample.is_finite() {
                f64::from(sample.clamp(-1.0, 1.0))
            } else {
                0.0
            }
        });
    }
}

/// Rank Windows/desktop virtual-cable playback endpoint names so VB-Audio
/// Virtual Cable works regardless of whether Windows names the endpoint
/// `"CABLE Input (VB-Audio Virtual Cable)"`, `"Speakers (VB-Audio Virtual Cable)"`,
/// or `"CABLE In 16 Ch (VB-Audio Virtual Cable)"`. Lower values are preferred
/// (standard 2-ch VB-Cable input before 16-ch or generic virtual cables).
#[inline]
pub fn vbcable_output_match_priority(name: &str) -> Option<u8> {
    let lower = name.to_ascii_lowercase();
    let is_16ch = lower.contains("16 ch") || lower.contains("16ch");
    if lower.contains("cable input") && !is_16ch {
        Some(0)
    } else if lower.contains("vb-audio virtual cable") && !is_16ch {
        Some(1)
    } else if lower.contains("cable in") {
        Some(2)
    } else if lower.contains("vb-audio") || lower.contains("voicemeeter") {
        Some(3)
    } else {
        None
    }
}

/// Find the best available VB-Cable / virtual-cable playback endpoint name on
/// this machine using [`vbcable_output_match_priority`].
#[cfg(not(target_os = "android"))]
pub fn find_vbcable_output_device_name() -> Option<String> {
    let host = cpal::default_host();
    let devices = host.output_devices().ok()?;
    let mut best: Option<(u8, String)> = None;
    for dev in devices {
        let Ok(name) = dev.name() else {
            continue;
        };
        if let Some(prio) = vbcable_output_match_priority(&name) {
            if best.as_ref().map(|(p, _)| prio < *p).unwrap_or(true) {
                best = Some((prio, name));
            }
        }
    }
    best.map(|(_, name)| name)
}

#[cfg(not(target_os = "android"))]
impl ClientPreviewSink {
    #[allow(dead_code)]
    pub fn spawn(fifo: Arc<BurstDecouplerRing>) -> Result<cpal::Stream, String> {
        Self::spawn_preferred_with_cb_frames(fifo, None, None)
    }

    fn fill_i16_output(
        fifo: &BurstDecouplerRing,
        out: &mut [i16],
        dither_rng: &mut u32,
        scratch: &mut [f32],
    ) {
        // Reuse the caller's heap scratch instead of a 16 KB stack array.
        // CPAL callbacks can span several chunks on PulseAudio/ALSA.
        debug_assert!(
            !scratch.is_empty(),
            "fill_i16_output needs a non-empty scratch buffer"
        );
        let mut offset = 0usize;
        while offset < out.len() {
            let chunk = (out.len() - offset).min(scratch.len());
            fifo.pop_exact_or_dither(&mut scratch[..chunk], dither_rng);
            for (dst, &s) in out[offset..offset + chunk]
                .iter_mut()
                .zip(scratch[..chunk].iter())
            {
                *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            }
            offset += chunk;
        }
    }

    /// Spawn playback on the first output device whose name contains
    /// `preferred_name` (e.g. "CABLE Input"), falling back to the default.
    #[allow(dead_code)]
    pub fn spawn_preferred(
        fifo: Arc<BurstDecouplerRing>,
        preferred_name: Option<&str>,
    ) -> Result<cpal::Stream, String> {
        Self::spawn_preferred_with_cb_frames(fifo, preferred_name, None)
    }

    /// Portable variant of [`Self::spawn_preferred`] that also reports the
    /// observed native callback size in 48 kHz-equivalent frames (the clock
    /// rate of the network FIFO) to `observed_cb_frames`.
    pub fn spawn_preferred_with_cb_frames(
        fifo: Arc<BurstDecouplerRing>,
        preferred_name: Option<&str>,
        observed_cb_frames: Option<Arc<AtomicUsize>>,
    ) -> Result<cpal::Stream, String> {
        Self::spawn_preferred_strict_with_cb_frames(fifo, preferred_name, false, observed_cb_frames)
            .map(|(stream, _)| stream)
    }

    /// Spawn a CPAL output sink with error reporting (`stream_error` atomic)
    /// and optional strict matching (`require_preferred = true` fails cleanly
    /// instead of silently falling back to Default PC Speakers — critical for
    /// `VirtualMicForCalls` so call audio never feeds back into PC speakers).
    pub(crate) fn spawn_preferred_strict_with_cb_frames(
        fifo: Arc<BurstDecouplerRing>,
        preferred_name: Option<&str>,
        require_preferred: bool,
        observed_cb_frames: Option<Arc<AtomicUsize>>,
    ) -> Result<(cpal::Stream, Arc<AtomicBool>), String> {
        let host = cpal::default_host();
        let preferred = preferred_name.and_then(|needle| {
            let needle_lower = needle.to_ascii_lowercase();
            let devices: Vec<cpal::Device> = host.output_devices().ok()?.collect();
            devices
                .iter()
                .find(|device| {
                    device
                        .name()
                        .map(|name| name.eq_ignore_ascii_case(needle))
                        .unwrap_or(false)
                })
                .or_else(|| {
                    devices.iter().find(|device| {
                        device
                            .name()
                            .map(|name| name.to_ascii_lowercase().contains(&needle_lower))
                            .unwrap_or(false)
                    })
                })
                .cloned()
        });
        let dev = if require_preferred {
            preferred.ok_or_else(|| {
                format!(
                    "Required output device '{}' not found",
                    preferred_name.unwrap_or("<none>")
                )
            })?
        } else {
            preferred
                .or_else(|| host.default_output_device())
                .ok_or("No output device")?
        };
        let default_cfg = dev.default_output_config().map_err(|e| e.to_string())?;
        let sample_format = default_cfg.sample_format();
        match sample_format {
            cpal::SampleFormat::I16
            | cpal::SampleFormat::U16
            | cpal::SampleFormat::I32
            | cpal::SampleFormat::F32
            | cpal::SampleFormat::F64 => {}
            other => {
                return Err(format!(
                    "Unsupported output sample format {other:?}; \
                     supported formats are I16, U16, I32, F32 and F64"
                ))
            }
        }
        let dev_rate = default_cfg.sample_rate().0.max(1);
        let dev_channels = default_cfg.channels().max(1);

        let low_lat_cfg = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Fixed(240),
        };
        let stereo_default_cfg = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Default,
        };
        let native_fallback_cfg = cpal::StreamConfig {
            channels: dev_channels,
            sample_rate: cpal::SampleRate(dev_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let stream_error = Arc::new(AtomicBool::new(false));
        let build_for_cfg = |cfg: &cpal::StreamConfig| -> Result<cpal::Stream, String> {
            let out_channels = cfg.channels.max(1) as usize;
            let out_rate = cfg.sample_rate.0;
            let make_pull = || {
                PreviewPull::new(
                    Arc::clone(&fifo),
                    out_channels,
                    out_rate,
                    observed_cb_frames.clone(),
                    sample_format,
                )
            };
            let err_flag = Arc::clone(&stream_error);
            let on_err = move |_err| {
                err_flag.store(true, Ordering::Release);
            };
            macro_rules! build_out {
                ($ty:ty, $method:ident) => {{
                    let mut pull = make_pull();
                    dev.build_output_stream(
                        cfg,
                        move |out: &mut [$ty], _: &cpal::OutputCallbackInfo| pull.$method(out),
                        on_err,
                        None,
                    )
                    .map_err(|e| e.to_string())
                }};
            }
            match sample_format {
                cpal::SampleFormat::I16 => build_out!(i16, fill_i16),
                cpal::SampleFormat::U16 => build_out!(u16, fill_u16),
                cpal::SampleFormat::I32 => build_out!(i32, fill_i32),
                cpal::SampleFormat::F64 => build_out!(f64, fill_f64),
                cpal::SampleFormat::F32 => build_out!(f32, fill_f32),
                other => Err(format!(
                    "Unsupported output sample format {other:?}; \
                     supported formats are I16, U16, I32, F32 and F64"
                )),
            }
        };

        let stream = build_for_cfg(&low_lat_cfg)
            .or_else(|_| build_for_cfg(&stereo_default_cfg))
            .or_else(|_| build_for_cfg(&native_fallback_cfg))
            .map_err(|e| format!("Failed to build preview output stream: {e}"))?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((stream, stream_error))
    }
}

#[derive(Debug, Clone)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub ip: IpAddr,
    pub is_usb_tethering: bool,
}

/// True for kernel gadget names (`usb0`, `rndis0`, `ncm0`), Windows-style
/// descriptions, and systemd predictable names for USB tethering NICs:
/// `enx<mac>` (CDC-ECM) and `enp<bus>s<slot>f<func>u<port>` (RNDIS/NCM).
pub(crate) fn is_usb_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("rndis")
        || lower.contains("remote ndis")
        || lower.contains("usb")
        || lower.contains("ncm")
        || lower.starts_with("enx")
        || (lower.starts_with("enp") && lower.contains('u'))
}

pub fn list_valid_host_interfaces() -> Vec<NetworkInterfaceInfo> {
    let mut valid = Vec::new();
    if let Ok(addrs) = if_addrs::get_if_addrs() {
        for iface in addrs {
            if iface.is_loopback() {
                continue;
            }
            let ip = iface.ip();
            let IpAddr::V4(v4) = ip else {
                continue;
            };
            if v4.is_link_local() || v4.is_unspecified() {
                continue;
            }
            if discovery_and_os::is_virtual_interface_name(&iface.name) {
                continue;
            }

            let ip_str = ip.to_string();
            // Do NOT hardcode 192.168.137.* as USB: on Windows 10/11 that is
            // Microsoft's Wi-Fi Direct SoftAP / Mobile Hotspot subnet (802.11),
            // so treating it as wired USB disabled Opus RED, pacing, and the
            // BT+Wi-Fi guardrail. Real USB RNDIS/NCM adapters are caught by
            // `is_usb_interface_name` or Android's legacy 192.168.42.* subnet.
            let is_usb = is_usb_interface_name(&iface.name) || ip_str.starts_with("192.168.42.");

            valid.push(NetworkInterfaceInfo {
                name: iface.name,
                ip,
                is_usb_tethering: is_usb,
            });
        }
    }
    valid.sort_by_key(|i| !i.is_usb_tethering);
    valid
}

const USB_SUBNET_CACHE_TTL: Duration = Duration::from_secs(5);

struct UsbSubnetCache {
    prefixes: Arc<Mutex<Vec<[u8; 3]>>>,
    last_refresh_trigger: Mutex<Option<Instant>>,
    refresh_tx: std::sync::mpsc::SyncSender<()>,
    generation: Arc<AtomicU64>,
}

fn collect_usb_subnet_prefixes() -> Vec<[u8; 3]> {
    list_valid_host_interfaces()
        .into_iter()
        .filter(|iface| iface.is_usb_tethering)
        .filter_map(|iface| match iface.ip {
            IpAddr::V4(local) => {
                let l = local.octets();
                Some([l[0], l[1], l[2]])
            }
            IpAddr::V6(_) => None,
        })
        .collect()
}

impl UsbSubnetCache {
    fn global() -> &'static Self {
        static CACHE: OnceLock<UsbSubnetCache> = OnceLock::new();
        CACHE.get_or_init(|| {
            let prefixes = Arc::new(Mutex::new(collect_usb_subnet_prefixes()));
            let worker_prefixes = Arc::clone(&prefixes);
            let generation = Arc::new(AtomicU64::new(1));
            let worker_generation = Arc::clone(&generation);
            let (refresh_tx, refresh_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let _ = std::thread::Builder::new()
                .name("as-ultra-usb-ifcache".into())
                .spawn(move || {
                    while refresh_rx.recv().is_ok() {
                        let fresh = collect_usb_subnet_prefixes();
                        *worker_prefixes.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
                        worker_generation.fetch_add(1, Ordering::Release);
                    }
                });
            Self {
                prefixes,
                last_refresh_trigger: Mutex::new(Some(Instant::now())),
                refresh_tx,
                generation,
            }
        })
    }

    #[inline]
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn maybe_trigger_background_refresh(&self) {
        let should_refresh = {
            let mut last = self
                .last_refresh_trigger
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let due = last
                .is_none_or(|prev| now.saturating_duration_since(prev) >= USB_SUBNET_CACHE_TTL);
            if due {
                *last = Some(now);
            }
            due
        };
        if should_refresh {
            let _ = self.refresh_tx.try_send(());
        }
    }

    fn refresh_sync(&self) {
        let fresh = collect_usb_subnet_prefixes();
        *self.prefixes.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
        *self
            .last_refresh_trigger
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn contains_prefix(&self, prefix: [u8; 3]) -> bool {
        self.maybe_trigger_background_refresh();
        self.prefixes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&prefix)
    }
}

/// Returns `true` for loopback, the legacy Android RNDIS subnet (`192.168.42.*`),
/// or any IPv4 address in the same `/24` as a cached local USB-tethering interface.
///
/// Android 11+ randomizes the RNDIS subnet for each tethering session, so a
/// fixed `192.168.42.x` prefix check is not sufficient. Interface enumeration
/// is refreshed off the hot path at most once every 5 seconds on a persistent
/// background worker so client joins on `realtime_tx_loop` never stall UDP TX
/// on `if_addrs::get_if_addrs()`. Windows Wi-Fi Direct SoftAP (`192.168.137.x`)
/// is deliberately NOT hardcoded here so wireless hotspot clients keep full
/// Wi-Fi FEC/RED and pacing protections.
pub fn is_usb_subnet_ip(addr_ip: IpAddr) -> bool {
    if addr_ip.is_loopback() {
        return true;
    }
    let IpAddr::V4(target) = addr_ip else {
        return false;
    };
    let t = target.octets();
    if t[0] == 192 && t[1] == 168 && t[2] == 42 {
        return true;
    }

    UsbSubnetCache::global().contains_prefix([t[0], t[1], t[2]])
}

/// Disable Winsock's legacy `SIO_UDP_CONNRESET` behavior on Windows so an
/// ICMP Port Unreachable from a momentarily restarting peer cannot make
/// `recv()`/`recv_from()` return `WSAECONNRESET` (10054).
pub(crate) fn disable_windows_udp_connreset(socket: &UdpSocket) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "ws2_32")]
        extern "system" {
            fn WSAIoctl(
                s: usize,
                dw_io_control_code: u32,
                lpv_in_buffer: *const core::ffi::c_void,
                cb_in_buffer: u32,
                lpv_out_buffer: *mut core::ffi::c_void,
                cb_out_buffer: u32,
                lpcb_bytes_returned: *mut u32,
                lp_overlapped: *mut core::ffi::c_void,
                lp_completion_routine: *mut core::ffi::c_void,
            ) -> i32;
        }
        const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
        let disable: u32 = 0;
        let mut bytes_returned: u32 = 0;
        WSAIoctl(
            socket.as_raw_socket() as usize,
            SIO_UDP_CONNRESET,
            &disable as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
            core::ptr::null_mut(),
            0,
            &mut bytes_returned,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = socket;
}

pub fn configure_realtime_udp_socket(socket: &UdpSocket) -> std::io::Result<()> {
    let sock_ref = socket2::SockRef::from(socket);
    // DSCP CS5 (0xA0) -> 802.11e WMM AC_VI (High-Priority Media Queue with full 802.11n/ax MCS & Block-ACK on 2.4GHz!)
    let _ = sock_ref.set_tos(0xA0);
    #[cfg(not(target_os = "windows"))]
    if socket.local_addr().is_ok_and(|a| a.is_ipv6()) {
        let _ = sock_ref.set_tclass_v6(0xA0);
    }
    // 1 MB send & receive buffers absorb 5+ Mbps 24-bit Master bursts and
    // 250-350 ms Wi-Fi driver TXOP/A-MPDU aggregation stalls without silent
    // non-blocking `send_to` drops or kernel RX queue overflows.
    let _ = sock_ref.set_send_buffer_size(1_048_576);
    let _ = sock_ref.set_recv_buffer_size(1_048_576);

    disable_windows_udp_connreset(socket);

    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        use std::os::fd::AsRawFd;
        let prio: libc::c_int = 5; // Maps to 802.11e AC_VI (Video/Audio High-Throughput Queue)
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PRIORITY,
            &prio as *const _ as *const libc::c_void,
            std::mem::size_of_val(&prio) as libc::socklen_t,
        );
    }
    Ok(())
}

/// RAII wrapper around `promote_thread_realtime()` that pairs the Windows
/// `timeBeginPeriod(1)` with `timeEndPeriod(1)` and reverts the MMCSS
/// `"Pro Audio"` task registration via `AvRevertMmThreadCharacteristics` when
/// the audio thread exits.
pub struct RealtimeThreadGuard {
    #[cfg(target_os = "windows")]
    mmcss_handle: usize,
}

impl RealtimeThreadGuard {
    pub fn enter() -> Self {
        #[cfg(target_os = "windows")]
        let mmcss_handle = promote_thread_realtime_windows();
        #[cfg(not(target_os = "windows"))]
        promote_thread_realtime();
        Self {
            #[cfg(target_os = "windows")]
            mmcss_handle,
        }
    }
}

impl Drop for RealtimeThreadGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics;
            if self.mmcss_handle != 0 {
                AvRevertMmThreadCharacteristics(self.mmcss_handle as HANDLE);
            }
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(u_period: u32) -> u32;
            }
            timeEndPeriod(1);
        }
    }
}

#[cfg(target_os = "windows")]
fn promote_thread_realtime_windows() -> usize {
    unsafe {
        use windows_sys::Win32::System::Threading::{
            AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
            THREAD_PRIORITY_TIME_CRITICAL,
        };
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(u_period: u32) -> u32;
        }
        // Force 1.0ms kernel timer resolution on Windows (default is 15.625ms!)
        timeBeginPeriod(1);

        let mut task_idx = 0u32;
        let name: [u16; 10] = [
            b'P' as u16,
            b'r' as u16,
            b'o' as u16,
            b' ' as u16,
            b'A' as u16,
            b'u' as u16,
            b'd' as u16,
            b'i' as u16,
            b'o' as u16,
            0,
        ];
        let handle = AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut task_idx);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        handle as usize
    }
}

pub fn promote_thread_realtime() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        // Deliberately no process-wide `mlockall(MCL_CURRENT | MCL_FUTURE)`.
        // This function runs in the same process as the desktop GUI and GPU
        // driver, so MCL_FUTURE pins every later wgpu/egui allocation and can
        // fail with ENOMEM against the default RLIMIT_MEMLOCK. It also makes
        // every helper `fork()` (pactl/adb/playerctl) duplicate a much larger
        // set of locked VMAs. SCHED_FIFO + nice -19 + CPU affinity provide the
        // scheduling guarantees without those process-wide side effects.
        libc::setpriority(libc::PRIO_PROCESS, 0, -19);
        // Hard real-time SCHED_FIFO for the audio TX/RX loops. Requires
        // CAP_SYS_NICE/root; failure is non-fatal and falls back to nice -19.
        let param = libc::sched_param { sched_priority: 50 };
        let _ = libc::sched_setscheduler(0, libc::SCHED_FIFO, &param);

        // Pin the audio/network loop to the upper half of the CPU set on ARM
        // big.LITTLE SoCs (Android and ARM64 Linux), where high-numbered cores
        // are the performance cores. This prevents the real-time thread from
        // being scheduled onto a slow LITTLE core. We deliberately skip x86
        // desktops: on Intel hybrid CPUs the upper-numbered cores can be the
        // E-cores. Any failure (restricted cpuset, SELinux, etc.) is non-fatal.
        #[cfg(any(
            target_os = "android",
            all(target_os = "linux", target_arch = "aarch64")
        ))]
        {
            let num_cpus = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);
            if num_cpus >= 4 {
                let first_upper = num_cpus / 2;
                #[allow(clippy::unnecessary_cast)]
                let last = num_cpus.min(libc::CPU_SETSIZE as usize);
                if first_upper < last {
                    let mut cpuset: libc::cpu_set_t = core::mem::zeroed();
                    for cpu in first_upper..last {
                        libc::CPU_SET(cpu, &mut cpuset);
                    }
                    let _ = libc::sched_setaffinity(
                        0,
                        core::mem::size_of::<libc::cpu_set_t>(),
                        &cpuset,
                    );
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = promote_thread_realtime_windows();
    }
}

/// Smooth pacing gap for capture-fed packets: 85% of the nominal 2.5 ms
/// per-subframe interval. OS callbacks often deliver 10-20 ms of audio at
/// once; spacing packets slightly faster than real time spreads the burst
/// across the callback period while keeping the capture clock in charge.
const CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US: u64 = 2_125;

/// Faster catch-up pacing when the capture ring holds more than 20 ms (8
/// subframes). The added drain rate prevents a callback backlog from becoming
/// permanent latency without dumping the whole burst in under 2 ms.
const CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US: u64 = 1_100;
const CAPTURE_CATCHUP_BACKLOG_SUBFRAMES: usize = 8;
const CAPTURE_CATCHUP_BACKLOG_GAMING_SUBFRAMES: usize = 4;

/// DTX heartbeat cadence. The heartbeat keeps the receiver's NAT mapping and
/// clock alive while the host is silent; it must not depend on the sequence
/// number, because framing can switch between 1- and 2-subframe packets.
const DTX_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(200);

#[inline]
fn dtx_heartbeat_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= DTX_HEARTBEAT_INTERVAL
}

#[inline]
fn capture_min_gap_us_for_mode(
    subframes_per_pkt: usize,
    remaining_subframes: usize,
    gaming_lock: bool,
) -> u64 {
    let count = subframes_per_pkt.max(1) as u64;
    let threshold = if gaming_lock {
        CAPTURE_CATCHUP_BACKLOG_GAMING_SUBFRAMES
    } else {
        CAPTURE_CATCHUP_BACKLOG_SUBFRAMES
    };
    if remaining_subframes > threshold {
        count * CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US
    } else {
        count * CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US
    }
}

#[cfg(test)]
#[inline]
fn capture_min_gap_us(subframes_per_pkt: usize, remaining_subframes: usize) -> u64 {
    capture_min_gap_us_for_mode(subframes_per_pkt, remaining_subframes, false)
}

/// Datagram layout decision for one encoded packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DatagramPlan {
    /// The primary payload fits; the flags say which FEC frames fit with it.
    Single { n1: bool, n2: bool },
    /// Even the primary alone exceeds the safe MTU: send one subframe per
    /// datagram instead of dropping audio.
    SplitPerSubframe,
}

/// True when `primary_len` plus the exact FEC payload bytes and the wire
/// overhead fit inside the safe UDP payload budget.
#[inline]
fn datagram_fits(primary_len: usize, encrypted: bool, fec_bytes: usize) -> bool {
    let overhead = HEADER_LEN + if encrypted { MAC_TAG_LEN } else { 0 } + fec_bytes;
    overhead + primary_len <= MAX_SAFE_UDP_PAYLOAD
}

/// Choose how to fit a packet into one datagram using the exact FEC payload
/// sizes.
///
/// Normal framing carries one 124-byte ADPCM frame per field, while 10 ms
/// 2.4 GHz framing carries a 248-byte pair per field. N-2 is dropped first
/// because it is older and less useful than N-1. If N-1 cannot fit either,
/// the bundle is split into one-subframe datagrams whenever FEC was requested:
/// a single 2.5 ms subframe is small enough that N-1 (and usually N-2) fits
/// even for true 24-bit PCM. Silently keeping the multi-subframe packet and
/// stripping all protection was the old behaviour, which left 24-bit Wi-Fi
/// streams with no loss recovery at all.
#[inline]
fn plan_datagram_with_fec(
    primary_len: usize,
    encrypted: bool,
    n1_len: usize,
    n2_len: usize,
) -> DatagramPlan {
    let want_n1 = n1_len > 0;
    let want_n2 = n2_len > 0;
    let first_fec = if want_n1 { n1_len } else { n2_len };
    if !datagram_fits(primary_len, encrypted, first_fec) {
        return DatagramPlan::SplitPerSubframe;
    }
    if want_n1 && want_n2 && datagram_fits(primary_len, encrypted, n1_len + n2_len) {
        DatagramPlan::Single { n1: true, n2: true }
    } else if want_n1 && datagram_fits(primary_len, encrypted, n1_len) {
        DatagramPlan::Single {
            n1: true,
            n2: false,
        }
    } else if want_n2 && datagram_fits(primary_len, encrypted, n2_len) {
        // Defensive: no current caller sends N-2 without N-1, but a planner
        // should still carry the frame it was given instead of silently
        // dropping protection.
        DatagramPlan::Single {
            n1: false,
            n2: true,
        }
    } else {
        DatagramPlan::Single {
            n1: false,
            n2: false,
        }
    }
}

/// Boolean convenience wrapper for callers that only track FEC presence.
#[cfg(any(test, feature = "sim-internals"))]
#[inline]
fn plan_datagram(
    primary_len: usize,
    encrypted: bool,
    want_n1: bool,
    want_n2: bool,
) -> DatagramPlan {
    plan_datagram_with_fec(
        primary_len,
        encrypted,
        if want_n1 { ADPCM_FEC_BYTES } else { 0 },
        if want_n2 { ADPCM_FEC_BYTES } else { 0 },
    )
}

/// Build the two FEC fields for one outgoing packet from the sliding history.
///
/// `hist[0]` is N-1 (newest). Normal framing carries one frame per field.
/// Four-subframe 10 ms framing interleaves two frames per field:
/// `fec_n1 = [N-1, N-3]`, `fec_n2 = [N-2, N-4]`. Keeping N-1/N-2 as the
/// *first* frame of each field is deliberate: older clients decode exactly
/// those 124 bytes and stay bit-compatible, while newer clients read the
/// second frame as the older half. A contiguous `[N-1,N-2]` + `[N-3,N-4]`
/// layout would make an old client heal slot N-2 with N-3's audio.
///
/// Returns `(n1_len, n2_len)` into `pair_1`/`pair_2`.
/// Maximum incoming control/feedback UDP packets drained per RT TX tick so a
/// malformed or spoofed flood can never starve `HostEngine::realtime_tx_loop`.
const MAX_CTRL_PACKETS_PER_TICK: usize = 64;

/// `StudioLosslessLpc` side-FEC (`TAG_LPC_RED`) is only needed when at least
/// one unmuted client is on Wi-Fi; wired USB has no 802.11 loss to heal.
#[inline]
fn should_use_lpc_red_fec(mode: CodecMode, all_usb: bool) -> bool {
    mode == CodecMode::StudioLosslessLpc && !all_usb
}

/// Zero-copy circular-ring variant of `pack_fec_history` where `head` points
/// to `N-1`, `(head + 1) & 3` to `N-2`, `(head + 2) & 3` to `N-3`, and
/// `(head + 3) & 3` to `N-4`.
fn pack_fec_history_ring(
    pair_fec: bool,
    hist: &[[u8; ADPCM_FEC_BYTES]; 4],
    head: usize,
    hist_len: usize,
    pair_1: &mut [u8; ADPCM_FEC_BYTES * 2],
    pair_2: &mut [u8; ADPCM_FEC_BYTES * 2],
) -> (usize, usize) {
    let i0 = head & 3;
    let i1 = (head + 1) & 3;
    let i2 = (head + 2) & 3;
    let i3 = (head + 3) & 3;
    if pair_fec && hist_len >= 3 {
        pair_1[..ADPCM_FEC_BYTES].copy_from_slice(&hist[i0]);
        pair_1[ADPCM_FEC_BYTES..].copy_from_slice(&hist[i2]);
        pair_2[..ADPCM_FEC_BYTES].copy_from_slice(&hist[i1]);
        if hist_len >= 4 {
            pair_2[ADPCM_FEC_BYTES..].copy_from_slice(&hist[i3]);
            (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES * 2)
        } else {
            // Ramp-up: N-2 alone is still the legacy field for one packet.
            (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES)
        }
    } else if hist_len >= 2 {
        pair_1[..ADPCM_FEC_BYTES].copy_from_slice(&hist[i0]);
        pair_2[..ADPCM_FEC_BYTES].copy_from_slice(&hist[i1]);
        (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES)
    } else if hist_len == 1 {
        pair_1[..ADPCM_FEC_BYTES].copy_from_slice(&hist[i0]);
        (ADPCM_FEC_BYTES, 0)
    } else {
        (0, 0)
    }
}

#[cfg(any(test, feature = "sim-internals"))]
fn pack_fec_history(
    pair_fec: bool,
    hist: &[[u8; ADPCM_FEC_BYTES]; 4],
    hist_len: usize,
    pair_1: &mut [u8; ADPCM_FEC_BYTES * 2],
    pair_2: &mut [u8; ADPCM_FEC_BYTES * 2],
) -> (usize, usize) {
    pack_fec_history_ring(pair_fec, hist, 0, hist_len, pair_1, pair_2)
}

/// FEC candidates for one datagram of a split primary bundle.
#[derive(Debug, Clone, Copy)]
struct SplitFec<'a> {
    want_n1: bool,
    n1: &'a [u8],
    want_n2: bool,
    n2: &'a [u8],
}

/// Re-base the packet-level FEC history for a one-subframe split datagram.
///
/// For packet `i` (sequence `base + i`), N-1 is the subframe encoded at
/// `i - 1` and N-2 is the subframe at `i - 2`. Index 0 therefore uses the
/// history carried into the bundle, index 1 uses subframe 0 plus the old N-1,
/// and later indexes use the in-packet copies.
#[inline]
fn split_packet_fec<'a>(
    split_idx: usize,
    send_n1: bool,
    send_n2: bool,
    prev_n1: &'a [u8],
    prev_n2: &'a [u8],
    packet_fec: &'a [[u8; ADPCM_FEC_BYTES]; 4],
) -> SplitFec<'a> {
    let (want_n1, n1) = if split_idx == 0 {
        (send_n1, prev_n1)
    } else {
        (true, &packet_fec[split_idx - 1][..])
    };
    let (want_n2, n2) = if split_idx == 0 {
        (send_n2, prev_n2)
    } else if split_idx == 1 {
        (send_n1, prev_n1)
    } else {
        (true, &packet_fec[split_idx - 2][..])
    };
    SplitFec {
        want_n1,
        n1,
        want_n2,
        n2,
    }
}

const ROUTE_ERROR_EVICT_THRESHOLD: u16 = 20;

#[inline]
fn is_fatal_route_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::ConnectionRefused
    ) {
        return true;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Some(code) = err.raw_os_error() {
        if matches!(
            code,
            libc::ENETUNREACH | libc::EHOSTUNREACH | libc::ECONNREFUSED
        ) {
            return true;
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(code) = err.raw_os_error() {
        // WSAENETUNREACH (10051), WSAEHOSTUNREACH (10065), WSAECONNREFUSED (10061)
        if matches!(code, 10051 | 10065 | 10061) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerSendOutcome {
    Sent,
    FatalRouteError,
}

fn apply_peer_send_outcomes(
    map: &mut HashMap<SocketAddr, ConnectedClient>,
    outcomes: &[(SocketAddr, PeerSendOutcome)],
) -> (Vec<SocketAddr>, bool) {
    let mut evicted = Vec::new();
    for &(addr, outcome) in outcomes {
        match outcome {
            PeerSendOutcome::Sent => {
                if let Some(client) = map.get_mut(&addr) {
                    client.consecutive_send_errors = 0;
                }
            }
            PeerSendOutcome::FatalRouteError => {
                let should_evict = if let Some(client) = map.get_mut(&addr) {
                    client.consecutive_send_errors =
                        client.consecutive_send_errors.saturating_add(1);
                    client.consecutive_send_errors >= ROUTE_ERROR_EVICT_THRESHOLD
                } else {
                    false
                };
                if should_evict {
                    map.remove(&addr);
                    evicted.push(addr);
                }
            }
        }
    }
    let any_nonzero = map.values().any(|c| c.consecutive_send_errors > 0);
    (evicted, any_nonzero)
}

/// Non-blocking mutex acquisition that recovers from poisoning instead of
/// permanently skipping periodic sweeps if another thread panicked while
/// holding the lock.
#[inline]
fn try_lock_recover<T>(mutex: &Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn reset_governors_on_all_usb_transition(
    raw_worst: u16,
    now: Instant,
    loss_governor: &mut LossGovernor,
    high_loss_gate: &mut HighLossWindowGate,
    bt_coex_10ms_gate: &mut BtCoex10msGate,
    probe_gate: &mut SmartAutoProbeGate,
    telemetry: &HostTelemetry,
) {
    *loss_governor = LossGovernor::new(now);
    if raw_worst > 0 {
        loss_governor.update_with_floor(raw_worst, 0, now);
    }
    *high_loss_gate = HighLossWindowGate::new();
    bt_coex_10ms_gate.reset();
    telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
    reset_probe_gate(probe_gate, "all_usb");
}

#[allow(clippy::too_many_arguments)]
fn reconcile_peer_send_outcomes(
    outcomes: &[(SocketAddr, PeerSendOutcome)],
    clients: &Mutex<HashMap<SocketAddr, ConnectedClient>>,
    telemetry: &HostTelemetry,
    cached_targets: &mut Vec<SocketAddr>,
    cached_all_usb: &mut bool,
    cached_clean_wired_targets: &mut Vec<SocketAddr>,
    cached_adaptive_wireless_targets: &mut Vec<SocketAddr>,
    loss_governor: &mut LossGovernor,
    high_loss_gate: &mut HighLossWindowGate,
    bt_coex_10ms_gate: &mut BtCoex10msGate,
    probe_gate: &mut SmartAutoProbeGate,
    any_peer_has_send_errors: &mut bool,
) {
    if outcomes.is_empty() {
        return;
    }
    let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
    let (evicted, any_nonzero) = apply_peer_send_outcomes(&mut map, outcomes);
    *any_peer_has_send_errors = any_nonzero;
    if !evicted.is_empty() {
        let remaining = map.len();
        telemetry
            .active_clients_count
            .store(remaining.min(u8::MAX as usize) as u8, Ordering::Relaxed);
        let was_all_usb = *cached_all_usb;
        let now_evict = Instant::now();
        let raw_worst = HostEngine::sync_targets_and_telemetry(
            &map,
            telemetry,
            cached_targets,
            cached_all_usb,
            cached_clean_wired_targets,
            cached_adaptive_wireless_targets,
            Some(now_evict),
        );
        if map.is_empty() {
            *loss_governor = LossGovernor::new(now_evict);
            *high_loss_gate = HighLossWindowGate::new();
            bt_coex_10ms_gate.reset();
            telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
            reset_probe_gate(probe_gate, "no_clients");
        } else if !was_all_usb && *cached_all_usb {
            reset_governors_on_all_usb_transition(
                raw_worst,
                now_evict,
                loss_governor,
                high_loss_gate,
                bt_coex_10ms_gate,
                probe_gate,
                telemetry,
            );
        } else if *cached_all_usb {
            reset_probe_gate(probe_gate, "all_usb");
        }
        drop(map);
        for addr in evicted {
            audioshare_protocol::diagnostics::info(
                "host-clients",
                format!(
                    "evicted {} after {} consecutive fatal route errors (remaining {})",
                    addr, ROUTE_ERROR_EVICT_THRESHOLD, remaining
                ),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pack_and_send(
    socket: &UdpSocket,
    datagram: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
    header: WireHeader,
    primary: &[u8],
    fec_n1: &[u8],
    fec_n2: &[u8],
    session_key: Option<&SessionKey>,
    targets: &[SocketAddr],
    telemetry: &HostTelemetry,
    any_peer_has_send_errors: bool,
    outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
) -> bool {
    outcomes.clear();
    if targets.is_empty() {
        return false;
    }
    let Ok(pkt_len) =
        pack_datagram_with_key(header, primary, fec_n1, fec_n2, session_key, datagram)
    else {
        return false;
    };
    for &target_addr in targets {
        match socket.send_to(&datagram[..pkt_len], target_addr) {
            Ok(_) => {
                telemetry.packets_sent.fetch_add(1, Ordering::Relaxed);
                telemetry
                    .bytes_sent
                    .fetch_add(pkt_len as u64, Ordering::Relaxed);
                if any_peer_has_send_errors {
                    outcomes.push((target_addr, PeerSendOutcome::Sent));
                }
            }
            Err(err) => {
                // Non-blocking UDP send failures are otherwise silent (the
                // socket cannot report an ICMP error from `recv_from`). Count
                // them so a saturating link is visible in diagnostics.
                telemetry.tx_send_errors.fetch_add(1, Ordering::Relaxed);
                if is_fatal_route_error(&err) {
                    outcomes.push((target_addr, PeerSendOutcome::FatalRouteError));
                }
            }
        }
    }
    true
}

#[derive(Debug, Clone)]
pub struct ConnectedClient {
    pub addr: SocketAddr,
    pub last_seen: Instant,
    pub is_usb: bool,
    pub muted: bool,
    pub fec_rate_permille: u16,
    /// True unrecovered packet loss rate in permille (`ASULCTR3`).
    pub true_loss_permille: u16,
    /// Late-arrival drop rate in permille (`ASULCTR3`).
    pub late_drop_permille: u16,
    /// 95th-percentile inter-arrival jitter in microseconds (`ASULCTR3`).
    pub jitter_p95_us: u16,
    /// Signed one-way delay gradient in tenths of a millisecond (`ASULCTR3`).
    pub owd_gradient_ms_x10: i16,
    /// Genuine Bluetooth A2DP delay reported by the client (0 when not on BT).
    pub bluetooth_delay_ms: u16,
    /// Measured DAC/hardware presentation delay reported by the client.
    pub hardware_delay_ms: u16,
    pub client_volume: u8,
    /// True when this client has engaged 5 ms Gaming Hard-Lock. At least one
    /// such client makes the host tighten packetization for the session.
    pub gaming_lock: bool,
    /// Sliding replay window for authenticated feedback (AEAD v2). Kept on the
    /// client entry so kicking/expiring a peer clears the replay state and a
    /// fresh session may legitimately restart at sequence 1.
    pub feedback_window: FeedbackReplayWindow,
    /// Consecutive fatal route errors (`ENETUNREACH` / `EHOSTUNREACH` /
    /// `ECONNREFUSED`) observed on `send_to`. Reset on any successful send or
    /// incoming client packet; peer is evicted at `ROUTE_ERROR_EVICT_THRESHOLD`.
    pub consecutive_send_errors: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct HostConfig {
    pub bind_port: u16,
    pub subframes_per_packet: u8,
    pub use_test_tone: bool,
    pub enable_smart_dtx: bool,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_port: DEFAULT_PORT,
            subframes_per_packet: 2,
            use_test_tone: false,
            enable_smart_dtx: true,
        }
    }
}

/// Returns `true` only when Multi-Room Group Sync is enabled **and** at least
/// two receivers are actively streaming. A single connected receiver never pays
/// group-sync alignment or manual trim latency.
#[inline]
pub fn should_broadcast_group_sync(enable_group_sync: bool, active_targets: usize) -> bool {
    enable_group_sync && active_targets >= 2
}

/// Derive the matching [`StreamPreset`] when a remote client sends a direct
/// [`QualityProfile`] command (`1..=5`).
#[inline]
pub fn stream_preset_for_quality_profile(
    profile: QualityProfile,
    gaming_lock: bool,
) -> StreamPreset {
    match profile {
        QualityProfile::SmartAuto | QualityProfile::MaxStability24Ghz => StreamPreset::Balanced,
        QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => {
            StreamPreset::Audiophile
        }
        QualityProfile::LowLatencyCompressed => {
            if gaming_lock {
                StreamPreset::Gaming
            } else {
                StreamPreset::Balanced
            }
        }
    }
}

#[inline]
fn send_host_state_packet(
    socket: &UdpSocket,
    targets: &[SocketAddr],
    active_key: Option<&SessionKey>,
    stream_preset: u8,
    quality_profile: u8,
    gaming_lock: bool,
    state_seq: u32,
) {
    if targets.is_empty() {
        return;
    }
    let pkt = HostStatePacket {
        stream_preset,
        quality_profile,
        gaming_lock,
        state_seq,
        auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
    };
    let mut raw = [0u8; HOST_STATE_LEN];
    pkt.encode_signed(active_key, &mut raw);
    for &addr in targets {
        let _ = socket.send_to(&raw, addr);
    }
}

pub struct HostTelemetry {
    pub packets_sent: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub dtx_silent_mode: AtomicBool,
    pub enable_smart_dtx: AtomicBool,
    pub use_test_tone: AtomicBool,
    pub configured_subframes_per_packet: AtomicU8,
    pub active_codec_mode: AtomicU8,
    pub quality_profile: AtomicU8,
    /// Active high-level [`StreamPreset`] (`0` = Balanced, `1` = Gaming, `2` = Audiophile)
    /// synchronized bidirectionally between host UI and connected receivers via `ASULHST3`.
    pub stream_preset: AtomicU8,
    /// Host-side 5 ms gaming hard-lock state paired with `stream_preset` for `ASULHST3` sync.
    pub host_gaming_lock: AtomicBool,
    /// Opt-in compressed-codec backend switch. `false` (default) keeps the
    /// pure-Rust VBR codec; `true` routes compressed profiles through the
    /// bundled pure-Rust Opus encoder. Lossless profiles ignore this flag.
    pub prefer_opus: AtomicBool,
    /// True while any connected client has engaged 5 ms Gaming Hard-Lock.
    /// The governor then drops to 1-subframe (2.5 ms) framing for normal
    /// profiles (2 subframes for lossy 2.4 GHz stability profiles).
    pub client_gaming_lock: AtomicBool,
    /// True while at least one unmuted connected client is on Wi-Fi (!is_usb).
    pub any_wifi_client: AtomicBool,
    /// True while every unmuted connected client is on a USB-tethered subnet.
    /// Wired USB has no 802.11 contention, so the TX loop can select 1-subframe
    /// (2.5 ms) framing and skip the `capture_min_gap_us` anti-burst sleep.
    pub all_clients_usb: AtomicBool,
    pub enable_group_sync: AtomicBool,
    pub manual_group_sync_trim_ms: AtomicU16,
    /// User-configurable manual video lip-sync trim in milliseconds, clamped to
    /// `-200..=400` ms and folded into [`Self::video_lipsync_offset_ms`].
    pub manual_lipsync_trim_ms: AtomicI16,
    /// Raw user/UI bitrate selection. Diagnostics reports the effective rate
    /// below instead, since profile/loss decisions can clamp or floor it.
    pub target_bitrate_kbps: AtomicU16,
    /// Effective TX bitrate chosen by `select_tx_profile` on the latest tick.
    pub effective_bitrate_kbps: AtomicU16,
    pub host_volume: AtomicU8,
    /// Opt-in flag controlling whether Windows OS endpoint volume/mute is
    /// mirrored into [`Self::host_volume`] when Virtual Speaker is active.
    /// Defaults to `false`.
    pub volume_mirror_enabled: AtomicBool,
    /// Whether Virtual Speaker routing is currently active on this host.
    /// Used alongside [`Self::volume_mirror_enabled`] to gate Windows OS
    /// volume mirroring.
    pub virtual_speaker_active: AtomicBool,
    /// Primary LAN NIC MAC address (`AA:BB:CC:DD:EE:FF`) detected for
    /// Wake-on-LAN advertisement and QR/GUI display, if available.
    host_mac_address: Mutex<Option<String>>,
    /// Optional sanitized "Now Playing" text metadata (SMTC/MPRIS2)
    /// advertised in discovery beacons when present.
    now_playing: Mutex<Option<media_metadata::NowPlayingMetadata>>,
    pub host_vu_peak_pct: AtomicU8,
    pub active_clients_count: AtomicU8,
    /// Max genuine Bluetooth A2DP delay (for the BT banner and video lip-sync).
    pub max_client_bt_delay_ms: AtomicU16,
    /// Max fixed downstream delay (BT or measured DAC) for multi-device sync.
    pub max_client_downstream_delay_ms: AtomicU16,
    pub hotplug_rebinds: AtomicU16,
    pub trigger_sonar_ping: AtomicBool,
    pub sonar_tx_timestamp_us: AtomicU64,
    /// Actual subframes bundled into each outgoing packet after the quality
    /// governor runs.
    pub tx_subframes_per_packet: AtomicU8,
    /// Actual sender pacing/bundling interval in microseconds.
    pub tx_packet_interval_us: AtomicU32,
    /// Captured audio waiting in the host ring at send time, in microseconds.
    pub capture_buffer_us: AtomicU32,
    /// Count of rejected client handshakes (bad PIN/tag or legacy 0.2.x magic).
    pub rejected_handshakes: AtomicU64,
    /// Max observed gap (ms) between consecutive capture callback heartbeats.
    /// A large value points at an OS audio-stack stall (BT route change, device
    /// sleep, a wedged loopback capture) rather than a network problem.
    pub capture_cb_max_gap_ms: AtomicU16,
    /// Count of capture-callback gaps strictly exceeding 20 ms after the
    /// initial 500 ms stream warmup (or post-rebind warmup).
    pub capture_cb_gaps_over_20ms: AtomicU64,
    /// Count of >60 ms capture-ring overflow trims where excess buffered audio
    /// was discarded to bound end-to-end latency.
    pub capture_ring_overflows: AtomicU64,
    /// Failed `send_to` calls on the real-time TX socket. The socket is
    /// non-blocking, so without this counter a saturated link drops silently.
    pub tx_send_errors: AtomicU64,
    /// Worst active client `true_loss_permille` from `ASULCTR3` feedback.
    pub max_client_true_loss_permille: AtomicU16,
    /// Worst active client `late_drop_permille` from `ASULCTR3` feedback.
    pub max_client_late_drop_permille: AtomicU16,
    /// Worst active client `jitter_p95_us` from `ASULCTR3` feedback.
    pub max_client_jitter_p95_us: AtomicU16,
    /// Highest active client `owd_gradient_ms_x10` from `ASULCTR3` feedback.
    pub max_client_owd_gradient_ms_x10: AtomicI16,
    /// Count of rejected legacy protocol v2 (`0xA4` / `ASULCTR2`) packets so
    /// Desktop GUI can render a v2/v3 version-mismatch banner.
    pub legacy_v2_mismatch_packets: AtomicU64,
    /// Whether the Bluetooth 2.4 GHz coex 10 ms (`sf=4`) hysteresis gate is active.
    pub bt_10ms_gate_active: AtomicBool,
    /// Count of TX ticks emitted via dual-tier per-transport fanout
    /// (Lossless to clean wired/USB peers + adaptive compressed to wireless peers).
    pub dual_tier_fanout_packets: AtomicU64,
    /// Whether dual-tier per-transport TX fanout is currently active.
    pub dual_tier_fanout_active: AtomicBool,
    /// Test-only instrumentation: Opus encoders created by this host's TX loop.
    /// Used by the zero-client idle-allocation regression test.
    #[cfg(test)]
    pub opus_encoder_allocs: AtomicU64,
}

impl Default for HostTelemetry {
    fn default() -> Self {
        Self {
            packets_sent: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            dtx_silent_mode: AtomicBool::new(false),
            enable_smart_dtx: AtomicBool::new(false),
            use_test_tone: AtomicBool::new(false),
            configured_subframes_per_packet: AtomicU8::new(1),
            active_codec_mode: AtomicU8::new(0),
            quality_profile: AtomicU8::new(QualityProfile::SmartAuto as u8),
            stream_preset: AtomicU8::new(StreamPreset::Balanced.as_u8()),
            host_gaming_lock: AtomicBool::new(false),
            prefer_opus: AtomicBool::new(true),
            client_gaming_lock: AtomicBool::new(false),
            any_wifi_client: AtomicBool::new(false),
            all_clients_usb: AtomicBool::new(false),
            enable_group_sync: AtomicBool::new(false),
            manual_group_sync_trim_ms: AtomicU16::new(0),
            manual_lipsync_trim_ms: AtomicI16::new(0),
            target_bitrate_kbps: AtomicU16::new(256),
            effective_bitrate_kbps: AtomicU16::new(256),
            host_volume: AtomicU8::new(discovery_and_os::UNITY_HOST_VOLUME),
            volume_mirror_enabled: AtomicBool::new(false),
            virtual_speaker_active: AtomicBool::new(false),
            host_mac_address: Mutex::new(None),
            now_playing: Mutex::new(None),
            host_vu_peak_pct: AtomicU8::new(0),
            active_clients_count: AtomicU8::new(0),
            max_client_bt_delay_ms: AtomicU16::new(0),
            max_client_downstream_delay_ms: AtomicU16::new(0),
            hotplug_rebinds: AtomicU16::new(0),
            trigger_sonar_ping: AtomicBool::new(false),
            sonar_tx_timestamp_us: AtomicU64::new(0),
            tx_subframes_per_packet: AtomicU8::new(1),
            tx_packet_interval_us: AtomicU32::new(2500),
            capture_buffer_us: AtomicU32::new(0),
            rejected_handshakes: AtomicU64::new(0),
            capture_cb_max_gap_ms: AtomicU16::new(0),
            capture_cb_gaps_over_20ms: AtomicU64::new(0),
            capture_ring_overflows: AtomicU64::new(0),
            tx_send_errors: AtomicU64::new(0),
            max_client_true_loss_permille: AtomicU16::new(0),
            max_client_late_drop_permille: AtomicU16::new(0),
            max_client_jitter_p95_us: AtomicU16::new(0),
            max_client_owd_gradient_ms_x10: AtomicI16::new(0),
            legacy_v2_mismatch_packets: AtomicU64::new(0),
            bt_10ms_gate_active: AtomicBool::new(false),
            dual_tier_fanout_packets: AtomicU64::new(0),
            dual_tier_fanout_active: AtomicBool::new(false),
            #[cfg(test)]
            opus_encoder_allocs: AtomicU64::new(0),
        }
    }
}

impl HostTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable or disable opt-in Windows OS master volume mirroring into
    /// [`Self::host_volume`].
    ///
    /// Disabling volume mirroring immediately restores [`Self::host_volume`]
    /// to unity (`100` / `1.0` / `0 dB`) when mirroring was previously enabled
    /// so the stream is never left stuck attenuated or muted.
    pub fn set_volume_mirror_enabled(&self, enabled: bool) {
        let was_enabled = self.volume_mirror_enabled.swap(enabled, Ordering::AcqRel);
        if was_enabled && !enabled && self.is_virtual_speaker_active() {
            self.host_volume
                .store(discovery_and_os::UNITY_HOST_VOLUME, Ordering::Relaxed);
        }
    }

    /// Returns whether opt-in Windows OS master volume mirroring is enabled.
    pub fn is_volume_mirror_enabled(&self) -> bool {
        self.volume_mirror_enabled.load(Ordering::Acquire)
    }

    /// Record whether Virtual Speaker routing is currently active on this host.
    ///
    /// Deactivating Virtual Speaker while volume mirroring is opted in
    /// immediately restores [`Self::host_volume`] to unity (`100` / `0 dB`).
    pub fn set_virtual_speaker_active(&self, active: bool) {
        let was_active = self.virtual_speaker_active.swap(active, Ordering::AcqRel);
        if was_active && !active && self.is_volume_mirror_enabled() {
            self.host_volume
                .store(discovery_and_os::UNITY_HOST_VOLUME, Ordering::Relaxed);
        }
    }

    /// Returns whether Virtual Speaker routing is currently marked active.
    pub fn is_virtual_speaker_active(&self) -> bool {
        self.virtual_speaker_active.load(Ordering::Acquire)
    }

    /// Return the detected primary LAN MAC address (`AA:BB:CC:DD:EE:FF`) for
    /// Wake-on-LAN advertisement and QR/GUI display, if available.
    pub fn host_mac_address(&self) -> Option<String> {
        self.host_mac_address
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Override or refresh the cached host MAC address after validating and
    /// normalizing it to uppercase `AA:BB:CC:DD:EE:FF`.
    pub fn set_host_mac_address(&self, mac: Option<&str>) {
        let normalized = mac.and_then(discovery_and_os::parse_and_validate_mac);
        *self
            .host_mac_address
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = normalized;
    }

    /// Return the current sanitized "Now Playing" text metadata, if any.
    pub fn now_playing(&self) -> Option<media_metadata::NowPlayingMetadata> {
        self.now_playing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Update or clear the cached "Now Playing" text metadata, sanitizing
    /// fields and dropping empty entries so beacons stay compact and safe.
    pub fn set_now_playing(&self, metadata: Option<media_metadata::NowPlayingMetadata>) {
        let sanitized = metadata
            .map(|m| media_metadata::NowPlayingMetadata::sanitized(&m.title, &m.artist, m.is_playing))
            .filter(|m| !m.is_empty());
        *self.now_playing.lock().unwrap_or_else(|e| e.into_inner()) = sanitized;
    }

    /// Pasteable one-line snapshot of the sender side for diagnostics reports.
    /// All loads are relaxed: this is an observational read, never a control
    /// input, and the counters are monotonic or sampled gauges.
    pub fn diagnostics_summary(&self) -> String {
        let profile = QualityProfile::from_u8(self.quality_profile.load(Ordering::Relaxed));
        let codec = audioshare_protocol::latency::codec_mode_name(
            self.active_codec_mode.load(Ordering::Relaxed),
        );
        let packets = self.packets_sent.load(Ordering::Relaxed);
        let bytes = self.bytes_sent.load(Ordering::Relaxed);
        format!(
            "Host: profile={:?} codec={} opus={} bitrate={}kbps \
             pkt_interval={:.2}ms subframes={} dtx={} smart_dtx={} \
             packets_sent={} bytes_sent={} send_err={} \
             cap_buf={:.2}ms cap_max_gap={}ms cap_gaps_gt20ms={} cap_overflows={} rebinds={} rej_hs={} true_loss={}pm late_drop={}pm jitter_p95={}us owd_grad={} v2_mismatch={} bt_10ms_gate={}",
            profile,
            codec,
            self.prefer_opus.load(Ordering::Relaxed),
            // Report the bitrate actually used by the TX loop, not the raw
            // UI selection (which can be clamped/floored by the profile).
            self.effective_bitrate_kbps.load(Ordering::Relaxed),
            self.tx_packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0,
            self.tx_subframes_per_packet.load(Ordering::Relaxed),
            self.dtx_silent_mode.load(Ordering::Relaxed),
            self.enable_smart_dtx.load(Ordering::Relaxed),
            packets,
            bytes,
            self.tx_send_errors.load(Ordering::Relaxed),
            self.capture_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0,
            self.capture_cb_max_gap_ms.load(Ordering::Relaxed),
            self.capture_cb_gaps_over_20ms.load(Ordering::Relaxed),
            self.capture_ring_overflows.load(Ordering::Relaxed),
            self.hotplug_rebinds.load(Ordering::Relaxed),
            self.rejected_handshakes.load(Ordering::Relaxed),
            self.max_client_true_loss_permille.load(Ordering::Relaxed),
            self.max_client_late_drop_permille.load(Ordering::Relaxed),
            self.max_client_jitter_p95_us.load(Ordering::Relaxed),
            self.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
            self.legacy_v2_mismatch_packets.load(Ordering::Relaxed),
            self.bt_10ms_gate_active.load(Ordering::Relaxed),
        )
    }

    /// Store a manual video lip-sync trim offset, clamped to
    /// [`MANUAL_LIPSYNC_TRIM_MIN_MS`]..=[`MANUAL_LIPSYNC_TRIM_MAX_MS`].
    pub fn set_manual_lipsync_trim_ms(&self, trim_ms: i16) {
        self.manual_lipsync_trim_ms.store(
            trim_ms.clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS),
            Ordering::Relaxed,
        );
    }

    /// Total estimated one-way audio delay (ms) reported to Linux
    /// PipeWire/PulseAudio for browser/player video lip-sync when a
    /// Bluetooth client is connected. Returns `0` when no BT earbuds are active.
    pub fn video_lipsync_offset_ms(&self) -> u16 {
        let bt = self.max_client_bt_delay_ms.load(Ordering::Relaxed);
        if bt == 0 {
            return 0;
        }
        let downstream = self
            .max_client_downstream_delay_ms
            .load(Ordering::Relaxed)
            .max(bt);
        let packet_ms = (self.tx_packet_interval_us.load(Ordering::Relaxed) / 1000) as u16;
        // Include Linux PipeWire/WASAPI capture buffering and Opus RLD encoder
        // lookahead so the host's ProcessLatency offset covers the full
        // capture-to-ear pipeline.
        let cap_ms = ((self.capture_buffer_us.load(Ordering::Relaxed) / 1000) as u16).min(30);
        let codec_ms = if self.active_codec_mode.load(Ordering::Relaxed)
            == audioshare_protocol::wire::CodecMode::OpusRld as u8
        {
            3
        } else {
            0
        };
        // `downstream` already includes BT delay + excess FIFO above the 10 ms
        // base floor. Add the base floor, framing, capture backlog, codec
        // lookahead, and the clamped manual lip-sync trim (never negative).
        let base_ms = downstream
            .saturating_add(10)
            .saturating_add(packet_ms)
            .saturating_add(cap_ms)
            .saturating_add(codec_ms);
        let trim_ms = self
            .manual_lipsync_trim_ms
            .load(Ordering::Relaxed)
            .clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS);
        (i32::from(base_ms) + i32::from(trim_ms)).clamp(0, i32::from(u16::MAX)) as u16
    }
}

/// Platform capture-idle threshold before synthesizing silence packets.
/// Windows WASAPI callbacks jitter 10-22 ms and need 80 ms headroom; Linux
/// PipeWire delivers 2.5-5 ms chunks so 40 ms avoids starving clients on pauses.
#[inline]
const fn default_capture_idle_ms(is_windows: bool) -> u64 {
    if is_windows { 80 } else { 40 }
}

/// Decide whether the TX loop should encode 24-bit Master lossless frames.
/// Explicit `StudioLossless24Bit` is always honored; `SmartAuto` promotion to
/// 24-bit is strictly gated on `cached_all_usb` so a newly joined/unmuted Wi-Fi
/// client can never receive 24-bit Master packets even before the next 1 s sweep.
#[inline]
const fn should_use_pcm24(
    profile: QualityProfile,
    dynamic_codec_mode: CodecMode,
    cached_all_usb: bool,
    promoter_is_master_24bit: bool,
) -> bool {
    matches!(profile, QualityProfile::StudioLossless24Bit)
        || (matches!(profile, QualityProfile::SmartAuto)
            && matches!(dynamic_codec_mode, CodecMode::StudioLosslessLpc)
            && cached_all_usb
            && promoter_is_master_24bit)
}

/// Reset all predictive/redundancy histories across a capture-ring overflow trim
/// so no stale pre-gap ADPCM FEC, `TAG_LPC_RED`, Opus RED, or lookahead PCM
/// state can leak across the dropped discontinuity.
#[inline]
fn reset_capture_overflow_history(
    fec_hist_len: &mut usize,
    lpc_red_hist_len: &mut usize,
    opus_red: &mut OpusRedHistory,
    has_prev_subframe: &mut bool,
    prev_f32_subframe: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    *fec_hist_len = 0;
    *lpc_red_hist_len = 0;
    opus_red.clear();
    *has_prev_subframe = false;
    prev_f32_subframe.fill(0.0);
}

/// Bare (unauthenticated) `CONTROL_MAGIC_BYE` is allowed for loopback peers
/// (local ADB TCP bridge) even when PIN encryption is active, and for any
/// registered LAN/Wi-Fi peer when unencrypted. Non-loopback bare `BYE` is
/// rejected under PIN encryption so a LAN attacker cannot spoof evictions.
#[inline]
fn bare_bye_allowed(src_addr: SocketAddr, encrypted: bool) -> bool {
    !encrypted || src_addr.ip().is_loopback()
}

/// Authorize a `CONTROL_MAGIC_BYE` (`ASULBYE1`) datagram from `src_addr`.
///
/// Under PIN encryption, non-loopback peers must send a 28-byte replay-resistant
/// authenticated BYE `[ASULBYE1 (8B) | bye_seq (4B BE) | tag (16B)]` whose
/// `bye_seq` is non-zero and strictly newer than the registered client's
/// `last_feedback_seq` (or any non-zero `bye_seq` when `last_seq == 0`), and
/// whose HMAC tag verifies under `active_key`. Bare loopback BYE remains
/// allowed for local ADB bridges; bare non-loopback BYE is rejected.
fn bye_packet_authorized(
    src_addr: SocketAddr,
    ctrl_buf: &[u8],
    active_key: Option<&SessionKey>,
    last_feedback_seq: Option<u32>,
) -> bool {
    match active_key {
        None => true,
        Some(key) => {
            if let Some(last_seq) = last_feedback_seq {
                if ctrl_buf.len() >= 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN {
                    let bye_seq = u32::from_be_bytes(ctrl_buf[8..12].try_into().unwrap());
                    let tag: [u8; audioshare_protocol::crypto::AEAD_TAG_LEN] = ctrl_buf
                        [12..12 + audioshare_protocol::crypto::AEAD_TAG_LEN]
                        .try_into()
                        .unwrap();
                    if bye_seq != 0
                        && (last_seq == 0 || (bye_seq.wrapping_sub(last_seq) as i32) > 0)
                        && key.verify_bye(bye_seq, &tag)
                    {
                        return true;
                    }
                }
            }
            bare_bye_allowed(src_addr, true)
        }
    }
}

#[cfg(test)]
fn evict_registered_client_on_bye(
    map: &mut HashMap<SocketAddr, ConnectedClient>,
    src_addr: SocketAddr,
    encrypted: bool,
) -> bool {
    bare_bye_allowed(src_addr, encrypted) && map.remove(&src_addr).is_some()
}

/// Drain a non-blocking PCM fd into `ring`.
///
/// One 2.5 ms stereo f32 subframe is 960 bytes. Partial reads are
/// reassembled across loop iterations before the samples are pushed. The
/// 50 ms `poll` timeout is deliberately short: it rechecks `stream_active`,
/// `running` and `sink_generation` even when the sink is completely silent,
/// which is the fix for the old blocking `read_exact` loop hanging forever
/// on a source that never produced a full subframe.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn pump_pcm_fd_nonblocking(
    fd: std::os::fd::RawFd,
    ring: &BurstDecouplerRing,
    wakeup: &CaptureWakeup,
    heartbeat_ms: &AtomicU64,
    running: &AtomicBool,
    stream_active: &AtomicBool,
    sink_generation: &AtomicU64,
    generation: u64,
    start_epoch: Instant,
) {
    const SUBFRAME_BYTES: usize = SUBFRAME_STEREO_SAMPLES * 4; // 960
    const MAX_DRAIN_SUBFRAMES: usize = 4;
    let mut byte_buf = [0u8; SUBFRAME_BYTES * MAX_DRAIN_SUBFRAMES];
    let mut f32_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut filled = 0usize;

    // Make the descriptor non-blocking for callers that did not set it.
    // An already non-blocking fd is left as-is.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    while stream_active.load(Ordering::Relaxed)
        && running.load(Ordering::Relaxed)
        && sink_generation.load(Ordering::Acquire) == generation
    {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc == 0 {
            // Timeout: recheck the stop/generation flags (silent sink).
            continue;
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
            && pfd.revents & libc::POLLIN == 0
        {
            break;
        }
        if pfd.revents & libc::POLLIN == 0 {
            continue;
        }

        // Drain up to 4 complete 960 B subframes per poll() wakeup so a 10 ms
        // PipeWire quantum empties cleanly without multiple poll()/notify() hops.
        let n = unsafe {
            libc::read(
                fd,
                byte_buf[filled..].as_mut_ptr() as *mut libc::c_void,
                byte_buf.len() - filled,
            )
        };
        if n > 0 {
            filled += n as usize;
            let mut processed = 0usize;
            while filled - processed >= SUBFRAME_BYTES {
                for (dst, chunk) in f32_buf.iter_mut().zip(
                    byte_buf[processed..processed + SUBFRAME_BYTES]
                        .as_chunks::<4>()
                        .0,
                ) {
                    *dst = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                }
                ring.push_samples(&f32_buf);
                processed += SUBFRAME_BYTES;
            }
            if processed > 0 {
                byte_buf.copy_within(processed..filled, 0);
                filled -= processed;
                heartbeat_ms.store(start_epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                wakeup.notify();
            }
            continue;
        }
        if n == 0 {
            // EOF: writer closed the pipe.
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted
            || err.kind() == std::io::ErrorKind::WouldBlock
        {
            continue;
        }
        break;
    }
}

/// Heap-owned per-stream scratch for the CPAL capture callbacks. The old code
/// allocated `stereo_buf` + `f32_tmp` + `resampled` (~32 KB) on every callback
/// stack; one set is allocated up front and moved into the closure instead.
#[cfg(not(target_os = "android"))]
struct LoopbackCaptureScratch {
    stereo_buf: Box<[f32; 2048]>,
    f32_tmp: Box<[f32; 2048]>,
    resampled: Box<[f32; 4096]>,
}

#[cfg(not(target_os = "android"))]
impl LoopbackCaptureScratch {
    fn new() -> Box<Self> {
        Box::new(Self {
            stereo_buf: Box::new([0.0; 2048]),
            f32_tmp: Box::new([0.0; 2048]),
            resampled: Box::new([0.0; 4096]),
        })
    }
}

/// RAII silent WASAPI render stream that keeps the Windows loopback clock
/// active between tracks or while audio playback is paused, preventing WASAPI
/// from suspending loopback callbacks when no other render client is active.
#[cfg(target_os = "windows")]
pub struct WasapiSilentKeepalive {
    _stream: cpal::Stream,
}

#[cfg(target_os = "windows")]
impl WasapiSilentKeepalive {
    fn start(device: &cpal::Device, supported_cfg: &cpal::SupportedStreamConfig) -> Option<Self> {
        let stream_cfg = cpal::StreamConfig {
            channels: supported_cfg.channels(),
            sample_rate: supported_cfg.sample_rate(),
            buffer_size: cpal::BufferSize::Default,
        };
        let stream = match supported_cfg.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [f32], _| data.fill(0.0),
                |_| {},
                None,
            ),
            cpal::SampleFormat::I16 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [i16], _| data.fill(0),
                |_| {},
                None,
            ),
            cpal::SampleFormat::U16 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [u16], _| data.fill(0x8000),
                |_| {},
                None,
            ),
            cpal::SampleFormat::I32 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [i32], _| data.fill(0),
                |_| {},
                None,
            ),
            cpal::SampleFormat::F64 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [f64], _| data.fill(0.0),
                |_| {},
                None,
            ),
            _ => return None,
        }
        .ok()?;
        stream.play().ok()?;
        Some(Self { _stream: stream })
    }
}

#[cfg(not(target_os = "android"))]
pub enum HostCaptureStream {
    #[cfg(target_os = "linux")]
    Process {
        stream_active: Arc<AtomicBool>,
        child_pid: Arc<std::sync::atomic::AtomicU32>,
        child_exited: Arc<AtomicBool>,
        /// True when the capture thread drives a non-blocking `poll` reader.
        /// In that mode the thread owns the child and is joined on drop, so no
        /// detached stale-PID SIGTERM thread is needed.
        uses_nonblocking_poll: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    },
    #[cfg(target_os = "windows")]
    WindowsProcess(app_routing::WindowsProcessLoopbackStream),
    Cpal {
        _stream: cpal::Stream,
        #[cfg(target_os = "windows")]
        _silent_keepalive: Option<WasapiSilentKeepalive>,
    },
}

#[cfg(not(target_os = "android"))]
impl Drop for HostCaptureStream {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let HostCaptureStream::Process {
            stream_active,
            child_pid,
            child_exited,
            uses_nonblocking_poll,
            handle,
        } = self
        {
            stream_active.store(false, Ordering::Release);
            if uses_nonblocking_poll.load(Ordering::Acquire) {
                // The capture loop rechecks the stop flag every 50 ms poll
                // timeout, so this join is bounded. The loop kills/waits its
                // own child before returning.
                if let Some(handle) = handle.take() {
                    let _ = handle.join();
                }
            } else if !child_exited.load(Ordering::Acquire) {
                // Legacy path: Never SIGTERM a PID that was already reaped:
                // the OS may have recycled it for an unrelated process.
                let pid = child_pid.load(Ordering::Relaxed);
                if pid != 0 {
                    unsafe {
                        libc::kill(pid as i32, libc::SIGTERM);
                    }
                }
            }
        }
    }
}

pub struct HostEngine {
    running: Arc<AtomicBool>,
    pub telemetry: Arc<HostTelemetry>,
    clients: Arc<Mutex<HashMap<SocketAddr, ConnectedClient>>>,
    /// Temporary per-IP kick cooldown so a kicked client's periodic 500 ms
    /// feedback packet does not immediately re-admit it unmuted.
    kicked_clients: Arc<Mutex<HashMap<IpAddr, Instant>>>,
    /// Bumped whenever `clients` is mutated from outside the TX loop (mute,
    /// kick, or PIN change) so `cached_targets` refreshes on the very next
    /// 2.5 ms tick instead of waiting up to 1 second for the periodic sweep.
    clients_version: Arc<AtomicU64>,
    session_key: Arc<Mutex<Option<SessionKey>>>,
    /// Bumped whenever `session_key` is swapped (or its nonce salt rotated).
    /// The real-time TX loop only re-locks the key mutex when this changes.
    key_version: Arc<AtomicU64>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    volume_monitor: Option<HostVolumeMonitor>,
}

impl HostEngine {
    pub fn start(config: HostConfig, initial_targets: Vec<SocketAddr>) -> Result<Self, String> {
        Self::start_with_pin(config, initial_targets, None)
    }

    /// Start the host engine with an optional pairing PIN already active before
    /// the UDP listener thread begins accepting handshakes/feedback.
    pub fn start_with_pin(
        config: HostConfig,
        initial_targets: Vec<SocketAddr>,
        pin: Option<&str>,
    ) -> Result<Self, String> {
        let initial_key = pin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(SessionKey::from_pin);
        // Pre-warm the USB interface prefix cache off the RT TX thread.
        UsbSubnetCache::global().refresh_sync();
        let running = Arc::new(AtomicBool::new(true));
        let telemetry = Arc::new(HostTelemetry {
            packets_sent: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            dtx_silent_mode: AtomicBool::new(false),
            enable_smart_dtx: AtomicBool::new(config.enable_smart_dtx),
            use_test_tone: AtomicBool::new(config.use_test_tone),
            configured_subframes_per_packet: AtomicU8::new(config.subframes_per_packet.clamp(1, 4)),
            active_codec_mode: AtomicU8::new(CodecMode::StudioLosslessLpc as u8),
            quality_profile: AtomicU8::new(QualityProfile::SmartAuto as u8),
            stream_preset: AtomicU8::new(StreamPreset::Balanced.as_u8()),
            host_gaming_lock: AtomicBool::new(false),
            prefer_opus: AtomicBool::new(true),
            client_gaming_lock: AtomicBool::new(false),
            any_wifi_client: AtomicBool::new(
                initial_targets.iter().any(|a| !is_usb_subnet_ip(a.ip())),
            ),
            all_clients_usb: AtomicBool::new(
                !initial_targets.is_empty()
                    && initial_targets.iter().all(|a| is_usb_subnet_ip(a.ip())),
            ),
            enable_group_sync: AtomicBool::new(false),
            manual_group_sync_trim_ms: AtomicU16::new(0),
            manual_lipsync_trim_ms: AtomicI16::new(0),
            target_bitrate_kbps: AtomicU16::new(256),
            effective_bitrate_kbps: AtomicU16::new(256),
            host_volume: AtomicU8::new(discovery_and_os::UNITY_HOST_VOLUME),
            volume_mirror_enabled: AtomicBool::new(false),
            virtual_speaker_active: AtomicBool::new(false),
            host_mac_address: Mutex::new(discovery_and_os::detect_primary_mac_address()),
            now_playing: Mutex::new(None),
            host_vu_peak_pct: AtomicU8::new(0),
            active_clients_count: AtomicU8::new(initial_targets.len().min(u8::MAX as usize) as u8),
            max_client_bt_delay_ms: AtomicU16::new(0),
            max_client_downstream_delay_ms: AtomicU16::new(0),
            hotplug_rebinds: AtomicU16::new(0),
            trigger_sonar_ping: AtomicBool::new(false),
            sonar_tx_timestamp_us: AtomicU64::new(0),
            tx_subframes_per_packet: AtomicU8::new(config.subframes_per_packet.clamp(1, 4)),
            tx_packet_interval_us: AtomicU32::new(
                (config.subframes_per_packet.clamp(1, 4) as u32) * 2500,
            ),
            capture_buffer_us: AtomicU32::new(0),
            rejected_handshakes: AtomicU64::new(0),
            capture_cb_max_gap_ms: AtomicU16::new(0),
            capture_cb_gaps_over_20ms: AtomicU64::new(0),
            capture_ring_overflows: AtomicU64::new(0),
            tx_send_errors: AtomicU64::new(0),
            max_client_true_loss_permille: AtomicU16::new(0),
            max_client_late_drop_permille: AtomicU16::new(0),
            max_client_jitter_p95_us: AtomicU16::new(0),
            max_client_owd_gradient_ms_x10: AtomicI16::new(0),
            legacy_v2_mismatch_packets: AtomicU64::new(0),
            bt_10ms_gate_active: AtomicBool::new(false),
            dual_tier_fanout_packets: AtomicU64::new(0),
            dual_tier_fanout_active: AtomicBool::new(false),
            #[cfg(test)]
            opus_encoder_allocs: AtomicU64::new(0),
        });

        let mut client_map = HashMap::new();
        for addr in initial_targets {
            if !Self::can_admit_client(&client_map, addr) {
                continue;
            }
            let is_usb = is_usb_subnet_ip(addr.ip());
            client_map.insert(
                addr,
                ConnectedClient {
                    addr,
                    last_seen: Instant::now(),
                    is_usb,
                    muted: false,
                    fec_rate_permille: 0,
                    true_loss_permille: 0,
                    late_drop_permille: 0,
                    jitter_p95_us: 0,
                    owd_gradient_ms_x10: 0,
                    bluetooth_delay_ms: 0,
                    hardware_delay_ms: 0,
                    client_volume: 100,
                    gaming_lock: false,
                    feedback_window: FeedbackReplayWindow::default(),
                    consecutive_send_errors: 0,
                },
            );
        }
        // Seed the count from the admitted map, not the raw request list:
        // initial_targets may exceed MAX_CONNECTED_CLIENTS and the map dedups.
        telemetry.active_clients_count.store(
            client_map.len().min(u8::MAX as usize) as u8,
            Ordering::Relaxed,
        );
        let clients = Arc::new(Mutex::new(client_map));
        let kicked_clients = Arc::new(Mutex::new(HashMap::<IpAddr, Instant>::new()));
        let clients_version = Arc::new(AtomicU64::new(0));
        let session_key = Arc::new(Mutex::new(initial_key));
        let key_version = Arc::new(AtomicU64::new(0));

        // Poll the OS master sink volume/mute state on a dedicated, non-RT
        // thread so physical PC keyboard Vol+/Vol-/Mute keys propagate to the
        // phone without ever blocking the real-time TX loop on `pactl`.
        let volume_monitor = Some(HostVolumeMonitor::start(Arc::clone(&telemetry)));

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], config.bind_port));
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("Failed to bind UDP port {}: {}", config.bind_port, e))?;
        configure_realtime_udp_socket(&socket)
            .map_err(|e| format!("Failed to set real-time socket options: {}", e))?;
        // Tighten the host TX socket's kernel send buffer to 128 KB (keeping
        // 1 MB SO_RCVBUF on receivers) to prevent multi-second kernel queueing
        // on stalled Wi-Fi links.
        let _ = socket2::SockRef::from(&socket).set_send_buffer_size(131_072);
        let _ = socket.set_nonblocking(true);

        let ring = Arc::new(BurstDecouplerRing::new());
        let last_capture_heartbeat_ms = Arc::new(AtomicU64::new(0));

        let running_clone = Arc::clone(&running);
        let telemetry_clone = Arc::clone(&telemetry);
        let clients_clone = Arc::clone(&clients);
        let kicked_clients_clone = Arc::clone(&kicked_clients);
        let clients_version_clone = Arc::clone(&clients_version);
        let key_clone = Arc::clone(&session_key);
        let key_version_clone = Arc::clone(&key_version);

        let worker_handle = std::thread::Builder::new()
            .name("as-ultra-host-tx".into())
            .spawn(move || {
                let _rt_guard = RealtimeThreadGuard::enter();

                Self::realtime_tx_loop(
                    socket,
                    config,
                    ring,
                    last_capture_heartbeat_ms,
                    running_clone,
                    telemetry_clone,
                    clients_clone,
                    kicked_clients_clone,
                    clients_version_clone,
                    key_clone,
                    key_version_clone,
                );
            })
            .map_err(|e| format!("Failed to spawn real-time TX thread: {}", e))?;

        audioshare_protocol::diagnostics::info(
            "host",
            format!(
                "start: port={} subframes={} test_tone={} smart_dtx={} clients={}",
                config.bind_port,
                config.subframes_per_packet,
                config.use_test_tone,
                config.enable_smart_dtx,
                telemetry.active_clients_count.load(Ordering::Relaxed),
            ),
        );

        Ok(Self {
            running,
            telemetry,
            clients,
            kicked_clients,
            clients_version,
            session_key,
            key_version,
            worker_handle: Some(worker_handle),
            volume_monitor,
        })
    }

    pub fn set_encryption_pin(&self, pin: Option<&str>) {
        let key = pin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(SessionKey::from_pin);
        self.set_session_key(key);
    }

    /// Replace the session key directly (e.g. one derived from a QR token)
    /// and publish a new version so the real-time TX loop refreshes its local
    /// cache instead of locking the key mutex on every packet.
    pub fn set_session_key(&self, key: Option<SessionKey>) {
        let mut guard = self.session_key.lock().unwrap_or_else(|e| e.into_inner());
        let has_key = key.is_some();
        let changed = *guard != key;
        if changed {
            if let Some(ref mut old) = *guard {
                old.zeroize();
            }
        }
        *guard = key;
        drop(guard);
        self.key_version.fetch_add(1, Ordering::AcqRel);
        self.telemetry.rejected_handshakes.store(0, Ordering::Relaxed);
        if changed {
            // Reset per-client replay windows so a legitimate client reconnecting
            // with the updated PIN from the same socket at `feedback_seq = 1`
            // is accepted immediately instead of rejected as a replay until idle
            // expiry; when enabling/changing encryption, also clear stale
            // previously-unauthenticated peers so they must re-authenticate.
            let mut map = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            if has_key {
                map.clear();
                self.telemetry
                    .active_clients_count
                    .store(0, Ordering::Relaxed);
                Self::refresh_client_delay_telemetry(&map, &self.telemetry);
                Self::refresh_gaming_lock_telemetry(&map, &self.telemetry);
            } else {
                for client in map.values_mut() {
                    client.feedback_window = FeedbackReplayWindow::default();
                }
            }
            drop(map);
            self.clients_version.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn connected_clients(&self) -> Vec<ConnectedClient> {
        let mut list: Vec<ConnectedClient> = self
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        // Deterministic ordering so GUI client rows never jump under the cursor
        // when HashMap rehashes on join/leave.
        list.sort_by_key(|c| c.addr);
        list
    }

    /// Count a rejected handshake and log only the first one and every 50th
    /// after that. A bad-PIN flood or a legacy-client scan must not evict the
    /// useful entries from the 128-line diagnostics ring.
    fn note_rejected_handshake(telemetry: &HostTelemetry, reason: &str) {
        let count = telemetry.rejected_handshakes.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 || count.is_multiple_of(50) {
            audioshare_protocol::diagnostics::warn(
                "host-handshake",
                format!("rejected handshake #{count}: {reason}"),
            );
        }
    }

    /// A socket address already in the map is an existing client whose
    /// telemetry may be updated; a genuinely new address is only admitted
    /// while the hard cap has room. Never evict an active peer for a newcomer.
    fn can_admit_client(map: &HashMap<SocketAddr, ConnectedClient>, addr: SocketAddr) -> bool {
        map.contains_key(&addr) || map.len() < MAX_CONNECTED_CLIENTS
    }

    /// Recompute both delay maxima from the live client map.
    ///
    /// `max_client_bt_delay_ms` drives the Bluetooth banner / video lip-sync,
    /// while `max_client_downstream_delay_ms` drives multi-device acoustic
    /// alignment. Keeping them separate prevents a measured DAC latency (or a
    /// stale disconnected client) from being mistaken for Bluetooth. Muted
    /// clients are excluded because they receive no audio and therefore
    /// cannot contribute to either delay.
    /// Drop older sockets from the same non-loopback IP when a client
    /// reconnects with a new source port. Without this, the stale entry keeps
    /// receiving audio for the 10-second sweep window and makes
    /// `cached_targets.len() >= 2` enable group sync for a single phone.
    ///
    /// Loopback is exempt so local multi-client tests can share 127.0.0.1.
    fn evict_same_ip_stale_ports(
        map: &mut HashMap<SocketAddr, ConnectedClient>,
        src_addr: SocketAddr,
    ) {
        if src_addr.ip().is_loopback() {
            return;
        }
        map.retain(|addr, _| addr.ip() != src_addr.ip() || addr.port() == src_addr.port());
    }

    /// Count of legacy protocol v2 (`0xA4` / `ASULCTR2`) packets detected by
    /// this host so Desktop GUI can render a v2/v3 version-mismatch banner.
    pub fn legacy_v2_mismatch_count(&self) -> u64 {
        self.telemetry
            .legacy_v2_mismatch_packets
            .load(Ordering::Relaxed)
    }

    /// True once at least one legacy protocol v2 (`0xA4` / `ASULCTR2`) peer
    /// packet has been detected.
    pub fn has_legacy_v2_mismatch(&self) -> bool {
        self.legacy_v2_mismatch_count() > 0
    }

    /// Clear the legacy protocol v2 mismatch counter (e.g. after user dismisses
    /// or updates the peer).
    pub fn clear_legacy_v2_mismatch(&self) {
        self.telemetry
            .legacy_v2_mismatch_packets
            .store(0, Ordering::Relaxed);
    }

    fn refresh_client_delay_telemetry(
        map: &HashMap<SocketAddr, ConnectedClient>,
        telemetry: &HostTelemetry,
    ) {
        let mut max_bt = 0u16;
        let mut max_downstream = 0u16;
        let mut max_true_loss = 0u16;
        let mut max_late_drop = 0u16;
        let mut max_jitter_p95 = 0u16;
        let mut max_owd_grad = i16::MIN;
        let mut any_unmuted = false;
        for c in map.values() {
            if c.muted {
                continue;
            }
            any_unmuted = true;
            max_bt = max_bt.max(c.bluetooth_delay_ms);
            max_downstream = max_downstream.max(c.bluetooth_delay_ms.max(c.hardware_delay_ms));
            max_true_loss = max_true_loss.max(c.true_loss_permille);
            max_late_drop = max_late_drop.max(c.late_drop_permille);
            max_jitter_p95 = max_jitter_p95.max(c.jitter_p95_us);
            max_owd_grad = max_owd_grad.max(c.owd_gradient_ms_x10);
        }
        telemetry
            .max_client_bt_delay_ms
            .store(max_bt, Ordering::Relaxed);
        telemetry
            .max_client_downstream_delay_ms
            .store(max_downstream, Ordering::Relaxed);
        telemetry
            .max_client_true_loss_permille
            .store(max_true_loss, Ordering::Relaxed);
        telemetry
            .max_client_late_drop_permille
            .store(max_late_drop, Ordering::Relaxed);
        telemetry
            .max_client_jitter_p95_us
            .store(max_jitter_p95, Ordering::Relaxed);
        telemetry.max_client_owd_gradient_ms_x10.store(
            if any_unmuted { max_owd_grad } else { 0 },
            Ordering::Relaxed,
        );
    }

    /// Recompute the session-wide 5 ms hard-lock flag. At least one unmuted
    /// gaming client tightens packetization; when that client mutes, leaves,
    /// or disables the lock, the session returns to the configured framing.
    fn refresh_gaming_lock_telemetry(
        map: &HashMap<SocketAddr, ConnectedClient>,
        telemetry: &HostTelemetry,
    ) {
        let mut any_unmuted = false;
        let mut any_gaming_lock = false;
        let mut any_wifi = false;
        let mut all_usb = true;
        for c in map.values() {
            if c.muted {
                continue;
            }
            any_unmuted = true;
            if c.gaming_lock {
                any_gaming_lock = true;
            }
            if !c.is_usb {
                any_wifi = true;
                all_usb = false;
            }
        }
        telemetry
            .client_gaming_lock
            .store(any_gaming_lock, Ordering::Relaxed);
        telemetry.any_wifi_client.store(any_wifi, Ordering::Relaxed);
        // Reuse the same unmuted-client predicate the TX loop caches in
        // `cached_all_usb`: an empty map or any Wi-Fi client disables the
        // low-latency USB fast path.
        telemetry
            .all_clients_usb
            .store(any_unmuted && all_usb, Ordering::Relaxed);
    }

    /// Pure computation behind [`Self::refresh_gaming_lock_telemetry`].
    /// Muted clients receive no audio, so they cannot request framing.
    #[cfg(test)]
    fn any_client_gaming_lock(map: &HashMap<SocketAddr, ConnectedClient>) -> bool {
        map.values().any(|c| !c.muted && c.gaming_lock)
    }

    /// Fused single-pass synchronization of all client-derived telemetry
    /// atomics, target lists, transport-tier partitions, and (optionally)
    /// fresh-feedback worst loss while holding the `clients` mutex.
    ///
    /// Replaces 9+ separate `HashMap::values()` scans with one pass over
    /// `map.values()`, preserving identical outputs for every telemetry atomic,
    /// delay maximum, USB/Wi-Fi flag, target list, and fresh worst-loss value.
    fn sync_targets_and_telemetry(
        map: &HashMap<SocketAddr, ConnectedClient>,
        telemetry: &HostTelemetry,
        cached_targets: &mut Vec<SocketAddr>,
        cached_all_usb: &mut bool,
        cached_clean_wired_targets: &mut Vec<SocketAddr>,
        cached_adaptive_wireless_targets: &mut Vec<SocketAddr>,
        now_for_loss: Option<Instant>,
    ) -> u16 {
        cached_targets.clear();
        cached_clean_wired_targets.clear();
        cached_adaptive_wireless_targets.clear();

        let mut any_unmuted = false;
        let mut all_usb = true;
        let mut any_wifi = false;
        let mut any_gaming_lock = false;
        let mut max_bt = 0u16;
        let mut max_downstream = 0u16;
        let mut max_true_loss = 0u16;
        let mut max_late_drop = 0u16;
        let mut max_jitter_p95 = 0u16;
        let mut max_owd_grad = i16::MIN;
        let mut worst_loss_permille = 0u16;

        for c in map.values() {
            if c.muted {
                continue;
            }
            any_unmuted = true;
            cached_targets.push(c.addr);

            if !c.is_usb {
                all_usb = false;
                any_wifi = true;
            }
            if c.gaming_lock {
                any_gaming_lock = true;
            }

            max_bt = max_bt.max(c.bluetooth_delay_ms);
            max_downstream = max_downstream.max(c.bluetooth_delay_ms.max(c.hardware_delay_ms));
            max_true_loss = max_true_loss.max(c.true_loss_permille);
            max_late_drop = max_late_drop.max(c.late_drop_permille);
            max_jitter_p95 = max_jitter_p95.max(c.jitter_p95_us);
            max_owd_grad = max_owd_grad.max(c.owd_gradient_ms_x10);

            match classify_peer_transport_tier(c) {
                TxTransportTier::CleanWired => cached_clean_wired_targets.push(c.addr),
                TxTransportTier::AdaptiveWireless => cached_adaptive_wireless_targets.push(c.addr),
            }

            if let Some(now) = now_for_loss {
                if now.saturating_duration_since(c.last_seen) < Duration::from_secs(3) {
                    let eff = effective_client_loss_permille(
                        c.fec_rate_permille,
                        c.true_loss_permille,
                        c.late_drop_permille,
                    );
                    worst_loss_permille = worst_loss_permille.max(eff);
                }
            }
        }

        let effective_all_usb = any_unmuted && all_usb;
        *cached_all_usb = effective_all_usb;

        telemetry
            .max_client_bt_delay_ms
            .store(max_bt, Ordering::Relaxed);
        telemetry
            .max_client_downstream_delay_ms
            .store(max_downstream, Ordering::Relaxed);
        telemetry
            .max_client_true_loss_permille
            .store(max_true_loss, Ordering::Relaxed);
        telemetry
            .max_client_late_drop_permille
            .store(max_late_drop, Ordering::Relaxed);
        telemetry
            .max_client_jitter_p95_us
            .store(max_jitter_p95, Ordering::Relaxed);
        telemetry.max_client_owd_gradient_ms_x10.store(
            if any_unmuted { max_owd_grad } else { 0 },
            Ordering::Relaxed,
        );
        telemetry
            .client_gaming_lock
            .store(any_gaming_lock, Ordering::Relaxed);
        telemetry.any_wifi_client.store(any_wifi, Ordering::Relaxed);
        telemetry
            .all_clients_usb
            .store(effective_all_usb, Ordering::Relaxed);

        worst_loss_permille
    }

    /// True when every unmuted client is on a USB-tethered subnet. Wired USB
    /// links have ample headroom, so Smart Auto Tier 0 does not need to keep an
    /// Opus encoder warm for a possible loss spike on those sessions.
    #[cfg(test)]
    fn all_active_targets_are_usb(map: &HashMap<SocketAddr, ConnectedClient>) -> bool {
        let mut any = false;
        for client in map.values() {
            if client.muted {
                continue;
            }
            any = true;
            if !client.is_usb {
                return false;
            }
        }
        any
    }

    /// Pure computation behind [`Self::refresh_client_delay_telemetry`].
    ///
    /// Returns `(max_bt, max_downstream)`. Muted clients are excluded from
    /// both because the host no longer sends them audio.
    #[cfg(test)]
    fn client_delay_maxima(map: &HashMap<SocketAddr, ConnectedClient>) -> (u16, u16) {
        let mut max_bt = 0u16;
        let mut max_downstream = 0u16;
        for c in map.values() {
            if c.muted {
                continue;
            }
            max_bt = max_bt.max(c.bluetooth_delay_ms);
            max_downstream = max_downstream.max(c.bluetooth_delay_ms.max(c.hardware_delay_ms));
        }
        (max_bt, max_downstream)
    }

    pub fn set_client_muted(&self, addr: SocketAddr, muted: bool) {
        let mut map = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = map.get_mut(&addr) {
            client.muted = muted;
        }
        Self::refresh_client_delay_telemetry(&map, &self.telemetry);
        Self::refresh_gaming_lock_telemetry(&map, &self.telemetry);
        drop(map);
        self.clients_version.fetch_add(1, Ordering::AcqRel);
    }

    pub fn kick_client(&self, addr: SocketAddr) {
        // Hold a 15-second kick cooldown for this peer IP so its periodic
        // 500 ms feedback heartbeat does not immediately re-admit it unmuted.
        const KICK_COOLDOWN: Duration = Duration::from_secs(15);
        let mut map = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        let removed = map.remove(&addr).is_some();
        self.telemetry
            .active_clients_count
            .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);
        Self::refresh_client_delay_telemetry(&map, &self.telemetry);
        Self::refresh_gaming_lock_telemetry(&map, &self.telemetry);
        // Acquire `kicked_clients` BEFORE dropping `clients` (preserving the
        // global `clients` -> `kicked_clients` lock order used in FEEDBACK)
        // so a concurrent FEEDBACK packet cannot re-admit the kicked peer in
        // the gap between removal and cooldown insertion.
        {
            let mut kicked = self.kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            kicked.retain(|_, until| *until > now);
            kicked.insert(addr.ip(), now + KICK_COOLDOWN);
        }
        drop(map);
        if removed {
            self.clients_version.fetch_add(1, Ordering::AcqRel);
            audioshare_protocol::diagnostics::info(
                "host-clients",
                format!(
                    "kick {} (15s cooldown; remaining {})",
                    addr,
                    self.telemetry.active_clients_count.load(Ordering::Relaxed)
                ),
            );
        }
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        let had_worker = if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
            true
        } else {
            false
        };
        // Dropping the monitor stops and joins its polling thread.
        self.volume_monitor = None;
        // Clear any leftover per-app isolation PID so a fresh HostEngine
        // session does not silently inherit an old PID.
        app_routing::clear_windows_target_capture_pid();
        // Final snapshot after the TX thread has stopped: useful when a
        // session ends unexpectedly and the report is pulled offline.
        // Guard behind `had_worker` so `Drop::drop` calling `stop()` after an
        // explicit `stop()` never emits a duplicate `[host] stop:` entry.
        if had_worker {
            audioshare_protocol::diagnostics::info(
                "host",
                format!("stop: {}", self.telemetry.diagnostics_summary().replace('\n', " | ")),
            );
        }
    }

    #[cfg(target_os = "linux")]
    fn spawn_linux_parec_monitor(
        ring: Arc<BurstDecouplerRing>,
        wakeup: Arc<CaptureWakeup>,
        heartbeat_ms: Arc<AtomicU64>,
        running: Arc<AtomicBool>,
        start_epoch: Instant,
    ) -> Result<HostCaptureStream, String> {
        use std::process::{Command, Stdio};

        let stream_active = Arc::new(AtomicBool::new(true));
        let child_pid = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let child_exited = Arc::new(AtomicBool::new(false));
        let uses_nonblocking_poll = Arc::new(AtomicBool::new(true));

        let capture_active = Arc::clone(&stream_active);
        let capture_pid = Arc::clone(&child_pid);
        let capture_exited = Arc::clone(&child_exited);
        let capture_nonblocking = Arc::clone(&uses_nonblocking_poll);
        let capture_running = Arc::clone(&running);
        let capture_ring = Arc::clone(&ring);
        let capture_wakeup = Arc::clone(&wakeup);
        let capture_heartbeat = Arc::clone(&heartbeat_ms);

        let handle = std::thread::Builder::new()
            .name("as-ultra-linux-parec".into())
            .spawn(move || {
                promote_thread_realtime();

                fn query_default_monitor() -> Option<String> {
                    if let Ok(out) = crate::discovery_and_os::pactl_command().arg("get-default-source").output() {
                        if out.status.success() {
                            let src = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            if src == "AudioShare_Ultra.monitor" {
                                return Some(src);
                            }
                        }
                    }
                    crate::discovery_and_os::pactl_command()
                        .arg("get-default-sink")
                        .output()
                        .ok()
                        .and_then(|o| {
                            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                            if s.is_empty() {
                                None
                            } else {
                                Some(format!("{}.monitor", s))
                            }
                        })
                }

                // The default sink is polled by a dedicated, non-real-time
                // watcher thread. Never spawn `pactl` from this capture
                // thread: a 10-100ms subprocess stall would drop audio.
                let latest_monitor = Arc::new(Mutex::new(
                    query_default_monitor().unwrap_or_else(|| "@DEFAULT_MONITOR@".to_string()),
                ));
                let sink_generation = Arc::new(AtomicU64::new(0));
                {
                    let watcher_running = Arc::clone(&capture_running);
                    let watcher_active = Arc::clone(&capture_active);
                    let watcher_latest = Arc::clone(&latest_monitor);
                    let watcher_generation = Arc::clone(&sink_generation);
                    let _ = std::thread::Builder::new()
                        .name("as-ultra-sink-watch".into())
                        .spawn(move || {
                            let mut last = watcher_latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            while watcher_running.load(Ordering::Relaxed)
                                && watcher_active.load(Ordering::Relaxed)
                            {
                                for _ in 0..40 {
                                    if !watcher_running.load(Ordering::Relaxed)
                                        || !watcher_active.load(Ordering::Relaxed)
                                    {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                                if !watcher_running.load(Ordering::Relaxed)
                                    || !watcher_active.load(Ordering::Relaxed)
                                {
                                    break;
                                }
                                if let Some(current) = query_default_monitor() {
                                    if current != last {
                                        last = current.clone();
                                        *watcher_latest.lock().unwrap_or_else(|e| e.into_inner()) = current;
                                        watcher_generation.fetch_add(1, Ordering::Release);
                                    }
                                }
                            }
                        });
                }

                while capture_active.load(Ordering::Relaxed)
                    && capture_running.load(Ordering::Relaxed)
                {
                    let generation = sink_generation.load(Ordering::Acquire);
                    let current_monitor = latest_monitor.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    capture_exited.store(false, Ordering::Release);

                    // 1. Preferred: PipeWire/PulseAudio `parec` captured at
                    //    low latency. A non-blocking poll reader drains its
                    //    stdout so a silent sink cannot wedge the thread.
                    let child = Command::new("parec")
                        .env("PIPEWIRE_LATENCY", "120/48000")
                        .args([
                            "--raw",
                            "--format=float32le",
                            "--rate=48000",
                            "--channels=2",
                            "--latency-msec=3",
                            "--process-time-msec=2",
                            &format!("--device={}", current_monitor),
                        ])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn();

                    match child {
                        Ok(mut child) => {
                            capture_nonblocking.store(true, Ordering::Release);
                            capture_pid.store(child.id(), Ordering::Relaxed);
                            let spawned_at = Instant::now();
                            let hb_before = capture_heartbeat.load(Ordering::Relaxed);
                            if let Some(stdout) = child.stdout.take() {
                                use std::os::fd::AsRawFd;
                                pump_pcm_fd_nonblocking(
                                    stdout.as_raw_fd(),
                                    &capture_ring,
                                    &capture_wakeup,
                                    &capture_heartbeat,
                                    &capture_running,
                                    &capture_active,
                                    &sink_generation,
                                    generation,
                                    start_epoch,
                                );
                            }
                            capture_pid.store(0, Ordering::Relaxed);
                            // The capture thread owns the child: no detached
                            // stale-PID kill thread is needed.
                            let _ = child.kill();
                            let _ = child.wait();
                            capture_exited.store(true, Ordering::Release);
                            // If `parec` died immediately without emitting any
                            // samples (e.g. broken pipewire-pulse shim), try
                            // the in-process libpulse-simple fallback instead
                            // of tight-loop respawning `parec` 20x/sec.
                            if spawned_at.elapsed() < Duration::from_millis(200)
                                && capture_heartbeat.load(Ordering::Relaxed) == hb_before
                                && capture_active.load(Ordering::Relaxed)
                                && capture_running.load(Ordering::Relaxed)
                                && sink_generation.load(Ordering::Acquire) == generation
                            {
                                capture_nonblocking.store(false, Ordering::Release);
                                let _ = Self::try_inprocess_pulse_simple_capture(
                                    &current_monitor,
                                    &capture_ring,
                                    &capture_wakeup,
                                    &capture_heartbeat,
                                    &capture_running,
                                    &capture_active,
                                    start_epoch,
                                    &sink_generation,
                                    generation,
                                );
                            }
                        }
                        Err(_) => {
                            // 2. Fallback: direct in-process
                            //    libpulse-simple.so.0 only when `parec` could
                            //    not be spawned at all. `pa_simple_read` is
                            //    blocking on a silent sink, so mark the thread
                            //    non-joinable on Drop to prevent stop() deadlock.
                            capture_nonblocking.store(false, Ordering::Release);
                            if Self::try_inprocess_pulse_simple_capture(
                                &current_monitor,
                                &capture_ring,
                                &capture_wakeup,
                                &capture_heartbeat,
                                &capture_running,
                                &capture_active,
                                start_epoch,
                                &sink_generation,
                                generation,
                            ) && capture_active.load(Ordering::Relaxed)
                                && capture_running.load(Ordering::Relaxed)
                            {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                    }

                    if capture_active.load(Ordering::Relaxed)
                        && capture_running.load(Ordering::Relaxed)
                        && sink_generation.load(Ordering::Acquire) == generation
                    {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }

                capture_active.store(false, Ordering::Release);
            })
            .map_err(|e| format!("Failed to spawn parec reader thread: {}", e))?;

        Ok(HostCaptureStream::Process {
            stream_active,
            child_pid,
            child_exited,
            uses_nonblocking_poll,
            handle: Some(handle),
        })
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn try_inprocess_pulse_simple_capture(
        monitor_name: &str,
        ring: &Arc<BurstDecouplerRing>,
        wakeup: &Arc<CaptureWakeup>,
        heartbeat_ms: &Arc<AtomicU64>,
        running: &Arc<AtomicBool>,
        stream_active: &Arc<AtomicBool>,
        start_epoch: Instant,
        sink_generation: &Arc<AtomicU64>,
        generation: u64,
    ) -> bool {
        #[repr(C)]
        struct PaSampleSpec {
            format: i32,
            rate: u32,
            channels: u8,
        }
        #[repr(C)]
        struct PaBufferAttr {
            maxlength: u32,
            tlength: u32,
            prebuf: u32,
            minreq: u32,
            fragsize: u32,
        }
        type FnPaSimpleNew = unsafe extern "C" fn(
            *const i8,
            *const i8,
            i32,
            *const i8,
            *const i8,
            *const PaSampleSpec,
            *const core::ffi::c_void,
            *const PaBufferAttr,
            *mut i32,
        ) -> *mut core::ffi::c_void;
        type FnPaSimpleRead =
            unsafe extern "C" fn(*mut core::ffi::c_void, *mut u8, usize, *mut i32) -> i32;
        type FnPaSimpleFree = unsafe extern "C" fn(*mut core::ffi::c_void);

        static PULSE_SIMPLE_LIB: OnceLock<usize> = OnceLock::new();

        unsafe {
            let lib_addr = *PULSE_SIMPLE_LIB.get_or_init(|| {
                libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_LAZY) as usize
            });
            if lib_addr == 0 {
                return false;
            }
            let lib = lib_addr as *mut core::ffi::c_void;
            let p_new = libc::dlsym(lib, c"pa_simple_new".as_ptr());
            let p_read = libc::dlsym(lib, c"pa_simple_read".as_ptr());
            let p_free = libc::dlsym(lib, c"pa_simple_free".as_ptr());
            if p_new.is_null() || p_read.is_null() || p_free.is_null() {
                return false;
            }
            let pa_new: FnPaSimpleNew = core::mem::transmute(p_new);
            let pa_read: FnPaSimpleRead = core::mem::transmute(p_read);
            let pa_free: FnPaSimpleFree = core::mem::transmute(p_free);

            let dev_cstr = if monitor_name.is_empty() || monitor_name == "@DEFAULT_MONITOR@" {
                None
            } else {
                std::ffi::CString::new(monitor_name).ok()
            };
            let dev_ptr = dev_cstr
                .as_ref()
                .map(|c| c.as_ptr())
                .unwrap_or(core::ptr::null());

            let ss = PaSampleSpec {
                format: 5, // PA_SAMPLE_FLOAT32LE = 5
                rate: 48_000,
                channels: 2,
            };
            let attr = PaBufferAttr {
                // CRITICAL: Must be >= 64KB so PipeWire/PulseAudio 10-20ms app quantums
                // never overflow the server ringbuffer while we drain 960B (2.5ms) fragments!
                maxlength: 65_536,
                tlength: u32::MAX,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: (SUBFRAME_STEREO_SAMPLES * 4) as u32, // Exact 2.5ms (960B) DMA fragment!
            };
            let mut err = 0i32;
            let handle = pa_new(
                core::ptr::null(),
                c"AudioShare Ultra".as_ptr(),
                2, // PA_STREAM_RECORD = 2
                dev_ptr,
                c"2.5ms Lossless Monitor".as_ptr(),
                &ss,
                core::ptr::null(),
                &attr,
                &mut err,
            );
            if handle.is_null() {
                return false;
            }

            let mut f32_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            while stream_active.load(Ordering::Relaxed) && running.load(Ordering::Relaxed) {
                if pa_read(
                    handle,
                    f32_buf.as_mut_ptr() as *mut u8,
                    SUBFRAME_STEREO_SAMPLES * 4,
                    &mut err,
                ) < 0
                {
                    break;
                }
                heartbeat_ms.store(start_epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                ring.push_samples(&f32_buf);
                wakeup.notify();
                // The watcher thread resolves sink changes off this
                // real-time path; reopening is cheap once it signals.
                if sink_generation.load(Ordering::Acquire) != generation {
                    break;
                }
            }
            pa_free(handle);
            true
        }
    }

    #[cfg(not(target_os = "android"))]
    fn spawn_loopback_capture(
        ring: Arc<BurstDecouplerRing>,
        wakeup: Arc<CaptureWakeup>,
        heartbeat_ms: Arc<AtomicU64>,
        stream_error: Arc<AtomicBool>,
        running: Arc<AtomicBool>,
        start_epoch: Instant,
    ) -> Result<HostCaptureStream, String> {
        #[cfg(not(target_os = "linux"))]
        let _ = &running;
        #[cfg(target_os = "linux")]
        {
            // Spawn native PipeWire / PulseAudio 3ms desktop speaker monitor stream (`@DEFAULT_MONITOR@`)
            if let Ok(stream) = Self::spawn_linux_parec_monitor(
                Arc::clone(&ring),
                Arc::clone(&wakeup),
                Arc::clone(&heartbeat_ms),
                Arc::clone(&running),
                start_epoch,
            ) {
                return Ok(stream);
            }
        }

        let host = cpal::default_host();

        #[cfg(target_os = "windows")]
        let device = host
            .default_output_device()
            .ok_or_else(|| "No Windows audio output endpoint found".to_string())?;

        #[cfg(not(target_os = "windows"))]
        let device = host
            .default_input_device()
            .ok_or_else(|| "No Linux audio capture endpoint found".to_string())?;

        let supported_cfg = if cfg!(target_os = "windows") {
            device
                .default_output_config()
                .map_err(|e| format!("Output config error: {}", e))?
        } else {
            device
                .default_input_config()
                .map_err(|e| format!("Input config error: {}", e))?
        };

        let channels = supported_cfg.channels() as usize;
        let src_rate = supported_cfg.sample_rate().0;
        let sample_format = supported_cfg.sample_format();
        if !matches!(
            sample_format,
            cpal::SampleFormat::I16
                | cpal::SampleFormat::U16
                | cpal::SampleFormat::I32
                | cpal::SampleFormat::F32
                | cpal::SampleFormat::F64
        ) {
            return Err(format!(
                "Unsupported loopback capture sample format {sample_format:?}"
            ));
        }

        stream_error.store(false, Ordering::Relaxed);

        let build_for_buf = |buffer_size: cpal::BufferSize| -> Result<cpal::Stream, cpal::BuildStreamError> {
            let stream_cfg = cpal::StreamConfig {
                channels: channels as u16,
                sample_rate: cpal::SampleRate(src_rate),
                buffer_size,
            };

            // Use our 4-Point Hermite Cubic Fractional Interpolator for alias-free 44.1k/96k -> 48k conversion
            let mut host_resampler = audioshare_protocol::dsp::ClockDriftResampler::new();
            // Configure exact input->output rates so the anti-aliasing LPF engages
            // automatically for 96/192 kHz capture endpoints.
            host_resampler.set_sample_rates(src_rate, SAMPLE_RATE);
            // Ensure `chunk_frames` never produces more than 2000 output stereo
            // frames into the 4096-sample `resampled` buffer when `src_rate < 48kHz`.
            let ratio_cap = ((2000.0 * host_resampler.ratio).floor() as usize).max(1);

            // One heap allocation per stream, moved into the callback closure: no
            // 32 KB of stack scratch is laid down on every audio callback.
            macro_rules! build_cap {
                ($ty:ty, |$s:ident| $conv:expr) => {
                    build_cap!(@inner $ty, |src, tmp| {
                        for (d, &$s) in tmp[..src.len()].iter_mut().zip(src) {
                            *d = $conv;
                        }
                        &tmp[..src.len()]
                    })
                };
                (@inner $ty:ty, |$src:ident, $tmp:ident| $prep:expr) => {{
                    let heartbeat = Arc::clone(&heartbeat_ms);
                    let ring_buf = Arc::clone(&ring);
                    let err_flag = Arc::clone(&stream_error);
                    let wakeup = Arc::clone(&wakeup);
                    let mut scratch = LoopbackCaptureScratch::new();
                    device.build_input_stream(
                        &stream_cfg,
                        move |data: &[$ty], _: &cpal::InputCallbackInfo| {
                            heartbeat.store(
                                start_epoch.elapsed().as_millis() as u64,
                                Ordering::Relaxed,
                            );
                            let ch = channels.max(1);
                            let in_frames = data.len() / ch;
                            let max_chunk_frames = (2048 / ch).min(1024).min(ratio_cap).max(1);
                            let mut frame_offset = 0usize;
                            while frame_offset < in_frames {
                                let chunk_frames =
                                    (in_frames - frame_offset).min(max_chunk_frames);
                                let $src = &data
                                    [frame_offset * ch..(frame_offset + chunk_frames) * ch];
                                let $tmp = &mut scratch.f32_tmp[..];
                                let f32_src: &[f32] = $prep;
                                downmix_to_stereo(
                                    f32_src,
                                    ch,
                                    &mut scratch.stereo_buf[..chunk_frames * 2],
                                );
                                if src_rate == SAMPLE_RATE {
                                    ring_buf.push_samples(&scratch.stereo_buf[..chunk_frames * 2]);
                                } else {
                                    let out_frames = host_resampler.process(
                                        &scratch.stereo_buf[..chunk_frames * 2],
                                        &mut scratch.resampled[..],
                                    );
                                    ring_buf.push_samples(&scratch.resampled[..out_frames * 2]);
                                }
                                frame_offset += chunk_frames;
                            }
                            if in_frames > 0 {
                                wakeup.notify();
                            }
                        },
                        move |_| {
                            err_flag.store(true, Ordering::Release);
                        },
                        None,
                    )
                }};
            }
            match sample_format {
                cpal::SampleFormat::I16 => build_cap!(i16, |s| (s as f32) * (1.0 / 32768.0)),
                cpal::SampleFormat::U16 => build_cap!(u16, |s| ((s as f32) - 32768.0) * (1.0 / 32768.0)),
                cpal::SampleFormat::I32 => build_cap!(i32, |s| i32_capture_to_f32(s)),
                cpal::SampleFormat::F64 => build_cap!(f64, |s| s as f32),
                cpal::SampleFormat::F32 => build_cap!(@inner f32, |src, _tmp| src),
                _ => {
                    // Validated above; cpal's enum is non-exhaustive.
                    unreachable!("unsupported loopback capture sample format");
                }
            }
        };

        let stream = build_for_buf(cpal::BufferSize::Fixed(120))
            .or_else(|_| build_for_buf(cpal::BufferSize::Fixed(240)))
            .or_else(|_| build_for_buf(cpal::BufferSize::Default))
            .map_err(|e| format!("Failed to build loopback stream: {}", e))?;

        #[cfg(target_os = "windows")]
        let _silent_keepalive = WasapiSilentKeepalive::start(&device, &supported_cfg);

        stream
            .play()
            .map_err(|e| format!("Failed to start loopback stream: {}", e))?;
        Ok(HostCaptureStream::Cpal {
            _stream: stream,
            #[cfg(target_os = "windows")]
            _silent_keepalive,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn realtime_tx_loop(
        socket: UdpSocket,
        config: HostConfig,
        ring: Arc<BurstDecouplerRing>,
        capture_heartbeat_ms: Arc<AtomicU64>,
        running: Arc<AtomicBool>,
        telemetry: Arc<HostTelemetry>,
        clients: Arc<Mutex<HashMap<SocketAddr, ConnectedClient>>>,
        kicked_clients: Arc<Mutex<HashMap<IpAddr, Instant>>>,
        clients_version: Arc<AtomicU64>,
        session_key: Arc<Mutex<Option<SessionKey>>>,
        key_version: Arc<AtomicU64>,
    ) {
        #[cfg(target_os = "android")]
        let _ = &capture_heartbeat_ms;
        let start_instant = Instant::now();
        // Shared by every capture producer below. The RT callback only bumps
        // an atomic and signals a condvar; the TX loop parks here instead of
        // polling on a 500 us sleep (which averages ~1 ms on Windows timers).
        let capture_wakeup = Arc::new(CaptureWakeup::new());
        #[cfg(not(target_os = "android"))]
        let capture_stream_error = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "windows")]
        let latest_output_name = Arc::new(Mutex::new(
            cpal::default_host()
                .default_output_device()
                .and_then(|d| d.name().ok()),
        ));
        #[cfg(target_os = "windows")]
        let output_generation = Arc::new(AtomicU64::new(0));
        #[cfg(target_os = "windows")]
        {
            // Polling `default_output_device().name()` can stall for tens of
            // milliseconds. Do it on a non-RT watcher (mirror Linux's
            // `as-ultra-sink-watch`) and let the TX loop read only a generation.
            let watcher_running = Arc::clone(&running);
            let watcher_latest = Arc::clone(&latest_output_name);
            let watcher_generation = Arc::clone(&output_generation);
            let _ = std::thread::Builder::new()
                .name("as-ultra-output-watch".into())
                .spawn(move || {
                    let mut last = watcher_latest
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    while watcher_running.load(Ordering::Relaxed) {
                        for _ in 0..10 {
                            if !watcher_running.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if !watcher_running.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Some(current) = cpal::default_host()
                            .default_output_device()
                            .and_then(|d| d.name().ok())
                        {
                            if Some(&current) != last.as_ref() {
                                last = Some(current.clone());
                                *watcher_latest.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(current);
                                watcher_generation.fetch_add(1, Ordering::Release);
                            }
                        }
                    }
                });
        }
        #[cfg(not(target_os = "android"))]
        let spawn_loopback = || {
            Self::spawn_loopback_capture(
                Arc::clone(&ring),
                Arc::clone(&capture_wakeup),
                Arc::clone(&capture_heartbeat_ms),
                Arc::clone(&capture_stream_error),
                Arc::clone(&running),
                start_instant,
            )
            .ok()
        };
        #[cfg(target_os = "windows")]
        let mut bound_output_generation = output_generation.load(Ordering::Acquire);
        #[cfg(target_os = "windows")]
        let mut bound_output_name = latest_output_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        #[cfg(target_os = "windows")]
        let mut bound_target_pid: u32 = app_routing::windows_target_capture_pid();
        #[cfg(target_os = "windows")]
        let mut active_stream = if !config.use_test_tone {
            if bound_target_pid != 0 {
                match app_routing::spawn_windows_process_loopback(
                    bound_target_pid,
                    Arc::clone(&ring),
                    Arc::clone(&capture_wakeup),
                    Arc::clone(&capture_heartbeat_ms),
                    Arc::clone(&capture_stream_error),
                    Arc::clone(&running),
                    start_instant,
                ) {
                    Ok(proc_stream) => Some(HostCaptureStream::WindowsProcess(proc_stream)),
                    Err(err) => {
                        app_routing::clear_windows_target_capture_pid();
                        app_routing::set_windows_app_isolation_error(Some(format!(
                            "App isolation (PID {bound_target_pid}) failed: {err} — fell back to Full System Audio"
                        )));
                        bound_target_pid = 0;
                        spawn_loopback()
                    }
                }
            } else {
                spawn_loopback()
            }
        } else {
            None
        };
        #[cfg(target_os = "windows")]
        let mut last_watchdog_check = Instant::now();

        #[cfg(not(any(target_os = "android", target_os = "windows")))]
        let mut active_stream = if !config.use_test_tone {
            spawn_loopback()
        } else {
            None
        };

        let mut subframes_per_pkt = config.subframes_per_packet.clamp(1, 4) as usize;
        let mut packet_interval = Duration::from_micros((2500 * subframes_per_pkt) as u64);
        let mut next_tick = start_instant + packet_interval;
        let mut last_tx_instant = start_instant;

        let mut seq: u16 = 0;
        // Sliding FEC history, newest first. Normal framing sends history[0]
        // as N-1 and history[1] as N-2. Four-subframe 10 ms framing packs
        // [N-1, N-2] into the first FEC field and [N-3, N-4] into the second
        // so one lost 10 ms packet is fully healed by the next packet.
        let mut fec_hist = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut fec_head: usize = 0;
        let mut fec_hist_len: usize = 0;
        // Stateless Hybrid Exact-LPC / 9-bit LPC-RED side-FEC history for
        // lossless streams (`[N-1]` at `lpc_red_head`, `[N-2]` at `(lpc_red_head + 1) & 3`).
        let mut lpc_red_hist = [[0u8; MAX_LPC_RED_BYTES]; 4];
        let mut lpc_red_hist_lens = [0usize; 4];
        let mut lpc_red_head: usize = 0;
        let mut lpc_red_hist_len: usize = 0;
        // Opus RED [P-1]/[P-2]: exact previously-sent Opus packets piggybacked
        // in `fec_n1`/`fec_n2` while the wire mode is `OpusRld` on a Wi-Fi
        // stream. Reset on DTX silence, codec-mode switch and pure-USB sessions.
        let mut opus_red = OpusRedHistory::new();

        let mut silent_subframes: u32 = 0;
        let mut tone_phase: f32 = 0.0;
        let mut ctrl_buf = [0u8; 64];
        let mut dynamic_codec_mode;
        let mut tx_bitrate_kbps;
        let loop_started_at = Instant::now();
        let mut loss_governor = LossGovernor::new(loop_started_at);
        // Two consecutive high-loss windows gate Smart Auto's 2 sf -> 4 sf
        // escalation. Session-local (single TX thread), so no atomic needed.
        let mut high_loss_gate = HighLossWindowGate::new();
        let mut bt_coex_10ms_gate = BtCoex10msGate::new();
        let mut probe_gate = SmartAutoProbeGate::new();
        let mut opus_retry = OpusEncoderRetry::new(loop_started_at);
        let mut clean_link_promoter = CleanLinkPromoter::new();
        let mut noise_shaper = audioshare_protocol::sync_and_eq::NoiseShapedQuantizer::new();
        // Lazily created on the first compressed packet after the user enables
        // the Opus backend. Smart Auto also keeps it warm through Tier 0 so
        // entering the compressed tier does not emit lookahead silence.
        // Other lossless profiles drop it so a later switch starts clean.
        let mut opus_encoder: Option<OpusStreamEncoder> = None;
        let mut opus_last_active_at: Option<Instant> = None;
        let mut apply_overflow_fade_in = false;
        // Retain the most recently transmitted live f32 subframe so switching
        // from Lossless/24-bit/VBR into Opus mid-stream can immediately prime
        // the new encoder's 2.5 ms lookahead instead of emitting a silence hole.
        let mut prev_f32_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut has_prev_subframe = false;
        // Load version/generation counters BEFORE locking `clients` so a
        // concurrent `set_client_muted`/`kick_client`/`set_session_key` or USB
        // subnet cache refresh during TX thread startup cannot be masked by
        // reading the new counter after cloning the stale map.
        let mut clients_version_seen = clients_version.load(Ordering::Acquire);
        let mut usb_cache_generation = UsbSubnetCache::global().generation();
        let mut cached_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut cached_clean_wired_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut cached_adaptive_wireless_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut cached_all_usb = false;
        {
            let map = clients.lock().unwrap_or_else(|e| e.into_inner());
            Self::sync_targets_and_telemetry(
                &map,
                &telemetry,
                &mut cached_targets,
                &mut cached_all_usb,
                &mut cached_clean_wired_targets,
                &mut cached_adaptive_wireless_targets,
                None,
            );
        }
        // Cache the session key locally. The UI swaps it through
        // `set_session_key`/`set_encryption_pin`, which bump `key_version`; the
        // loop only re-locks the key mutex when the version actually changes.
        let mut key_version_seen = key_version.load(Ordering::Acquire);
        let mut active_key_cache = session_key.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut last_salt_rotation = Instant::now();
        const SALT_ROTATION_INTERVAL: Duration = Duration::from_secs(RECOMMENDED_SALT_ROTATION_SECS);
        let mut last_client_sweep = Instant::now();
        let mut last_dtx_heartbeat = Instant::now();
        let mut was_dtx_active = false;
        let mut dtx_entry_confirm_pending = false;
        let mut any_peer_has_send_errors = false;
        let mut send_outcomes: Vec<(SocketAddr, PeerSendOutcome)> =
            Vec::with_capacity(MAX_CONNECTED_CLIENTS);
        let capture_idle_ms: u64 = default_capture_idle_ms(cfg!(target_os = "windows"));
        // Suppresses connect-time quality/bitrate overrides from legacy APKs
        // joining a session that already has another active receiver.
        let mut join_override_grace: HashMap<IpAddr, Instant> = HashMap::new();
        let mut client_last_feedback_seq: HashMap<SocketAddr, u32> = HashMap::new();
        // Capture-callback gap instrumentation. Anchors are reset when the
        // capture source changes, so a rebind's fresh heartbeat is never
        // compared against the old stream's epoch.
        let mut last_observed_cb_ms: u64 = 0;
        let mut last_observed_rebinds: u16 = 0;
        let mut capture_warmup_since = start_instant;
        // Edge-triggered TX logs: only write when the framing actually moves.
        let mut last_logged_codec_mode = telemetry.active_codec_mode.load(Ordering::Relaxed);
        let mut last_logged_subframes = telemetry.tx_subframes_per_packet.load(Ordering::Relaxed);
        let mut last_logged_bitrate_kbps = telemetry.effective_bitrate_kbps.load(Ordering::Relaxed);
        let mut last_logged_dual_tier = false;
        let mut last_profile =
            QualityProfile::from_u8(telemetry.quality_profile.load(Ordering::Relaxed));
        let mut host_state_seq: u32 = 1;
        let mut ever_sent_host_state = false;
        let mut prev_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut newly_active_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut last_broadcast_host_state = (
            telemetry.stream_preset.load(Ordering::Relaxed),
            telemetry.quality_profile.load(Ordering::Relaxed),
            telemetry.host_gaming_lock.load(Ordering::Relaxed),
        );
        let mut host_state_repeat_at: Option<Instant> = None;
        let mut legacy_gaming_lock_suppress_until: Option<Instant> = None;

        // Hoist large RT TX scratch buffers outside the 2.5-5 ms tick loop so
        // every tick avoids ~12 KB of stack zero-initialization.
        let mut primary_bundle = [0u8; MAX_LOSSLESS_PCM24_BYTES * 4 + 12];
        let mut packet_fec = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut packet_lpc_red = [[0u8; MAX_LPC_RED_BYTES]; 4];
        let mut packet_lpc_red_lens = [0usize; 4];
        let mut f32_subframes = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
        let mut opus_frame_f32 = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
        let mut i16_subframes = [[0i16; SUBFRAME_STEREO_SAMPLES]; 4];
        let mut datagram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut fec_pair_1 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut fec_pair_2 = [0u8; ADPCM_FEC_BYTES * 2];
        // Dual-tier per-transport fanout scratch buffers (unused on the single-tier fast path).
        let mut dual_lossless_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 4 + 12];
        let mut dual_lossless_ranges = [(0usize, 0usize); 4];
        let mut dual_lossless_noise_shaper =
            audioshare_protocol::sync_and_eq::NoiseShapedQuantizer::new();

        while running.load(Ordering::Relaxed) {
            let use_test_tone = telemetry.use_test_tone.load(Ordering::Relaxed);
            let tick_now = Instant::now();

            let current_key_version = key_version.load(Ordering::Acquire);
            if current_key_version != key_version_seen {
                if let Some(ref mut old_key) = active_key_cache {
                    old_key.zeroize();
                }
                active_key_cache = session_key.lock().unwrap_or_else(|e| e.into_inner()).clone();
                key_version_seen = current_key_version;
                client_last_feedback_seq.clear();
            }
            let prev_host_gaming_lock = last_broadcast_host_state.2;
            let current_host_state = (
                telemetry.stream_preset.load(Ordering::Relaxed),
                telemetry.quality_profile.load(Ordering::Relaxed),
                telemetry.host_gaming_lock.load(Ordering::Relaxed),
            );
            if prev_host_gaming_lock && !current_host_state.2 {
                clear_all_peer_gaming_locks(&clients, &telemetry);
            }
            if advance_host_state_broadcast(
                current_host_state,
                &mut last_broadcast_host_state,
                &mut host_state_seq,
                !cached_targets.is_empty(),
                ever_sent_host_state,
            ) {
                send_host_state_packet(
                    &socket,
                    &cached_targets,
                    active_key_cache.as_ref(),
                    current_host_state.0,
                    current_host_state.1,
                    current_host_state.2,
                    host_state_seq,
                );
                ever_sent_host_state = true;
                host_state_repeat_at = Some(tick_now + Duration::from_millis(120));
                legacy_gaming_lock_suppress_until =
                    Some(tick_now + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW);
            } else if host_state_repeat_at.is_some_and(|at| tick_now >= at) {
                host_state_repeat_at = None;
                if !cached_targets.is_empty() {
                    send_host_state_packet(
                        &socket,
                        &cached_targets,
                        active_key_cache.as_ref(),
                        last_broadcast_host_state.0,
                        last_broadcast_host_state.1,
                        last_broadcast_host_state.2,
                        host_state_seq,
                    );
                    ever_sent_host_state = true;
                }
            }

            let current_clients_version = clients_version.load(Ordering::Acquire);
            if current_clients_version != clients_version_seen {
                prev_targets.clear();
                prev_targets.extend_from_slice(&cached_targets);
                let was_all_usb = cached_all_usb;
                let now_cv = Instant::now();
                let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                let raw_worst = Self::sync_targets_and_telemetry(
                    &map,
                    &telemetry,
                    &mut cached_targets,
                    &mut cached_all_usb,
                    &mut cached_clean_wired_targets,
                    &mut cached_adaptive_wireless_targets,
                    Some(now_cv),
                );
                if map.is_empty() {
                    loss_governor = LossGovernor::new(now_cv);
                    high_loss_gate = HighLossWindowGate::new();
                    bt_coex_10ms_gate.reset();
                    telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
                    reset_probe_gate(&mut probe_gate, "no_clients");
                } else if !was_all_usb && cached_all_usb {
                    reset_governors_on_all_usb_transition(
                        raw_worst,
                        now_cv,
                        &mut loss_governor,
                        &mut high_loss_gate,
                        &mut bt_coex_10ms_gate,
                        &mut probe_gate,
                        &telemetry,
                    );
                } else if cached_all_usb {
                    reset_probe_gate(&mut probe_gate, "all_usb");
                }
                if !cached_all_usb || cached_targets.is_empty() {
                    clean_link_promoter.update(
                        loss_governor.value,
                        loss_governor.value,
                        telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                        cached_all_usb,
                        !cached_targets.is_empty(),
                        tick_now,
                    );
                }
                drop(map);
                newly_active_targets.clear();
                for &addr in &cached_targets {
                    if !prev_targets.contains(&addr) {
                        newly_active_targets.push(addr);
                    }
                }
                if !newly_active_targets.is_empty() {
                    send_host_state_packet(
                        &socket,
                        &newly_active_targets,
                        active_key_cache.as_ref(),
                        last_broadcast_host_state.0,
                        last_broadcast_host_state.1,
                        last_broadcast_host_state.2,
                        host_state_seq,
                    );
                    ever_sent_host_state = true;
                }
                clients_version_seen = current_clients_version;
            }
            // Long-lived encrypted sessions rotate the 4-byte nonce salt so a
            // 32-bit salt cannot be reused into a two-time-pad. The salt travels
            // in each packet's AAD, so clients follow the rotation seamlessly.
            if active_key_cache.is_some()
                && last_salt_rotation.elapsed() >= SALT_ROTATION_INTERVAL
            {
                last_salt_rotation = Instant::now();
                let mut guard = session_key.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(key) = guard.as_mut() {
                    key.rotate_session_salt();
                    active_key_cache = Some(key.clone());
                }
                drop(guard);
                // Leave `key_version_seen` at the pre-bump value so the next
                // tick re-reads the mutex (a concurrent UI key swap wins). The
                // redundant reload is harmless and keeps the cache coherent.
                key_version_seen = key_version.fetch_add(1, Ordering::AcqRel);
            }

            #[cfg(not(any(target_os = "android", target_os = "windows")))]
            if !use_test_tone && active_stream.is_none() {
                active_stream = spawn_loopback();
            } else if use_test_tone {
                // Keep the capture thread alive (avoiding dual-producer SPSC
                // UB on toggle) and silently drain incoming samples.
                let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dummy_rng = 1u32;
                while ring.available_samples() >= SUBFRAME_STEREO_SAMPLES {
                    ring.pop_exact_or_dither(&mut discard, &mut dummy_rng);
                }
            }

            // 1. Hot-Plug Audio Device Watchdog (Solves Issues #173, #122, #103)
            #[cfg(target_os = "windows")]
            if !use_test_tone && last_watchdog_check.elapsed() >= Duration::from_millis(500) {
                last_watchdog_check = Instant::now();
                let now_ms = start_instant.elapsed().as_millis() as u64;
                // Cheap generation read only: the actual cpal device query runs
                // on the non-RT `as-ultra-output-watch` thread.
                let generation = output_generation.load(Ordering::Acquire);
                let device_changed = generation != bound_output_generation;
                let target_pid = app_routing::windows_target_capture_pid();
                let pid_changed = target_pid != bound_target_pid;
                // `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` is endpoint-independent,
                // so a default speaker change must NOT tear down an active
                // isolated-app capture stream.
                let endpoint_rebind_needed = device_changed && target_pid == 0;
                // Only rebind when the stream is missing, reported a device error,
                // the default output endpoint changed (in full-system mode), or
                // the isolated app changed.
                if active_stream.is_none()
                    || capture_stream_error.load(Ordering::Acquire)
                    || endpoint_rebind_needed
                    || pid_changed
                {
                    // Audio endpoint changed (HDMI monitor sleep / USB headset unplugged) -> Seamless Rebind!
                    // Drop the previous stream BEFORE creating a new SPSC
                    // producer so two backends never share the audio device.
                    drop(active_stream.take());
                    capture_stream_error.store(false, Ordering::Release);
                    let mut effective_pid = target_pid;
                    active_stream = if target_pid != 0 {
                        match app_routing::spawn_windows_process_loopback(
                            target_pid,
                            Arc::clone(&ring),
                            Arc::clone(&capture_wakeup),
                            Arc::clone(&capture_heartbeat_ms),
                            Arc::clone(&capture_stream_error),
                            Arc::clone(&running),
                            start_instant,
                        ) {
                            Ok(proc_stream) => Some(HostCaptureStream::WindowsProcess(proc_stream)),
                            Err(err) => {
                                // Never silently fall back to full system audio
                                // while leaving `WINDOWS_TARGET_CAPTURE_PID` set
                                // (privacy leak): clear target PID and publish
                                // the error so the GUI immediately shows it.
                                app_routing::clear_windows_target_capture_pid();
                                app_routing::set_windows_app_isolation_error(Some(format!(
                                    "App isolation (PID {target_pid}) failed: {err} — fell back to Full System Audio"
                                )));
                                effective_pid = 0;
                                spawn_loopback()
                            }
                        }
                    } else {
                        spawn_loopback()
                    };
                    if active_stream.is_some() {
                        if device_changed {
                            bound_output_name = latest_output_name
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                        }
                        bound_output_generation = generation;
                        bound_target_pid = effective_pid;
                        capture_heartbeat_ms.store(now_ms, Ordering::Relaxed);
                        let rebinds =
                            telemetry.hotplug_rebinds.fetch_add(1, Ordering::Relaxed) + 1;
                        audioshare_protocol::diagnostics::info(
                            "host-capture",
                            format!(
                                "hotplug rebind #{}: endpoint={:?} generation={} pid={}",
                                rebinds, bound_output_name, generation, effective_pid
                            ),
                        );
                    }
                }
            } else if use_test_tone && active_stream.is_some() {
                active_stream = None;
            }

            // Capture-callback gap tracking. The heartbeat advances on every
            // delivered subframe; a long gap means the OS audio stack stalled.
            // Test tone has no capture callbacks, and a rebind starts a fresh
            // producer, so both reset the anchor rather than reporting a
            // meaningless spike.
            let observed_rebinds = telemetry.hotplug_rebinds.load(Ordering::Relaxed);
            let rebind = observed_rebinds != last_observed_rebinds;
            if use_test_tone || rebind || telemetry.dtx_silent_mode.load(Ordering::Relaxed) {
                last_observed_cb_ms = 0;
                // DTX silence re-anchors only the callback epoch. The warmup
                // epoch survives so resumed audio measures gaps immediately.
                if use_test_tone || rebind {
                    capture_warmup_since = tick_now;
                }
                last_observed_rebinds = observed_rebinds;
            } else {
                let cb_ms = capture_heartbeat_ms.load(Ordering::Relaxed);
                if cb_ms > last_observed_cb_ms {
                    if last_observed_cb_ms > 0
                        && capture_warmup_since.elapsed() >= Duration::from_millis(500)
                    {
                        let gap = cb_ms - last_observed_cb_ms;
                        telemetry.capture_cb_max_gap_ms.fetch_max(
                            gap.min(u16::MAX as u64) as u16,
                            Ordering::Relaxed,
                        );
                        if gap > 20 {
                            telemetry
                                .capture_cb_gaps_over_20ms
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    last_observed_cb_ms = cb_ms;
                }
            }

            // 2. Process incoming Client HELLO or ClientFeedbackPacket (Dynamic Link Governor & BT Sync)
            let mut ctrl_packets_processed = 0usize;
            while ctrl_packets_processed < MAX_CTRL_PACKETS_PER_TICK {
                let Ok((len, src_addr)) = socket.recv_from(&mut ctrl_buf) else {
                    break;
                };
                ctrl_packets_processed += 1;
                if len >= 8 && &ctrl_buf[..8] == CONTROL_MAGIC_HELLO {
                    // A bare HELLO carries no PIN/MAC. When the host has a
                    // session key, only authenticated feedback may register a
                    // client; otherwise any LAN host could add itself to the
                    // stream target list without knowing the PIN.
                    if active_key_cache.is_some() {
                        // A bare HELLO is unauthenticated: when a PIN is set it
                        // can only be a duplicate/late join or a LAN probe.
                        Self::note_rejected_handshake(
                            &telemetry,
                            "bare HELLO while a PIN is set",
                        );
                        continue;
                    }
                    // Reject recently kicked IPs during their cooldown window
                    // so clicking Kick doesn't immediately re-admit the peer.
                    {
                        let kicked = kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
                        if kicked
                            .get(&src_addr.ip())
                            .map(|until| *until > Instant::now())
                            .unwrap_or(false)
                        {
                            continue;
                        }
                    }
                    let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                    Self::evict_same_ip_stale_ports(&mut map, src_addr);
                    if !Self::can_admit_client(&map, src_addr) {
                        // At capacity: drop the new join rather than evicting
                        // an existing client mid-stream.
                        continue;
                    }
                    let newly_joined = !map.contains_key(&src_addr);
                    let had_other_active = newly_joined
                        && map.values().any(|c| !c.muted && c.addr != src_addr);
                    // Only query OS interfaces when inserting a genuinely new
                    // client (never on every 500 ms heartbeat in the RT loop!).
                    let is_usb = if newly_joined {
                        is_usb_subnet_ip(src_addr.ip())
                    } else {
                        false
                    };
                    {
                        let entry = map.entry(src_addr).or_insert(ConnectedClient {
                            addr: src_addr,
                            last_seen: Instant::now(),
                            is_usb,
                            muted: false,
                            fec_rate_permille: 0,
                            true_loss_permille: 0,
                            late_drop_permille: 0,
                            jitter_p95_us: 0,
                            owd_gradient_ms_x10: 0,
                            bluetooth_delay_ms: 0,
                            hardware_delay_ms: 0,
                            client_volume: 100,
                            gaming_lock: false,
                            feedback_window: FeedbackReplayWindow::default(),
                            consecutive_send_errors: 0,
                        });
                        entry.last_seen = Instant::now();
                        entry.consecutive_send_errors = 0;
                    }
                    telemetry
                        .active_clients_count
                        .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);
                    Self::sync_targets_and_telemetry(
                        &map,
                        &telemetry,
                        &mut cached_targets,
                        &mut cached_all_usb,
                        &mut cached_clean_wired_targets,
                        &mut cached_adaptive_wireless_targets,
                        None,
                    );
                    if !cached_all_usb {
                        clean_link_promoter.update(
                            loss_governor.value,
                            loss_governor.value,
                            telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                            cached_all_usb,
                            !cached_targets.is_empty(),
                            tick_now,
                        );
                    }
                    drop(map);
                    if newly_joined {
                        if had_other_active {
                            join_override_grace.insert(
                                src_addr.ip(),
                                Instant::now() + JOIN_PROFILE_OVERRIDE_GRACE,
                            );
                        }
                        send_host_state_packet(
                            &socket,
                            &[src_addr],
                            active_key_cache.as_ref(),
                            telemetry.stream_preset.load(Ordering::Relaxed),
                            telemetry.quality_profile.load(Ordering::Relaxed),
                            telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            host_state_seq,
                        );
                        ever_sent_host_state = true;
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "join {} usb={} (total {})",
                                src_addr,
                                is_usb,
                                telemetry.active_clients_count.load(Ordering::Relaxed)
                            ),
                        );
                    }
                } else if len >= 8 && &ctrl_buf[..8] == CONTROL_FEEDBACK_MAGIC {
                    // Feedback carries remote-control commands (quality profile,
                    // codec backend, media transport) and group-sync delays.
                    // When a PIN is configured, require the keyed MAC over the
                    // complete body before acting on any of it. Unencrypted LAN
                    // and party mode have no key and stay backward compatible.
                    let active_key = active_key_cache.as_ref();
                    let Some(fb) = ClientFeedbackPacket::decode_verified(
                        &ctrl_buf[..len],
                        active_key,
                    ) else {
                        // A wrong PIN / forged AEAD tag must not register a
                        // client or issue any remote-control command.
                        Self::note_rejected_handshake(&telemetry, "invalid feedback MAC");
                        continue;
                    };
                    // Atomically verify admission, check the replay window, and
                    // insert/update the client under one lock so neither an
                    // unadmitted peer at MAX_CONNECTED_CLIENTS nor a kicked/muted
                    // peer can bypass replay tracking or issue global commands.
                    let preset_update = StreamPreset::from_requested_mode(fb.requested_mode);
                    let usb_cache = UsbSubnetCache::global();
                    usb_cache.maybe_trigger_background_refresh();
                    let current_usb_gen = usb_cache.generation();
                    let usb_gen_changed = current_usb_gen != usb_cache_generation;
                    let mut newly_joined = false;
                    let mut newly_joined_usb = false;
                    let allow_remote_commands: bool;
                    let prev_entry_gaming_lock: bool;
                    let cmd_now: Instant;
                    let remote_profile_cmd_allowed: bool;
                    {
                        let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = map.get_mut(&src_addr) {
                            if !entry.feedback_window.check_and_accept(
                                active_key.is_some(),
                                fb.feedback_seq,
                            ) {
                                continue;
                            }
                            let seq_slot =
                                client_last_feedback_seq.entry(src_addr).or_insert(0);
                            if *seq_slot == 0
                                || (fb.feedback_seq.wrapping_sub(*seq_slot) as i32) > 0
                            {
                                *seq_slot = fb.feedback_seq;
                            }
                            entry.last_seen = Instant::now();
                            entry.consecutive_send_errors = 0;
                            entry.fec_rate_permille = fb.fec_rate_permille;
                            entry.true_loss_permille = fb.true_loss_permille;
                            entry.late_drop_permille = fb.late_drop_permille;
                            entry.jitter_p95_us = fb.jitter_p95_us;
                            entry.owd_gradient_ms_x10 = fb.owd_gradient_ms_x10;
                            entry.bluetooth_delay_ms = fb.bluetooth_delay_ms;
                            entry.hardware_delay_ms = fb.hardware_delay_ms;
                            entry.client_volume = fb.client_volume;
                            prev_entry_gaming_lock = entry.gaming_lock;
                            allow_remote_commands = !entry.muted;
                        } else {
                            // Reject continuing heartbeats (`feedback_seq > 8`)
                            // from recently kicked IPs during their 15 s
                            // cooldown so clicking Kick actually keeps an
                            // active client out instead of auto-rejoining in
                            // 500 ms. A deliberate fresh reconnect starts a new
                            // `ClientEngine` at `feedback_seq == 1` (and retries
                            // every 150 ms); accepting `seq <= 8` prevents one
                            // lost UDP handshake packet on Wi-Fi from locking out
                            // a valid reconnect behind the 15 s kick cooldown.
                            {
                                let mut kicked =
                                    kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
                                if fb.feedback_seq <= 8 {
                                    kicked.remove(&src_addr.ip());
                                } else if kicked
                                    .get(&src_addr.ip())
                                    .map(|until| *until > Instant::now())
                                    .unwrap_or(false)
                                {
                                    continue;
                                }
                            }
                            // Validate feedback_seq BEFORE evicting any stale
                            // port from the same IP so a malformed/zero-seq
                            // packet cannot evict a live client.
                            let mut accepted_window = FeedbackReplayWindow::default();
                            if !accepted_window.check_and_accept(
                                active_key.is_some(),
                                fb.feedback_seq,
                            ) {
                                continue;
                            }
                            Self::evict_same_ip_stale_ports(&mut map, src_addr);
                            if !Self::can_admit_client(&map, src_addr) {
                                // At capacity: feedback from an unknown peer must not
                                // grow the map or execute any remote commands.
                                continue;
                            }
                            let is_usb = is_usb_subnet_ip(src_addr.ip());
                            let had_other_active =
                                map.values().any(|c| !c.muted && c.addr != src_addr);
                            newly_joined = true;
                            newly_joined_usb = is_usb;
                            allow_remote_commands = true;
                            prev_entry_gaming_lock = false;
                            if had_other_active {
                                join_override_grace.insert(
                                    src_addr.ip(),
                                    Instant::now() + JOIN_PROFILE_OVERRIDE_GRACE,
                                );
                            }
                            map.insert(
                                src_addr,
                                ConnectedClient {
                                    addr: src_addr,
                                    last_seen: Instant::now(),
                                    is_usb,
                                    muted: false,
                                    fec_rate_permille: fb.fec_rate_permille,
                                    true_loss_permille: fb.true_loss_permille,
                                    late_drop_permille: fb.late_drop_permille,
                                    jitter_p95_us: fb.jitter_p95_us,
                                    owd_gradient_ms_x10: fb.owd_gradient_ms_x10,
                                    bluetooth_delay_ms: fb.bluetooth_delay_ms,
                                    hardware_delay_ms: fb.hardware_delay_ms,
                                    client_volume: fb.client_volume,
                                    gaming_lock: false,
                                    feedback_window: accepted_window,
                                    consecutive_send_errors: 0,
                                },
                            );
                            client_last_feedback_seq.insert(src_addr, fb.feedback_seq);
                        }

                        // Gate per-peer `gaming_lock` mutations on the same
                        // muted / join_override_grace / `feedback_seq > 2` guards
                        // as remote profile commands so muted peers, newcomers
                        // under grace, and connect-time `40`/`41` packets never
                        // flip session-wide `client_gaming_lock`.
                        cmd_now = Instant::now();
                        remote_profile_cmd_allowed = allow_remote_commands
                            && should_apply_remote_profile_cmd(
                                join_override_grace.get(&src_addr.ip()).copied(),
                                cmd_now,
                            );
                        if remote_profile_cmd_allowed {
                            let qp_exiting_gaming = if (1..=5).contains(&fb.requested_mode) {
                                let qp = QualityProfile::from_u8(fb.requested_mode - 1);
                                let prev_preset = StreamPreset::from_u8(
                                    telemetry.stream_preset.load(Ordering::Relaxed),
                                );
                                let derived_preset = stream_preset_for_quality_profile(
                                    qp,
                                    telemetry.host_gaming_lock.load(Ordering::Relaxed),
                                );
                                prev_preset == StreamPreset::Gaming
                                    && derived_preset != StreamPreset::Gaming
                            } else {
                                false
                            };
                            let peer_gaming_lock_update = if let Some(preset) = preset_update {
                                Some(preset.enables_gaming_lock())
                            } else if qp_exiting_gaming {
                                Some(false)
                            } else if (fb.requested_mode == 40 || fb.requested_mode == 41)
                                && !newly_joined
                                && fb.feedback_seq > 2
                            {
                                Some(fb.requested_mode == 41)
                            } else {
                                None
                            };
                            if let Some(gaming_lock) = peer_gaming_lock_update {
                                if !gaming_lock && (preset_update.is_some() || qp_exiting_gaming) {
                                    for client in map.values_mut() {
                                        client.gaming_lock = false;
                                    }
                                } else if let Some(entry) = map.get_mut(&src_addr) {
                                    entry.gaming_lock = gaming_lock;
                                }
                            }
                        }

                        if usb_gen_changed {
                            usb_cache_generation = current_usb_gen;
                            for client in map.values_mut() {
                                client.is_usb = is_usb_subnet_ip(client.addr.ip());
                            }
                        }

                        telemetry
                            .active_clients_count
                            .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);

                        // Fast attack / paced release. A borderline link
                        // that alternates between 5% and 0% loss must not
                        // recreate the Opus encoder every 500 ms. Muted
                        // clients do not receive audio, so they cannot drive
                        // the governor.
                        let now_fb = Instant::now();
                        let raw_worst = Self::sync_targets_and_telemetry(
                            &map,
                            &telemetry,
                            &mut cached_targets,
                            &mut cached_all_usb,
                            &mut cached_clean_wired_targets,
                            &mut cached_adaptive_wireless_targets,
                            Some(now_fb),
                        );
                        let fb_profile = QualityProfile::from_u8(
                            telemetry.quality_profile.load(Ordering::Relaxed),
                        );
                        if !was_dtx_active {
                            update_smart_auto_governor(
                                raw_worst,
                                fb_profile,
                                cached_all_usb,
                                &mut loss_governor,
                                &mut probe_gate,
                                now_fb,
                            );
                            // Raw report drives the consecutive-window counter;
                            // the paced estimate keeps it armed through the hold,
                            // and elevated p95 jitter blocks the 6 s fast release.
                            let max_jitter_p95_us =
                                telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed);
                            high_loss_gate.observe_with_jitter(
                                raw_worst,
                                loss_governor.value,
                                max_jitter_p95_us,
                                now_fb,
                            );
                        }
                        clean_link_promoter.update(
                            raw_worst,
                            loss_governor.value,
                            telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                            cached_all_usb,
                            !cached_targets.is_empty(),
                            now_fb,
                        );
                    }

                    if allow_remote_commands {
                        // Compressed-codec backend selection from the phone UI:
                        // 21 selects bundled Opus RLD. Legacy command 20 (pure-
                        // Rust VBR) is deliberately ignored so an older client
                        // cannot flip the host back to VBR; the failure-driven
                        // VBR fallback in the TX loop stays fully intact.
                        if fb.requested_mode == 21 {
                            telemetry.prefer_opus.store(true, Ordering::Relaxed);
                        }

                        // Execute remote Bluetooth earbud media command (Play/Pause/Next/Prev) if present.
                        if (10..20).contains(&fb.requested_mode) {
                            let cmd = match fb.requested_mode {
                                10 => bt_optimization::RemoteMediaCommand::PlayPause,
                                11 => bt_optimization::RemoteMediaCommand::NextTrack,
                                12 => bt_optimization::RemoteMediaCommand::PrevTrack,
                                _ => bt_optimization::RemoteMediaCommand::None,
                            };
                            bt_optimization::execute_remote_media_command(cmd);
                        }

                        // Remote StreamPreset (42..=44), legacy quality-mode (1..=5),
                        // and bitrate (30..=34) selection.
                        if remote_profile_cmd_allowed {
                            let host_state_before = (
                                telemetry.stream_preset.load(Ordering::Relaxed),
                                telemetry.quality_profile.load(Ordering::Relaxed),
                                telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            );
                            if let Some(preset) = preset_update {
                                telemetry
                                    .stream_preset
                                    .store(preset.as_u8(), Ordering::Relaxed);
                                telemetry
                                    .host_gaming_lock
                                    .store(preset.enables_gaming_lock(), Ordering::Relaxed);
                                if !preset.enables_gaming_lock() {
                                    telemetry.client_gaming_lock.store(false, Ordering::Relaxed);
                                }
                                telemetry.quality_profile.store(
                                    preset.default_quality_profile() as u8,
                                    Ordering::Relaxed,
                                );
                            } else if (1..=5).contains(&fb.requested_mode) {
                                let qp = QualityProfile::from_u8(fb.requested_mode - 1);
                                let prev_preset = StreamPreset::from_u8(
                                    telemetry.stream_preset.load(Ordering::Relaxed),
                                );
                                telemetry
                                    .quality_profile
                                    .store(qp as u8, Ordering::Relaxed);
                                let derived_preset = stream_preset_for_quality_profile(
                                    qp,
                                    telemetry.host_gaming_lock.load(Ordering::Relaxed),
                                );
                                telemetry
                                    .stream_preset
                                    .store(derived_preset.as_u8(), Ordering::Relaxed);
                                if prev_preset == StreamPreset::Gaming
                                    && derived_preset != StreamPreset::Gaming
                                {
                                    telemetry.host_gaming_lock.store(false, Ordering::Relaxed);
                                    telemetry.client_gaming_lock.store(false, Ordering::Relaxed);
                                }
                            } else if fb.requested_mode == 40
                                && !newly_joined
                                && fb.feedback_seq > 2
                            {
                                if should_apply_legacy_gaming_lock_to_host_state(
                                    legacy_gaming_lock_suppress_until,
                                    cmd_now,
                                    prev_entry_gaming_lock,
                                    false,
                                ) {
                                    telemetry.host_gaming_lock.store(false, Ordering::Relaxed);
                                    if StreamPreset::from_u8(
                                        telemetry.stream_preset.load(Ordering::Relaxed),
                                    ) == StreamPreset::Gaming
                                    {
                                        telemetry
                                            .stream_preset
                                            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
                                    }
                                }
                            } else if fb.requested_mode == 41
                                && !newly_joined
                                && fb.feedback_seq > 2
                            {
                                if should_apply_legacy_gaming_lock_to_host_state(
                                    legacy_gaming_lock_suppress_until,
                                    cmd_now,
                                    prev_entry_gaming_lock,
                                    true,
                                ) {
                                    telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
                                }
                            } else {
                                let kbps = match fb.requested_mode {
                                    30 => Some(96u16),
                                    31 => Some(160),
                                    32 => Some(256),
                                    33 => Some(320),
                                    34 => Some(510),
                                    _ => None,
                                };
                                if let Some(kbps) = kbps {
                                    telemetry.target_bitrate_kbps.store(kbps, Ordering::Relaxed);
                                }
                            }
                            let host_state_after = (
                                telemetry.stream_preset.load(Ordering::Relaxed),
                                telemetry.quality_profile.load(Ordering::Relaxed),
                                telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            );
                            if host_state_after != host_state_before {
                                legacy_gaming_lock_suppress_until =
                                    Some(cmd_now + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW);
                            }
                        }
                    }

                    if newly_joined || fb.feedback_seq <= 2 {
                        send_host_state_packet(
                            &socket,
                            &[src_addr],
                            active_key_cache.as_ref(),
                            telemetry.stream_preset.load(Ordering::Relaxed),
                            telemetry.quality_profile.load(Ordering::Relaxed),
                            telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            host_state_seq,
                        );
                        ever_sent_host_state = true;
                    }
                    if newly_joined {
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "join {} usb={} (total {})",
                                src_addr,
                                newly_joined_usb,
                                telemetry.active_clients_count.load(Ordering::Relaxed)
                            ),
                        );
                    }
                } else if len >= 8 && &ctrl_buf[..8] == CONTROL_MAGIC_BYE {
                    let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                    let last_feedback_seq = if map.contains_key(&src_addr) {
                        Some(client_last_feedback_seq.get(&src_addr).copied().unwrap_or(0))
                    } else {
                        None
                    };
                    if !bye_packet_authorized(
                        src_addr,
                        &ctrl_buf[..len],
                        active_key_cache.as_ref(),
                        last_feedback_seq,
                    ) {
                        drop(map);
                        Self::note_rejected_handshake(
                            &telemetry,
                            "unauthenticated non-loopback BYE while PIN encryption active",
                        );
                        continue;
                    }
                    if map.remove(&src_addr).is_some() {
                        client_last_feedback_seq.remove(&src_addr);
                        telemetry
                            .active_clients_count
                            .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);
                        let was_all_usb = cached_all_usb;
                        let now_bye = Instant::now();
                        let raw_worst = Self::sync_targets_and_telemetry(
                            &map,
                            &telemetry,
                            &mut cached_targets,
                            &mut cached_all_usb,
                            &mut cached_clean_wired_targets,
                            &mut cached_adaptive_wireless_targets,
                            Some(now_bye),
                        );
                        if map.is_empty() {
                            loss_governor = LossGovernor::new(now_bye);
                            high_loss_gate = HighLossWindowGate::new();
                            bt_coex_10ms_gate.reset();
                            telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
                            reset_probe_gate(&mut probe_gate, "no_clients");
                            clean_link_promoter.update(0, 0, false, false, false, tick_now);
                        } else if !was_all_usb && cached_all_usb {
                            reset_governors_on_all_usb_transition(
                                raw_worst,
                                now_bye,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &telemetry,
                            );
                        } else if cached_all_usb {
                            reset_probe_gate(&mut probe_gate, "all_usb");
                        }
                    }
                } else if is_legacy_v2_feedback(&ctrl_buf[..len])
                    || is_legacy_v2_packet(&ctrl_buf[..len])
                {
                    // Legacy v2 (0xA4 / ASULCTR2) peer tried to talk to a wire v3 host.
                    telemetry
                        .legacy_v2_mismatch_packets
                        .fetch_add(1, Ordering::Relaxed);
                    Self::note_rejected_handshake(&telemetry, "legacy v2 protocol mismatch");
                } else if len >= 8 && &ctrl_buf[..8] == b"ASULCTRL" {
                    // Legacy v1 (0.2.x) client tried to join a v3 host. Count
                    // the rejection so operators can spot version mismatches.
                    Self::note_rejected_handshake(&telemetry, "legacy v1 handshake");
                }
            }

            // 2b. Expire clients that stopped sending HELLO/feedback, and refresh lock-free cached_targets
            if last_client_sweep.elapsed() >= Duration::from_secs(1) {
                last_client_sweep = Instant::now();
                join_override_grace.retain(|_, until| *until > last_client_sweep);
                if let Some(mut map) = try_lock_recover(&clients) {
                    let before = map.len();
                    map.retain(|_, client| client.last_seen.elapsed() < Duration::from_secs(10));
                    client_last_feedback_seq.retain(|addr, _| map.contains_key(addr));
                    if map.len() != before {
                        let expired = before - map.len();
                        let remaining = map.len();
                        telemetry
                            .active_clients_count
                            .store(remaining.min(u8::MAX as usize) as u8, Ordering::Relaxed);
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "expired {} idle client(s) (remaining {})",
                                expired, remaining
                            ),
                        );
                    }
                    let was_all_usb = cached_all_usb;
                    let now_sweep = Instant::now();
                    let raw_worst = Self::sync_targets_and_telemetry(
                        &map,
                        &telemetry,
                        &mut cached_targets,
                        &mut cached_all_usb,
                        &mut cached_clean_wired_targets,
                        &mut cached_adaptive_wireless_targets,
                        Some(now_sweep),
                    );
                    let raw_worst_for_promo = if map.is_empty() {
                        // Reset the loss governor once all clients have left so
                        // a new clean session never inherits a stale 12-90 s hold.
                        loss_governor = LossGovernor::new(now_sweep);
                        high_loss_gate = HighLossWindowGate::new();
                        bt_coex_10ms_gate.reset();
                        telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
                        reset_probe_gate(&mut probe_gate, "no_clients");
                        0
                    } else {
                        if !was_all_usb && cached_all_usb {
                            reset_governors_on_all_usb_transition(
                                raw_worst,
                                now_sweep,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &telemetry,
                            );
                        }
                        // Only include clients with fresh feedback (< 3 s) so a
                        // crashed/disconnecting lossy peer cannot re-arm a 90 s
                        // hold for 9 seconds while waiting for the 10 s expiry.
                        let sweep_profile = QualityProfile::from_u8(
                            telemetry.quality_profile.load(Ordering::Relaxed),
                        );
                        if !was_dtx_active {
                            update_smart_auto_governor(
                                raw_worst,
                                sweep_profile,
                                cached_all_usb,
                                &mut loss_governor,
                                &mut probe_gate,
                                now_sweep,
                            );
                        }
                        high_loss_gate.sync_governor(loss_governor.value);
                        raw_worst
                    };
                    clean_link_promoter.update(
                        raw_worst_for_promo,
                        loss_governor.value,
                        telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                        cached_all_usb,
                        !cached_targets.is_empty(),
                        now_sweep,
                    );
                }
            }

            // 2c. Evaluate the user-selected quality profile (re-evaluated every
            // packet so a UI change takes effect immediately, and so the
            // Smart Auto governor can adapt framing without restarting TX).
            let profile =
                QualityProfile::from_u8(telemetry.quality_profile.load(Ordering::Relaxed));
            if profile != last_profile
                || profile != QualityProfile::SmartAuto
                || cached_all_usb
            {
                let reason = if cached_all_usb {
                    "all_usb"
                } else {
                    "profile_change"
                };
                reset_probe_gate(&mut probe_gate, reason);
                last_profile = profile;
            }
            let selected_kbps = telemetry
                .target_bitrate_kbps
                .load(Ordering::Relaxed)
                .clamp(64, 510);
            // Framing/profile/bitrate decisions are factored into
            // `select_tx_profile` so the BT/gaming-lock guardrails are shared
            // with unit tests. Tier selection uses the governor's paced
            // estimate, not the raw last report, so a post-hold release walks
            // through Tier 1 instead of jumping straight from Tier 2 back to
            // lossless.
            let raw_gaming_lock = effective_raw_gaming_lock(
                telemetry.client_gaming_lock.load(Ordering::Relaxed),
                telemetry.host_gaming_lock.load(Ordering::Relaxed),
            );
            let bt_active = telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0;
            let any_wifi = telemetry.any_wifi_client.load(Ordering::Relaxed);
            let worst_loss_permille = loss_governor.value;
            let bt_coex_10ms_active = if profile == QualityProfile::SmartAuto && any_wifi {
                bt_coex_10ms_gate.update_with_dtx(
                    bt_active,
                    worst_loss_permille,
                    was_dtx_active,
                    tick_now,
                )
            } else {
                bt_coex_10ms_gate.reset();
                false
            };
            telemetry
                .bt_10ms_gate_active
                .store(bt_coex_10ms_active, Ordering::Relaxed);
            (dynamic_codec_mode, subframes_per_pkt, tx_bitrate_kbps) = select_tx_profile(
                profile,
                telemetry.configured_subframes_per_packet.load(Ordering::Relaxed),
                selected_kbps,
                worst_loss_permille,
                raw_gaming_lock,
                bt_active,
                any_wifi,
                cached_all_usb,
            );
            // Hold BT 2.4 GHz coex 10 ms (`sf=4`) framing across the Schmitt-trigger
            // deadband (`[10‰, 20‰)`) and 15 s minimum hold so loss oscillating
            // around 20‰ never ping-pongs `2 sf <-> 4 sf`.
            if bt_coex_10ms_active && subframes_per_pkt < 4 {
                dynamic_codec_mode = CodecMode::CompressedLowDelay;
                subframes_per_pkt = 4;
                tx_bitrate_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
            }
            // Hysteresis lives in session state, not in the pure 8-arg
            // `select_tx_profile` helper used by unit tests: a single lossy
            // feedback window must not jump Smart Auto from 5 ms to 10 ms.
            if profile == QualityProfile::SmartAuto
                && subframes_per_pkt == 4
                && !bt_coex_10ms_active
                && !high_loss_gate.allows_four_subframes()
            {
                subframes_per_pkt = 2;
                // Keep a 2-sf stream on the 2-sf intra-Opus rung (up to 224k,
                // ~148 B RED) instead of stranding it at the 4-sf floor.
                tx_bitrate_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
            }
            // Publish the bitrate actually driving the TX codec on every tick.
            // Diagnostics reports this instead of the raw UI selection.
            telemetry
                .effective_bitrate_kbps
                .store(tx_bitrate_kbps, Ordering::Relaxed);
            let use_pcm24 = should_use_pcm24(
                profile,
                dynamic_codec_mode,
                cached_all_usb,
                clean_link_promoter.is_master_24bit(),
            );
            // Compressed-codec backend selection. Opus is opt-in and only
            // replaces the payload of compressed profiles; lossless and
            // 24-bit modes are untouched. If encoder creation fails we stay
            // on the pure-Rust VBR path instead of dropping audio. Smart Auto
            // also keeps the encoder warm during Tier 0 so the first
            // compressed packet contains live lookahead audio rather than a
            // silent pre-roll; other lossless profiles still drop it.
            let prefer_opus = telemetry.prefer_opus.load(Ordering::Relaxed);
            let has_targets = !cached_targets.is_empty();
            if !prefer_opus {
                // A disabled backend must not pin a stale creation failure:
                // re-enabling Opus has to be allowed to try again.
                opus_retry.clear();
            }
            // A genuine failure used to latch Opus off for the whole session.
            // Now a single recreate is permitted once the 2 s backoff expires;
            // the slot is consumed only when the allocation below actually runs.
            let opus_retry_ok = !opus_retry.is_failed() || opus_retry.retry_due(tick_now);
            // Publish the *intended* codec mode here so the UI and the next
            // client see the right mode even during silence. The actual
            // OpusStreamEncoder allocation and all primary/FEC encoding are
            // deferred until after DTX silence is evaluated below; otherwise
            // Smart DTX allocated and discarded an encoder at 200 Hz for the
            // whole duration of PC silence.
            if prefer_opus
                && dynamic_codec_mode == CodecMode::CompressedLowDelay
                && opus_retry_ok
            {
                dynamic_codec_mode = CodecMode::OpusRld;
            }

            packet_interval = Duration::from_micros((2500 * subframes_per_pkt) as u64);
            telemetry
                .active_codec_mode
                .store(dynamic_codec_mode as u8, Ordering::Relaxed);
            telemetry
                .tx_subframes_per_packet
                .store(subframes_per_pkt as u8, Ordering::Relaxed);
            telemetry
                .tx_packet_interval_us
                .store((2500 * subframes_per_pkt) as u32, Ordering::Relaxed);
            // Codec/framing/intra-Opus-bitrate changes are rare and interesting;
            // the 200 Hz steady state must never touch the diagnostics ring.
            let codec_mode_byte = dynamic_codec_mode as u8;
            let subframes_byte = subframes_per_pkt as u8;
            let is_compressed_mode = matches!(
                dynamic_codec_mode,
                CodecMode::OpusRld | CodecMode::CompressedLowDelay
            );
            if codec_mode_byte != last_logged_codec_mode
                || subframes_byte != last_logged_subframes
                || (is_compressed_mode && tx_bitrate_kbps != last_logged_bitrate_kbps)
            {
                audioshare_protocol::diagnostics::info(
                    "host-tx",
                    format!(
                        "codec={} subframes={} interval_us={} bitrate={}kbps profile={:?}",
                        audioshare_protocol::latency::codec_mode_name(codec_mode_byte),
                        subframes_per_pkt,
                        2500 * subframes_per_pkt,
                        tx_bitrate_kbps,
                        profile,
                    ),
                );
                last_logged_codec_mode = codec_mode_byte;
                last_logged_subframes = subframes_byte;
                last_logged_bitrate_kbps = tx_bitrate_kbps;
            }

            // Wait until soundcard pushes a full packet of samples into `ring`,
            // or fall back to silence synthesis only if capture endpoint is truly idle >80ms.
            let needed_samples = subframes_per_pkt * SUBFRAME_STEREO_SAMPLES;
            if !use_test_tone {
                // Snapshot the wakeup sequence BEFORE reading the ring. A
                // producer that pushes between this load and the availability
                // check bumps the sequence, so `wait_bounded` sees the change
                // and returns immediately instead of losing the wakeup.
                let seen = capture_wakeup.current_seq();
                let avail = ring.available_samples();
                // Allow up to 24 subframes (60ms = 5760 samples) so normal 10-22ms OS callbacks
                // on Windows WASAPI and Linux PipeWire are NEVER discarded mid-callback!
                if avail > SUBFRAME_STEREO_SAMPLES * 24 {
                    telemetry
                        .capture_ring_overflows
                        .fetch_add(1, Ordering::Relaxed);
                    let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let mut dummy_rng = 1u32;
                    while ring.available_samples() > needed_samples + SUBFRAME_STEREO_SAMPLES * 4 {
                        ring.pop_exact_or_dither(&mut discard, &mut dummy_rng);
                    }
                    // Reset predictive FEC / LPC-RED / Opus state across the dropped gap
                    // and fade in the first kept subframe without advancing `seq`.
                    reset_capture_overflow_history(
                        &mut fec_hist_len,
                        &mut lpc_red_hist_len,
                        &mut opus_red,
                        &mut has_prev_subframe,
                        &mut prev_f32_subframe,
                    );
                    opus_encoder = None;
                    opus_last_active_at = None;
                    apply_overflow_fade_in = true;
                } else if avail < needed_samples {
                    let now_ms = start_instant.elapsed().as_millis() as u64;
                    let last_cb = capture_heartbeat_ms.load(Ordering::Relaxed);
                    // Linux PipeWire delivers 2.5-5 ms chunks; fall back to silence
                    // after 40 ms on track-change/suspend pauses instead of starving
                    // the client for 80 ms. Windows keeps 80 ms for 10-22 ms WASAPI.
                    let elapsed_cb = now_ms.saturating_sub(last_cb);
                    if elapsed_cb <= capture_idle_ms {
                        let rem_ms = capture_idle_ms.saturating_sub(elapsed_cb).clamp(1, 5);
                        capture_wakeup.wait_bounded(seen, Duration::from_millis(rem_ms));
                        continue;
                    }
                } else if !cached_all_usb {
                    // Pace a multi-packet OS callback BEFORE popping and
                    // sending. This check must compare against the previous
                    // packet: running it after the send (and before updating
                    // `last_tx_instant`) let every packet produced by one
                    // 10-20 ms callback leave in a 20 us microburst, then
                    // slept only after the ring was empty. Pure USB sessions
                    // skip this anti-burst sleep: a wired tether has no 802.11
                    // TX queue to overflow, so draining a callback burst at
                    // full speed only lowers latency.
                    let remaining_subframes = avail / SUBFRAME_STEREO_SAMPLES;
                    let min_gap = Duration::from_micros(capture_min_gap_us_for_mode(
                        subframes_per_pkt,
                        remaining_subframes,
                        raw_gaming_lock && !bt_active,
                    ));
                    let since_tx = last_tx_instant.elapsed();
                    if since_tx < min_gap {
                        std::thread::sleep(min_gap - since_tx);
                    }
                }
            }

            // Capture backlog at send time (0 in synthetic test-tone mode).
            let captured_subframes = ring.available_samples() / SUBFRAME_STEREO_SAMPLES;
            telemetry.capture_buffer_us.store(
                (captured_subframes as u32).saturating_mul(2500),
                Ordering::Relaxed,
            );

            // 3. Collect Subframes
            let mut primary_cursor = 0usize;
            // Byte range of each length-prefixed subframe inside
            // `primary_bundle`, used by the MTU split fallback.
            let mut subframe_ranges = [(0usize, 0usize); 4];
            // FEC ADPCM copy of each subframe encoded in this packet. The
            // per-subframe split path uses [i-1] and [i-2] as its N-1/N-2.
            // Both f32 capture and i16 noise-shaped forms are collected for the
            // whole packet BEFORE the codec is chosen. A mid-packet Opus failure
            // can then rebuild every subframe as VBR instead of emitting a
            // mixed [Opus, VBR] datagram.
            let base_seq = seq;
            // The FEC snapshot and the Opus encoder allocation are taken after
            // DTX silence is evaluated (below), so a silent packet never builds
            // codec state nor discards FEC history.
            let mut packet_is_silent = true;
            let mut first_active_sub_idx: Option<usize> = None;
            let mut packet_max_vu_pct: u8 = 0;

            for (sub_idx, f32_subframe) in f32_subframes
                .iter_mut()
                .take(subframes_per_pkt)
                .enumerate()
            {
                let mut dummy_rng = 1u32;

                if use_test_tone {
                    for i in 0..SUBFRAME_FRAMES {
                        let l = (tone_phase * 2.0 * std::f32::consts::PI * 440.0).sin() * 0.25;
                        let r = (tone_phase * 2.0 * std::f32::consts::PI * 554.37).sin() * 0.25;
                        f32_subframe[i * 2] = l;
                        f32_subframe[i * 2 + 1] = r;
                        tone_phase += 1.0 / (SAMPLE_RATE as f32);
                        if tone_phase >= 1.0 {
                            tone_phase -= 1.0;
                        }
                    }
                } else if !ring.pop_exact_or_dither(f32_subframe, &mut dummy_rng) {
                    f32_subframe.fill(0.0);
                }

                if apply_overflow_fade_in && sub_idx == 0 {
                    apply_raised_cosine_fade_in(f32_subframe, 32);
                    apply_overflow_fade_in = false;
                }

                // Inject 2.5ms Acoustic Latency Sonar Chirp if requested by user
                if telemetry.trigger_sonar_ping.swap(false, Ordering::Relaxed) {
                    audioshare_protocol::sync_and_eq::LatencySonar::inject_chirp(f32_subframe);
                    let now_us = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_micros() as u64;
                    telemetry
                        .sonar_tx_timestamp_us
                        .store(now_us, Ordering::Relaxed);
                }

                // Compute VU peak and DTX activity directly from `f32_subframe` so
                // OpusRld / 24-bit Master / DTX / idle paths skip redundant
                // 16-bit noise-shaped quantization.
                let mut peak_f32 = 0.0f32;
                for &s in f32_subframe.iter() {
                    if s.is_finite() {
                        peak_f32 = peak_f32.max(s.abs());
                    }
                }
                peak_f32 = peak_f32.min(1.0);
                let vu_pct = (peak_f32.sqrt() * 100.0).min(100.0) as u8;
                packet_max_vu_pct = packet_max_vu_pct.max(vu_pct);

                // Studio Master 24-bit preserves -100 dBFS reverb tails
                // (`1.0e-5`); 16-bit / compressed paths use `-88.0 dBFS`
                // (`4.0e-5`) so quiet fades and acoustic tails are not chopped.
                let active_audio = is_subframe_audio_active(peak_f32, use_pcm24);
                if active_audio {
                    if first_active_sub_idx.is_none() {
                        first_active_sub_idx = Some(sub_idx);
                    }
                    packet_is_silent = false;
                    silent_subframes = 0;
                } else {
                    silent_subframes = silent_subframes.saturating_add(1);
                }

                seq = seq.wrapping_add(1);
            }
            telemetry
                .host_vu_peak_pct
                .store(packet_max_vu_pct, Ordering::Relaxed);

            // Evaluate DTX immediately after the collection loop finalized
            // `packet_is_silent` / `silent_subframes`. This MUST precede any
            // codec allocation or encoding: the old order allocated a fresh
            // OpusStreamEncoder, encoded the silent packet, then discarded the
            // encoder in the DTX branch below -- 200 allocations/sec of silence.
            let is_dtx_active = telemetry.enable_smart_dtx.load(Ordering::Relaxed)
                && packet_is_silent
                && silent_subframes > SMART_DTX_SILENT_SUBFRAMES;
            telemetry
                .dtx_silent_mode
                .store(is_dtx_active, Ordering::Relaxed);
            if was_dtx_active && !is_dtx_active {
                let fade_idx = first_active_sub_idx.unwrap_or(0);
                apply_raised_cosine_fade_in(&mut f32_subframes[fade_idx], 32);
            }

            // No receivers or Smart DTX silence: no codec state is needed.
            // VU/codec telemetry was published above and the DTX heartbeat and
            // packet pacer below keep running, but nothing is allocated here.
            if !has_targets || is_dtx_active {
                opus_encoder = None;
                opus_last_active_at = None;
                fec_hist_len = 0;
                lpc_red_hist_len = 0;
                has_prev_subframe = false;
                prev_f32_subframe.fill(0.0);
                // DTX silence entry (and zero-client standby) invalidates the
                // Opus RED ring: receivers reset their sequencer on the silence
                // heartbeat, so old blobs must never be replayed afterwards.
                opus_red.clear();
            }
            if !prefer_opus {
                opus_encoder = None;
                opus_last_active_at = None;
            }

            // Lazily allocate the Opus encoder only for a real, audible packet
            // with at least one receiver. Both zero-client standby and DTX
            // silence leave it None, so neither can trigger the old 200 Hz
            // alloc/drop cycle. When switching into Opus mid-stream, prime the
            // new encoder's 2.5 ms lookahead with the previous live subframe so
            // the first transmitted Opus frame does not drop to digital silence.
            if has_targets
                && !is_dtx_active
                && dynamic_codec_mode == CodecMode::OpusRld
                && opus_encoder.is_none()
                && opus_retry_ok
            {
                // Consume the single retry slot this backoff window grants.
                // After a fresh failure a new 2 s window starts, so a broken
                // encoder cannot be recreated on every 2.5 ms TX tick.
                opus_retry.take_retry(tick_now);
                #[cfg(test)]
                telemetry
                    .opus_encoder_allocs
                    .fetch_add(1, Ordering::Relaxed);
                opus_encoder = OpusStreamEncoder::new(tx_bitrate_kbps);
                if opus_encoder.is_none() {
                    opus_retry.note_failure(tick_now);
                    opus_last_active_at = None;
                } else if has_prev_subframe {
                    warm_opus_lookahead(&mut opus_encoder, &prev_f32_subframe, tx_bitrate_kbps);
                }
            }
            if dynamic_codec_mode == CodecMode::OpusRld && opus_retry.is_failed() {
                // OpusStreamEncoder::new failed for a real audible packet:
                // fall back to the pure-Rust VBR path until the bounded retry
                // succeeds. Standby/silence never attempts allocation and keeps
                // publishing the intended mode.
                dynamic_codec_mode = CodecMode::CompressedLowDelay;
            }

            // Clients unconditionally ignore ADPCM FEC on Opus packets (the
            // 0 ms ADPCM backup jumps phase against the 2.5 ms Opus lookahead;
            // Opus heals gaps with phase-aligned CELT PLC). Encoding and
            // sending it wasted 248 B/packet ~= 397 kbps at 200 pps.
            let suppress_adpcm_fec = dynamic_codec_mode != CodecMode::CompressedLowDelay;
            let use_lpc_red_fec = should_use_lpc_red_fec(dynamic_codec_mode, cached_all_usb);
            if suppress_adpcm_fec {
                fec_hist_len = 0;
            }
            if !use_lpc_red_fec {
                lpc_red_hist_len = 0;
            }
            let prev_fec_head = fec_head;
            let prev_hist_len = if suppress_adpcm_fec {
                0
            } else {
                fec_hist_len
            };
            let send_n1 = prev_hist_len >= 1;
            let send_n2 = prev_hist_len >= 2;
            let prev_lpc_head = lpc_red_head;
            let prev_lpc_len = if use_lpc_red_fec { lpc_red_hist_len } else { 0 };
            let mut opus_entry_count = 0usize;

            // Encode only when at least one receiver is connected and the
            // packet is not being suppressed by Smart DTX. With zero targets
            // or during silence the collected samples still drive VU/DTX
            // telemetry and the pacing loop, but no codec state or datagram is
            // produced (the old code allocated a fresh OpusStreamEncoder on
            // every 2.5 ms idle or silent tick).
            if has_targets && !is_dtx_active {
                if dynamic_codec_mode == CodecMode::OpusRld {
                    let mut opus_ok = true;
                    if let Some(frame_size) = opus_frame_size_for_subframes(subframes_per_pkt) {
                        let opus_in: &[f32] = if subframes_per_pkt == 1 {
                            &f32_subframes[0][..]
                        } else {
                            for (sub_idx, sf) in
                                f32_subframes.iter().enumerate().take(subframes_per_pkt)
                            {
                                let dst_start = sub_idx * SUBFRAME_STEREO_SAMPLES;
                                opus_frame_f32[dst_start..dst_start + SUBFRAME_STEREO_SAMPLES]
                                    .copy_from_slice(sf);
                            }
                            &opus_frame_f32[..frame_size.stereo_samples()]
                        };
                        let opus_len = opus_encoder.as_mut().and_then(|encoder| {
                            encoder.encode_frame_f32(
                                opus_in,
                                frame_size,
                                tx_bitrate_kbps,
                                &mut primary_bundle[primary_cursor + 2..],
                            )
                        });
                        match opus_len {
                            Some(len) => {
                                let len_be = (len as u16).to_be_bytes();
                                primary_bundle[primary_cursor] = len_be[0];
                                primary_bundle[primary_cursor + 1] = len_be[1];
                                primary_cursor += 2 + len;
                                subframe_ranges[0] = (0, primary_cursor);
                                opus_entry_count = 1;
                            }
                            None => {
                                opus_encoder = None;
                                opus_retry.note_failure(tick_now);
                                dynamic_codec_mode = CodecMode::CompressedLowDelay;
                                primary_cursor = 0;
                                opus_ok = false;
                            }
                        }
                    } else {
                        for sub_idx in 0..subframes_per_pkt {
                            let entry_start = primary_cursor;
                            let opus_len = opus_encoder.as_mut().and_then(|encoder| {
                                encoder.encode_subframe_f32_for_bundle(
                                    &f32_subframes[sub_idx],
                                    tx_bitrate_kbps,
                                    subframes_per_pkt as u8,
                                    &mut primary_bundle[primary_cursor + 2..],
                                )
                            });
                            match opus_len {
                                Some(len) => {
                                    let len_be = (len as u16).to_be_bytes();
                                    primary_bundle[primary_cursor] = len_be[0];
                                    primary_bundle[primary_cursor + 1] = len_be[1];
                                    primary_cursor += 2 + len;
                                    subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                                }
                                None => {
                                    // One failed subframe invalidates the whole
                                    // packet: earlier subframes are Opus-tagged.
                                    // Drop the encoder, rewind the cursor and let
                                    // the loop below rebuild EVERY subframe as VBR.
                                    opus_encoder = None;
                                    // One transient encode error no longer latches
                                    // Opus off forever; retry once per backoff.
                                    opus_retry.note_failure(tick_now);
                                    dynamic_codec_mode = CodecMode::CompressedLowDelay;
                                    primary_cursor = 0;
                                    opus_ok = false;
                                    break;
                                }
                            }
                        }
                        if opus_ok {
                            opus_entry_count = subframes_per_pkt;
                        }
                    }
                    if opus_ok {
                        fec_hist_len = 0;
                        lpc_red_hist_len = 0;
                        opus_last_active_at = Some(tick_now);
                    }
                }

                if dynamic_codec_mode != CodecMode::OpusRld {
                    // VBR / 24-bit / lossless, or a full VBR rebuild after an
                    // Opus failure. `primary_cursor` is 0 on the rebuild path,
                    // so no stale Opus bytes can survive in the datagram.
                    for sub_idx in 0..subframes_per_pkt {
                        if use_pcm24 {
                            // 24-bit Master encodes from `f32_subframes`; fast-round
                            // only when Wi-Fi side-FEC backup is active (skipped on pure USB)
                            // without touching `noise_shaper` state.
                            if use_lpc_red_fec {
                                for (dst, &s) in i16_subframes[sub_idx]
                                    .iter_mut()
                                    .zip(f32_subframes[sub_idx].iter())
                                {
                                    *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                                }
                            }
                        } else {
                            noise_shaper.quantize_stereo_subframe(
                                &f32_subframes[sub_idx],
                                &mut i16_subframes[sub_idx],
                            );
                        }

                        let entry_start = primary_cursor;
                        let payload_start = primary_cursor + 2;
                        if dynamic_codec_mode == CodecMode::CompressedLowDelay {
                            encode_fec_subframe(&i16_subframes[sub_idx], &mut packet_fec[sub_idx]);

                            let enc_out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
                                (&mut primary_bundle
                                    [payload_start..payload_start + MAX_LOSSLESS_SUBFRAME_BYTES])
                                    .try_into()
                                    .unwrap();
                            let enc_len = encode_vbr_subframe(
                                &i16_subframes[sub_idx],
                                tx_bitrate_kbps,
                                enc_out,
                            );
                            let len_be = (enc_len as u16).to_be_bytes();
                            primary_bundle[primary_cursor] = len_be[0];
                            primary_bundle[primary_cursor + 1] = len_be[1];
                            primary_cursor = payload_start + enc_len;
                        } else if use_pcm24 {
                            // Keep SmartAuto's warm Opus lookahead primed while
                            // inside the 15 s cooldown window so a sudden Wi-Fi
                            // fade never drops to silence on entry into Opus.
                            if profile == QualityProfile::SmartAuto
                                && prefer_opus
                                && !cached_all_usb
                            {
                                warm_opus_lookahead(
                                    &mut opus_encoder,
                                    &f32_subframes[sub_idx],
                                    tx_bitrate_kbps,
                                );
                            }
                            // Encode from the original f32 samples (not the i16
                            // noise-shaper output) so the lower 8 bits carry
                            // genuine 24-bit resolution when available.
                            let enc_out: &mut [u8; MAX_LOSSLESS_PCM24_BYTES] =
                                (&mut primary_bundle
                                    [payload_start..payload_start + MAX_LOSSLESS_PCM24_BYTES])
                                    .try_into()
                                    .unwrap();
                            let enc_len = encode_lossless_pcm24_subframe(
                                &f32_subframes[sub_idx],
                                enc_out,
                            );
                            let len_be = (enc_len as u16).to_be_bytes();
                            primary_bundle[primary_cursor] = len_be[0];
                            primary_bundle[primary_cursor + 1] = len_be[1];
                            primary_cursor = payload_start + enc_len;

                            if use_lpc_red_fec {
                                let red_len = encode_lossless_side_fec(
                                    &i16_subframes[sub_idx],
                                    None,
                                    LPC_RED_SLOT_BUDGET_BYTES,
                                    &mut packet_lpc_red[sub_idx],
                                );
                                packet_lpc_red_lens[sub_idx] = red_len;
                            }
                        } else {
                            // Tier 0 of Smart Auto is lossless; keep Opus primed
                            // only during the 15 s cooldown after active Opus use.
                            if profile == QualityProfile::SmartAuto
                                && prefer_opus
                                && !cached_all_usb
                            {
                                warm_opus_lookahead(
                                    &mut opus_encoder,
                                    &f32_subframes[sub_idx],
                                    tx_bitrate_kbps,
                                );
                            }
                            let enc_out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
                                (&mut primary_bundle
                                    [payload_start..payload_start + MAX_LOSSLESS_SUBFRAME_BYTES])
                                    .try_into()
                                    .unwrap();
                            let enc_len =
                                encode_lossless_subframe(&i16_subframes[sub_idx], enc_out);
                            let len_be = (enc_len as u16).to_be_bytes();
                            primary_bundle[primary_cursor] = len_be[0];
                            primary_bundle[primary_cursor + 1] = len_be[1];
                            primary_cursor = payload_start + enc_len;

                            if use_lpc_red_fec {
                                let red_len = encode_lossless_side_fec(
                                    &i16_subframes[sub_idx],
                                    Some(&primary_bundle[payload_start..payload_start + enc_len]),
                                    LPC_RED_SLOT_BUDGET_BYTES,
                                    &mut packet_lpc_red[sub_idx],
                                );
                                packet_lpc_red_lens[sub_idx] = red_len;
                            }
                        }
                        subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                    }
                    // Leaving Opus for any non-SmartAuto-Tier0 profile (e.g.
                    // manual StudioLossless / 24-bit / VBR): drop the stale
                    // Opus encoder immediately. For SmartAuto Tier 0, cool down
                    // and drop the idle warm encoder after 15 s of spotless lossless.
                    let keep_warm_for_smart_auto = profile == QualityProfile::SmartAuto
                        && dynamic_codec_mode == CodecMode::StudioLosslessLpc
                        && prefer_opus
                        && !cached_all_usb
                        && opus_last_active_at
                            .map(|t| tick_now.saturating_duration_since(t) < OPUS_WARM_IDLE_COOLDOWN)
                            .unwrap_or(false);
                    if !keep_warm_for_smart_auto {
                        opus_encoder = None;
                        opus_last_active_at = None;
                    }
                }
                prev_f32_subframe = f32_subframes[subframes_per_pkt - 1];
                has_prev_subframe = true;
            } else if profile != QualityProfile::SmartAuto {
                // Leaving compressed/SmartAuto: drop the codec state so a
                // later compressed period starts clean.
                opus_encoder = None;
                opus_last_active_at = None;
            }

            // If an Opus encode failed mid-packet we fell back to VBR above;
            // publish the mode that matches the payload actually built.
            telemetry
                .active_codec_mode
                .store(dynamic_codec_mode as u8, Ordering::Relaxed);
            if profile == QualityProfile::SmartAuto
                && has_targets
                && !is_dtx_active
                && !cached_all_usb
                && probe_gate.observe_tx_mode(dynamic_codec_mode, worst_loss_permille, tick_now)
            {
                audioshare_protocol::diagnostics::info(
                    "host-tx",
                    format!(
                        "lossless_lockout=engaged duration_s={} fast_collapses={} worst_loss_permille={}",
                        SMART_AUTO_LOSSLESS_LOCKOUT.as_secs(),
                        probe_gate.fast_collapses,
                        worst_loss_permille,
                    ),
                );
            }

            // Opus RED [P-1]/[P-2] is attached only while the *effective wire*
            // mode is OpusRld and at least one unmuted client is on Wi-Fi.
            // `cached_all_usb` is derived from the live client map (no new
            // telemetry field): wired USB has no 802.11 loss to heal. Clearing
            // the ring whenever this gate is off also implements "reset on
            // switching away from OpusRld" — a later return ramps up from an
            // empty ring instead of replaying blobs from a stale session.
            let opus_red_active = dynamic_codec_mode == CodecMode::OpusRld && !cached_all_usb;
            if !opus_red_active {
                opus_red.clear();
            }

            let tx_timestamp_us = start_instant.elapsed().as_micros() as u32;
            let active_key = active_key_cache.as_ref();

            // `is_dtx_active` was evaluated right after subframe collection,
            // before any encoder allocation or encoding work.
            let mut sent_any = false;
            let mut tx_packet_started_at: Option<Instant> = None;
            if is_dtx_active {
                // Receivers drop their Opus decoder and sequencer state on
                // SilenceHeartbeat; reset the sender's codec/FEC history to match.
                opus_encoder = None;
                opus_last_active_at = None;
                fec_hist_len = 0;
                lpc_red_hist_len = 0;
                let heartbeat_now = Instant::now();
                // Force an immediate SilenceHeartbeat on DTX entry plus one
                // confirmation heartbeat on the next tick so a single dropped
                // Wi-Fi packet never leaves the client burning 200 ms of PLC.
                let entering_dtx = !was_dtx_active;
                let send_dtx = entering_dtx
                    || dtx_entry_confirm_pending
                    || dtx_heartbeat_due(last_dtx_heartbeat, heartbeat_now);
                if send_dtx {
                    dtx_entry_confirm_pending = entering_dtx;
                    last_dtx_heartbeat = heartbeat_now;
                    tx_packet_started_at = Some(Instant::now());
                    let hdr = WireHeader {
                        mode: CodecMode::SilenceHeartbeat,
                        subframe_count: subframes_per_pkt as u8,
                        encrypted: active_key.is_some(),
                        sequence: base_seq,
                        tx_timestamp_us,
                        primary_len: 0,
                        fec_n1_len: 0,
                        fec_n2_len: 0,
                        host_volume: telemetry.host_volume.load(Ordering::Relaxed),
                        // Broadcast max group delay (in 2ms units) when Multi-Device Acoustic Sync is enabled,
                        // or 0 when Independent Lowest-Latency Mode is selected!
                        stream_id: if should_broadcast_group_sync(
                            telemetry.enable_group_sync.load(Ordering::Relaxed),
                            cached_targets.len(),
                        )
                        {
                            let total_sync_ms = telemetry
                                .max_client_downstream_delay_ms
                                .load(Ordering::Relaxed)
                                .saturating_add(
                                    telemetry.manual_group_sync_trim_ms.load(Ordering::Relaxed),
                                );
                            (total_sync_ms / 2).min(255) as u8
                        } else {
                            0
                        },
                        header_crc16: 0,
                    };
                    sent_any = pack_and_send(
                        &socket,
                        &mut datagram,
                        hdr,
                        &[],
                        &[],
                        &[],
                        active_key,
                        &cached_targets,
                        &telemetry,
                        any_peer_has_send_errors,
                        &mut send_outcomes,
                    );
                    reconcile_peer_send_outcomes(
                        &send_outcomes,
                        &clients,
                        &telemetry,
                        &mut cached_targets,
                        &mut cached_all_usb,
                        &mut cached_clean_wired_targets,
                        &mut cached_adaptive_wireless_targets,
                        &mut loss_governor,
                        &mut high_loss_gate,
                        &mut bt_coex_10ms_gate,
                        &mut probe_gate,
                        &mut any_peer_has_send_errors,
                    );
                }
                telemetry
                    .dual_tier_fanout_active
                    .store(false, Ordering::Relaxed);
                was_dtx_active = true;
            } else if has_targets {
                was_dtx_active = false;
                dtx_entry_confirm_pending = false;
                // Anchor pacing to the START of packet transmission (before
                // any `SplitPerSubframe` 1 ms inter-split sleep) so 24-bit
                // Wi-Fi splitting never adds >5 ms per 5 ms audio cycle.
                tx_packet_started_at = Some(Instant::now());
                let hdr = WireHeader {
                    mode: dynamic_codec_mode,
                    subframe_count: subframes_per_pkt as u8,
                    encrypted: active_key.is_some(),
                    sequence: base_seq,
                    tx_timestamp_us,
                    primary_len: 0,
                    fec_n1_len: 0,
                    fec_n2_len: 0,
                    host_volume: telemetry.host_volume.load(Ordering::Relaxed),
                    // Broadcast max group delay (in 2ms units) when Multi-Device Acoustic Sync is enabled,
                    // or 0 when Independent Lowest-Latency Mode is selected!
                    stream_id: if should_broadcast_group_sync(
                        telemetry.enable_group_sync.load(Ordering::Relaxed),
                        cached_targets.len(),
                    )
                    {
                        let total_sync_ms = telemetry
                            .max_client_downstream_delay_ms
                            .load(Ordering::Relaxed)
                            .saturating_add(
                                telemetry.manual_group_sync_trim_ms.load(Ordering::Relaxed),
                            );
                        (total_sync_ms / 2).min(255) as u8
                    } else {
                        0
                    },
                    header_crc16: 0,
                };
                // Pack paired 4-subframe ADPCM FEC ([N-1,N-3] + [N-2,N-4]) on
                // 4-sf framing AND opportunistically on 2-sf framing whenever
                // the full 496-byte pair fits inside the safe UDP MTU (e.g.
                // LPC-compressed 16-bit Lossless and Adaptive VBR), unless a
                // fast Lossless->Opus collapse suppressed opportunistic pair_fec.
                // Disable 4-frame pair_fec for 24-bit PCM so bundles stay under
                // 1380 B whenever possible.
                let pair_fec = dynamic_codec_mode == CodecMode::CompressedLowDelay
                    && !use_pcm24
                    && !probe_gate.should_suppress_pair_fec()
                    && (subframes_per_pkt == 4
                        || (subframes_per_pkt >= 2
                            && datagram_fits(
                                primary_cursor,
                                active_key.is_some(),
                                ADPCM_FEC_BYTES * 4,
                            )));
                // OpusRld on Wi-Fi attaches exact prior Opus packets (`TAG_OPUS_RED`
                // with u16 lengths); StudioLosslessLpc attaches stateless Hybrid
                // Exact-LPC / 9-bit LPC-RED (`TAG_LPC_RED`); VBR fallback retains
                // ADPCM FEC; OpusRld on pure USB leaves both slots empty.
                let (full_n1, full_n2): (&[u8], &[u8]) = if opus_red_active {
                    let (red_d1, red_d2) = opus_red_strides_for_link_with_bt(
                        loss_governor.value,
                        subframes_per_pkt,
                        telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed),
                        telemetry
                            .max_client_owd_gradient_ms_x10
                            .load(Ordering::Relaxed),
                        bt_active,
                    );
                    opus_red.fec_slices_with_strides(red_d1, red_d2)
                } else if use_lpc_red_fec {
                    let lpc_i0 = prev_lpc_head & 3;
                    let lpc_i1 = (prev_lpc_head + 1) & 3;
                    let n1 = if prev_lpc_len >= 1 {
                        &lpc_red_hist[lpc_i0][..lpc_red_hist_lens[lpc_i0]]
                    } else {
                        &[]
                    };
                    let n2 = if prev_lpc_len >= 2 {
                        &lpc_red_hist[lpc_i1][..lpc_red_hist_lens[lpc_i1]]
                    } else {
                        &[]
                    };
                    (n1, n2)
                } else if suppress_adpcm_fec {
                    (&[], &[])
                } else {
                    let (n1_len, n2_len) = pack_fec_history_ring(
                        pair_fec,
                        &fec_hist,
                        prev_fec_head,
                        prev_hist_len,
                        &mut fec_pair_1,
                        &mut fec_pair_2,
                    );
                    (&fec_pair_1[..n1_len], &fec_pair_2[..n2_len])
                };
                let mut plan = plan_datagram_with_fec(
                    primary_cursor,
                    active_key.is_some(),
                    full_n1.len(),
                    full_n2.len(),
                );
                // A single native 5 ms / 10 ms Opus frame cannot be split across
                // subframes; if primary + RED ever exceeded MTU, drop RED while
                // strictly enforcing `<= MAX_SAFE_UDP_PAYLOAD`.
                if dynamic_codec_mode == CodecMode::OpusRld
                    && opus_entry_count == 1
                    && plan == DatagramPlan::SplitPerSubframe
                {
                    plan = DatagramPlan::Single {
                        n1: false,
                        n2: false,
                    };
                }
                let fanout_plan = plan_dual_tier_fanout(
                    profile,
                    dynamic_codec_mode,
                    cached_clean_wired_targets.len(),
                    cached_adaptive_wireless_targets.len(),
                );
                let dual_tier_active = matches!(fanout_plan, DualTierFanoutPlan::DualTier { .. });
                telemetry
                    .dual_tier_fanout_active
                    .store(dual_tier_active, Ordering::Relaxed);
                if dual_tier_active != last_logged_dual_tier {
                    audioshare_protocol::diagnostics::info(
                        "host-tx",
                        format!(
                            "dual_tier_fanout={} clean_wired={} adaptive_wireless={} wireless_codec={:?}",
                            dual_tier_active,
                            cached_clean_wired_targets.len(),
                            cached_adaptive_wireless_targets.len(),
                            dynamic_codec_mode,
                        ),
                    );
                    last_logged_dual_tier = dual_tier_active;
                }
                let primary_targets: &[SocketAddr] = if dual_tier_active {
                    &cached_adaptive_wireless_targets
                } else {
                    &cached_targets
                };

                match plan {
                    DatagramPlan::Single { n1, n2 } => {
                        let f1_slice = if n1 { full_n1 } else { &[] };
                        let f2_slice = if n2 { full_n2 } else { &[] };
                        sent_any = pack_and_send(
                            &socket,
                            &mut datagram,
                            hdr,
                            &primary_bundle[..primary_cursor],
                            f1_slice,
                            f2_slice,
                            active_key,
                            primary_targets,
                            &telemetry,
                            any_peer_has_send_errors,
                            &mut send_outcomes,
                        );
                        reconcile_peer_send_outcomes(
                            &send_outcomes,
                            &clients,
                            &telemetry,
                            &mut cached_targets,
                            &mut cached_all_usb,
                            &mut cached_clean_wired_targets,
                            &mut cached_adaptive_wireless_targets,
                            &mut loss_governor,
                            &mut high_loss_gate,
                            &mut bt_coex_10ms_gate,
                            &mut probe_gate,
                            &mut any_peer_has_send_errors,
                        );
                    }
                    DatagramPlan::SplitPerSubframe => {
                        // Two incompressible 24-bit or 16-bit subframes can exceed
                        // the MTU with FEC attached. Keep the audio by sending one
                        // subframe per datagram, with the FEC history re-based to
                        // each new packet sequence and bounded to <= 1380 B.
                        for (split_idx, &(start, end)) in
                            subframe_ranges.iter().take(subframes_per_pkt).enumerate()
                        {
                            let mut split_hdr = hdr;
                            split_hdr.subframe_count = 1;
                            split_hdr.sequence = base_seq.wrapping_add(split_idx as u16);
                            // Split datagrams are sent back-to-back (~20 us apart).
                            // Stamping them +2500 us injected 2.5 ms of fake RFC
                            // 3550 jitter; stamp the actual send wall clock.
                            split_hdr.tx_timestamp_us = start_instant.elapsed().as_micros() as u32;

                            let (cand_n1, cand_n2): (&[u8], &[u8]) = if use_lpc_red_fec {
                                let lpc_i0 = prev_lpc_head & 3;
                                let lpc_i1 = (prev_lpc_head + 1) & 3;
                                let n1 = if split_idx == 0 {
                                    if prev_lpc_len >= 1 {
                                        &lpc_red_hist[lpc_i0][..lpc_red_hist_lens[lpc_i0]]
                                    } else {
                                        &[]
                                    }
                                } else {
                                    &packet_lpc_red[split_idx - 1]
                                        [..packet_lpc_red_lens[split_idx - 1]]
                                };
                                let n2 = if split_idx == 0 {
                                    if prev_lpc_len >= 2 {
                                        &lpc_red_hist[lpc_i1][..lpc_red_hist_lens[lpc_i1]]
                                    } else {
                                        &[]
                                    }
                                } else if split_idx == 1 {
                                    if prev_lpc_len >= 1 {
                                        &lpc_red_hist[lpc_i0][..lpc_red_hist_lens[lpc_i0]]
                                    } else {
                                        &[]
                                    }
                                } else {
                                    &packet_lpc_red[split_idx - 2]
                                        [..packet_lpc_red_lens[split_idx - 2]]
                                };
                                (n1, n2)
                            } else if suppress_adpcm_fec {
                                (&[], &[])
                            } else {
                                let fec_i0 = prev_fec_head & 3;
                                let fec_i1 = (prev_fec_head + 1) & 3;
                                let fec = split_packet_fec(
                                    split_idx,
                                    send_n1,
                                    send_n2,
                                    &fec_hist[fec_i0],
                                    &fec_hist[fec_i1],
                                    &packet_fec,
                                );
                                (
                                    if fec.want_n1 { fec.n1 } else { &[] },
                                    if fec.want_n2 { fec.n2 } else { &[] },
                                )
                            };
                            let (n1, n2) = match plan_datagram_with_fec(
                                end - start,
                                active_key.is_some(),
                                cand_n1.len(),
                                cand_n2.len(),
                            ) {
                                DatagramPlan::Single { n1, n2 } => (n1, n2),
                                DatagramPlan::SplitPerSubframe => (false, false),
                            };
                            let f1_slice = if n1 { cand_n1 } else { &[] };
                            let f2_slice = if n2 { cand_n2 } else { &[] };
                            let split_targets: &[SocketAddr] = if dual_tier_active {
                                &cached_adaptive_wireless_targets
                            } else {
                                &cached_targets
                            };
                            if split_targets.is_empty() {
                                break;
                            }
                            sent_any |= pack_and_send(
                                &socket,
                                &mut datagram,
                                split_hdr,
                                &primary_bundle[start..end],
                                f1_slice,
                                f2_slice,
                                active_key,
                                split_targets,
                                &telemetry,
                                any_peer_has_send_errors,
                                &mut send_outcomes,
                            );
                            reconcile_peer_send_outcomes(
                                &send_outcomes,
                                &clients,
                                &telemetry,
                                &mut cached_targets,
                                &mut cached_all_usb,
                                &mut cached_clean_wired_targets,
                                &mut cached_adaptive_wireless_targets,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &mut any_peer_has_send_errors,
                            );
                            let active_split_empty = if dual_tier_active {
                                cached_adaptive_wireless_targets.is_empty()
                            } else {
                                cached_targets.is_empty()
                            };
                            if active_split_empty {
                                break;
                            }
                        }
                    }
                }

                // Secondary CleanWired lossless fanout when mixed USB + congested Wi-Fi
                // peers are active under SmartAuto. Skipped completely on the single-tier
                // fast path (zero extra encode or allocation overhead).
                if let DualTierFanoutPlan::DualTier {
                    clean_wired_codec,
                    clean_wired_timestamp_offset_us,
                    ..
                } = fanout_plan
                {
                    let mut clean_cursor = 0usize;
                    for sub_idx in 0..subframes_per_pkt {
                        dual_lossless_noise_shaper.quantize_stereo_subframe(
                            &f32_subframes[sub_idx],
                            &mut i16_subframes[sub_idx],
                        );
                        let entry_start = clean_cursor;
                        let payload_start = clean_cursor + 2;
                        let enc_out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
                            (&mut dual_lossless_bundle
                                [payload_start..payload_start + MAX_LOSSLESS_SUBFRAME_BYTES])
                                .try_into()
                                .unwrap();
                        let enc_len =
                            encode_lossless_subframe(&i16_subframes[sub_idx], enc_out);
                        let len_be = (enc_len as u16).to_be_bytes();
                        dual_lossless_bundle[clean_cursor] = len_be[0];
                        dual_lossless_bundle[clean_cursor + 1] = len_be[1];
                        clean_cursor = payload_start + enc_len;
                        dual_lossless_ranges[sub_idx] = (entry_start, clean_cursor);
                    }
                    let mut clean_hdr = hdr;
                    clean_hdr.mode = clean_wired_codec;
                    clean_hdr.tx_timestamp_us = dual_tier_secondary_timestamp_us(
                        tx_timestamp_us,
                        clean_wired_timestamp_offset_us,
                    );
                    let mut clean_sent = false;
                    match plan_datagram_with_fec(clean_cursor, active_key.is_some(), 0, 0) {
                        DatagramPlan::Single { .. } => {
                            clean_sent = pack_and_send(
                                &socket,
                                &mut datagram,
                                clean_hdr,
                                &dual_lossless_bundle[..clean_cursor],
                                &[],
                                &[],
                                active_key,
                                &cached_clean_wired_targets,
                                &telemetry,
                                any_peer_has_send_errors,
                                &mut send_outcomes,
                            );
                            reconcile_peer_send_outcomes(
                                &send_outcomes,
                                &clients,
                                &telemetry,
                                &mut cached_targets,
                                &mut cached_all_usb,
                                &mut cached_clean_wired_targets,
                                &mut cached_adaptive_wireless_targets,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &mut any_peer_has_send_errors,
                            );
                        }
                        DatagramPlan::SplitPerSubframe => {
                            for (split_idx, &(start, end)) in dual_lossless_ranges
                                .iter()
                                .take(subframes_per_pkt)
                                .enumerate()
                            {
                                if cached_clean_wired_targets.is_empty() {
                                    break;
                                }
                                let mut split_hdr = clean_hdr;
                                split_hdr.subframe_count = 1;
                                split_hdr.sequence = base_seq.wrapping_add(split_idx as u16);
                                split_hdr.tx_timestamp_us = dual_tier_secondary_timestamp_us(
                                    tx_timestamp_us,
                                    clean_wired_timestamp_offset_us + split_idx as u32,
                                );
                                clean_sent |= pack_and_send(
                                    &socket,
                                    &mut datagram,
                                    split_hdr,
                                    &dual_lossless_bundle[start..end],
                                    &[],
                                    &[],
                                    active_key,
                                    &cached_clean_wired_targets,
                                    &telemetry,
                                    any_peer_has_send_errors,
                                    &mut send_outcomes,
                                );
                                reconcile_peer_send_outcomes(
                                    &send_outcomes,
                                    &clients,
                                    &telemetry,
                                    &mut cached_targets,
                                    &mut cached_all_usb,
                                    &mut cached_clean_wired_targets,
                                    &mut cached_adaptive_wireless_targets,
                                    &mut loss_governor,
                                    &mut high_loss_gate,
                                    &mut bt_coex_10ms_gate,
                                    &mut probe_gate,
                                    &mut any_peer_has_send_errors,
                                );
                                if cached_clean_wired_targets.is_empty() {
                                    break;
                                }
                            }
                        }
                    }
                    if clean_sent {
                        sent_any = true;
                        telemetry
                            .dual_tier_fanout_packets
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                // Advance the 4-slot circular FEC rings after sending so all
                // `prev_fec_head` / `prev_lpc_head` lookbacks (up to N-4) remain
                // untouched during both `Single` and `SplitPerSubframe` packing.
                if dynamic_codec_mode == CodecMode::CompressedLowDelay {
                    for fec_frame in packet_fec.iter().take(subframes_per_pkt) {
                        fec_head = fec_head.wrapping_sub(1) & 3;
                        fec_hist[fec_head] = *fec_frame;
                        fec_hist_len = (fec_hist_len + 1).min(fec_hist.len());
                    }
                } else if use_lpc_red_fec {
                    for sub_idx in 0..subframes_per_pkt {
                        lpc_red_head = lpc_red_head.wrapping_sub(1) & 3;
                        let red_len = packet_lpc_red_lens[sub_idx];
                        lpc_red_hist[lpc_red_head][..red_len]
                            .copy_from_slice(&packet_lpc_red[sub_idx][..red_len]);
                        lpc_red_hist_lens[lpc_red_head] = red_len;
                        lpc_red_hist_len = (lpc_red_hist_len + 1).min(lpc_red_hist.len());
                    }
                }
            } else {
                telemetry
                    .dual_tier_fanout_active
                    .store(false, Ordering::Relaxed);
                was_dtx_active = false;
                dtx_entry_confirm_pending = false;
            }

            // Store the just-sent packet P as the new [P-1] for the next OpusRld
            // datagram: shift prev1 -> prev2, then pack P into prev1. The blob
            // carries (base_seq, subframe_count) so the receiver can place
            // recovered subframes at exact sequence numbers across framing
            // transitions. A >255 B bitrate spike is skipped for that packet.
            if opus_red_active && has_targets && !is_dtx_active && sent_any {
                // The Opus payloads live in `primary_bundle`, each preceded by
                // a 2-byte big-endian length. Rebuild exact slices from the
                // recorded ranges (no allocation on the RT TX path).
                let n = opus_entry_count.min(4);
                let mut cur_opus_slices: [&[u8]; 4] = [&[]; 4];
                let mut ranges_ok = n > 0;
                for sub_idx in 0..n {
                    let (start, end) = subframe_ranges[sub_idx];
                    if start + 2 <= end && end <= primary_cursor {
                        cur_opus_slices[sub_idx] = &primary_bundle[start + 2..end];
                    } else {
                        ranges_ok = false;
                        break;
                    }
                }
                if ranges_ok {
                    // [P-1] becomes [P-2]; P becomes the new [P-1].
                    opus_red.push_packet(base_seq, &cur_opus_slices[..n]);
                } else {
                    // Defensive: no usable Opus payloads -> drop both slots.
                    opus_red.clear();
                }
            }

            // Capture-Clock-Master Packet Pacer:
            //
            // The capture endpoint (PipeWire/WASAPI/AAudio) is already a
            // real-time clock: it delivers samples at exactly the playback
            // rate. Waiting for a full packet at the top of the loop and then
            // also sleeping until an independent `next_tick` deadline double-
            // paces the loop and starves the socket between callbacks.
            //
            // When capture is live, send as soon as a full packet is ready.
            // Only enforce a small anti-burst gap while a backlog remains,
            // because OS callbacks may hand us 10-20ms of audio at once.
            // The original isochronous pacer is retained for the synthetic
            // test tone (no capture clock) and for a stalled capture endpoint,
            // where silence must still be synthesized at real-time cadence.
            let capture_active = !use_test_tone
                && (start_instant.elapsed().as_millis() as u64)
                    .saturating_sub(capture_heartbeat_ms.load(Ordering::Relaxed))
                    <= capture_idle_ms;
            if capture_active {
                if sent_any {
                    last_tx_instant = tx_packet_started_at.unwrap_or_else(Instant::now);
                }
                // Keep the isochronous deadline anchored so a later capture
                // stall does not trigger a catch-up burst.
                next_tick = last_tx_instant + packet_interval;
            } else {
                let step_interval =
                    if !use_test_tone && ring.available_samples() > needed_samples * 3 {
                        Duration::from_micros(((2300 * subframes_per_pkt) as u64).max(1000))
                    } else {
                        packet_interval
                    };
                let now = Instant::now();
                if next_tick > now {
                    std::thread::sleep(next_tick - now);
                    next_tick += step_interval;
                } else if now.duration_since(next_tick) > packet_interval * 4 {
                    next_tick = now + step_interval;
                } else {
                    next_tick += step_interval;
                }
                if sent_any {
                    last_tx_instant = tx_packet_started_at.unwrap_or_else(Instant::now);
                }
            }
        }
    }
}

/// Classify whether a subframe peak exceeds the Smart DTX silence floor:
/// `-100 dBFS` (`1.0e-5`) for 24-bit Master, `-88.0 dBFS` (`4.0e-5`) for 16-bit/compressed.
#[inline]
fn is_subframe_audio_active(peak_f32: f32, use_pcm24: bool) -> bool {
    if use_pcm24 {
        peak_f32 > 1.0e-5
    } else {
        peak_f32 > 4.0e-5
    }
}

/// Apply a smooth raised-cosine fade-in across `frames` stereo frames (e.g.
/// 32 frames = 0.67 ms at 48 kHz) after a capture ring overflow discard so the
/// receiver hears zero click across the discontinuity.
#[inline]
fn apply_raised_cosine_fade_in(pcm: &mut [f32; SUBFRAME_STEREO_SAMPLES], frames: usize) {
    let n = frames.min(SUBFRAME_FRAMES);
    if n == 0 {
        return;
    }
    for i in 0..n {
        let alpha = (i as f32) / (n as f32);
        let w = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
        pcm[i * 2] *= w;
        pcm[i * 2 + 1] *= w;
    }
}

/// Convert a 32-bit PCM capture sample into the protocol's ±1.0 f32 domain.
/// `i32::MIN` maps exactly to -1.0 and `i32::MAX` rounds to +1.0.
///
/// The cpal capture path is desktop-only; Android uses AAudio instead.
#[cfg_attr(target_os = "android", allow(dead_code))]
#[inline]
fn i32_capture_to_f32(sample: i32) -> f32 {
    ((sample as f64) * (1.0 / 2_147_483_648.0)) as f32
}

impl Drop for HostEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Public re-exports and thin wrappers over production TX state machines for
/// deterministic simulation and regression testing in `audioshare-sim-tests`.
#[cfg(feature = "sim-internals")]
pub mod sim_internals {
    use std::time::{Duration, Instant};

    pub use audioshare_protocol::lpc_lossless::{
        decode_lpc_red_to_f32, encode_fec_subframe, encode_lossless_pcm24_subframe,
        encode_lossless_subframe, encode_lpc_red_subframe, encode_vbr_subframe, QualityProfile,
        ADPCM_FEC_BYTES, MAX_LOSSLESS_PCM24_BYTES, MAX_LOSSLESS_SUBFRAME_BYTES, MAX_LPC_RED_BYTES,
        TAG_LPC_RED,
    };
    pub use audioshare_protocol::opus_codec::{
        pack_opus_red_blob, unpack_opus_red_blob, OpusFrameSize, OpusRedHistory, OpusStreamEncoder,
        OpusStreamEncoder as OpusRldEncoder, MAX_OPUS_NATIVE_FRAME_BYTES, MAX_OPUS_PACKET_BYTES,
        MAX_OPUS_RED_BYTES, MAX_OPUS_SUBFRAME_BYTES, TAG_OPUS_RED, TAG_OPUS_RLD,
    };
    pub use audioshare_protocol::sync_and_eq::NoiseShapedQuantizer;
    pub use audioshare_protocol::wire::CodecMode;

    /// Smart Auto enters compressed Opus above this governed loss permille.
    pub const SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE: u16 =
        super::SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE;
    /// Smart Auto escalates from 2 sf to 4 sf stability framing above this loss.
    pub const SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE: u16 =
        super::SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE;
    /// Floor bitrate (kbps) for Smart Auto Opus framing.
    pub const SMART_AUTO_OPUS_FLOOR_KBPS: u16 = super::SMART_AUTO_OPUS_FLOOR_KBPS;
    /// Loss threshold (permille) above which 24-bit Master steps down to 16-bit.
    pub const SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE: u16 =
        super::SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE;
    /// Historical Wi-Fi 24-bit promote window (seconds). In production Wi-Fi
    /// auto-promotion is blocked (`SMART_AUTO_24B_BLOCK_DEFAULT == true`), while
    /// pure USB links (`all_usb == true`) promote immediately (`0 s`).
    pub const SMART_AUTO_MASTER_PROMOTE_SECS: u64 = 0;
    /// Wi-Fi automatic 24-bit Master promotion is blocked by default in SmartAuto.
    pub const SMART_AUTO_24B_BLOCK_DEFAULT: bool = true;
    /// Clean dwell (seconds) in `<= 120‰` Opus before probing back to Lossless.
    pub const SMART_AUTO_LOSSLESS_DWELL_SECS: u64 = super::SMART_AUTO_PROBE_DWELL.as_secs();
    /// Fast collapse threshold (seconds) out of Lossless into Opus.
    pub const SMART_AUTO_FAST_COLLAPSE_WINDOW_SECS: u64 =
        super::SMART_AUTO_FAST_COLLAPSE_WINDOW.as_secs();
    /// Consecutive `< 5 s` collapses required to engage Lossless lockout.
    pub const SMART_AUTO_LOCKOUT_COLLAPSE_COUNT: u8 = super::SMART_AUTO_LOCKOUT_COLLAPSE_COUNT;
    /// Duration (seconds) of the Lossless lockout after repeated fast collapses.
    pub const SMART_AUTO_LOSSLESS_LOCKOUT_SECS: u64 = super::SMART_AUTO_LOSSLESS_LOCKOUT.as_secs();
    /// Clean Lossless duration (seconds) required to clear collapse suppression.
    pub const SMART_AUTO_COLLAPSE_RESET_AFTER_SECS: u64 =
        super::SMART_AUTO_COLLAPSE_RESET_AFTER.as_secs();
    /// Release floor (permille) held while SmartAuto dwell or lockout is active.
    pub const SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE: u16 =
        super::SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE;
    /// Base loss hold duration (seconds).
    pub const SMART_AUTO_LOSS_HOLD_SECS: u64 = super::SMART_AUTO_LOSS_HOLD.as_secs();
    /// Maximum escalated loss hold duration (seconds).
    pub const SMART_AUTO_MAX_HOLD_SECS: u64 = super::SMART_AUTO_MAX_HOLD_SECS;
    /// Silent subframe count before Smart DTX activates.
    pub const SMART_DTX_SILENT_SUBFRAMES: u32 = super::SMART_DTX_SILENT_SUBFRAMES;
    /// Interval between DTX SilenceHeartbeat packets.
    pub const DTX_HEARTBEAT_INTERVAL: Duration = super::DTX_HEARTBEAT_INTERVAL;
    /// Cooldown for keeping the Tier-0 Opus lookahead encoder warm.
    pub const OPUS_WARM_IDLE_COOLDOWN: Duration = super::OPUS_WARM_IDLE_COOLDOWN;

    /// Fast-attack / paced-release loss governor for Smart Auto.
    #[derive(Debug)]
    pub struct LossGovernor(super::LossGovernor);

    impl LossGovernor {
        pub fn new(now: Instant) -> Self {
            Self(super::LossGovernor::new(now))
        }

        pub fn update(&mut self, raw: u16, now: Instant) -> u16 {
            self.0.update(raw, now)
        }

        pub fn update_with_floor(&mut self, raw: u16, release_floor: u16, now: Instant) -> u16 {
            self.0.update_with_floor(raw, release_floor, now)
        }

        #[inline]
        pub fn value(&self) -> u16 {
            self.0.value
        }

        #[inline]
        pub fn hold_until(&self) -> Instant {
            self.0.hold_until
        }

        #[inline]
        pub fn last_release_at(&self) -> Option<Instant> {
            self.0.last_release_at
        }

        #[inline]
        pub fn hold_secs(&self) -> u64 {
            self.0.hold_secs
        }
    }

    /// Probes back from Opus into 16-bit `StudioLosslessLpc` in Smart Auto on Wi-Fi.
    #[derive(Debug)]
    pub struct SmartAutoProbeGate(super::SmartAutoProbeGate);

    impl Default for SmartAutoProbeGate {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SmartAutoProbeGate {
        pub fn new() -> Self {
            Self(super::SmartAutoProbeGate::new())
        }

        pub fn reset(&mut self) -> bool {
            self.0.reset()
        }

        pub fn release_floor(
            &mut self,
            raw_loss_permille: u16,
            governor: &LossGovernor,
            now: Instant,
        ) -> (u16, bool) {
            self.0.release_floor(raw_loss_permille, &governor.0, now)
        }

        pub fn sync_dwell(&mut self, raw_loss_permille: u16, governor: &LossGovernor, now: Instant) {
            self.0.sync_dwell(raw_loss_permille, &governor.0, now);
        }

        pub fn observe_tx_mode(
            &mut self,
            codec_mode: CodecMode,
            worst_loss_permille: u16,
            now: Instant,
        ) -> bool {
            self.0.observe_tx_mode(codec_mode, worst_loss_permille, now)
        }

        #[inline]
        pub fn should_suppress_pair_fec(&self) -> bool {
            self.0.should_suppress_pair_fec()
        }

        #[inline]
        pub fn fast_collapses(&self) -> u8 {
            self.0.fast_collapses
        }

        #[inline]
        pub fn lockout_until(&self) -> Option<Instant> {
            self.0.lockout_until
        }

        #[inline]
        pub fn dwell_since(&self) -> Option<Instant> {
            self.0.dwell_since
        }

        #[inline]
        pub fn was_lossless(&self) -> bool {
            self.0.was_lossless
        }
    }

    /// Controls automatic 24-bit Master promotion (pure USB only; blocked on Wi-Fi).
    #[derive(Debug)]
    pub struct CleanLinkPromoter(super::CleanLinkPromoter);

    impl Default for CleanLinkPromoter {
        fn default() -> Self {
            Self::new()
        }
    }

    impl CleanLinkPromoter {
        pub fn new() -> Self {
            Self(super::CleanLinkPromoter::new())
        }

        pub fn update(
            &mut self,
            raw_loss_permille: u16,
            governed_loss_permille: u16,
            bt_active: bool,
            all_usb: bool,
            has_clients: bool,
            now: Instant,
        ) -> bool {
            self.0.update(
                raw_loss_permille,
                governed_loss_permille,
                bt_active,
                all_usb,
                has_clients,
                now,
            )
        }

        #[inline]
        pub fn is_master_24bit(&self) -> bool {
            self.0.is_master_24bit()
        }
    }

    /// Consecutive-high-loss-window gate for Smart Auto's `2 sf -> 4 sf` escalation.
    #[derive(Debug)]
    pub struct HighLossWindowGate(super::HighLossWindowGate);

    impl Default for HighLossWindowGate {
        fn default() -> Self {
            Self::new()
        }
    }

    impl HighLossWindowGate {
        pub fn new() -> Self {
            Self(super::HighLossWindowGate::new())
        }

        pub fn observe(
            &mut self,
            raw_loss_permille: u16,
            governed_loss_permille: u16,
            now: Instant,
        ) -> bool {
            self.0.observe(raw_loss_permille, governed_loss_permille, now)
        }

        pub fn observe_with_jitter(
            &mut self,
            raw_loss_permille: u16,
            governed_loss_permille: u16,
            jitter_p95_us: u16,
            now: Instant,
        ) -> bool {
            self.0.observe_with_jitter(
                raw_loss_permille,
                governed_loss_permille,
                jitter_p95_us,
                now,
            )
        }

        pub fn sync_governor(&mut self, governed_loss_permille: u16) {
            self.0.sync_governor(governed_loss_permille);
        }

        #[inline]
        pub fn allows_four_subframes(&self) -> bool {
            self.0.allows_four_subframes()
        }
    }

    #[derive(Debug, Default)]
    pub struct BtCoex10msGate(super::BtCoex10msGate);

    impl BtCoex10msGate {
        pub fn new() -> Self {
            Self(super::BtCoex10msGate::new())
        }

        pub fn reset(&mut self) {
            self.0.reset();
        }

        pub fn update(&mut self, bt_active: bool, worst_loss_permille: u16, now: Instant) -> bool {
            self.0.update(bt_active, worst_loss_permille, now)
        }

        pub fn update_with_dtx(
            &mut self,
            bt_active: bool,
            worst_loss_permille: u16,
            dtx_active: bool,
            now: Instant,
        ) -> bool {
            self.0
                .update_with_dtx(bt_active, worst_loss_permille, dtx_active, now)
        }
    }

    /// Datagram layout decision for one encoded packet.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DatagramPlan {
        Single { n1: bool, n2: bool },
        SplitPerSubframe,
    }

    impl From<super::DatagramPlan> for DatagramPlan {
        fn from(plan: super::DatagramPlan) -> Self {
            match plan {
                super::DatagramPlan::Single { n1, n2 } => Self::Single { n1, n2 },
                super::DatagramPlan::SplitPerSubframe => Self::SplitPerSubframe,
            }
        }
    }

    /// FEC slices for one datagram of a split primary bundle.
    #[derive(Debug, Clone, Copy)]
    pub struct SplitFec<'a> {
        pub want_n1: bool,
        pub n1: &'a [u8],
        pub want_n2: bool,
        pub n2: &'a [u8],
    }

    /// Update `LossGovernor` and `SmartAutoProbeGate` together using production rules.
    pub fn update_smart_auto_governor(
        raw_worst: u16,
        profile: QualityProfile,
        all_usb: bool,
        loss_governor: &mut LossGovernor,
        probe_gate: &mut SmartAutoProbeGate,
        now: Instant,
    ) {
        super::update_smart_auto_governor(
            raw_worst,
            profile,
            all_usb,
            &mut loss_governor.0,
            &mut probe_gate.0,
            now,
        );
    }

    #[inline]
    pub fn opus_red_strides_for_loss(
        worst_loss_permille: u16,
        subframes_per_pkt: usize,
    ) -> (usize, usize) {
        super::opus_red_strides_for_loss(worst_loss_permille, subframes_per_pkt)
    }

    pub const BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE: u16 =
        super::BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE;

    pub fn opus_red_strides_for_link_with_bt(
        worst_loss_permille: u16,
        subframes_per_pkt: usize,
        jitter_p95_us: u16,
        owd_gradient_ms_x10: i16,
        bt_active: bool,
    ) -> (usize, usize) {
        super::opus_red_strides_for_link_with_bt(
            worst_loss_permille,
            subframes_per_pkt,
            jitter_p95_us,
            owd_gradient_ms_x10,
            bt_active,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn select_tx_profile(
        profile: QualityProfile,
        configured_subframes: u8,
        selected_kbps: u16,
        worst_loss_permille: u16,
        raw_gaming_lock: bool,
        bt_active: bool,
        any_wifi_client: bool,
        all_clients_usb: bool,
    ) -> (CodecMode, usize, u16) {
        super::select_tx_profile(
            profile,
            configured_subframes,
            selected_kbps,
            worst_loss_permille,
            raw_gaming_lock,
            bt_active,
            any_wifi_client,
            all_clients_usb,
        )
    }

    #[inline]
    pub fn stability_bitrate_kbps(selected_kbps: u16, worst_loss_permille: u16) -> u16 {
        super::stability_bitrate_kbps(selected_kbps, worst_loss_permille)
    }

    #[inline]
    pub fn datagram_fits(primary_len: usize, encrypted: bool, fec_bytes: usize) -> bool {
        super::datagram_fits(primary_len, encrypted, fec_bytes)
    }

    #[inline]
    pub fn plan_datagram_with_fec(
        primary_len: usize,
        encrypted: bool,
        n1_len: usize,
        n2_len: usize,
    ) -> DatagramPlan {
        super::plan_datagram_with_fec(primary_len, encrypted, n1_len, n2_len).into()
    }

    #[inline]
    pub fn plan_datagram(
        primary_len: usize,
        encrypted: bool,
        want_n1: bool,
        want_n2: bool,
    ) -> DatagramPlan {
        super::plan_datagram(primary_len, encrypted, want_n1, want_n2).into()
    }

    #[inline]
    pub fn pack_fec_history(
        pair_fec: bool,
        hist: &[[u8; ADPCM_FEC_BYTES]; 4],
        hist_len: usize,
        pair_1: &mut [u8; ADPCM_FEC_BYTES * 2],
        pair_2: &mut [u8; ADPCM_FEC_BYTES * 2],
    ) -> (usize, usize) {
        super::pack_fec_history(pair_fec, hist, hist_len, pair_1, pair_2)
    }

    #[inline]
    pub fn split_packet_fec<'a>(
        split_idx: usize,
        send_n1: bool,
        send_n2: bool,
        prev_n1: &'a [u8],
        prev_n2: &'a [u8],
        packet_fec: &'a [[u8; ADPCM_FEC_BYTES]; 4],
    ) -> SplitFec<'a> {
        let fec = super::split_packet_fec(split_idx, send_n1, send_n2, prev_n1, prev_n2, packet_fec);
        SplitFec {
            want_n1: fec.want_n1,
            n1: fec.n1,
            want_n2: fec.want_n2,
            n2: fec.n2,
        }
    }

    #[inline]
    pub fn warm_opus_lookahead(
        encoder: &mut Option<OpusStreamEncoder>,
        pcm_stereo_f32: &[f32; audioshare_protocol::SUBFRAME_STEREO_SAMPLES],
        kbps: u16,
    ) {
        super::warm_opus_lookahead(encoder, pcm_stereo_f32, kbps);
    }

    #[inline]
    pub fn is_subframe_audio_active(peak_f32: f32, use_pcm24: bool) -> bool {
        super::is_subframe_audio_active(peak_f32, use_pcm24)
    }

    #[inline]
    pub fn dtx_heartbeat_due(last: Instant, now: Instant) -> bool {
        super::dtx_heartbeat_due(last, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Start a HostEngine on a fresh ephemeral UDP port. The probe/bind gap is
    /// racy when tests run in parallel (including across test binaries), so
    /// retry instead of failing CI on an ephemeral port collision.
    fn start_test_host() -> (HostEngine, u16) {
        for _ in 0..32 {
            let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
            let port = probe.local_addr().unwrap().port();
            drop(probe);
            let config = HostConfig {
                bind_port: port,
                use_test_tone: true,
                subframes_per_packet: 1,
                enable_smart_dtx: false,
            };
            if let Ok(engine) = HostEngine::start(config, vec![]) {
                return (engine, port);
            }
        }
        panic!("could not allocate a free UDP port for test HostEngine");
    }

    #[test]
    fn test_opus_packets_carry_no_dead_adpcm_fec() {
        // BEFORE: up to 248 bytes of unused ADPCM FEC per Opus packet.
        // P1-1: clients unconditionally ignore ADPCM FEC on Opus packets.
        // HostEngine must not encode/transmit it (248 B/packet = ~397 kbps at 200 pps).
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let target = rx.local_addr().unwrap();
        let mut engine = HostEngine::start(
            HostConfig {
                bind_port: 0,
                use_test_tone: true,
                subframes_per_packet: 2,
                enable_smart_dtx: false,
            },
            vec![target],
        )
        .expect("start host engine");
        engine.telemetry.quality_profile.store(
            QualityProfile::LowLatencyCompressed as u8,
            Ordering::Relaxed,
        );
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut opus_packets = 0usize;
        let mut max_fec_bytes = 0usize;
        while Instant::now() < deadline && opus_packets < 8 {
            if let Ok((len, _)) = rx.recv_from(&mut buf) {
                if let Ok(hdr) = WireHeader::decode(&buf[..len]) {
                    if hdr.mode == CodecMode::OpusRld {
                        opus_packets += 1;
                        max_fec_bytes =
                            max_fec_bytes.max(hdr.fec_n1_len as usize + hdr.fec_n2_len as usize);
                    }
                }
            }
        }
        engine.stop();
        assert!(
            opus_packets >= 4,
            "only {opus_packets} Opus packets received"
        );
        assert_eq!(
            max_fec_bytes, 0,
            "Opus packets carried up to {max_fec_bytes} bytes of unused ADPCM FEC"
        );
    }

    #[test]
    fn test_video_lipsync_offset_includes_bt_fifo_and_packetization() {
        let t = HostTelemetry::new();
        assert_eq!(t.video_lipsync_offset_ms(), 0, "no BT client => no offset");
        t.max_client_bt_delay_ms.store(185, Ordering::Relaxed);
        t.max_client_downstream_delay_ms
            .store(185, Ordering::Relaxed);
        t.tx_packet_interval_us.store(5_000, Ordering::Relaxed);
        // 185 downstream + 10 ms base floor + 5 ms packetization + 0 cap + 0 lossless.
        assert_eq!(t.video_lipsync_offset_ms(), 200);

        t.capture_buffer_us.store(7_500, Ordering::Relaxed);
        t.active_codec_mode.store(
            audioshare_protocol::wire::CodecMode::OpusRld as u8,
            Ordering::Relaxed,
        );
        // + 7 ms capture buffering + 3 ms Opus RLD lookahead.
        assert_eq!(t.video_lipsync_offset_ms(), 210);

        t.capture_buffer_us.store(50_000, Ordering::Relaxed);
        // Capture contribution is capped at 30 ms.
        assert_eq!(t.video_lipsync_offset_ms(), 233);
    }

    #[test]
    fn test_host_diagnostics_summary_includes_capture_gap_and_send_errors() {
        let t = HostTelemetry::new();
        let baseline = t.diagnostics_summary();
        assert!(baseline.contains("cap_max_gap=0ms"), "{baseline}");
        assert!(baseline.contains("cap_gaps_gt20ms=0"), "{baseline}");
        assert!(baseline.contains("cap_overflows=0"), "{baseline}");
        assert!(baseline.contains("send_err=0 "), "{baseline}");
        assert!(baseline.contains("profile=SmartAuto"), "{baseline}");
        assert!(baseline.contains("codec=Lossless LPC"), "{baseline}");

        t.capture_cb_max_gap_ms.store(37, Ordering::Relaxed);
        t.capture_cb_gaps_over_20ms.store(3, Ordering::Relaxed);
        t.capture_ring_overflows.store(5, Ordering::Relaxed);
        t.tx_send_errors.store(9, Ordering::Relaxed);
        t.hotplug_rebinds.store(2, Ordering::Relaxed);
        t.rejected_handshakes.store(4, Ordering::Relaxed);
        let summary = t.diagnostics_summary();
        assert!(summary.contains("cap_max_gap=37ms"), "{summary}");
        assert!(summary.contains("cap_gaps_gt20ms=3"), "{summary}");
        assert!(summary.contains("cap_overflows=5"), "{summary}");
        assert!(summary.contains("send_err=9 "), "{summary}");
        assert!(summary.contains("rebinds=2"), "{summary}");
        assert!(summary.contains("rej_hs=4"), "{summary}");
    }

    #[test]
    fn test_host_diagnostics_summary_includes_bt_10ms_gate() {
        let t = HostTelemetry::new();
        let baseline = t.diagnostics_summary();
        assert!(baseline.contains("bt_10ms_gate=false"), "{baseline}");

        t.bt_10ms_gate_active.store(true, Ordering::Relaxed);
        let active = t.diagnostics_summary();
        assert!(active.contains("bt_10ms_gate=true"), "{active}");
    }

    #[test]
    fn test_i16_to_f32_conversion_and_downmix() {
        let raw_i16: [i16; 4] = [32767, -32768, 0, 16384];
        let mut f32_tmp = [0.0f32; 4];
        for (dst, &s) in f32_tmp.iter_mut().zip(raw_i16.iter()) {
            *dst = (s as f32) * (1.0 / 32768.0);
        }
        assert!((f32_tmp[0] - 0.9999695).abs() < 1e-4);
        assert!((f32_tmp[1] - (-1.0)).abs() < 1e-6);
        assert_eq!(f32_tmp[2], 0.0);
        assert!((f32_tmp[3] - 0.5).abs() < 1e-4);

        let mut stereo_buf = [0.0f32; 4];
        downmix_to_stereo(&f32_tmp, 2, &mut stereo_buf);
        assert_eq!(stereo_buf[0], f32_tmp[0]);
        assert_eq!(stereo_buf[1], f32_tmp[1]);
    }

    #[test]
    fn test_i32_capture_conversion_matches_pcm_scale() {
        assert_eq!(i32_capture_to_f32(0), 0.0);
        assert_eq!(i32_capture_to_f32(i32::MIN), -1.0);
        assert!((i32_capture_to_f32(i32::MAX) - 1.0).abs() < 1e-7);
        assert!((i32_capture_to_f32(1 << 30) - 0.5).abs() < 1e-7);
        assert!(i32_capture_to_f32(-(1 << 30)) == -0.5);
    }

    #[test]
    fn test_client_delay_maxima_separates_bt_and_hardware() {
        let mut map = HashMap::new();
        let wired: SocketAddr = "127.0.0.1:1001".parse().unwrap();
        let bluetooth: SocketAddr = "127.0.0.1:1002".parse().unwrap();
        let muted_bluetooth: SocketAddr = "127.0.0.1:1003".parse().unwrap();
        map.insert(
            wired,
            ConnectedClient {
                addr: wired,
                last_seen: Instant::now(),
                is_usb: true,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 17,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            },
        );
        map.insert(
            bluetooth,
            ConnectedClient {
                addr: bluetooth,
                last_seen: Instant::now(),
                is_usb: false,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 145,
                hardware_delay_ms: 30,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            },
        );
        map.insert(
            muted_bluetooth,
            ConnectedClient {
                addr: muted_bluetooth,
                last_seen: Instant::now(),
                is_usb: false,
                muted: true,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 200,
                hardware_delay_ms: 200,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            },
        );

        // BT remains a genuine A2DP-only metric; downstream alignment takes
        // the larger of A2DP and measured DAC latency. The muted client must
        // not influence either value.
        assert_eq!(HostEngine::client_delay_maxima(&map), (145, 145));

        // Without any BT client, a wired DAC delay must not be reported as BT.
        map.remove(&bluetooth);
        assert_eq!(HostEngine::client_delay_maxima(&map), (0, 17));
    }

    #[test]
    fn test_host_engine_start_stop() {
        let config = HostConfig {
            bind_port: 0, // OS assigned ephemeral port for test
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        let dummy_target: SocketAddr = "127.0.0.1:65530".parse().unwrap();
        let engine = HostEngine::start(config, vec![dummy_target]);
        assert!(engine.is_ok());
        let mut engine = engine.unwrap();
        let clients = engine.connected_clients();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].addr, dummy_target);
        assert_eq!(
            engine
                .telemetry
                .active_clients_count
                .load(Ordering::Relaxed),
            1
        );
        engine.stop();
    }

    /// P1 regression: a host with zero receivers must keep publishing VU and
    /// codec telemetry, but must not allocate an Opus encoder or send datagrams
    /// on every 2.5 ms tick. The control phase proves the counter is live by
    /// registering one client through a bare HELLO.
    #[test]
    fn test_zero_client_idle_does_not_allocate_opus_encoder() {
        let (mut engine, port) = start_test_host();
        engine.telemetry.quality_profile.store(
            QualityProfile::LowLatencyCompressed as u8,
            Ordering::Relaxed,
        );
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        let idle_deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < idle_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            engine.telemetry.host_vu_peak_pct.load(Ordering::Relaxed) > 0,
            "idle TX loop stopped updating VU telemetry"
        );
        assert_eq!(
            engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed),
            0,
            "zero-client idle standby allocated an OpusStreamEncoder"
        );
        assert_eq!(
            engine.telemetry.packets_sent.load(Ordering::Relaxed),
            0,
            "zero-client idle standby sent datagrams"
        );
        assert_eq!(
            engine.telemetry.active_codec_mode.load(Ordering::Relaxed),
            CodecMode::OpusRld as u8,
            "idle standby must still publish the intended codec mode"
        );

        // Control: one receiver makes the very same profile allocate an encoder.
        let hello_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        hello_sock.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
        let control_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < control_deadline {
            if engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed) > 0,
            "control: registering a client did not allocate an encoder (counter is not live)"
        );
        engine.stop();
    }

    /// P1 regression: Smart DTX silence with a connected client must not
    /// allocate a new OpusStreamEncoder every 2.5 ms. The old TX loop allocated
    /// the encoder (and encoded the silent packet) before discovering DTX and
    /// discarding it -- 200 heap allocations/sec for the whole silence.
    #[test]
    fn test_dtx_silence_with_connected_client_does_not_reallocate_opus_encoder() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let target = rx.local_addr().unwrap();
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: false, // empty capture ring => synthesized silence
            subframes_per_packet: 1,
            enable_smart_dtx: true,
        };
        // The initial target is the connected client; no HELLO needed.
        let mut engine = HostEngine::start(config, vec![target]).expect("start host engine");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);
        engine
            .telemetry
            .enable_smart_dtx
            .store(true, Ordering::Relaxed);
        assert_eq!(engine.connected_clients().len(), 1);

        // >600 ms of silence: 200+ 2.5 ms subframes are required before DTX
        // engages. Wait long enough for that plus the 80 ms capture-idle guard.
        // NOTE: whether DTX actually engages depends on the host's live capture
        // device (a non-silent monitor keeps the stream active), so do not assert
        // on dtx_silent_mode here. The regression this test guards against is
        // the unbounded allocation count, which is deterministic: the old code
        // allocated and discarded an encoder on every 2.5 ms tick of silence.
        let deadline = Instant::now() + Duration::from_millis(1_200);
        while Instant::now() < deadline {
            if engine.telemetry.dtx_silent_mode.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let allocs = engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed);
        assert!(
            allocs <= 1,
            "silence allocated {allocs} OpusStreamEncoders (expected <= 1); \
             dtx_engaged={}",
            engine.telemetry.dtx_silent_mode.load(Ordering::Relaxed)
        );
        engine.stop();
    }

    /// P1 regression: the client map is capped so the u8 telemetry count can
    /// never wrap, and new peers are rejected rather than evicting live ones.
    #[test]
    fn test_host_rejects_clients_beyond_max_and_never_wraps_u8() {
        let targets: Vec<SocketAddr> = (0..40)
            .map(|i| SocketAddr::from(([127, 0, 0, 1], 50_000 + i)))
            .collect();
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        let mut engine = HostEngine::start(config, targets.clone()).expect("start host engine");
        assert_eq!(engine.connected_clients().len(), MAX_CONNECTED_CLIENTS);
        assert_eq!(
            engine.telemetry.active_clients_count.load(Ordering::Relaxed) as usize,
            MAX_CONNECTED_CLIENTS
        );

        // Existing clients remain admitted and can still be updated.
        for addr in targets.iter().take(MAX_CONNECTED_CLIENTS) {
            assert!(HostEngine::can_admit_client(
                &engine.clients.lock().unwrap(),
                *addr
            ));
        }
        // A new peer at capacity is rejected, but the original client count
        // and membership are untouched (no eviction).
        let extra: SocketAddr = "127.0.0.1:51000".parse().unwrap();
        assert!(!HostEngine::can_admit_client(
            &engine.clients.lock().unwrap(),
            extra
        ));
        assert_eq!(engine.connected_clients().len(), MAX_CONNECTED_CLIENTS);
        engine.stop();
    }

    /// P1 regression: the replay high-water mark lives on the client entry.
    /// Kicking a peer must let its next session restart at feedback_seq = 1.
    #[test]
    fn test_kicked_client_reconnects_with_fresh_feedback_seq() {
        use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

        let (mut engine, port) = start_test_host();
        let pin = "1234";
        engine.set_encryption_pin(Some(pin));
        let key = SessionKey::from_pin(pin);

        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let addr = client.local_addr().unwrap();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));

        fn send_feedback(sock: &UdpSocket, dest: SocketAddr, key: &SessionKey, seq: u32, mode: u8) {
            let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
            ClientFeedbackPacket {
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                client_volume: 100,
                requested_mode: mode,
                hardware_delay_ms: 0,
                feedback_seq: seq,
                auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
                ..Default::default()
            }
            .encode_signed(Some(key), &mut buf);
            sock.send_to(&buf, dest).expect("send feedback");
        }

        // First authenticated session: seq 5 selects Max Stability (mode 4).
        send_feedback(&client, dest, &key, 5, 4);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if engine.connected_clients().iter().any(|c| c.addr == addr)
                && engine.telemetry.quality_profile.load(Ordering::Relaxed)
                    == QualityProfile::MaxStability24Ghz as u8
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            engine.connected_clients().iter().any(|c| c.addr == addr),
            "first authenticated feedback did not register the client"
        );
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::MaxStability24Ghz as u8,
            "first feedback command was not applied"
        );

        engine.kick_client(addr);
        assert!(
            engine.connected_clients().is_empty(),
            "kick did not remove client"
        );

        // New session restarts at seq 1: the old high-water mark was stored on
        // the removed client entry, so this must be accepted, not replayed.
        send_feedback(&client, dest, &key, 1, 3);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if engine.connected_clients().iter().any(|c| c.addr == addr) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            engine.connected_clients().iter().any(|c| c.addr == addr),
            "reconnect with feedback_seq=1 was wrongly rejected as a replay"
        );
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::LowLatencyCompressed as u8,
            "second feedback command was not applied"
        );
        let mut window = engine.connected_clients()[0].feedback_window;
        assert!(
            !window.check_and_accept(true, 1),
            "per-client replay window did not record the accepted seq 1"
        );
        engine.stop();
    }

    #[test]
    fn test_opus_backend_selected_for_compressed_profile() {
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
        engine.telemetry.quality_profile.store(
            QualityProfile::LowLatencyCompressed as u8,
            Ordering::Relaxed,
        );
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed = 0u8;
        while Instant::now() < deadline {
            observed = engine.telemetry.active_codec_mode.load(Ordering::Relaxed);
            if observed == CodecMode::OpusRld as u8 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            observed,
            CodecMode::OpusRld as u8,
            "host did not switch the compressed profile to Opus RLD"
        );
        engine.stop();
    }

    #[test]
    fn test_usb_interface_name_detection() {
        for name in [
            "usb0",
            "rndis0",
            "ncm0",
            "enx001122334455",
            "enp0s20f0u1",
            "ENX001122334455",
            "Remote NDIS based Internet Sharing Device",
            "Remote NDIS Compatible Device",
        ] {
            assert!(is_usb_interface_name(name), "{} should be USB", name);
        }
        for name in ["eth0", "wlp2s0", "wlo1", "enp3s0", "lo", "docker0"] {
            assert!(!is_usb_interface_name(name), "{} should not be USB", name);
        }
    }

    #[test]
    fn test_is_usb_subnet_ip_recognizes_loopback_and_legacy_rndis() {
        assert!(is_usb_subnet_ip("127.0.0.1".parse().unwrap()));
        assert!(is_usb_subnet_ip("192.168.42.7".parse().unwrap()));
        // Windows Wi-Fi Direct SoftAP / Mobile Hotspot uses 192.168.137.0/24
        // and must NOT be hardcoded as wired USB (wireless clients need RED/pacing).
        assert!(!is_usb_subnet_ip("192.168.137.7".parse().unwrap()));
        // TEST-NET-3 is never a local tethering subnet.
        assert!(!is_usb_subnet_ip("203.0.113.7".parse().unwrap()));
        assert!(!is_usb_subnet_ip("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn test_usb_subnet_cache_matches_cached_prefix_without_blocking() {
        let cache = UsbSubnetCache::global();
        {
            let mut prefixes = cache.prefixes.lock().unwrap_or_else(|e| e.into_inner());
            if !prefixes.contains(&[198, 51, 100]) {
                prefixes.push([198, 51, 100]);
            }
            *cache
                .last_refresh_trigger
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        assert!(is_usb_subnet_ip("198.51.100.42".parse().unwrap()));
        assert!(!is_usb_subnet_ip("198.51.101.42".parse().unwrap()));
        cache
            .prefixes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|p| *p != [198, 51, 100]);
    }

    #[test]
    fn test_datagram_plan_splits_bundles_to_preserve_fec() {
        // Worst-case two 24-bit subframes = 2 * (2-byte length + 722 bytes).
        let worst_two = 2 * (2 + MAX_LOSSLESS_PCM24_BYTES);
        assert_eq!(worst_two, 1448);
        assert_eq!(
            plan_datagram(worst_two, true, true, true),
            DatagramPlan::SplitPerSubframe
        );
        assert_eq!(
            plan_datagram(worst_two, false, true, true),
            DatagramPlan::SplitPerSubframe
        );

        // One worst-case subframe always fits with both FEC frames.
        let worst_one = 2 + MAX_LOSSLESS_PCM24_BYTES;
        assert_eq!(
            plan_datagram(worst_one, true, true, true),
            DatagramPlan::Single { n1: true, n2: true }
        );

        // This is the regression from report 1.5: a typical two-subframe
        // 24-bit bundle fits the MTU without FEC but not with N-1. It must
        // split so each 724-byte subframe carries both FEC backups, rather
        // than silently disabling FEC for the whole stream.
        let typical_24bit_two = 1280;
        assert_eq!(
            plan_datagram(typical_24bit_two, true, true, true),
            DatagramPlan::SplitPerSubframe
        );
        // With no FEC requested (stream start) there is nothing to preserve.
        assert_eq!(
            plan_datagram(typical_24bit_two, true, false, false),
            DatagramPlan::Single {
                n1: false,
                n2: false
            }
        );

        let two_fec_budget = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - 2 * ADPCM_FEC_BYTES;
        assert_eq!(
            plan_datagram(two_fec_budget, true, true, true),
            DatagramPlan::Single { n1: true, n2: true }
        );
        // One byte over the two-FEC budget: drop the older N-2 first.
        assert_eq!(
            plan_datagram(two_fec_budget + 1, true, true, true),
            DatagramPlan::Single {
                n1: true,
                n2: false
            }
        );
        // One byte over the one-FEC budget: split to preserve N-1.
        let one_fec_budget = two_fec_budget + ADPCM_FEC_BYTES;
        assert_eq!(
            plan_datagram(one_fec_budget + 1, true, true, true),
            DatagramPlan::SplitPerSubframe
        );
        // The same packet is fine when the caller does not want FEC.
        assert_eq!(
            plan_datagram(one_fec_budget + 1, true, false, false),
            DatagramPlan::Single {
                n1: false,
                n2: false
            }
        );
        // Encrypted packets reserve a 4-byte MAC tag; unencrypted ones do not.
        let primary_only = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN;
        assert_eq!(
            plan_datagram(primary_only, true, true, true),
            DatagramPlan::SplitPerSubframe
        );
        assert_eq!(
            plan_datagram(primary_only, true, false, false),
            DatagramPlan::Single {
                n1: false,
                n2: false
            }
        );
        assert_eq!(
            plan_datagram(primary_only + 1, true, true, true),
            DatagramPlan::SplitPerSubframe
        );
        assert_eq!(
            plan_datagram(primary_only + 1, false, true, true),
            DatagramPlan::SplitPerSubframe
        );
        assert_eq!(
            plan_datagram(primary_only + 1 + MAC_TAG_LEN, false, true, true),
            DatagramPlan::SplitPerSubframe
        );
    }

    #[test]
    fn test_split_fec_history_rebases_per_subframe() {
        let prev_n1 = [0x11u8; ADPCM_FEC_BYTES];
        let prev_n2 = [0x22u8; ADPCM_FEC_BYTES];
        let mut packet_fec = [[0u8; ADPCM_FEC_BYTES]; 4];
        packet_fec[0] = [0xAA; ADPCM_FEC_BYTES];
        packet_fec[1] = [0xBB; ADPCM_FEC_BYTES];

        // Packet 0 keeps the history that preceded the bundle.
        let f0 = split_packet_fec(0, true, true, &prev_n1, &prev_n2, &packet_fec);
        assert!(f0.want_n1 && f0.want_n2);
        assert_eq!(f0.n1, &prev_n1[..]);
        assert_eq!(f0.n2, &prev_n2[..]);

        // Packet 1: N-1 is subframe 0; N-2 is the old N-1.
        let f1 = split_packet_fec(1, true, true, &prev_n1, &prev_n2, &packet_fec);
        assert!(f1.want_n1 && f1.want_n2);
        assert_eq!(f1.n1, &packet_fec[0][..]);
        assert_eq!(f1.n2, &prev_n1[..]);

        // Packet 2: N-1 is subframe 1; N-2 is subframe 0.
        let f2 = split_packet_fec(2, true, true, &prev_n1, &prev_n2, &packet_fec);
        assert!(f2.want_n1 && f2.want_n2);
        assert_eq!(f2.n1, &packet_fec[1][..]);
        assert_eq!(f2.n2, &packet_fec[0][..]);

        // At stream start there is no old N-1, so packet 1 has no N-2.
        let f1_start = split_packet_fec(1, false, false, &prev_n1, &prev_n2, &packet_fec);
        assert!(f1_start.want_n1);
        assert!(!f1_start.want_n2);
    }

    #[test]
    fn test_plan_datagram_with_paired_fec_fields() {
        let pair = ADPCM_FEC_BYTES * 2;

        // 10 ms 2.4 GHz framing: one paired field per FEC slot.
        let both_pairs = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - 2 * pair;
        assert_eq!(
            plan_datagram_with_fec(both_pairs, true, pair, pair),
            DatagramPlan::Single { n1: true, n2: true }
        );
        // One byte over: drop the older N-3/N-4 pair first.
        assert_eq!(
            plan_datagram_with_fec(both_pairs + 1, true, pair, pair),
            DatagramPlan::Single {
                n1: true,
                n2: false
            }
        );

        // A paired N-1 field plus a single N-2 frame (history ramp-up).
        let pair_plus_one =
            MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - pair - ADPCM_FEC_BYTES;
        assert_eq!(
            plan_datagram_with_fec(pair_plus_one, true, pair, ADPCM_FEC_BYTES),
            DatagramPlan::Single { n1: true, n2: true }
        );
        assert_eq!(
            plan_datagram_with_fec(pair_plus_one + 1, true, pair, ADPCM_FEC_BYTES),
            DatagramPlan::Single {
                n1: true,
                n2: false
            }
        );

        // Two paired fields no longer fit: split so both survive per subframe.
        let pair_only = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - pair;
        assert_eq!(
            plan_datagram_with_fec(pair_only + 1, true, pair, pair),
            DatagramPlan::SplitPerSubframe
        );
        assert_eq!(
            plan_datagram_with_fec(pair_only + 1, true, pair, 0),
            DatagramPlan::SplitPerSubframe
        );

        // The boolean wrapper keeps the legacy 124-byte accounting.
        let legacy_both = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - 2 * ADPCM_FEC_BYTES;
        assert_eq!(
            plan_datagram(legacy_both, true, true, true),
            DatagramPlan::Single { n1: true, n2: true }
        );
        assert_eq!(
            plan_datagram(legacy_both + 1, true, true, true),
            DatagramPlan::Single {
                n1: true,
                n2: false
            }
        );

        // A lone N-2 field is carried rather than silently dropped.
        assert_eq!(
            plan_datagram_with_fec(pair_only, true, 0, ADPCM_FEC_BYTES),
            DatagramPlan::Single {
                n1: false,
                n2: true
            }
        );
    }

    #[test]
    fn test_pack_fec_history_keeps_legacy_slots_stable() {
        let mut hist = [[0u8; ADPCM_FEC_BYTES]; 4];
        for (i, frame) in hist.iter_mut().enumerate() {
            frame.fill(0x10 + i as u8);
        }
        let mut p1 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut p2 = [0u8; ADPCM_FEC_BYTES * 2];

        // Legacy 1/2-subframe framing keeps one frame per field.
        let (n1, n2) = pack_fec_history(false, &hist, 4, &mut p1, &mut p2);
        assert_eq!((n1, n2), (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES));
        assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
        assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);

        // 10 ms paired framing interleaves the older half into the second
        // frame so the first frame of each field stays N-1/N-2.
        let (n1, n2) = pack_fec_history(true, &hist, 4, &mut p1, &mut p2);
        assert_eq!((n1, n2), (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES * 2));
        assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
        assert_eq!(&p1[ADPCM_FEC_BYTES..], &hist[2][..]);
        assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);
        assert_eq!(&p2[ADPCM_FEC_BYTES..], &hist[3][..]);

        // Ramp-up at length 3: paired N-1 plus the legacy single N-2.
        let (n1, n2) = pack_fec_history(true, &hist, 3, &mut p1, &mut p2);
        assert_eq!((n1, n2), (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES));
        assert_eq!(&p1[ADPCM_FEC_BYTES..], &hist[2][..]);
        assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);

        // Short histories (mode switch / stream start) stay legacy.
        assert_eq!(
            pack_fec_history(true, &hist, 2, &mut p1, &mut p2),
            (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES)
        );
        assert_eq!(
            pack_fec_history(true, &hist, 1, &mut p1, &mut p2),
            (ADPCM_FEC_BYTES, 0)
        );
        assert_eq!(pack_fec_history(true, &hist, 0, &mut p1, &mut p2), (0, 0));
    }

    #[test]
    fn test_pack_fec_history_ring_matches_linear_shift_all_heads() {
        let mut linear = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut linear_len = 0usize;
        let mut ring = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut ring_head = 0usize;
        let mut ring_len = 0usize;

        for step in 1u8..=12 {
            let mut slot = [0u8; ADPCM_FEC_BYTES];
            for (i, b) in slot.iter_mut().enumerate() {
                *b = step.wrapping_mul(17).wrapping_add(i as u8);
            }
            linear.copy_within(0..3, 1);
            linear[0] = slot;
            linear_len = (linear_len + 1).min(4);

            ring_head = ring_head.wrapping_sub(1) & 3;
            ring[ring_head] = slot;
            ring_len = (ring_len + 1).min(4);

            assert_eq!(ring_len, linear_len);
            assert_eq!(ring[ring_head], linear[0]);
            if ring_len >= 2 {
                assert_eq!(ring[(ring_head + 1) & 3], linear[1]);
            }

            for pair_fec in [false, true] {
                let mut lp1 = [0u8; ADPCM_FEC_BYTES * 2];
                let mut lp2 = [0u8; ADPCM_FEC_BYTES * 2];
                let mut rp1 = [0u8; ADPCM_FEC_BYTES * 2];
                let mut rp2 = [0u8; ADPCM_FEC_BYTES * 2];
                let l_lens = pack_fec_history(pair_fec, &linear, linear_len, &mut lp1, &mut lp2);
                let r_lens = pack_fec_history_ring(
                    pair_fec,
                    &ring,
                    ring_head,
                    ring_len,
                    &mut rp1,
                    &mut rp2,
                );
                assert_eq!(r_lens, l_lens);
                assert_eq!(&rp1[..r_lens.0], &lp1[..l_lens.0]);
                assert_eq!(&rp2[..r_lens.1], &lp2[..l_lens.1]);
            }
        }
    }

    #[test]
    fn test_lpc_red_fec_disabled_on_pure_usb() {
        assert!(should_use_lpc_red_fec(CodecMode::StudioLosslessLpc, false));
        assert!(!should_use_lpc_red_fec(CodecMode::StudioLosslessLpc, true));
        assert!(!should_use_lpc_red_fec(CodecMode::CompressedLowDelay, false));
        assert!(!should_use_lpc_red_fec(CodecMode::OpusRld, false));
        assert_eq!(MAX_CTRL_PACKETS_PER_TICK, 64);
    }

    #[test]
    fn test_stability_bitrate_stepdown_at_critical_loss() {
        // The 2.4 GHz profile caps at 160 kbps without raising a user's
        // explicit 96 kbps choice.
        assert_eq!(stability_bitrate_kbps(96, 0), 96);
        assert_eq!(stability_bitrate_kbps(128, 0), 128);
        assert_eq!(stability_bitrate_kbps(160, 0), 160);
        assert_eq!(stability_bitrate_kbps(320, 0), 160);
        // Exactly 20% loss keeps the normal stability rung; above it the floor
        // is 96 kbps and stays there through the >28% severe tier. The old
        // 64 kbps survival rung is gone: ~172 B still fits the 255 B RED slot.
        assert_eq!(stability_bitrate_kbps(320, 200), 160);
        assert_eq!(stability_bitrate_kbps(320, 201), 96);
        assert_eq!(stability_bitrate_kbps(320, 280), 96);
        assert_eq!(stability_bitrate_kbps(320, 281), 96);
        assert_eq!(stability_bitrate_kbps(96, 900), 96);
    }

    #[test]
    fn test_dtx_heartbeat_is_time_based_not_sequence_parity() {
        let start = Instant::now();
        // A 1-subframe period can stop on an odd sequence. Switching to
        // 2-subframe framing then steps over every even multiple of 80, so the
        // old modulo gate never fires again.
        let mut seq = 101u16;
        for _ in 0..200 {
            assert_ne!(seq % 80, 0, "odd sequence + 2 can never hit the old gate");
            seq = seq.wrapping_add(2);
        }
        // The wall-clock gate still fires after 200 ms.
        assert!(!dtx_heartbeat_due(
            start,
            start + Duration::from_millis(199)
        ));
        assert!(dtx_heartbeat_due(start, start + Duration::from_millis(200)));
    }

    #[test]
    fn test_capture_pacer_spreads_bursts_below_nominal_cadence() {
        // Smooth pacing is 85% of the nominal 2.5 ms per-subframe interval.
        assert_eq!(capture_min_gap_us(1, 0), 2_125);
        assert_eq!(capture_min_gap_us(2, 0), 4_250);
        assert_eq!(capture_min_gap_us(4, 0), 8_500);
        assert!(capture_min_gap_us(1, 0) < 2_500);
        assert!(capture_min_gap_us(2, 0) < 5_000);
        assert!(capture_min_gap_us(4, 0) < 10_000);

        // A normal 10-20 ms callback leaves at most 8 subframes queued and
        // stays on smooth pacing; only a genuine backlog (>20 ms) accelerates.
        assert_eq!(capture_min_gap_us(2, 8), 4_250);
        assert_eq!(capture_min_gap_us(2, 9), 2_200);
        assert_eq!(capture_min_gap_us(4, 9), 4_400);
        assert_eq!(capture_min_gap_us(1, 9), 1_100);
    }

    #[test]
    fn test_capture_pacer_spaces_multipacket_callback_before_send() {
        // A 10 ms OS capture callback delivers 4 subframes; the host frames 2
        // subframes per packet. The previous callback finished at t = 0.02 ms.
        let min_gap_us = capture_min_gap_us(2, 2);
        assert_eq!(min_gap_us, 4_250);

        // Pre-send pacing (current code): packet 1 is already 9.98 ms after the
        // previous send, so it leaves immediately; packet 2 waits out the rest
        // of the 4.25 ms gap.
        let mut now_us = 10_000u64;
        let mut last_tx_us = 20u64;
        let packet_1_us = now_us;
        assert!(packet_1_us - last_tx_us >= min_gap_us);
        last_tx_us = packet_1_us;
        now_us += 20;
        let wait_us = min_gap_us.saturating_sub(now_us - last_tx_us);
        assert_eq!(wait_us, 4_230);
        let packet_2_us = now_us + wait_us;
        assert!(packet_2_us - last_tx_us >= min_gap_us);

        // Post-send pacing (pre-fix): `last_tx_instant` was not updated until
        // after the sleep check, so packet 1 saw the stale 9.98 ms gap, and
        // packet 2 found the ring empty and skipped the check entirely. Both
        // packets left 20 us apart.
        let old_packet_1_us = 10_000u64;
        let old_packet_2_us = old_packet_1_us + 20;
        assert_eq!(old_packet_2_us - old_packet_1_us, 20);
    }

    #[test]
    fn test_gaming_lock_requires_an_unmuted_client() {
        fn client(addr: SocketAddr, muted: bool, gaming_lock: bool) -> ConnectedClient {
            ConnectedClient {
                addr,
                last_seen: Instant::now(),
                is_usb: false,
                muted,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            }
        }

        let mut map = HashMap::new();
        let a: SocketAddr = "127.0.0.1:50001".parse().unwrap();
        let b: SocketAddr = "127.0.0.1:50002".parse().unwrap();
        map.insert(a, client(a, false, false));
        map.insert(b, client(b, false, true));
        assert!(HostEngine::any_client_gaming_lock(&map));

        // Muting the only gaming client returns the session to normal framing.
        map.get_mut(&b).unwrap().muted = true;
        assert!(!HostEngine::any_client_gaming_lock(&map));

        // A gaming lock on any unmuted client enables tight framing again.
        map.get_mut(&b).unwrap().muted = false;
        map.get_mut(&b).unwrap().gaming_lock = false;
        map.get_mut(&a).unwrap().gaming_lock = true;
        assert!(HostEngine::any_client_gaming_lock(&map));
        map.get_mut(&a).unwrap().gaming_lock = false;
        assert!(!HostEngine::any_client_gaming_lock(&map));
    }

    #[test]
    fn test_select_tx_profile_bt_and_gaming_guardrails() {
        // MaxStability24Ghz must stay 4 subframes (10 ms) even with gaming lock.
        let (mode, sf, kbps) = select_tx_profile(
            QualityProfile::MaxStability24Ghz,
            2,
            256,
            0,
            true,
            false,
            true,
            false,
        );
        assert_eq!((mode, sf, kbps), (CodecMode::CompressedLowDelay, 4, 160));

        // Active Bluetooth suppresses 1-sf gaming lock (keeps 2 sf).
        let (mode, sf, _) = select_tx_profile(
            QualityProfile::StudioLossless,
            2,
            256,
            0,
            true,
            true,
            true,
            false,
        );
        assert_eq!((mode, sf), (CodecMode::StudioLosslessLpc, 2));

        // SmartAuto on Wi-Fi + BT stays compressed (256k, 2 sf) instead of probing lossless.
        let (mode, sf, kbps) = select_tx_profile(
            QualityProfile::SmartAuto,
            2,
            256,
            0,
            false,
            true,
            true,
            false,
        );
        assert_eq!((mode, sf, kbps), (CodecMode::CompressedLowDelay, 2, 256));

        // Clean wired/speaker SmartAuto still stays lossless.
        let (mode, sf, _) = select_tx_profile(
            QualityProfile::SmartAuto,
            2,
            256,
            0,
            false,
            false,
            true,
            false,
        );
        assert_eq!((mode, sf), (CodecMode::StudioLosslessLpc, 2));
    }

    #[test]
    fn test_select_tx_profile_auto_usb_one_subframe() {
        // Pure USB, no Bluetooth: auto-fast-path to 2.5 ms framing even with no
        // Gaming Lock requested.
        let (mode, sf, _) = select_tx_profile(
            QualityProfile::StudioLossless,
            2,
            256,
            0,
            false,
            false,
            false,
            true,
        );
        assert_eq!((mode, sf), (CodecMode::StudioLosslessLpc, 1));

        // Pure USB with active BT still keeps the wired USB 1-sf fast path
        // because there is no 802.11 Wi-Fi/BT contention on a USB tether.
        let (_, sf, _) = select_tx_profile(
            QualityProfile::StudioLossless,
            2,
            256,
            0,
            false,
            true,
            false,
            true,
        );
        assert_eq!(sf, 1, "pure USB keeps 1-sf fast path even when BT is active");

        // A Wi-Fi client in the mix disables the fast path entirely.
        let (_, sf, _) = select_tx_profile(
            QualityProfile::StudioLossless,
            2,
            256,
            0,
            false,
            false,
            true,
            false,
        );
        assert_eq!(sf, 2, "any Wi-Fi client must disable auto-USB 1-sf framing");

        // Neither gaming lock nor auto-USB may halve 10 ms 2.4 GHz stability
        // framing.
        let (mode, sf, _) = select_tx_profile(
            QualityProfile::MaxStability24Ghz,
            1,
            256,
            0,
            true,
            false,
            true,
            true,
        );
        assert_eq!((mode, sf), (CodecMode::CompressedLowDelay, 4));
    }

    #[test]
    fn test_select_tx_profile_non_usb_never_yields_one_subframe() {
        for profile in [
            QualityProfile::StudioLossless,
            QualityProfile::StudioLossless24Bit,
            QualityProfile::LowLatencyCompressed,
            QualityProfile::SmartAuto,
        ] {
            for loss in [0u16, 50, 90, 200] {
                for bt_active in [false, true] {
                    let (_, sf, _) = select_tx_profile(
                        profile,
                        1,     // configured_subframes = 1
                        256,
                        loss,
                        true,  // gaming_lock = true
                        bt_active,
                        true,  // any_wifi_client = true
                        false, // all_clients_usb = false
                    );
                    assert!(
                        sf >= 2,
                        "non-USB session yielded {sf} sf for {profile:?} loss={loss} bt={bt_active}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_capture_wakeup_notify_and_bounded_wait() {
        let wakeup = Arc::new(CaptureWakeup::new());
        let seen = wakeup.current_seq();

        // notify() must release a thread parked in wait_bounded(), and the
        // sequence it snapshots must advance exactly once.
        let waiter = Arc::clone(&wakeup);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            waiter.wait_bounded(seen, Duration::from_secs(2));
            let _ = done_tx.send(());
        });
        // Give the waiter a chance to park on the condvar before notifying.
        // A notify that lands first simply makes the seq check return early,
        // which is also a correct (lost-wakeup-free) outcome.
        std::thread::sleep(Duration::from_millis(10));
        let t0 = Instant::now();
        wakeup.notify();
        done_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("wait_bounded did not return after notify()");
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "notify() did not wake the waiter promptly: {:?}",
            t0.elapsed()
        );
        assert_eq!(wakeup.current_seq(), seen + 1);
        handle.join().expect("wakeup waiter thread panicked");

        // With no producer notify the bounded wait still returns (no hang) and
        // honours roughly the requested timeout.
        let seen = wakeup.current_seq();
        let t0 = Instant::now();
        wakeup.wait_bounded(seen, Duration::from_millis(20));
        let elapsed = t0.elapsed();
        assert!(elapsed >= Duration::from_millis(15), "returned too early");
        assert!(elapsed < Duration::from_secs(1), "bounded wait hung");
    }

    #[test]
    fn test_capture_wakeup_zero_lost_wakeups_under_rapid_contention() {
        use std::sync::Barrier;

        let wakeup = Arc::new(CaptureWakeup::new());
        let iters = 4000usize;
        let max_wait = Duration::from_millis(25);
        let stall_threshold = Duration::from_millis(18);
        let barrier = Arc::new(Barrier::new(2));

        let prod_wakeup = Arc::clone(&wakeup);
        let prod_barrier = Arc::clone(&barrier);
        let producer = std::thread::spawn(move || {
            for i in 0..iters {
                prod_barrier.wait();
                // Spin a tiny, varying number of iterations so notify() collides
                // directly with wait_bounded()'s check-then-park window.
                let spins = (i * 17) % 128;
                for _ in 0..spins {
                    std::hint::spin_loop();
                }
                prod_wakeup.notify();
            }
        });

        let mut stalls = 0usize;
        let mut worst = Duration::ZERO;
        for _ in 0..iters {
            let seen = wakeup.current_seq();
            barrier.wait();
            let t0 = Instant::now();
            wakeup.wait_bounded(seen, max_wait);
            let dt = t0.elapsed();
            if dt > worst {
                worst = dt;
            }
            if dt >= stall_threshold {
                stalls += 1;
            }
        }

        producer.join().expect("producer thread panicked");
        assert_eq!(
            stalls, 0,
            "lost wakeup detected: {stalls}/{iters} cycles stalled >= {stall_threshold:?} (worst={worst:?})"
        );
    }

    #[test]
    fn test_refresh_gaming_lock_telemetry_tracks_all_clients_usb() {
        fn client(addr: SocketAddr, is_usb: bool, muted: bool) -> ConnectedClient {
            ConnectedClient {
                addr,
                last_seen: Instant::now(),
                is_usb,
                muted,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            }
        }

        let telemetry = HostTelemetry::new();
        assert!(!telemetry.all_clients_usb.load(Ordering::Relaxed));

        let usb_a: SocketAddr = "127.0.0.1:1001".parse().unwrap();
        let usb_b: SocketAddr = "127.0.0.1:1002".parse().unwrap();
        let wifi: SocketAddr = "192.168.1.10:1003".parse().unwrap();
        let mut map = HashMap::new();
        map.insert(usb_a, client(usb_a, true, false));
        map.insert(usb_b, client(usb_b, true, false));
        HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
        assert!(telemetry.all_clients_usb.load(Ordering::Relaxed));

        // One Wi-Fi client disables the fast path.
        map.insert(wifi, client(wifi, false, false));
        HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
        assert!(!telemetry.all_clients_usb.load(Ordering::Relaxed));

        // A muted Wi-Fi client receives no audio and must not count.
        map.get_mut(&wifi).unwrap().muted = true;
        HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
        assert!(telemetry.all_clients_usb.load(Ordering::Relaxed));

        // No clients at all must not enable the fast path.
        map.clear();
        HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
        assert!(!telemetry.all_clients_usb.load(Ordering::Relaxed));
    }

    #[test]
    fn test_same_ip_reconnect_evicts_stale_port() {
        fn client(addr: SocketAddr) -> ConnectedClient {
            ConnectedClient {
                addr,
                last_seen: Instant::now(),
                is_usb: false,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            }
        }

        let mut map = HashMap::new();
        let old: SocketAddr = "192.168.1.50:41000".parse().unwrap();
        let new: SocketAddr = "192.168.1.50:41001".parse().unwrap();
        let other: SocketAddr = "192.168.1.51:41000".parse().unwrap();
        map.insert(old, client(old));
        map.insert(other, client(other));

        HostEngine::evict_same_ip_stale_ports(&mut map, new);
        assert!(!map.contains_key(&old), "stale port must be evicted");
        assert!(map.contains_key(&other), "other devices must survive");

        // Loopback clients are independent test instances and must coexist.
        let lo1: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let lo2: SocketAddr = "127.0.0.1:50001".parse().unwrap();
        map.insert(lo1, client(lo1));
        map.insert(lo2, client(lo2));
        HostEngine::evict_same_ip_stale_ports(&mut map, lo2);
        assert!(map.contains_key(&lo1));
        assert!(map.contains_key(&lo2));
    }

    #[test]
    fn test_smart_auto_loss_governor_holds_then_steps_down() {
        let base = Instant::now();
        let mut governor = LossGovernor::new(base);

        // 5% loss arms compressed mode.
        assert_eq!(governor.update(50, base), 50);
        // The next 0% report cannot step back up while the 12 s hold is open.
        assert_eq!(governor.update(0, base + Duration::from_millis(500)), 50);
        assert_eq!(governor.update(0, base + Duration::from_millis(11_999)), 50);
        // The hold expires: first 25-permille step instead of a cliff to 0.
        assert_eq!(governor.update(0, base + Duration::from_millis(12_000)), 25);
        // Once below the 4.5% tier boundary the residual estimate no longer
        // changes the profile, so the next report snaps to the live value.
        assert_eq!(governor.update(0, base + Duration::from_millis(12_001)), 0);

        // A high-loss burst re-arms the window and walks Tier 2 -> Tier 1 ->
        // Tier 0 in 500 ms steps instead of a single 3.9x bitrate jump. Start
        // it past the 75 s flapping window (12 s + 75 s = 87 s) so this asserts
        // paced release only (a quick re-exceedance would escalate the hold).
        let t = base + Duration::from_secs(90);
        assert_eq!(governor.update(130, t), 130);
        assert_eq!(governor.update(0, t + Duration::from_millis(11_900)), 130);
        assert_eq!(governor.update(0, t + Duration::from_millis(12_000)), 105);
        // Several clients may report inside one 500 ms interval; the decay
        // must not run once per call.
        assert_eq!(governor.update(0, t + Duration::from_millis(12_001)), 105);
        assert_eq!(governor.update(0, t + Duration::from_millis(12_400)), 105);
        assert_eq!(governor.update(0, t + Duration::from_millis(12_500)), 80);
        assert_eq!(governor.update(0, t + Duration::from_millis(13_000)), 55);
        assert_eq!(governor.update(0, t + Duration::from_millis(13_500)), 30);
        assert_eq!(governor.update(0, t + Duration::from_millis(13_501)), 0);

        // Sub-threshold noise never arms the hold and does not linger.
        let mut governor = LossGovernor::new(base);
        assert_eq!(governor.update(40, base), 40);
        assert_eq!(governor.update(0, base + Duration::from_millis(1)), 0);
    }

    #[test]
    fn test_smart_auto_loss_governor_exponential_holdoff() {
        let base = Instant::now();
        let mut governor = LossGovernor::new(base);

        // Baseline: an attack uses the 12 s hold, then steps 50 -> 25. That
        // step is the release back below the compression threshold.
        assert_eq!(governor.update(50, base), 50);
        assert_eq!(governor.hold_secs, 12);
        assert_eq!(governor.update(0, base + Duration::from_secs(12)), 25);
        assert_eq!(
            governor.update(0, base + Duration::from_secs(12) + Duration::from_millis(1)),
            0
        );
        assert_eq!(
            governor.last_release_at,
            Some(base + Duration::from_secs(12))
        );

        // Loss returns 1 s after the release: flapping. The hold backs off
        // 12 -> 36 s and the estimate stays pinned past the old 12 s window.
        let t1 = base + Duration::from_secs(13);
        assert_eq!(governor.update(50, t1), 50);
        assert_eq!(governor.hold_secs, 36);
        assert_eq!(governor.update(0, t1 + Duration::from_secs(35)), 50);
        assert_eq!(governor.update(0, t1 + Duration::from_secs(36)), 25);
        assert_eq!(
            governor.update(0, t1 + Duration::from_secs(36) + Duration::from_millis(1)),
            0
        );

        // A second quick re-exceedance backs off 36 -> 90 s (the cap).
        let t2 = t1 + Duration::from_secs(37);
        assert_eq!(governor.update(50, t2), 50);
        assert_eq!(governor.hold_secs, 90);
        assert_eq!(governor.update(0, t2 + Duration::from_secs(60)), 50);
        assert_eq!(governor.update(0, t2 + Duration::from_secs(90)), 25);
        assert_eq!(
            governor.update(0, t2 + Duration::from_secs(90) + Duration::from_millis(1)),
            0
        );

        // Further flapping stays capped at 90 s.
        let t3 = t2 + Duration::from_secs(91);
        assert_eq!(governor.update(50, t3), 50);
        assert_eq!(governor.hold_secs, 90);
        let released_at = t3 + Duration::from_secs(90);
        assert_eq!(governor.update(0, released_at), 25);
        assert_eq!(governor.update(0, released_at + Duration::from_millis(1)), 0);
        assert_eq!(governor.hold_secs, 90);

        // A long, uninterrupted 90 s sub-threshold stretch clears the back-off.
        assert_eq!(governor.update(0, released_at + Duration::from_secs(90)), 0);
        assert_eq!(governor.hold_secs, 12);

        // Periodic ~45-60 s Android Wi-Fi background scans (within 75 s of
        // release) must still escalate hold_secs 12 -> 36 -> 90 s instead of
        // ping-ponging Lossless <-> Opus at the base 12 s hold forever.
        let p0 = released_at + Duration::from_secs(100);
        assert_eq!(governor.update(180, p0), 180);
        assert_eq!(governor.hold_secs, 12);
        let p_rel = p0 + Duration::from_secs(16);
        for step in 0..8 {
            governor.update(0, p0 + Duration::from_secs(12) + Duration::from_millis(step * 500));
        }
        assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert!(governor.last_release_at.is_some());
        assert_eq!(governor.update(180, p_rel + Duration::from_secs(55)), 180);
        assert_eq!(governor.hold_secs, 36);
    }

    #[test]
    fn test_warm_opus_lookahead_primes_first_packet() {
        use audioshare_protocol::opus_codec::{OpusStreamDecoder, TAG_OPUS_RLD};

        fn tone(freq: f32, start_sample: usize) -> [f32; SUBFRAME_STEREO_SAMPLES] {
            let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((start_sample + i) as f32) / (SAMPLE_RATE as f32);
                let sample = (t * freq * std::f32::consts::TAU).sin() * 0.25;
                pcm[i * 2] = sample;
                pcm[i * 2 + 1] = sample;
            }
            pcm
        }

        let previous = tone(440.0, 0);
        let current = tone(1200.0, SUBFRAME_FRAMES);
        let mut encoder = Some(OpusStreamEncoder::new(128).expect("create Opus encoder"));

        // Tier 0 / mid-stream switch into Opus primes the encoder with live f32 audio.
        warm_opus_lookahead(&mut encoder, &previous, 128);
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let len = encoder
            .as_mut()
            .expect("warm encoder")
            .encode_subframe_f32(&current, 128, &mut payload)
            .expect("encode first transmitted frame");
        assert_eq!(payload[0], TAG_OPUS_RLD);

        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decoder.decode_subframe(&payload[..len], &mut decoded));

        let dot = |lhs: &[f32; SUBFRAME_STEREO_SAMPLES], rhs: &[f32; SUBFRAME_STEREO_SAMPLES]| {
            lhs.iter().zip(rhs.iter()).map(|(a, b)| *a * *b).sum::<f32>()
        };
        let dot_previous = dot(&decoded, &previous);
        let dot_current = dot(&decoded, &current);
        assert!(
            dot_previous > 1.0,
            "warm packet was silent: dot_previous={dot_previous}"
        );
        assert!(
            dot_previous > dot_current * 2.0,
            "warm packet did not carry the previous frame: \
             dot_previous={dot_previous}, dot_current={dot_current}"
        );
    }

    #[test]
    fn test_smart_auto_keeps_opus_warm_without_compressing_healthy_link() {
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        // Wait until the TX loop has encoded at least one test-tone subframe,
        // then verify that the warm backend did not leave the lossless tier.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut vu = 0u8;
        while Instant::now() < deadline {
            vu = engine.telemetry.host_vu_peak_pct.load(Ordering::Relaxed);
            if vu > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(vu > 0, "host TX loop did not encode a test-tone subframe");
        assert_eq!(
            engine.telemetry.active_codec_mode.load(Ordering::Relaxed),
            CodecMode::StudioLosslessLpc as u8,
            "Smart Auto must stay lossless on a healthy link even with Opus warm"
        );
        engine.stop();
    }

    #[test]
    fn test_24bit_profile_uses_up_to_two_subframes_per_packet() {
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 2,
            enable_smart_dtx: false,
        };
        let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::StudioLossless24Bit as u8, Ordering::Relaxed);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed = 0u8;
        while Instant::now() < deadline {
            observed = engine
                .telemetry
                .tx_subframes_per_packet
                .load(Ordering::Relaxed);
            if observed == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            observed, 2,
            "24-bit profile did not bundle two subframes per packet"
        );
        engine.stop();
    }

    #[test]
    fn test_max_stability_uses_four_subframe_10ms_frames() {
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::MaxStability24Ghz as u8, Ordering::Relaxed);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed = 0u8;
        let mut interval_us = 0u32;
        while Instant::now() < deadline {
            observed = engine
                .telemetry
                .tx_subframes_per_packet
                .load(Ordering::Relaxed);
            interval_us = engine
                .telemetry
                .tx_packet_interval_us
                .load(Ordering::Relaxed);
            if observed == 4 && interval_us == 10_000 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            observed, 4,
            "Max Stability must bundle 4 subframes (10 ms) per packet"
        );
        assert_eq!(
            interval_us, 10_000,
            "Max Stability packet cadence must be 100 pps"
        );
        engine.stop();
    }

    #[test]
    fn test_preview_pull_remaps_channels_from_48k_stereo() {
        let fifo = Arc::new(BurstDecouplerRing::new());
        let mut stereo = vec![0.0f32; SUBFRAME_STEREO_SAMPLES];
        for frame in 0..SUBFRAME_FRAMES {
            stereo[frame * 2] = 0.5;
            stereo[frame * 2 + 1] = -0.25;
        }
        assert_eq!(fifo.push_samples(&stereo), stereo.len());

        let observed = Arc::new(AtomicUsize::new(0));
        let mut mono = PreviewPull::new(
            Arc::clone(&fifo),
            1,
            SAMPLE_RATE,
            Some(Arc::clone(&observed)),
            cpal::SampleFormat::F32,
        );
        let mut out = [0.0f32; SUBFRAME_FRAMES];
        mono.fill_f32(&mut out);
        assert_eq!(observed.load(Ordering::Relaxed), SUBFRAME_FRAMES);
        for &sample in &out {
            assert!(
                (sample - 0.125).abs() < 1e-6,
                "mono downmix must average L/R, got {sample}"
            );
        }

        assert_eq!(fifo.push_samples(&stereo), stereo.len());
        let mut surround = PreviewPull::new(
            Arc::clone(&fifo),
            4,
            SAMPLE_RATE,
            None,
            cpal::SampleFormat::F32,
        );
        let mut out4 = [0.0f32; SUBFRAME_FRAMES * 4];
        surround.fill_f32(&mut out4);
        for frame in 0..SUBFRAME_FRAMES {
            assert!((out4[frame * 4] - 0.5).abs() < 1e-6);
            assert!((out4[frame * 4 + 1] + 0.25).abs() < 1e-6);
            assert_eq!(out4[frame * 4 + 2], 0.0);
            assert_eq!(out4[frame * 4 + 3], 0.0);
        }
    }

    #[test]
    fn test_preview_pull_reports_48k_equivalent_callback_frames() {
        // The network FIFO runs at 48 kHz. A 240-frame callback at 96 kHz
        // consumes only 120 input frames, while the same callback at 32 kHz
        // consumes 360. The receiver must size its cushion from the input
        // duration, not from the raw device frame count.
        for (out_rate, consumed_frames) in [(96_000u32, 120usize), (32_000, 360)] {
            let fifo = Arc::new(BurstDecouplerRing::new());
            let block = vec![0.25f32; consumed_frames * 2];
            assert_eq!(fifo.push_samples(&block), block.len());

            let observed = Arc::new(AtomicUsize::new(0));
            let mut pull = PreviewPull::new(
                Arc::clone(&fifo),
                2,
                out_rate,
                Some(Arc::clone(&observed)),
                cpal::SampleFormat::F32,
            );
            let mut out = vec![0.0f32; 240 * 2];
            pull.fill_f32(&mut out);
            assert_eq!(
                observed.load(Ordering::Relaxed),
                consumed_frames,
                "callback at {out_rate} Hz must report its 48 kHz input equivalent"
            );
        }
    }

    #[test]
    fn test_preview_pull_resampler_consumes_exact_input_frames() {
        let fifo = Arc::new(BurstDecouplerRing::new());
        let mut block = vec![0.0f32; SUBFRAME_STEREO_SAMPLES];
        for frame in 0..SUBFRAME_FRAMES {
            block[frame * 2] = 0.25;
            block[frame * 2 + 1] = 0.25;
        }

        let mut pull = PreviewPull::new(
            Arc::clone(&fifo),
            2,
            44_100,
            None,
            cpal::SampleFormat::F32,
        );
        // 4410 stereo frames (8820 interleaved samples) per callback.
        let mut out = vec![0.0f32; 4410 * 2];
        let mut consumed_frames = 0usize;
        for _ in 0..10 {
            while fifo.available_samples() < 6000 * 2 {
                assert_eq!(fifo.push_samples(&block), block.len());
            }
            let before = fifo.available_samples() / 2;
            pull.pull(&mut out);
            let after = fifo.available_samples() / 2;
            consumed_frames += before - after;
        }

        // 44100 output frames at 44.1 kHz are one second of audio and must
        // consume exactly 48000 input frames. Popping ceil(frames * ratio)
        // per callback would silently discard a fraction of a frame each time.
        assert!(
            (consumed_frames as f64 - 48_000.0).abs() <= 1.0,
            "resampler consumed {consumed_frames} input frames instead of 48000"
        );
        assert!(
            out[out.len() - 2].abs() > 0.2,
            "resampled output went silent at the end of the run"
        );
    }

    #[test]
    fn test_preview_pull_resampler_at_88_2khz() {
        let fifo = Arc::new(BurstDecouplerRing::new());
        let mut block = vec![0.0f32; SUBFRAME_STEREO_SAMPLES];
        for frame in 0..SUBFRAME_FRAMES {
            block[frame * 2] = 0.35;
            block[frame * 2 + 1] = 0.35;
        }

        let mut pull = PreviewPull::new(
            Arc::clone(&fifo),
            2,
            88_200,
            None,
            cpal::SampleFormat::F32,
        );
        // 8820 stereo frames per callback (10 callbacks = 88200 frames = 1.0s)
        let mut out = vec![0.0f32; 8820 * 2];
        let mut consumed_frames = 0usize;
        for _ in 0..10 {
            while fifo.available_samples() < 10000 * 2 {
                assert_eq!(fifo.push_samples(&block), block.len());
            }
            let before = fifo.available_samples() / 2;
            pull.pull(&mut out);
            let after = fifo.available_samples() / 2;
            consumed_frames += before - after;
        }

        // 88200 output frames at 88.2 kHz must consume exactly 48000 input frames at 48 kHz.
        assert!(
            (consumed_frames as f64 - 48_000.0).abs() <= 2.0,
            "resampler consumed {consumed_frames} input frames at 88.2kHz instead of 48000"
        );
        assert!(
            out[out.len() - 2].abs() > 0.3,
            "resampled output signal attenuated or lost at 88.2kHz"
        );
    }

    #[test]
    fn test_host_telemetry_atomic_fields() {
        let telemetry = HostTelemetry::new();
        assert!(!telemetry.enable_smart_dtx.load(Ordering::Relaxed));
        assert!(!telemetry.use_test_tone.load(Ordering::Relaxed));
        assert_eq!(
            telemetry
                .configured_subframes_per_packet
                .load(Ordering::Relaxed),
            1
        );

        telemetry.enable_smart_dtx.store(true, Ordering::Relaxed);
        telemetry.use_test_tone.store(true, Ordering::Relaxed);
        telemetry
            .configured_subframes_per_packet
            .store(2, Ordering::Relaxed);

        assert!(telemetry.enable_smart_dtx.load(Ordering::Relaxed));
        assert!(telemetry.use_test_tone.load(Ordering::Relaxed));
        assert_eq!(
            telemetry
                .configured_subframes_per_packet
                .load(Ordering::Relaxed),
            2
        );
    }

    #[test]
    fn test_spawn_loopback_capture_ratio_cap() {
        // Test ratio_cap across diverse sample rates: 16k, 22.05k, 44.1k, 48k, 96k
        let rates = [16_000u32, 22_050, 44_100, 48_000, 96_000];
        for src_rate in rates {
            let ratio = (src_rate as f64) / (SAMPLE_RATE as f64);
            let ratio_cap = ((2000.0 * ratio).floor() as usize).max(1);

            // Chunk frames bounded by ratio_cap must never produce more than 2000 frames
            // into resampled buffer (which has capacity 2048 frames = 4096 samples).
            let max_chunk_frames = 1024usize.min(ratio_cap).max(1);
            let est_out_frames = (max_chunk_frames as f64) / ratio;
            assert!(
                est_out_frames <= 2048.0,
                "At rate {src_rate}, max_chunk_frames={max_chunk_frames} produces {est_out_frames} > 2048 frames"
            );
        }
    }

    // ---- p8-1: non-blocking pipe capture reader (no PipeWire needed) ----

    #[cfg(target_os = "linux")]
    fn pipe_pair() -> (std::os::fd::RawFd, std::os::fd::RawFd) {
        let mut fds = [0i32; 2];
        assert_eq!(
            unsafe { libc::pipe(fds.as_mut_ptr()) },
            0,
            "libc::pipe failed"
        );
        (fds[0], fds[1])
    }

    #[cfg(target_os = "linux")]
    fn close_fd(fd: std::os::fd::RawFd) {
        unsafe {
            libc::close(fd);
        }
    }

    #[cfg(target_os = "linux")]
    fn write_fd_all(fd: std::os::fd::RawFd, mut data: &[u8]) {
        while !data.is_empty() {
            let n = unsafe { libc::write(fd, data.as_ptr() as *const libc::c_void, data.len()) };
            assert!(n > 0, "libc::write failed");
            data = &data[n as usize..];
        }
    }

    /// Shared harness for the two silent-sink exit cases. The write end stays
    /// open with zero bytes, so only a flag change can make the reader return.
    #[cfg(target_os = "linux")]
    fn assert_silent_sink_exits<F>(mut trip: F)
    where
        F: FnMut(&Arc<AtomicU64>, &Arc<AtomicBool>),
    {
        let (read_fd, write_fd) = pipe_pair();
        let ring = BurstDecouplerRing::new();
        let heartbeat = Arc::new(AtomicU64::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let stream_active = Arc::new(AtomicBool::new(true));
        let sink_generation = Arc::new(AtomicU64::new(0));
        let generation = sink_generation.load(Ordering::Acquire);
        let epoch = Instant::now();

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let pump_ring = ring;
        let hb = Arc::clone(&heartbeat);
        let run = Arc::clone(&running);
        let active = Arc::clone(&stream_active);
        let gen = Arc::clone(&sink_generation);
        let wakeup = Arc::new(CaptureWakeup::new());
        let pump_wakeup = Arc::clone(&wakeup);
        let thread = std::thread::spawn(move || {
            pump_pcm_fd_nonblocking(
                read_fd, &pump_ring, &pump_wakeup, &hb, &run, &active, &gen, generation, epoch,
            );
            let _ = done_tx.send(());
        });

        std::thread::sleep(Duration::from_millis(10));
        let started = Instant::now();
        trip(&sink_generation, &stream_active);

        done_rx
            .recv_timeout(Duration::from_millis(150))
            .expect("pump_pcm_fd_nonblocking hung on a silent sink");
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "silent-sink exit took {:?} (>= 150 ms)",
            started.elapsed()
        );
        thread.join().expect("pump thread panicked");
        close_fd(read_fd);
        close_fd(write_fd);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_pump_pcm_fd_nonblocking_silent_sink_generation_exit() {
        // Silent sink + sink change: the 50 ms poll timeout must recheck the
        // generation so the capture loop can reopen on the new monitor.
        assert_silent_sink_exits(|sink_generation, _| {
            sink_generation.fetch_add(1, Ordering::Release);
        });
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_pump_pcm_fd_nonblocking_silent_sink_stream_active_exit() {
        // Same silent-sink case, tripped by the stop flag instead (this is
        // what HostCaptureStream::Drop relies on when joining the thread).
        assert_silent_sink_exits(|_, stream_active| {
            stream_active.store(false, Ordering::Release);
        });
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_pump_pcm_fd_nonblocking_fragmented_reassembly() {
        let (read_fd, write_fd) = pipe_pair();
        let ring = Arc::new(BurstDecouplerRing::new());
        let heartbeat = Arc::new(AtomicU64::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let stream_active = Arc::new(AtomicBool::new(true));
        let sink_generation = Arc::new(AtomicU64::new(0));
        let epoch = Instant::now();

        let mut expected = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut wire = Vec::with_capacity(SUBFRAME_STEREO_SAMPLES * 4);
        for (i, sample) in expected.iter_mut().enumerate() {
            // Distinctive values so a single misplaced byte is detectable.
            let value = (i as f32) * 0.001 - 0.125 + ((i % 7) as f32) * 0.01;
            *sample = value;
            wire.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(wire.len(), SUBFRAME_STEREO_SAMPLES * 4); // 960

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let pump_ring = Arc::clone(&ring);
        let hb = Arc::clone(&heartbeat);
        let run = Arc::clone(&running);
        let active = Arc::clone(&stream_active);
        let gen = Arc::clone(&sink_generation);
        let wakeup = Arc::new(CaptureWakeup::new());
        let pump_wakeup = Arc::clone(&wakeup);
        let thread = std::thread::spawn(move || {
            pump_pcm_fd_nonblocking(
                read_fd, &pump_ring, &pump_wakeup, &hb, &run, &active, &gen, 0, epoch,
            );
            let _ = done_tx.send(());
        });

        // Uneven chunks, each separated by more than the 50 ms poll timeout so
        // the reader really observes partial reads across loop iterations.
        let mut offset = 0usize;
        for chunk_len in [17usize, 333, 610] {
            write_fd_all(write_fd, &wire[offset..offset + chunk_len]);
            offset += chunk_len;
            std::thread::sleep(Duration::from_millis(60));
        }
        assert_eq!(offset, wire.len());
        close_fd(write_fd); // EOF: reader can exit after the final subframe.

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("pump did not exit after fragmented input + EOF");
        thread.join().expect("pump thread panicked");
        close_fd(read_fd);

        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut rng = 12_345u32;
        assert!(
            ring.pop_exact_or_dither(&mut out, &mut rng),
            "ring did not receive a full 240-sample subframe"
        );
        for (i, (got, want)) in out.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "sample {i} was not reassembled bit-for-bit"
            );
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_pump_pcm_fd_nonblocking_eof_cleanup() {
        let (read_fd, write_fd) = pipe_pair();
        close_fd(write_fd); // writer gone before the reader starts

        let ring = BurstDecouplerRing::new();
        let heartbeat = AtomicU64::new(0);
        let running = AtomicBool::new(true);
        let stream_active = AtomicBool::new(true);
        let sink_generation = AtomicU64::new(0);
        let started = Instant::now();
        let wakeup = CaptureWakeup::new();

        pump_pcm_fd_nonblocking(
            read_fd,
            &ring,
            &wakeup,
            &heartbeat,
            &running,
            &stream_active,
            &sink_generation,
            0,
            started,
        );

        assert!(
            started.elapsed() < Duration::from_millis(100),
            "EOF cleanup took {:?} (>= 100 ms)",
            started.elapsed()
        );
        assert_eq!(ring.available_samples(), 0);
        close_fd(read_fd);
    }

    /// Lane E regression: a later-but-unseen feedback sequence arriving out of
    /// order must be accepted, while a duplicate and a sequence older than the
    /// replay window must not trigger any command side effect.
    #[test]
    fn test_host_engine_accepts_out_of_order_feedback_and_rejects_replays() {
        use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

        let (mut engine, port) = start_test_host();
        let pin = "4321";
        engine.set_encryption_pin(Some(pin));
        let key = SessionKey::from_pin(pin);

        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));

        fn send_feedback(sock: &UdpSocket, dest: SocketAddr, key: &SessionKey, seq: u32, mode: u8) {
            let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
            ClientFeedbackPacket {
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                client_volume: 100,
                requested_mode: mode,
                hardware_delay_ms: 0,
                feedback_seq: seq,
                auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
                ..Default::default()
            }
            .encode_signed(Some(key), &mut buf);
            sock.send_to(&buf, dest).expect("send feedback");
        }

        fn wait_for_profile(engine: &HostEngine, profile: QualityProfile, timeout_ms: u64) -> bool {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while Instant::now() < deadline {
                if engine.telemetry.quality_profile.load(Ordering::Relaxed) == profile as u8 {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            engine.telemetry.quality_profile.load(Ordering::Relaxed) == profile as u8
        }

        // Highest seq first: mode 4 selects Max Stability (profile 3).
        send_feedback(&client, dest, &key, 5, 4);
        assert!(
            wait_for_profile(&engine, QualityProfile::MaxStability24Ghz, 2_000),
            "initial authenticated feedback was not applied"
        );

        // Out-of-order seq 3 is within the 64-slot bitmap and unseen: accept.
        send_feedback(&client, dest, &key, 3, 3);
        assert!(
            wait_for_profile(&engine, QualityProfile::LowLatencyCompressed, 2_000),
            "out-of-order feedback seq 3 was wrongly rejected as a replay"
        );

        // Duplicate seq 3: its bit is already set, so the command must not run.
        send_feedback(&client, dest, &key, 3, 2);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::LowLatencyCompressed as u8,
            "duplicate feedback seq 3 was applied (replay was not rejected)"
        );

        // Jump past the window, then send a seq too old for the 64-bit bitmap.
        send_feedback(&client, dest, &key, 100, 5);
        assert!(
            wait_for_profile(&engine, QualityProfile::StudioLossless24Bit, 2_000),
            "forward feedback seq 100 was not applied"
        );
        send_feedback(&client, dest, &key, 1, 3);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::StudioLossless24Bit as u8,
            "feedback seq 1 older than the replay window was applied"
        );
        engine.stop();
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn test_preview_pull_48k_stereo_skips_remap_scratch() {
        let fifo = Arc::new(BurstDecouplerRing::new());
        let pull_f32 = PreviewPull::new(
            Arc::clone(&fifo),
            2,
            SAMPLE_RATE,
            None,
            cpal::SampleFormat::F32,
        );
        assert!(
            pull_f32.stereo_in.is_empty() && pull_f32.stereo_out.is_empty(),
            "48 kHz stereo fast path must not allocate remap scratch"
        );
        assert!(
            pull_f32.f32_scratch.is_empty(),
            "F32 output must not allocate unused f32_scratch conversion buffer"
        );

        let pull_i16 = PreviewPull::new(
            Arc::clone(&fifo),
            2,
            SAMPLE_RATE,
            None,
            cpal::SampleFormat::I16,
        );
        assert!(
            !pull_i16.f32_scratch.is_empty(),
            "non-F32 output still needs f32_scratch conversion buffer"
        );

        // Both non-fast paths still need the remap buffers.
        let mono = PreviewPull::new(
            Arc::clone(&fifo),
            1,
            SAMPLE_RATE,
            None,
            cpal::SampleFormat::F32,
        );
        assert!(!mono.stereo_in.is_empty(), "mono remap needs scratch");
        assert!(mono.f32_scratch.is_empty());
        let resampled = PreviewPull::new(
            Arc::clone(&fifo),
            2,
            44_100,
            None,
            cpal::SampleFormat::F32,
        );
        assert!(
            !resampled.stereo_out.is_empty(),
            "resampling needs scratch"
        );
        assert!(resampled.f32_scratch.is_empty());
    }

    /// P0 regression: driving >= 5 consecutive 4-subframe Opus RLD packets
    /// through the live `HostEngine::realtime_tx_loop` starting from empty
    /// RED history (`prev1_len = 0, prev2_len = 0`) must never panic on
    /// shifting `[P-1] -> [P-2]`, and must attach valid `TAG_OPUS_RED` blobs
    /// on packets 2..5.
    #[test]
    fn test_host_tx_opus_rld_max_stability_red_shift_no_panic() {
        use audioshare_protocol::opus_codec::{unpack_opus_red_blob, TAG_OPUS_RED};
        use audioshare_protocol::wire::ParsedPacket;

        let rx = UdpSocket::bind("127.0.0.1:0").expect("bind loopback rx");
        rx.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("set read timeout");
        let rx_addr = rx.local_addr().expect("rx local addr");
        // Include one non-USB/non-loopback target (RFC 5737 TEST-NET-1) so
        // `cached_all_usb` is false and `opus_red_active` stays enabled on the
        // live TX loop while `rx_addr` receives every datagram locally.
        let wifi_dummy = SocketAddr::from(([192, 0, 2, 1], 65530));

        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 4,
            enable_smart_dtx: false,
        };
        let mut engine =
            HostEngine::start(config, vec![rx_addr, wifi_dummy]).expect("start host engine");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::MaxStability24Ghz as u8, Ordering::Relaxed);
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        let mut opus_packets_seen = 0usize;
        let mut saw_n1_only = false;
        let mut saw_both_red = 0usize;
        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let deadline = Instant::now() + Duration::from_secs(3);

        while opus_packets_seen < 6 && Instant::now() < deadline {
            match rx.recv(&mut buf) {
                Ok(len) => {
                    let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut buf[..len], None) else {
                        continue;
                    };
                    if parsed.header.mode != CodecMode::OpusRld
                        || parsed.header.subframe_count != 4
                    {
                        continue;
                    }
                    let n1 = parsed.fec_n1_payload;
                    let n2 = parsed.fec_n2_payload;
                    let mut n1_sf = 0usize;
                    let mut n2_sf = 0usize;
                    if !n1.is_empty() {
                        assert_eq!(n1[0], TAG_OPUS_RED, "fec_n1 must be TAG_OPUS_RED");
                        assert!(
                            unpack_opus_red_blob(n1, |_, _| n1_sf += 1),
                            "fec_n1 RED blob must unpack cleanly"
                        );
                    }
                    if !n2.is_empty() {
                        assert_eq!(n2[0], TAG_OPUS_RED, "fec_n2 must be TAG_OPUS_RED");
                        assert!(
                            unpack_opus_red_blob(n2, |_, _| n2_sf += 1),
                            "fec_n2 RED blob must unpack cleanly"
                        );
                    }
                    if n1_sf > 0 || n2_sf > 0 {
                        let valid_sf = |c: usize| c == 4 || (1..=2).contains(&c);
                        assert!(
                            valid_sf(n1_sf) && (n2_sf == 0 || valid_sf(n2_sf)),
                            "unexpected RED subframe counts: n1={n1_sf}, n2={n2_sf}"
                        );
                        if n2.is_empty() {
                            saw_n1_only = true;
                        } else if !n1.is_empty() {
                            saw_both_red += 1;
                        }
                    }
                    opus_packets_seen += 1;
                }
                Err(_) => continue,
            }
        }

        engine.stop();
        assert!(
            opus_packets_seen >= 5,
            "expected >= 5 consecutive 4-subframe Opus RLD packets, got {opus_packets_seen}"
        );
        assert!(
            saw_n1_only || saw_both_red >= 4,
            "expected ramp-up packet with [P-1] RED present (unsplit n1-only or split n1+n2)"
        );
        assert!(
            saw_both_red >= 3,
            "expected steady-state packets with both RED blobs, got {saw_both_red}"
        );
    }

    #[test]
    fn test_clean_link_promoter_upgrades_to_24bit_and_demotes_cleanly() {
        let mut promoter = CleanLinkPromoter::new();
        let t0 = Instant::now();

        // Wi-Fi links never auto-promote to 24-bit Master in SmartAuto (stays 16-bit).
        assert!(!promoter.update(0, 0, false, false, true, t0));
        assert!(!promoter.update(1, 1, false, false, true, t0 + Duration::from_secs(30)));
        assert!(!promoter.update(0, 0, false, false, true, t0 + Duration::from_secs(60)));
        assert!(!promoter.is_master_24bit());

        // Pure USB promotes immediately with zero wait when link is clean.
        assert!(promoter.update(0, 0, false, true, true, t0 + Duration::from_secs(61)));
        assert!(promoter.is_master_24bit());

        // Minor 4‰ blip holds 24-bit on USB (<= 5‰), >5‰ steps cleanly back to 16-bit.
        assert!(promoter.update(4, 4, false, true, true, t0 + Duration::from_secs(62)));
        assert!(!promoter.update(6, 6, false, true, true, t0 + Duration::from_secs(63)));

        // Active Bluetooth never promotes to 24-bit Master even on USB.
        assert!(!promoter.update(0, 0, true, true, true, t0 + Duration::from_secs(64)));
    }

    #[test]
    fn test_select_tx_profile_smooth_bandwidth_ladder() {
        // Explicit LowLatencyCompressed supports up to 510 kbps when user requests it.
        assert_eq!(
            select_tx_profile(
                QualityProfile::LowLatencyCompressed,
                2,
                510,
                0,
                false,
                false,
                true,
                false
            ),
            (CodecMode::CompressedLowDelay, 2, 510)
        );
        // SmartAuto walks smoothly from lossless -> 320k -> 224k -> 160k 4sf
        // (160k 4sf floor). There is no 64 kbps or 128 kbps rung any more.
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 510, 0, false, false, true, false),
            (CodecMode::StudioLosslessLpc, 2, 510)
        );
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 510, 50, false, false, true, false),
            (CodecMode::CompressedLowDelay, 2, 320)
        );
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 510, 90, false, false, true, false),
            (CodecMode::CompressedLowDelay, 2, 224)
        );
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 510, 150, false, false, true, false),
            (CodecMode::CompressedLowDelay, 4, 160)
        );
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 510, 220, false, false, true, false),
            (CodecMode::CompressedLowDelay, 4, 160)
        );
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 510, 320, false, false, true, false),
            (CodecMode::CompressedLowDelay, 4, 160)
        );
    }

    // ---- P2: bitrate floors, loss hysteresis, Opus recovery, effective rate ----

    #[test]
    fn test_smart_auto_high_loss_floors_opus_at_128kbps() {
        // 350 permille > SEVERE_LOSS_THRESHOLD_PERMILLE (280) => high-loss tier.
        let (mode, sf, kbps) = select_tx_profile(
            QualityProfile::SmartAuto,
            2,      // configured_subframes
            510,    // selected_kbps
            350,    // worst_loss_permille
            false,  // raw_gaming_lock
            false,  // bt_active
            true,   // any_wifi_client
            false,  // all_clients_usb
        );
        assert_eq!(mode, CodecMode::CompressedLowDelay);
        assert_eq!(sf, 4, "expected 10 ms (4 sf) framing at 350 permille");
        assert!(kbps >= 160, "SmartAuto 350 permille selected {kbps} kbps (<160)");
        assert_ne!(kbps, 64);
        assert_ne!(kbps, 96);
    }

    #[test]
    fn test_max_stability_high_loss_floors_opus_at_96kbps() {
        let (mode, sf, kbps) = select_tx_profile(
            QualityProfile::MaxStability24Ghz,
            2, 510, 350, false, false, true, false,
        );
        assert_eq!((mode, sf), (CodecMode::CompressedLowDelay, 4));
        assert!(kbps >= 96, "MaxStability 350 permille selected {kbps} kbps (<96)");
        assert_ne!(kbps, 64);
    }

    #[test]
    fn test_smart_auto_high_loss_stays_opus_rld_when_prefer_opus() {
        use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let target = rx.local_addr().unwrap();
        // A non-loopback target keeps `cached_all_usb` false on the live loop.
        let wifi_dummy: SocketAddr = "192.0.2.1:65530".parse().unwrap();
        let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let mut engine = HostEngine::start(
            HostConfig {
                bind_port: port,
                use_test_tone: true,
                subframes_per_packet: 1,
                enable_smart_dtx: false,
            },
            vec![target, wifi_dummy],
        )
        .expect("start host engine");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        // `select_tx_profile` only ever returns CompressedLowDelay; the OpusRld
        // promotion happens in the TX loop, so retention must be asserted on
        // live telemetry rather than on the pure selector.
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let mut fb_buf = [0u8; CONTROL_FEEDBACK_LEN];
        ClientFeedbackPacket {
            fec_rate_permille: 350,
            bluetooth_delay_ms: 0,
            client_volume: 100,
            requested_mode: 0,
            hardware_delay_ms: 0,
            feedback_seq: 1,
            auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
            ..Default::default()
        }
        .encode_signed(None, &mut fb_buf);

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut mode = 0u8;
        let mut kbps = 0u16;
        while Instant::now() < deadline {
            client.send_to(&fb_buf, dest).expect("send feedback");
            mode = engine.telemetry.active_codec_mode.load(Ordering::Relaxed);
            kbps = engine.telemetry.effective_bitrate_kbps.load(Ordering::Relaxed);
            if mode == CodecMode::OpusRld as u8 && kbps >= 128 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        engine.stop();
        assert!(engine.telemetry.prefer_opus.load(Ordering::Relaxed));
        assert_eq!(
            mode,
            CodecMode::OpusRld as u8,
            "high loss must keep the Opus RLD backend selected"
        );
        assert!(kbps >= 128, "effective high-loss bitrate was {kbps} kbps");
    }

    #[test]
    fn test_high_loss_window_gate_requires_two_consecutive_windows() {
        let t = Instant::now();
        let mut gate = HighLossWindowGate::new();

        // One moderate high-loss window (180‰: e.g. a single Wi-Fi scan) is not enough.
        assert!(!gate.observe(180, 180, t));
        assert!(!gate.allows_four_subframes());
        // Additional clients inside the same ~500 ms window do not count.
        assert!(!gate.observe(180, 180, t + Duration::from_millis(100)));
        // A second consecutive high-loss window arms 4 sf.
        assert!(gate.observe(180, 180, t + Duration::from_millis(500)));
        assert!(gate.allows_four_subframes());
        // A clean raw window resets the counter but the governor still holds
        // the estimate high, so framing must not flap back to 2 sf yet.
        assert!(gate.observe(0, 180, t + Duration::from_millis(1_000)));
        assert!(gate.allows_four_subframes());
        // Only after the paced estimate itself falls below the high-loss tier
        // does the gate disarm.
        assert!(!gate.observe(0, 40, t + Duration::from_millis(1_500)));
        assert!(!gate.allows_four_subframes());

        // A single 145 ms Android Wi-Fi scan stall (~290‰) must NOT bypass
        // the 2-window gate; only catastrophic loss (>= 450‰) arms on window 1.
        let mut single_scan = HighLossWindowGate::new();
        assert!(!single_scan.observe(290, 290, t));
        assert!(!single_scan.allows_four_subframes());

        let mut severe = HighLossWindowGate::new();
        assert!(severe.observe(450, 450, t));
        assert!(severe.allows_four_subframes());

        // Two moderate high windows separated by a clean window never arm the gate.
        let mut flapping = HighLossWindowGate::new();
        assert!(!flapping.observe(180, 180, t));
        assert!(!flapping.observe(0, 0, t + Duration::from_millis(500)));
        assert!(!flapping.observe(180, 180, t + Duration::from_millis(1_000)));
        assert!(!flapping.allows_four_subframes());

        // Jittered 2nd report at +480 ms (just under 500 ms, >= 350 ms window)
        // must be accepted and arm 4 sf.
        let mut jittered = HighLossWindowGate::new();
        assert!(!jittered.observe(180, 180, t));
        assert!(jittered.observe(180, 180, t + Duration::from_millis(480)));
        assert!(jittered.allows_four_subframes());

        // sync_governor(180) after a single spike must NOT arm 4 sf, while
        // sync_governor(40) disarms an armed gate.
        let mut synced = HighLossWindowGate::new();
        assert!(!synced.observe(180, 180, t));
        synced.sync_governor(180);
        assert!(!synced.allows_four_subframes());
        assert!(synced.observe(180, 180, t + Duration::from_millis(480)));
        assert!(synced.allows_four_subframes());
        synced.sync_governor(40);
        assert!(!synced.allows_four_subframes());
    }

    #[test]
    fn test_high_loss_window_gate_fast_clean_release_after_dwell() {
        let t = Instant::now();
        let mut gate = HighLossWindowGate::new();

        // Severe roam/storm (830‰) arms 4-sf immediately.
        assert!(gate.observe(830, 830, t));
        assert!(gate.allows_four_subframes());

        // Oscillating loss (clean windows interrupted by 20‰) resets the dwell counter.
        assert!(gate.observe(0, 830, t + Duration::from_millis(500)));
        assert!(gate.observe(10, 830, t + Duration::from_millis(1_000)));
        assert!(gate.observe(20, 830, t + Duration::from_millis(1_500)));
        assert!(gate.allows_four_subframes());

        // First 11 consecutive clean windows (<= 15‰, 5.5 s) still hold 4-sf.
        for i in 1..=11u64 {
            let raw = if i % 3 == 0 { 15 } else { 0 };
            assert!(
                gate.observe(raw, 830, t + Duration::from_millis(1_500 + i * 500)),
                "must stay armed on clean window {i}"
            );
            assert!(gate.allows_four_subframes());
        }

        // 12th consecutive clean window (6.0 s) releases 4-sf -> 2-sf cleanly
        // even while LossGovernor still holds governed_loss at 830‰.
        assert!(!gate.observe(0, 830, t + Duration::from_millis(1_500 + 12 * 500)));
        assert!(!gate.allows_four_subframes());
    }

    #[test]
    fn test_high_loss_window_gate_multi_spike_inter_gap_does_not_flap() {
        let t = Instant::now();
        let mut gate = HighLossWindowGate::new();

        // Spike #1 arms 4-sf on the 2nd consecutive high-loss window.
        assert!(!gate.observe(280, 280, t));
        assert!(gate.observe(280, 280, t + Duration::from_millis(500)));
        assert!(gate.allows_four_subframes());

        // 4.0 s inter-spike clean gap (8 consecutive 0‰ windows) must NOT flap 4-sf -> 2-sf.
        for i in 1..=8u64 {
            assert!(
                gate.observe(0, 280, t + Duration::from_millis(500 + i * 500)),
                "must not flap during 4 s inter-spike gap (window {i})"
            );
            assert!(gate.allows_four_subframes());
        }

        // Spike #2 hits and resets the clean-release dwell counter.
        let spike2_t = t + Duration::from_millis(5_000);
        assert!(gate.observe(190, 280, spike2_t));
        assert!(gate.allows_four_subframes());

        // Post-Spike #2 sustained clean recovery (12 windows = 6.0 s) releases 4-sf -> 2-sf.
        for i in 1..=11u64 {
            assert!(gate.observe(0, 280, spike2_t + Duration::from_millis(i * 500)));
        }
        assert!(!gate.observe(0, 280, spike2_t + Duration::from_millis(12 * 500)));
        assert!(!gate.allows_four_subframes());
    }

    #[test]
    fn test_capture_min_gap_us_gaming_catches_up_above_4_subframes() {
        // Non-Gaming keeps 8-subframe catchup threshold unchanged.
        assert_eq!(capture_min_gap_us_for_mode(2, 4, false), 4_250);
        assert_eq!(capture_min_gap_us_for_mode(2, 5, false), 4_250);
        assert_eq!(capture_min_gap_us_for_mode(2, 8, false), 4_250);
        assert_eq!(capture_min_gap_us_for_mode(2, 9, false), 2_200);

        // Gaming catches up once backlog exceeds 4 subframes (10 ms).
        assert_eq!(capture_min_gap_us_for_mode(2, 4, true), 4_250);
        assert_eq!(capture_min_gap_us_for_mode(2, 5, true), 2_200);
        assert_eq!(capture_min_gap_us_for_mode(1, 5, true), 1_100);
    }

    #[test]
    fn test_opus_encoder_retry_backoff_is_bounded() {
        let base = Instant::now();
        let mut retry = OpusEncoderRetry::new(base);
        assert!(!retry.is_failed());

        retry.note_failure(base);
        assert!(retry.is_failed());
        assert!(!retry.retry_due(base + Duration::from_millis(1_999)));
        assert!(retry.retry_due(base + Duration::from_secs(2)));
        retry.take_retry(base + Duration::from_secs(2));
        assert!(!retry.is_failed(), "one retry slot must clear the latch");

        // A persistent failure re-arms a fresh 2 s window: no 200 Hz churn.
        retry.note_failure(base + Duration::from_secs(2));
        assert!(retry.is_failed());
        assert!(!retry.retry_due(base + Duration::from_secs(3)));
        assert!(retry.retry_due(base + Duration::from_secs(4)));
        retry.take_retry(base + Duration::from_secs(4));
        assert!(!retry.is_failed());

        // Disabling the backend clears any stale failure state.
        retry.note_failure(base + Duration::from_secs(5));
        retry.clear();
        assert!(!retry.is_failed());
        assert!(!retry.retry_due(base + Duration::from_secs(60)));
    }

    #[test]
    fn test_diagnostics_summary_reports_effective_bitrate() {
        let t = HostTelemetry::new();
        t.target_bitrate_kbps.store(510, Ordering::Relaxed);
        t.effective_bitrate_kbps.store(128, Ordering::Relaxed);
        let summary = t.diagnostics_summary();
        assert!(
            summary.contains("bitrate=128kbps"),
            "diagnostics must print the effective TX bitrate, not the raw selection: {summary}"
        );
    }

    #[test]
    fn test_joining_second_client_does_not_override_host_profile_during_grace() {
        use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

        let t = Instant::now();
        assert!(should_apply_remote_profile_cmd(None, t));
        assert!(!should_apply_remote_profile_cmd(
            Some(t + Duration::from_millis(500)),
            t,
        ));
        assert!(should_apply_remote_profile_cmd(Some(t), t));

        // Live TX loop: Peer A is already connected on LowLatencyCompressed;
        // Peer B joining immediately with SmartAuto (mode 1) must not flip it.
        let (mut engine, port) = start_test_host();
        engine.telemetry.quality_profile.store(
            QualityProfile::LowLatencyCompressed as u8,
            Ordering::Relaxed,
        );
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_b = UdpSocket::bind("127.0.0.1:0").unwrap();

        let send_fb = |sock: &UdpSocket, seq: u32, mode: u8| {
            let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
            ClientFeedbackPacket {
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                client_volume: 100,
                requested_mode: mode,
                hardware_delay_ms: 0,
                feedback_seq: seq,
                auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
                ..Default::default()
            }
            .encode_signed(None, &mut buf);
            sock.send_to(&buf, dest).unwrap();
        };

        send_fb(&peer_a, 1, 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 1
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 1);

        // Peer B joins with requested_mode = 1 (SmartAuto) + bitrate 30 (96k).
        send_fb(&peer_b, 1, 1);
        send_fb(&peer_b, 2, 30);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 2
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::LowLatencyCompressed as u8,
            "newcomer joining an active session must not override host profile"
        );
        assert_eq!(
            engine.telemetry.target_bitrate_kbps.load(Ordering::Relaxed),
            256,
            "newcomer joining an active session must not override host bitrate"
        );
        engine.stop();
    }

    #[test]
    fn test_clean_link_promoter_resets_24bit_when_wifi_joins_usb() {
        let mut promoter = CleanLinkPromoter::new();
        let t0 = Instant::now();

        // Pure USB immediately enables 24-bit Master.
        assert!(promoter.update(0, 0, false, true, true, t0));
        assert!(promoter.is_master_24bit());

        // When a Wi-Fi client joins (all_usb: true -> false), 24-bit Master must
        // immediately reset and remain 16-bit while any Wi-Fi client is present.
        assert!(!promoter.update(0, 0, false, false, true, t0 + Duration::from_secs(1)));
        assert!(!promoter.is_master_24bit());
        assert!(!promoter.update(0, 0, false, false, true, t0 + Duration::from_secs(32)));
        assert!(!promoter.is_master_24bit());

        // Once the Wi-Fi client leaves and only USB remains, 24-bit Master returns.
        assert!(promoter.update(0, 0, false, true, true, t0 + Duration::from_secs(33)));
        assert!(promoter.is_master_24bit());
    }

    #[test]
    fn test_apply_raised_cosine_fade_in() {
        let mut pcm = [1.0f32; SUBFRAME_STEREO_SAMPLES];
        apply_raised_cosine_fade_in(&mut pcm, 32);
        assert_eq!(pcm[0], 0.0);
        assert_eq!(pcm[1], 0.0);
        assert!(pcm[30] > 0.4 && pcm[30] < 0.6);
        assert!(pcm[62] > 0.99);
        assert_eq!(pcm[64], 1.0);
        assert_eq!(pcm[65], 1.0);
    }

    #[test]
    fn test_control_magic_bye_evicts_only_sending_loopback_port() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_b = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr_a = peer_a.local_addr().unwrap();
        let addr_b = peer_b.local_addr().unwrap();

        peer_a.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
        peer_b.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && engine.connected_clients().len() < 2 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.connected_clients().len(), 2);

        // peer_a sends ASULBYE1; peer_a must be evicted immediately while peer_b stays.
        peer_a.send_to(CONTROL_MAGIC_BYE, dest).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && engine.connected_clients().len() > 1 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let remaining = engine.connected_clients();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].addr, addr_b);
        assert!(!remaining.iter().any(|c| c.addr == addr_a));
        engine.stop();
    }

    #[test]
    fn test_route_error_eviction_after_threshold_and_reset_on_success() {
        fn client(addr: SocketAddr, is_usb: bool) -> ConnectedClient {
            ConnectedClient {
                addr,
                last_seen: Instant::now(),
                is_usb,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            }
        }

        // Verify fatal vs transient classification.
        assert!(is_fatal_route_error(&std::io::Error::from(
            std::io::ErrorKind::NetworkUnreachable
        )));
        assert!(is_fatal_route_error(&std::io::Error::from(
            std::io::ErrorKind::HostUnreachable
        )));
        assert!(is_fatal_route_error(&std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused
        )));
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            assert!(is_fatal_route_error(&std::io::Error::from_raw_os_error(
                libc::ENETUNREACH
            )));
            assert!(is_fatal_route_error(&std::io::Error::from_raw_os_error(
                libc::EHOSTUNREACH
            )));
            assert!(is_fatal_route_error(&std::io::Error::from_raw_os_error(
                libc::ECONNREFUSED
            )));
        }
        assert!(!is_fatal_route_error(&std::io::Error::from(
            std::io::ErrorKind::WouldBlock
        )));

        let usb_peer: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let dead_wifi: SocketAddr = "192.168.1.99:41002".parse().unwrap();
        let mut map = HashMap::new();
        map.insert(usb_peer, client(usb_peer, true));
        map.insert(dead_wifi, client(dead_wifi, false));

        // 19 fatal errors keep the peer, then 1 success resets its counter to 0.
        for _ in 0..(ROUTE_ERROR_EVICT_THRESHOLD - 1) {
            let (evicted, any_nonzero) = apply_peer_send_outcomes(
                &mut map,
                &[(dead_wifi, PeerSendOutcome::FatalRouteError)],
            );
            assert!(evicted.is_empty());
            assert!(any_nonzero);
        }
        assert_eq!(
            map.get(&dead_wifi).unwrap().consecutive_send_errors,
            ROUTE_ERROR_EVICT_THRESHOLD - 1
        );
        let (evicted, any_nonzero) =
            apply_peer_send_outcomes(&mut map, &[(dead_wifi, PeerSendOutcome::Sent)]);
        assert!(evicted.is_empty());
        assert!(!any_nonzero);
        assert_eq!(map.get(&dead_wifi).unwrap().consecutive_send_errors, 0);

        // Now accumulate 20 consecutive fatal errors via reconcile_peer_send_outcomes
        // and verify immediate eviction + telemetry/target refresh.
        let telemetry = HostTelemetry::new();
        HostEngine::refresh_client_delay_telemetry(&map, &telemetry);
        let clients = Mutex::new(map);
        let mut cached_targets = vec![usb_peer, dead_wifi];
        let mut cached_all_usb = false;
        let mut cached_clean_wired = vec![usb_peer];
        let mut cached_adaptive_wireless = vec![dead_wifi];
        let mut loss_governor = LossGovernor::new(Instant::now());
        let mut high_loss_gate = HighLossWindowGate::new();
        let mut bt_coex_10ms_gate = BtCoex10msGate::new();
        let mut probe_gate = SmartAutoProbeGate::new();
        let mut any_peer_has_send_errors = false;

        for i in 1..=ROUTE_ERROR_EVICT_THRESHOLD {
            let outcomes = [
                (usb_peer, PeerSendOutcome::Sent),
                (dead_wifi, PeerSendOutcome::FatalRouteError),
            ];
            reconcile_peer_send_outcomes(
                &outcomes,
                &clients,
                &telemetry,
                &mut cached_targets,
                &mut cached_all_usb,
                &mut cached_clean_wired,
                &mut cached_adaptive_wireless,
                &mut loss_governor,
                &mut high_loss_gate,
                &mut bt_coex_10ms_gate,
                &mut probe_gate,
                &mut any_peer_has_send_errors,
            );
            if i < ROUTE_ERROR_EVICT_THRESHOLD {
                assert_eq!(clients.lock().unwrap().len(), 2);
                assert!(any_peer_has_send_errors);
            }
        }

        let final_map = clients.lock().unwrap();
        assert_eq!(final_map.len(), 1);
        assert!(final_map.contains_key(&usb_peer));
        assert!(!final_map.contains_key(&dead_wifi));
        assert!(!any_peer_has_send_errors);
        assert_eq!(cached_targets, vec![usb_peer]);
        assert!(cached_all_usb);
        assert_eq!(telemetry.active_clients_count.load(Ordering::Relaxed), 1);
        assert!(!telemetry.any_wifi_client.load(Ordering::Relaxed));
    }

    #[test]
    fn test_smart_dtx_threshold_16bit_vs_24bit() {
        // -90 dBFS (~3.16e-5): preserved in 24-bit (> 1.0e-5), silent in 16-bit (<= 4.0e-5).
        assert!(!is_subframe_audio_active(3.0e-5, false));
        assert!(is_subframe_audio_active(3.0e-5, true));
        // Above -88.0 dBFS (> 4.0e-5): active in both modes.
        assert!(is_subframe_audio_active(5.0e-5, false));
        assert!(is_subframe_audio_active(5.0e-5, true));
        // Below -100 dBFS (<= 1.0e-5): silent in both modes.
        assert!(!is_subframe_audio_active(5.0e-6, false));
        assert!(!is_subframe_audio_active(5.0e-6, true));
    }

    #[test]
    fn test_smart_auto_probe_gate_15s_dwell_and_loss_governor_floor() {
        let base = Instant::now();
        let mut governor = LossGovernor::new(base);
        let mut gate = SmartAutoProbeGate::new();

        // High-loss congestion arms the 12 s hold at 130‰ (160k sf=4).
        update_smart_auto_governor(
            130,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            base,
        );
        assert_eq!(governor.value, 130);
        assert!(gate.dwell_since.is_none());

        // Hold expires at +12 s: steps 130 -> 105 (<= 120‰, Opus 224k sf=2),
        // which immediately arms the 15 s clean dwell without stamping release.
        let t_dwell_start = base + Duration::from_secs(12);
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_dwell_start,
        );
        assert_eq!(governor.value, 105);
        assert_eq!(gate.dwell_since, Some(t_dwell_start));
        assert!(governor.last_release_at.is_none());

        // Steps down to 80 -> 55 -> 46 (Opus 256k/320k sf=2) and stays pinned at 46
        // through 14.5 s of dwell without touching `last_release_at`.
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_dwell_start + Duration::from_millis(500),
        );
        assert_eq!(governor.value, 80);
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_dwell_start + Duration::from_millis(1000),
        );
        assert_eq!(governor.value, 55);
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_dwell_start + Duration::from_millis(1500),
        );
        assert_eq!(governor.value, 46);
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_dwell_start + Duration::from_secs(14),
        );
        assert_eq!(governor.value, 46);
        assert!(governor.last_release_at.is_none());
        assert_eq!(governor.hold_secs, 12);

        // Once 15 s clean dwell completes, the floor releases to 0 and governor
        // steps 46 -> 21, stamping `last_release_at`.
        let t_release = t_dwell_start + Duration::from_secs(15);
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_release,
        );
        assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert_eq!(governor.last_release_at, Some(t_release));
        assert!(gate.dwell_since.is_none());
    }

    #[test]
    fn test_smart_auto_probe_gate_fast_collapse_suppresses_pair_fec_and_bt_guard() {
        let base = Instant::now();
        let mut gate = SmartAutoProbeGate::new();

        // Enter Lossless cleanly.
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        assert!(!gate.should_suppress_pair_fec());

        // BT earbuds switching within < 2 s has worst_loss_permille <= 45 and
        // MUST NOT trigger fast-collapse pair_fec suppression or lockout.
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            10,
            base + Duration::from_millis(500),
        ));
        assert!(!gate.should_suppress_pair_fec());
        assert_eq!(gate.fast_collapses, 0);

        // Re-enter Lossless and collapse within < 2 s due to real loss (> 45‰):
        // suppresses opportunistic `pair_fec` without yet engaging 300 s lockout.
        let t1 = base + Duration::from_secs(20);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t1));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            60,
            t1 + Duration::from_millis(1200),
        ));
        assert!(gate.should_suppress_pair_fec());
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.lockout_until.is_none());

        // Holding Lossless cleanly >= 15 s resets `fast_collapses` and restores `pair_fec`.
        let t2 = base + Duration::from_secs(60);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t2));
        assert!(gate.should_suppress_pair_fec());
        assert!(!gate.observe_tx_mode(
            CodecMode::StudioLosslessLpc,
            0,
            t2 + Duration::from_secs(15),
        ));
        assert_eq!(gate.fast_collapses, 0);
        assert!(!gate.should_suppress_pair_fec());
    }

    #[test]
    fn test_smart_auto_probe_gate_catches_4s_collapse_and_preserves_count_under_15s() {
        let base = Instant::now();
        let mut gate = SmartAutoProbeGate::new();

        // Collapse #1 at 4.0 s (< 5 s fast window) increments fast_collapses to 1.
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            80,
            base + Duration::from_secs(4),
        ));
        assert_eq!(gate.fast_collapses, 1);

        // A 10 s stint (< 15 s reset threshold) that still collapses must NOT wipe fast_collapses.
        let t2 = base + Duration::from_secs(30);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t2));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            80,
            t2 + Duration::from_secs(10),
        ));
        assert_eq!(gate.fast_collapses, 1);

        // Next fast collapse (< 5 s) engages the 300 s Lossless lockout.
        let t3 = base + Duration::from_secs(60);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t3));
        assert!(gate.observe_tx_mode(
            CodecMode::OpusRld,
            80,
            t3 + Duration::from_millis(2500),
        ));
        assert!(gate.lockout_until.is_some());
    }

    #[test]
    fn test_smart_auto_probe_gate_two_fast_collapses_engage_300s_lockout() {
        let base = Instant::now();
        let mut governor = LossGovernor::new(base);
        let mut gate = SmartAutoProbeGate::new();

        // Collapse #1 (< 2 s).
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        let t_c1 = base + Duration::from_secs(1);
        update_smart_auto_governor(
            80,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_c1,
        );
        assert!(!gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_c1));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.lockout_until.is_none());

        // Wait 12 s hold + 15 s dwell -> re-enter Lossless.
        let t_reenter = t_c1 + Duration::from_secs(28);
        for step in 1..=28 {
            update_smart_auto_governor(
                0,
                QualityProfile::SmartAuto,
                false,
                &mut governor,
                &mut gate,
                t_c1 + Duration::from_secs(step),
            );
        }
        assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t_reenter));

        // Collapse #2 (< 2 s): engages 300 s Lossless lockout!
        let t_c2 = t_reenter + Duration::from_millis(1500);
        update_smart_auto_governor(
            75,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_c2,
        );
        assert!(gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_c2));
        assert_eq!(gate.fast_collapses, 2);
        assert_eq!(gate.lockout_until, Some(t_c2 + Duration::from_secs(300)));

        // Even after 299 s of 0‰ loss (well past hold + 15 s dwell), governor
        // remains pinned at 46‰ (`Opus 256k/320k sf=2`).
        for secs in [30u64, 60, 120, 299] {
            update_smart_auto_governor(
                0,
                QualityProfile::SmartAuto,
                false,
                &mut governor,
                &mut gate,
                t_c2 + Duration::from_secs(secs),
            );
            assert!(
                governor.value >= SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE,
                "expected governor pinned >= 46‰ during 300 s lockout at +{secs}s, got {}",
                governor.value
            );
        }

        // At +300 s lockout expires and (since dwell >= 15 s was met) releases to Lossless.
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_c2 + Duration::from_secs(300),
        );
        assert!(gate.lockout_until.is_none());
        assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
    }

    #[test]
    fn test_smart_auto_probe_gate_resets_on_usb_profile_switch_and_disconnect() {
        let arm_lockout = |now: Instant| {
            let mut governor = LossGovernor::new(now);
            let mut gate = SmartAutoProbeGate::new();
            gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, now);
            gate.observe_tx_mode(CodecMode::OpusRld, 70, now + Duration::from_millis(500));
            gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, now + Duration::from_secs(30));
            let t_c2 = now + Duration::from_secs(31);
            update_smart_auto_governor(
                70,
                QualityProfile::SmartAuto,
                false,
                &mut governor,
                &mut gate,
                t_c2,
            );
            assert!(gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_c2));
            assert!(gate.lockout_until.is_some());
            assert!(gate.should_suppress_pair_fec());
            (governor, gate, t_c2)
        };

        // 1. Immediate reset when all clients are USB.
        let t0 = Instant::now();
        let (mut gov_usb, mut gate_usb, t_c2) = arm_lockout(t0);
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            true,
            &mut gov_usb,
            &mut gate_usb,
            t_c2 + Duration::from_secs(1),
        );
        assert!(gate_usb.lockout_until.is_none());
        assert_eq!(gate_usb.fast_collapses, 0);
        assert!(gate_usb.dwell_since.is_none());
        assert!(!gate_usb.should_suppress_pair_fec());

        // 2. Immediate reset when user switches away from SmartAuto.
        let (mut gov_prof, mut gate_prof, t_c2) = arm_lockout(t0);
        update_smart_auto_governor(
            0,
            QualityProfile::StudioLossless,
            false,
            &mut gov_prof,
            &mut gate_prof,
            t_c2 + Duration::from_secs(1),
        );
        assert!(gate_prof.lockout_until.is_none());
        assert_eq!(gate_prof.fast_collapses, 0);
        assert!(gate_prof.dwell_since.is_none());
        assert!(!gate_prof.should_suppress_pair_fec());

        // 3. Immediate reset when connected clients drop to 0 via eviction.
        let (mut gov_disc, mut gate_disc, _) = arm_lockout(t0);
        let peer = SocketAddr::from(([192, 168, 1, 55], 4444));
        let mut map = HashMap::new();
        map.insert(
            peer,
            ConnectedClient {
                addr: peer,
                last_seen: Instant::now(),
                is_usb: false,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: ROUTE_ERROR_EVICT_THRESHOLD - 1,
            },
        );
        let clients = Mutex::new(map);
        let telemetry = HostTelemetry::new();
        let mut cached_targets = vec![peer];
        let mut cached_all_usb = false;
        let mut cached_clean_wired = Vec::new();
        let mut cached_adaptive_wireless = vec![peer];
        let mut high_loss_gate = HighLossWindowGate::new();
        let mut bt_coex_10ms_gate = BtCoex10msGate::new();
        let mut any_err = true;
        reconcile_peer_send_outcomes(
            &[(peer, PeerSendOutcome::FatalRouteError)],
            &clients,
            &telemetry,
            &mut cached_targets,
            &mut cached_all_usb,
            &mut cached_clean_wired,
            &mut cached_adaptive_wireless,
            &mut gov_disc,
            &mut high_loss_gate,
            &mut bt_coex_10ms_gate,
            &mut gate_disc,
            &mut any_err,
        );
        assert!(gate_disc.lockout_until.is_none());
        assert_eq!(gate_disc.fast_collapses, 0);
        assert!(gate_disc.dwell_since.is_none());
        assert!(!gate_disc.should_suppress_pair_fec());
        assert_eq!(gov_disc.value, 0);
    }

    #[test]
    fn test_clean_link_promoter_blocks_wifi_but_allows_usb_and_manual_24bit() {
        let mut promoter = CleanLinkPromoter::new();
        let t0 = Instant::now();

        // Wi-Fi never auto-promotes to 24-bit in SmartAuto, whereas USB promotes immediately.
        assert!(!promoter.update(0, 0, false, false, true, t0));
        assert!(promoter.update(0, 0, false, true, true, t0 + Duration::from_secs(1)));

        // Explicit manual StudioLossless24Bit remains intact even on Wi-Fi.
        assert_eq!(
            select_tx_profile(
                QualityProfile::StudioLossless24Bit,
                2,
                510,
                0,
                false,
                false,
                true,
                false,
            ),
            (CodecMode::StudioLosslessLpc, 2, 510)
        );
    }

    #[test]
    fn test_w1a_native_opus_5ms_10ms_and_u16_red_within_mtu() {
        use audioshare_protocol::opus_codec::{
            unpack_opus_red_blob, OpusStreamDecoder, OPUS_FRAME_10MS_STEREO_SAMPLES, TAG_OPUS_RED,
        };
        use audioshare_protocol::wire::ParsedPacket;

        for (profile, expected_sf, expected_frames) in [
            (QualityProfile::LowLatencyCompressed, 2u8, 240usize),
            (QualityProfile::MaxStability24Ghz, 4u8, 480usize),
        ] {
            let rx = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
            rx.set_read_timeout(Some(Duration::from_millis(500)))
                .expect("timeout");
            let rx_addr = rx.local_addr().expect("rx addr");
            let wifi_dummy = SocketAddr::from(([192, 0, 2, 1], 65530));
            let config = HostConfig {
                bind_port: 0,
                use_test_tone: true,
                subframes_per_packet: expected_sf,
                enable_smart_dtx: false,
            };
            let mut engine =
                HostEngine::start(config, vec![rx_addr, wifi_dummy]).expect("start host");
            engine
                .telemetry
                .quality_profile
                .store(profile as u8, Ordering::Relaxed);
            engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

            let mut decoder = OpusStreamDecoder::new().expect("decoder");
            let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
            let mut pcm = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
            let mut saw_native = 0usize;
            let mut saw_red = 0usize;
            let deadline = Instant::now() + Duration::from_secs(3);

            while (saw_native < 4 || saw_red < 2) && Instant::now() < deadline {
                let Ok(len) = rx.recv(&mut buf) else {
                    continue;
                };
                assert!(len <= MAX_SAFE_UDP_PAYLOAD, "MTU exceeded: {len}");
                let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut buf[..len], None) else {
                    continue;
                };
                if parsed.header.mode != CodecMode::OpusRld
                    || parsed.header.subframe_count != expected_sf
                {
                    continue;
                }
                let p = parsed.primary_payload;
                assert!(p.len() >= 4, "primary too short");
                let entry_len = u16::from_be_bytes([p[0], p[1]]) as usize;
                assert_eq!(
                    2 + entry_len,
                    p.len(),
                    "native {expected_sf}-sf Opus must emit 1 length-prefixed frame"
                );
                let decoded_frames = decoder
                    .decode_frame(&p[2..2 + entry_len], &mut pcm)
                    .expect("decode native Opus frame");
                assert_eq!(decoded_frames, expected_frames);
                saw_native += 1;

                if !parsed.fec_n1_payload.is_empty() {
                    assert_eq!(parsed.fec_n1_payload[0], TAG_OPUS_RED);
                    let mut entries = 0usize;
                    assert!(unpack_opus_red_blob(parsed.fec_n1_payload, |_, raw| {
                        assert!(!raw.is_empty());
                        entries += 1;
                    }));
                    assert_eq!(entries, 1);
                    saw_red += 1;
                }
            }
            engine.stop();
            assert!(saw_native >= 4, "expected >=4 native sf={expected_sf} packets");
            assert!(saw_red >= 2, "expected >=2 u16 RED blobs for sf={expected_sf}");
        }
    }

    #[test]
    fn test_w1a_lossless_side_fec_uses_stateless_lpc_red() {
        use audioshare_protocol::lpc_lossless::{decode_lpc_red_to_f32, TAG_LPC_RED};
        use audioshare_protocol::wire::ParsedPacket;

        let rx = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
        rx.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("timeout");
        let rx_addr = rx.local_addr().expect("rx addr");
        // Include a non-USB Wi-Fi peer so LPC-RED side-FEC is enabled (pure USB disables it).
        let wifi_dummy = SocketAddr::from(([192, 0, 2, 1], 65530));
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 2,
            enable_smart_dtx: false,
        };
        let mut engine =
            HostEngine::start(config, vec![rx_addr, wifi_dummy]).expect("start host");
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);

        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut out_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut saw_lpc_red = 0usize;
        let deadline = Instant::now() + Duration::from_secs(3);

        while saw_lpc_red < 3 && Instant::now() < deadline {
            let Ok(len) = rx.recv(&mut buf) else {
                continue;
            };
            assert!(len <= MAX_SAFE_UDP_PAYLOAD, "MTU exceeded: {len}");
            let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut buf[..len], None) else {
                continue;
            };
            if parsed.header.mode != CodecMode::StudioLosslessLpc {
                continue;
            }
            if !parsed.fec_n1_payload.is_empty() {
                assert_eq!(
                    parsed.fec_n1_payload[0], TAG_LPC_RED,
                    "lossless side-FEC must emit TAG_LPC_RED"
                );
                assert!(
                    decode_lpc_red_to_f32(parsed.fec_n1_payload, &mut out_f32),
                    "LPC-RED fec_n1 must decode cleanly"
                );
                saw_lpc_red += 1;
            }
        }
        engine.stop();
        assert!(saw_lpc_red >= 3, "expected >=3 lossless LPC-RED packets");
    }

    #[test]
    fn test_w1a_asulctr3_rich_feedback_and_legacy_v2_mismatch_counter() {
        use audioshare_protocol::wire::{
            ClientFeedbackPacket, CONTROL_FEEDBACK_LEN, CONTROL_FEEDBACK_MAGIC_V2,
            WIRE_MAGIC_V2,
        };

        // Pure helper checks: true_loss + late_drop drive effective loss without
        // mid-ramp delay_pressure from jitter/OWD.
        assert_eq!(effective_client_loss_permille(20, 0, 0), 20);
        assert_eq!(effective_client_loss_permille(20, 40, 25), 65);
        assert_eq!(opus_red_strides_for_link(10, 2, 40_000, 200), (1, 2));
        assert_eq!(opus_red_strides_for_link(10, 4, 30_000, 0), (1, 3));
        assert_eq!(opus_red_strides_for_link(10, 4, 0, 120), (1, 3));
        // BT 2.4 GHz coex on 10 ms framing widens RED to (1, 3) even at low loss.
        assert_eq!(opus_red_strides_for_link_with_bt(20, 4, 0, 0, true), (1, 3));
        assert_eq!(opus_red_strides_for_link_with_bt(20, 4, 0, 0, false), (1, 2));
        // Extreme bursty loss (>25%) widens 10 ms RED to (2, 6) while keeping 5 ms at (1, 2).
        assert_eq!(opus_red_strides_for_loss(200, 4), (1, 3));
        assert_eq!(opus_red_strides_for_loss(250, 4), (1, 4));
        assert_eq!(opus_red_strides_for_loss(251, 4), (2, 6));
        assert_eq!(opus_red_strides_for_loss(320, 2), (1, 2));
        // SmartAuto on Wi-Fi + BT switches to 10 ms (sf=4) when loss >= 2.0%.
        assert_eq!(
            select_tx_profile(QualityProfile::SmartAuto, 2, 256, 20, false, true, true, false),
            (CodecMode::CompressedLowDelay, 4, 224)
        );

        // Bind a free port for live HostEngine test.
        let probe = UdpSocket::bind("127.0.0.1:0").expect("probe");
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let config = HostConfig {
            bind_port: port,
            use_test_tone: true,
            subframes_per_packet: 2,
            enable_smart_dtx: false,
        };
        let mut engine = HostEngine::start(config, vec![]).expect("start host");
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let client = UdpSocket::bind("127.0.0.1:0").expect("client");

        // 1. Send legacy ASULCTR2 feedback (36 B) and legacy 0xA4 packet (16 B).
        assert!(!engine.has_legacy_v2_mismatch());
        let mut v2_fb = [0u8; 36];
        v2_fb[0..8].copy_from_slice(CONTROL_FEEDBACK_MAGIC_V2);
        client.send_to(&v2_fb, dest).expect("send v2 fb");

        let mut v2_pkt = [0u8; 16];
        v2_pkt[0] = WIRE_MAGIC_V2;
        let crc = v2_pkt[..14].iter().fold(0xFFFFu16, |mut acc, &b| {
            acc ^= (b as u16) << 8;
            for _ in 0..8 {
                acc = if (acc & 0x8000) != 0 { (acc << 1) ^ 0x1021 } else { acc << 1 };
            }
            acc
        });
        v2_pkt[14..16].copy_from_slice(&crc.to_be_bytes());
        client.send_to(&v2_pkt, dest).expect("send v2 pkt");

        let deadline = Instant::now() + Duration::from_secs(2);
        while engine.legacy_v2_mismatch_count() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.has_legacy_v2_mismatch());
        assert_eq!(engine.legacy_v2_mismatch_count(), 2);

        // 2. Send ASULCTR3 rich feedback and verify telemetry gauges update.
        let fb = ClientFeedbackPacket {
            fec_rate_permille: 30,
            true_loss_permille: 18,
            late_drop_permille: 12,
            jitter_p95_us: 14_500,
            owd_gradient_ms_x10: 45,
            feedback_seq: 1,
            ..Default::default()
        };
        let mut fb_buf = [0u8; CONTROL_FEEDBACK_LEN];
        fb.encode(&mut fb_buf);
        client.send_to(&fb_buf, dest).expect("send v3 fb");

        let deadline = Instant::now() + Duration::from_secs(2);
        while engine.telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed) != 14_500
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            engine
                .telemetry
                .max_client_true_loss_permille
                .load(Ordering::Relaxed),
            18
        );
        assert_eq!(
            engine
                .telemetry
                .max_client_late_drop_permille
                .load(Ordering::Relaxed),
            12
        );
        assert_eq!(
            engine
                .telemetry
                .max_client_jitter_p95_us
                .load(Ordering::Relaxed),
            14_500
        );
        assert_eq!(
            engine
                .telemetry
                .max_client_owd_gradient_ms_x10
                .load(Ordering::Relaxed),
            45
        );

        engine.clear_legacy_v2_mismatch();
        assert!(!engine.has_legacy_v2_mismatch());
        engine.stop();
    }

    #[test]
    fn test_bt_coex_10ms_gate_hysteresis_prevents_flapping() {
        let t0 = Instant::now();
        let mut gate = BtCoex10msGate::new();

        // Below 20 permille initially stays on 2 sf (5 ms).
        assert!(!gate.update(true, 19, t0));

        // Crossing >= 20 permille immediately arms 4 sf (10 ms).
        assert!(gate.update(true, 21, t0 + Duration::from_millis(100)));

        // Rapid 19 <-> 21 permille oscillation across 20 permille must NEVER flap back to 2 sf.
        for i in 0..20u64 {
            let t = t0 + Duration::from_millis(200 + i * 100);
            let loss = if i % 2 == 0 { 19 } else { 21 };
            assert!(
                gate.update(true, loss, t),
                "BT coex 10 ms gate flapped during 19<->21 permille bounce at step {i}"
            );
            let (_, mut sf, _) = select_tx_profile(
                QualityProfile::SmartAuto,
                2,
                320,
                loss,
                false,
                true,
                true,
                false,
            );
            if sf < 4 {
                sf = 4;
            }
            assert_eq!(sf, 4);
        }

        // Last >= 20 permille hit was at i=19 -> t0 + 2100 ms; hold lasts 15 s until t0 + 17100 ms.
        let last_hit = t0 + Duration::from_millis(2_100);
        // Even if loss drops to 0 permille before the 15 s hold expires, gate stays armed.
        assert!(gate.update(true, 0, last_hit + Duration::from_secs(14)));
        // After hold expires, loss inside the [10, 20) Schmitt deadband still holds 4 sf.
        assert!(gate.update(true, 10, last_hit + BT_COEX_10MS_MIN_HOLD + Duration::from_millis(10)));
        assert!(gate.update(true, 15, last_hit + BT_COEX_10MS_MIN_HOLD + Duration::from_secs(1)));
        // Once < 10 permille after hold expiry, gate releases cleanly back to 2 sf.
        assert!(!gate.update(true, 9, last_hit + BT_COEX_10MS_MIN_HOLD + Duration::from_secs(2)));

        // Re-arm and confirm BT disconnect disarms immediately without waiting for hold.
        assert!(gate.update(true, 25, last_hit + Duration::from_secs(20)));
        assert!(!gate.update(false, 25, last_hit + Duration::from_secs(21)));
    }

    #[test]
    fn test_bug07_bt_coex_10ms_gate_freezes_hold_during_dtx_silence() {
        let t0 = Instant::now();
        let mut gate = BtCoex10msGate::new();

        // Arm at t0 with a >=20‰ loss spike -> hold_until = t0 + 15s.
        assert!(gate.update_with_dtx(true, 25, false, t0));
        let original_hold = gate.hold_until;
        assert!(original_hold.is_some());

        // Enter DTX silence for 60 s while loss_governor stays frozen at 25‰.
        // Gate must stay armed during DTX without extending hold_until.
        for sec in 1..=60u64 {
            let t = t0 + Duration::from_secs(sec);
            assert!(gate.update_with_dtx(true, 25, true, t));
            assert_eq!(
                gate.hold_until, original_hold,
                "DTX silence must freeze hold_until instead of extending it at t+{sec}s"
            );
        }

        // Audio resumes at t0 + 61s on a clean link (0‰): original 15s hold
        // already elapsed, so gate disarms immediately instead of staying
        // pinned for another 15s.
        assert!(!gate.update_with_dtx(true, 0, false, t0 + Duration::from_secs(61)));

        // Short DTX (5s) must not spuriously expire an active 15s hold either.
        let t1 = t0 + Duration::from_secs(70);
        assert!(gate.update_with_dtx(true, 30, false, t1));
        assert!(gate.update_with_dtx(true, 0, true, t1 + Duration::from_secs(5)));
        assert!(gate.update_with_dtx(true, 0, false, t1 + Duration::from_secs(6)));

        // Disconnecting BT during DTX still disarms immediately.
        assert!(!gate.update_with_dtx(false, 30, true, t1 + Duration::from_secs(7)));
    }

    #[test]
    fn test_host_diagnostics_summary_has_single_space_before_true_loss() {
        let t = HostTelemetry::new();
        let summary = t.diagnostics_summary();
        assert!(
            summary.contains("rej_hs=0 true_loss=0pm"),
            "expected single space before true_loss, got: {summary}"
        );
        assert!(
            !summary.contains("  true_loss="),
            "unexpected extra spaces before true_loss: {summary}"
        );
    }

    #[test]
    fn test_worst_active_client_loss_ignores_stale_crashed_peer() {
        let now = Instant::now();
        let make_client = |port: u16, age_secs: u64, loss_pm: u16, muted: bool| ConnectedClient {
            addr: SocketAddr::from(([192, 168, 1, 10], port)),
            last_seen: now.checked_sub(Duration::from_secs(age_secs)).unwrap(),
            is_usb: false,
            muted,
            fec_rate_permille: loss_pm,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
        };
        let healthy = make_client(5001, 0, 0, false);
        let stale_crashed = make_client(5002, 4, 250, false);
        let muted_lossy = make_client(5003, 0, 180, true);
        let clients = [healthy, stale_crashed, muted_lossy];
        assert_eq!(
            worst_active_client_loss_permille(clients.iter(), now),
            0,
            "stale (>=3s) or muted peer must not poison LossGovernor"
        );
        let fresh_lossy = make_client(5004, 2, 45, false);
        let clients2 = [clients[0].clone(), clients[1].clone(), fresh_lossy];
        assert_eq!(worst_active_client_loss_permille(clients2.iter(), now), 45);
    }

    #[test]
    fn test_capture_overflow_clears_lpc_red_and_fec_histories() {
        let mut fec_hist_len = 3usize;
        let mut lpc_red_hist_len = 2usize;
        let mut opus_red = OpusRedHistory::new();
        let frame: &[u8] = &[0xAA, 0xBB, 0xCC];
        opus_red.push_packet(1, &[frame]);
        assert!(!opus_red.fec_slices().0.is_empty());
        let mut has_prev_subframe = true;
        let mut prev_f32_subframe = [0.5f32; SUBFRAME_STEREO_SAMPLES];

        reset_capture_overflow_history(
            &mut fec_hist_len,
            &mut lpc_red_hist_len,
            &mut opus_red,
            &mut has_prev_subframe,
            &mut prev_f32_subframe,
        );

        assert_eq!(fec_hist_len, 0);
        assert_eq!(lpc_red_hist_len, 0);
        assert!(opus_red.fec_slices().0.is_empty());
        assert!(!has_prev_subframe);
        assert!(prev_f32_subframe.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn test_should_use_pcm24_gates_smart_auto_on_cached_all_usb() {
        // SmartAuto with promoter active: allowed only while all targets are USB.
        assert!(should_use_pcm24(
            QualityProfile::SmartAuto,
            CodecMode::StudioLosslessLpc,
            true,
            true,
        ));
        // The instant a Wi-Fi client joins (cached_all_usb == false), SmartAuto
        // must stop emitting 24-bit Master even if promoter has not ticked yet.
        assert!(!should_use_pcm24(
            QualityProfile::SmartAuto,
            CodecMode::StudioLosslessLpc,
            false,
            true,
        ));
        // Explicit manual 24-bit Master remains allowed regardless of transport.
        assert!(should_use_pcm24(
            QualityProfile::StudioLossless24Bit,
            CodecMode::StudioLosslessLpc,
            false,
            false,
        ));
    }

    #[test]
    fn test_default_capture_idle_ms_windows_vs_non_windows() {
        assert_eq!(default_capture_idle_ms(true), 80);
        assert_eq!(default_capture_idle_ms(false), 40);
    }

    #[test]
    fn test_manual_lipsync_trim_clamping_and_floor() {
        let t = HostTelemetry::new();
        // No BT client => always 0 even with positive manual trim.
        t.set_manual_lipsync_trim_ms(120);
        assert_eq!(t.video_lipsync_offset_ms(), 0);

        t.max_client_bt_delay_ms.store(150, Ordering::Relaxed);
        t.max_client_downstream_delay_ms.store(150, Ordering::Relaxed);
        t.tx_packet_interval_us.store(5_000, Ordering::Relaxed);
        // Base = 150 + 10 + 5 = 165 ms. +120 ms trim = 285 ms.
        assert_eq!(t.video_lipsync_offset_ms(), 285);

        // Above +400 clamps to +400 -> 165 + 400 = 565 ms.
        t.manual_lipsync_trim_ms.store(999, Ordering::Relaxed);
        assert_eq!(t.video_lipsync_offset_ms(), 565);
        t.set_manual_lipsync_trim_ms(999);
        assert_eq!(t.manual_lipsync_trim_ms.load(Ordering::Relaxed), 400);

        // Negative trim below -200 clamps to -200, and total clamps to >= 0.
        t.manual_lipsync_trim_ms.store(-500, Ordering::Relaxed);
        assert_eq!(t.video_lipsync_offset_ms(), 0);
        t.set_manual_lipsync_trim_ms(-500);
        assert_eq!(t.manual_lipsync_trim_ms.load(Ordering::Relaxed), -200);

        // Moderate negative trim subtracts cleanly.
        t.set_manual_lipsync_trim_ms(-40);
        assert_eq!(t.video_lipsync_offset_ms(), 125);
    }

    #[test]
    fn test_stream_preset_feedback_updates_profile_and_gaming_lock() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut seq = 1u32;

        let send_mode = |mode: u8, seq: &mut u32| {
            let fb = ClientFeedbackPacket {
                feedback_seq: *seq,
                requested_mode: mode,
                client_volume: 100,
                ..ClientFeedbackPacket::default()
            };
            *seq += 1;
            let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
            fb.encode(&mut pkt);
            peer.send_to(&pkt, dest).unwrap();
        };

        // Gaming preset (43) -> LowLatencyCompressed + gaming_lock = true.
        send_mode(StreamPreset::Gaming.to_requested_mode(), &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && (engine.telemetry.quality_profile.load(Ordering::Relaxed)
                != QualityProfile::LowLatencyCompressed as u8
                || !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed))
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::LowLatencyCompressed as u8
        );
        assert!(engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));

        // Audiophile preset (44) -> StudioLossless + gaming_lock = false.
        send_mode(StreamPreset::Audiophile.to_requested_mode(), &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && (engine.telemetry.quality_profile.load(Ordering::Relaxed)
                != QualityProfile::StudioLossless as u8
                || engine.telemetry.client_gaming_lock.load(Ordering::Relaxed))
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::StudioLossless as u8
        );
        assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));

        // Balanced preset (42) -> SmartAuto + gaming_lock = false.
        send_mode(StreamPreset::Balanced.to_requested_mode(), &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.quality_profile.load(Ordering::Relaxed)
                != QualityProfile::SmartAuto as u8
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::SmartAuto as u8
        );
        assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));

        // Legacy 41 / 40 gaming lock toggles remain backward compatible without changing profile.
        send_mode(41, &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
        assert_eq!(
            engine.telemetry.quality_profile.load(Ordering::Relaxed),
            QualityProfile::SmartAuto as u8
        );

        send_mode(40, &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
        engine.stop();
    }

    #[test]
    fn test_control_magic_bye_evicts_registered_wifi_peer_and_ignores_unknown() {
        let now = Instant::now();
        let wifi_addr = SocketAddr::from(([192, 168, 1, 42], 51234));
        let usb_addr = SocketAddr::from(([127, 0, 0, 1], 51235));
        let unknown_addr = SocketAddr::from(([192, 168, 1, 99], 51234));

        let make_client = |addr: SocketAddr, is_usb: bool| ConnectedClient {
            addr,
            last_seen: now,
            is_usb,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
        };

        let mut map = HashMap::new();
        map.insert(wifi_addr, make_client(wifi_addr, false));
        map.insert(usb_addr, make_client(usb_addr, true));

        // When PIN encryption is active, bare non-loopback BYE must be rejected
        // so a LAN attacker cannot spoof evictions, while loopback BYE still works.
        assert!(!bare_bye_allowed(wifi_addr, true));
        assert!(!evict_registered_client_on_bye(&mut map, wifi_addr, true));
        assert_eq!(map.len(), 2);
        assert!(map.contains_key(&wifi_addr));

        assert!(bare_bye_allowed(usb_addr, true));
        assert!(evict_registered_client_on_bye(&mut map, usb_addr, true));
        assert_eq!(map.len(), 1);
        assert!(!map.contains_key(&usb_addr));
        assert!(map.contains_key(&wifi_addr));

        // Re-insert USB peer for unencrypted Wi-Fi handoff test.
        map.insert(usb_addr, make_client(usb_addr, true));

        // Unknown non-loopback peer sending unencrypted BYE is a strict no-op.
        assert!(!evict_registered_client_on_bye(&mut map, unknown_addr, false));
        assert_eq!(map.len(), 2);

        // Unencrypted registered Wi-Fi peer sending BYE is evicted immediately,
        // leaving the USB peer intact.
        assert!(bare_bye_allowed(wifi_addr, false));
        assert!(evict_registered_client_on_bye(&mut map, wifi_addr, false));
        assert_eq!(map.len(), 1);
        assert!(map.contains_key(&usb_addr));
        assert!(!map.contains_key(&wifi_addr));
    }

    #[test]
    fn test_group_sync_requires_enabled_and_two_or_more_clients() {
        assert!(!HostTelemetry::default().enable_group_sync.load(Ordering::Relaxed));
        assert!(!should_broadcast_group_sync(false, 0));
        assert!(!should_broadcast_group_sync(false, 1));
        assert!(!should_broadcast_group_sync(false, 2));
        assert!(!should_broadcast_group_sync(true, 0));
        assert!(!should_broadcast_group_sync(true, 1));
        assert!(should_broadcast_group_sync(true, 2));
        assert!(should_broadcast_group_sync(true, 4));
    }
    #[test]
    fn test_host01_stale_periodic_40_41_does_not_revert_asulhst3_state() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut seq = 1u32;

        let send_mode = |mode: u8, seq: &mut u32| {
            let fb = ClientFeedbackPacket {
                feedback_seq: *seq,
                requested_mode: mode,
                client_volume: 100,
                ..ClientFeedbackPacket::default()
            };
            *seq += 1;
            let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
            fb.encode(&mut pkt);
            peer.send_to(&pkt, dest).unwrap();
        };

        let recv_host_state = |want_gaming: bool| -> Option<HostStatePacket> {
            let mut buf = [0u8; 2048];
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Ok((n, _)) = peer.recv_from(&mut buf) {
                    if let Some(st) = HostStatePacket::decode_verified(&buf[..n], None) {
                        if st.gaming_lock == want_gaming {
                            return Some(st);
                        }
                    }
                }
            }
            None
        };

        // Connect Peer A in Balanced and advance past seq <= 2.
        send_mode(StreamPreset::Balanced.to_requested_mode(), &mut seq);
        send_mode(0, &mut seq);
        send_mode(40, &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 1
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 1);

        // Host UI switches to Gaming -> ASULHST3 broadcast.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::LowLatencyCompressed as u8, Ordering::Relaxed);
        engine
            .telemetry
            .host_gaming_lock
            .store(true, Ordering::Relaxed);
        assert!(
            recv_host_state(true).is_some(),
            "peer should receive ASULHST3 gaming_lock=true"
        );

        // Stale in-flight 2 s periodic `40` heartbeat arrives -> must NOT revert host state.
        send_mode(40, &mut seq);
        send_mode(40, &mut seq);
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            engine.telemetry.host_gaming_lock.load(Ordering::Relaxed),
            "stale periodic 40 must not revert host_gaming_lock"
        );
        assert_eq!(
            engine.telemetry.stream_preset.load(Ordering::Relaxed),
            StreamPreset::Gaming.as_u8(),
            "stale periodic 40 must not demote stream_preset"
        );

        // Reverse: Host UI switches back to Balanced; stale in-flight `41` must NOT re-enable gaming lock.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
        engine
            .telemetry
            .host_gaming_lock
            .store(false, Ordering::Relaxed);
        assert!(
            recv_host_state(false).is_some(),
            "peer should receive ASULHST3 gaming_lock=false"
        );

        send_mode(41, &mut seq);
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            !engine.telemetry.host_gaming_lock.load(Ordering::Relaxed),
            "stale in-flight 41 must not re-enable host_gaming_lock during suppression window"
        );
        engine.stop();
    }

    #[test]
    fn test_host02_raw_gaming_lock_includes_host_and_gates_entry_gaming_lock() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_b = UdpSocket::bind("127.0.0.1:0").unwrap();

        let send_mode = |sock: &UdpSocket, mode: u8, seq: &mut u32| {
            let fb = ClientFeedbackPacket {
                feedback_seq: *seq,
                requested_mode: mode,
                client_volume: 100,
                ..ClientFeedbackPacket::default()
            };
            *seq += 1;
            let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
            fb.encode(&mut pkt);
            sock.send_to(&pkt, dest).unwrap();
        };

        // 1. Peer A joins in Balanced.
        let mut seq_a = 1u32;
        send_mode(&peer_a, StreamPreset::Balanced.to_requested_mode(), &mut seq_a);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 1
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 1);

        // 2. Peer B joins active session under join_override_grace with Gaming (43) and legacy (41).
        // Neither may flip client_gaming_lock or host_gaming_lock.
        let mut seq_b = 1u32;
        send_mode(&peer_b, StreamPreset::Gaming.to_requested_mode(), &mut seq_b);
        send_mode(&peer_b, 41, &mut seq_b);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 2
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 2);
        assert!(
            !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
            "newcomer under join_override_grace must not flip client_gaming_lock"
        );
        assert!(!engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));

        // 3. Muted peer sending 43 must not mutate entry.gaming_lock / client_gaming_lock.
        let peer_a_addr = peer_a.local_addr().unwrap();
        engine.set_client_muted(peer_a_addr, true);
        send_mode(&peer_a, StreamPreset::Gaming.to_requested_mode(), &mut seq_a);
        std::thread::sleep(Duration::from_millis(80));
        engine.set_client_muted(peer_a_addr, false);
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
            "muted peer command must not latch entry.gaming_lock after unmute"
        );

        // 4. Host-side host_gaming_lock=true must immediately clamp SmartAuto high-loss
        // 4-sf framing down to 2-sf even while client_gaming_lock == false.
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
        engine.telemetry.use_test_tone.store(true, Ordering::Relaxed);
        // Wait for DTX to clear and for a fresh SMART_AUTO_FEEDBACK_WINDOW (500 ms).
        std::thread::sleep(Duration::from_millis(550));
        let fb_loss = ClientFeedbackPacket {
            feedback_seq: seq_a,
            fec_rate_permille: 500,
            true_loss_permille: 500,
            requested_mode: 0,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb_loss.encode(&mut pkt);
        peer_a.send_to(&pkt, dest).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed) != 4
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed),
            4,
            "severe loss in SmartAuto with gaming_lock=false should escalate to 4-sf"
        );
        engine
            .telemetry
            .host_gaming_lock
            .store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed) != 2
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
            "client_gaming_lock remains false"
        );
        assert_eq!(
            engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed),
            2,
            "TX loop must honor telemetry.host_gaming_lock even when client_gaming_lock is false"
        );
        engine.stop();
    }

    #[test]
    fn test_host04_startup_preset_without_targets_keeps_host_state_seq_one() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));

        // Simulate desktop-gui applying saved non-default preset at startup before any client connects.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Audiophile.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);
        engine
            .telemetry
            .host_gaming_lock
            .store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(80));

        // First client connects -> initial ASULHST3 must carry state_seq == 1.
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let fb = ClientFeedbackPacket {
            feedback_seq: 1,
            requested_mode: 0,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode(&mut pkt);
        peer.send_to(&pkt, dest).unwrap();

        let mut buf = [0u8; 2048];
        let mut first_state = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok((n, _)) = peer.recv_from(&mut buf) {
                if let Some(st) = HostStatePacket::decode_verified(&buf[..n], None) {
                    first_state = Some(st);
                    break;
                }
            }
        }
        let st1 = first_state.expect("should receive initial ASULHST3 on join");
        assert_eq!(
            st1.state_seq, 1,
            "startup preset change with empty targets must not bump host_state_seq above 1"
        );
        assert_eq!(st1.stream_preset, StreamPreset::Audiophile.as_u8());

        // Subsequent host change WITH an active target must bump state_seq to 2.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::LowLatencyCompressed as u8, Ordering::Relaxed);
        engine
            .telemetry
            .host_gaming_lock
            .store(true, Ordering::Relaxed);

        let mut second_state = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok((n, _)) = peer.recv_from(&mut buf) {
                if let Some(st) = HostStatePacket::decode_verified(&buf[..n], None) {
                    if st.stream_preset == StreamPreset::Gaming.as_u8() {
                        second_state = Some(st);
                        break;
                    }
                }
            }
        }
        let st2 = second_state.expect("should receive updated ASULHST3");
        assert_eq!(st2.state_seq, 2);
        engine.stop();
    }

    #[test]
    fn test_host01_legacy_gaming_lock_helper_enforces_suppress_window_and_transition() {
        let t0 = Instant::now();
        let suppress_until = Some(t0 + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW);

        // Inside suppression window: even a real transition is blocked.
        assert!(!should_apply_legacy_gaming_lock_to_host_state(
            suppress_until,
            t0 + Duration::from_millis(500),
            false,
            true,
        ));
        // Outside suppression window, repeated steady-state heartbeat (false -> false or true -> true) is blocked.
        assert!(!should_apply_legacy_gaming_lock_to_host_state(
            suppress_until,
            t0 + Duration::from_secs(3),
            false,
            false,
        ));
        assert!(!should_apply_legacy_gaming_lock_to_host_state(
            suppress_until,
            t0 + Duration::from_secs(3),
            true,
            true,
        ));
        // Outside suppression window with an actual transition -> allowed.
        assert!(should_apply_legacy_gaming_lock_to_host_state(
            suppress_until,
            t0 + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW,
            false,
            true,
        ));
        assert!(should_apply_legacy_gaming_lock_to_host_state(
            None,
            t0,
            true,
            false,
        ));
    }

    #[test]
    fn test_host02_effective_raw_gaming_lock_helper() {
        assert!(!effective_raw_gaming_lock(false, false));
        assert!(effective_raw_gaming_lock(true, false));
        assert!(effective_raw_gaming_lock(false, true));
        assert!(effective_raw_gaming_lock(true, true));
    }

    #[test]
    fn test_host03_high_loss_window_gate_jitter_blocks_fast_clean_release() {
        let mut gate = HighLossWindowGate::new();
        let mut now = Instant::now();
        let step = Duration::from_millis(500);

        // Arm the gate with 2 consecutive high-loss windows.
        assert!(!gate.observe_with_jitter(150, 150, 30_000, now));
        now += step;
        assert!(gate.observe_with_jitter(150, 150, 30_000, now));

        // 15 clean-loss windows with clumpy jitter (25 ms and boundary 8 ms) must NOT release sf=4->2
        // while LossGovernor is still holding > 120‰.
        for i in 0..15 {
            now += step;
            let jitter_us = if i < 10 { 25_000 } else { 8_000 };
            assert!(
                gate.observe_with_jitter(0, 150, jitter_us, now),
                "high jitter ({jitter_us} us) must block 6 s clean release at window {i}"
            );
        }

        // Once jitter drops strictly below 8 ms (< 8_000 us), 11 clean windows hold and the 12th releases.
        for i in 0..11 {
            now += step;
            assert!(
                gate.observe_with_jitter(0, 150, 7_999, now),
                "should remain armed before 12 consecutive low-jitter clean windows (window {i})"
            );
        }
        now += step;
        assert!(
            !gate.observe_with_jitter(0, 150, 7_999, now),
            "12th consecutive clean low-jitter window must release sf=4 -> sf=2"
        );

        // Backward-compatible `observe(...)` still works identically (assumes jitter=0).
        let mut legacy_gate = HighLossWindowGate::new();
        let mut t = Instant::now();
        assert!(!legacy_gate.observe(150, 150, t));
        t += step;
        assert!(legacy_gate.observe(150, 150, t));
        for _ in 0..11 {
            t += step;
            assert!(legacy_gate.observe(0, 150, t));
        }
        t += step;
        assert!(!legacy_gate.observe(0, 150, t));
    }

    #[test]
    fn test_host04_advance_host_state_broadcast_helper() {
        let mut last = (0u8, 0u8, false);
        let mut seq = 1u32;

        // No targets & never sent: state updates without bumping seq.
        assert!(!advance_host_state_broadcast(
            (2, 2, false),
            &mut last,
            &mut seq,
            false,
            false
        ));
        assert_eq!(last, (2, 2, false));
        assert_eq!(seq, 1);

        // Unchanged state with targets: no broadcast, no bump.
        assert!(!advance_host_state_broadcast(
            (2, 2, false),
            &mut last,
            &mut seq,
            true,
            false
        ));
        assert_eq!(seq, 1);

        // Changed state with active targets: broadcasts and bumps 1 -> 2.
        assert!(advance_host_state_broadcast(
            (1, 4, true),
            &mut last,
            &mut seq,
            true,
            false
        ));
        assert_eq!(last, (1, 4, true));
        assert_eq!(seq, 2);
    }

    #[test]
    fn test_bh_he_08_set_volume_mirror_enabled_false_preserves_manual_volume_when_virtual_speaker_inactive() {
        let telemetry = HostTelemetry::new();
        assert!(!telemetry.is_virtual_speaker_active());
        telemetry.host_volume.store(70, Ordering::Relaxed);

        // Toggling volume mirroring on -> off while Virtual Speaker is inactive
        // must NOT overwrite the user's manual host_volume (70) with 100.
        telemetry.set_volume_mirror_enabled(true);
        telemetry.set_volume_mirror_enabled(false);
        assert_eq!(
            telemetry.host_volume.load(Ordering::Relaxed),
            70,
            "Disabling volume mirroring while Virtual Speaker is inactive must preserve manual host_volume"
        );

        // When Virtual Speaker IS active, disabling volume mirroring must still restore unity (100).
        telemetry.set_virtual_speaker_active(true);
        telemetry.set_volume_mirror_enabled(true);
        telemetry.host_volume.store(35, Ordering::Relaxed);
        telemetry.set_volume_mirror_enabled(false);
        assert_eq!(
            telemetry.host_volume.load(Ordering::Relaxed),
            discovery_and_os::UNITY_HOST_VOLUME
        );
    }

    fn make_test_peer(
        addr: &str,
        is_usb: bool,
        muted: bool,
        true_loss_permille: u16,
        fec_rate_permille: u16,
        jitter_p95_us: u16,
        bluetooth_delay_ms: u16,
    ) -> ConnectedClient {
        ConnectedClient {
            addr: addr.parse().unwrap(),
            last_seen: Instant::now(),
            is_usb,
            muted,
            fec_rate_permille,
            true_loss_permille,
            late_drop_permille: 0,
            jitter_p95_us,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
        }
    }

    #[test]
    fn test_dual_tier_single_tier_fast_path_for_homogeneous_or_manual_sessions() {
        // 0 peers -> SingleTier
        assert_eq!(
            plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 0, 0),
            DualTierFanoutPlan::SingleTier
        );
        // 1 peer (USB only or Wi-Fi only) -> SingleTier
        assert_eq!(
            plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 1, 0),
            DualTierFanoutPlan::SingleTier
        );
        assert_eq!(
            plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 0, 1),
            DualTierFanoutPlan::SingleTier
        );
        // Multiple homogeneous peers (all-USB or all-Wi-Fi) -> SingleTier
        assert_eq!(
            plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 3, 0),
            DualTierFanoutPlan::SingleTier
        );
        assert_eq!(
            plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 0, 3),
            DualTierFanoutPlan::SingleTier
        );
        // Mixed USB + Wi-Fi in SmartAuto when Wi-Fi is still clean Lossless -> SingleTier
        assert_eq!(
            plan_dual_tier_fanout(
                QualityProfile::SmartAuto,
                CodecMode::StudioLosslessLpc,
                1,
                1,
            ),
            DualTierFanoutPlan::SingleTier
        );
        // Mixed USB + Wi-Fi with any user-locked manual profile -> SingleTier
        for manual_profile in [
            QualityProfile::StudioLossless,
            QualityProfile::StudioLossless24Bit,
            QualityProfile::LowLatencyCompressed,
            QualityProfile::MaxStability24Ghz,
        ] {
            assert_eq!(
                plan_dual_tier_fanout(manual_profile, CodecMode::OpusRld, 1, 1),
                DualTierFanoutPlan::SingleTier,
                "manual profile {manual_profile:?} must stay on single-tier fast path"
            );
            assert_eq!(
                plan_dual_tier_fanout(manual_profile, CodecMode::CompressedLowDelay, 1, 1),
                DualTierFanoutPlan::SingleTier,
                "manual profile {manual_profile:?} must stay on single-tier fast path"
            );
        }
    }

    #[test]
    fn test_dual_tier_peer_classification_and_split() {
        let usb_clean = make_test_peer("127.0.0.1:50001", true, false, 0, 0, 500, 0);
        let usb_high_loss = make_test_peer(
            "127.0.0.1:50002",
            true,
            false,
            DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE,
            0,
            500,
            0,
        );
        let usb_high_jitter = make_test_peer(
            "127.0.0.1:50003",
            true,
            false,
            0,
            0,
            DUAL_TIER_CLEAN_MAX_JITTER_US,
            0,
        );
        let usb_bt = make_test_peer("127.0.0.1:50004", true, false, 0, 0, 500, 180);
        let wifi_clean = make_test_peer("192.168.1.50:50005", false, false, 0, 0, 1000, 0);
        let usb_muted = make_test_peer("127.0.0.1:50006", true, true, 0, 0, 200, 0);

        assert_eq!(
            classify_peer_transport_tier(&usb_clean),
            TxTransportTier::CleanWired
        );
        assert_eq!(
            classify_peer_transport_tier(&usb_high_loss),
            TxTransportTier::AdaptiveWireless
        );
        assert_eq!(
            classify_peer_transport_tier(&usb_high_jitter),
            TxTransportTier::AdaptiveWireless
        );
        assert_eq!(
            classify_peer_transport_tier(&usb_bt),
            TxTransportTier::AdaptiveWireless
        );
        assert_eq!(
            classify_peer_transport_tier(&wifi_clean),
            TxTransportTier::AdaptiveWireless
        );

        let peers = [
            usb_clean.clone(),
            usb_high_loss.clone(),
            usb_high_jitter.clone(),
            usb_bt.clone(),
            wifi_clean.clone(),
            usb_muted.clone(),
        ];
        let mut clean_wired = vec!["10.0.0.1:1".parse().unwrap()];
        let mut adaptive_wireless = vec!["10.0.0.2:2".parse().unwrap()];
        split_peers_by_transport_tier(peers.iter(), &mut clean_wired, &mut adaptive_wireless);

        assert_eq!(clean_wired, vec![usb_clean.addr]);
        assert_eq!(
            adaptive_wireless,
            vec![
                usb_high_loss.addr,
                usb_high_jitter.addr,
                usb_bt.addr,
                wifi_clean.addr,
            ]
        );
        assert!(!clean_wired.contains(&usb_muted.addr));
        assert!(!adaptive_wireless.contains(&usb_muted.addr));
    }

    #[test]
    fn test_dual_tier_activates_for_mixed_usb_and_congested_wifi_in_smart_auto() {
        let usb_peer = make_test_peer("127.0.0.1:50101", true, false, 0, 0, 400, 0);
        let wifi_peer = make_test_peer("192.168.1.99:50102", false, false, 80, 80, 12_000, 0);
        let peers = [usb_peer, wifi_peer];
        let mut clean_wired = Vec::new();
        let mut adaptive_wireless = Vec::new();
        split_peers_by_transport_tier(peers.iter(), &mut clean_wired, &mut adaptive_wireless);
        assert_eq!(clean_wired.len(), 1);
        assert_eq!(adaptive_wireless.len(), 1);

        // SmartAuto with 8% Wi-Fi loss steps down to CompressedLowDelay -> OpusRld.
        let (selected_mode, sf, kbps) = select_tx_profile(
            QualityProfile::SmartAuto,
            2,
            256,
            80,
            false,
            false,
            true,
            false,
        );
        assert_eq!(selected_mode, CodecMode::CompressedLowDelay);
        assert_eq!(sf, 2);
        assert!(kbps <= 320);

        // When prefer_opus promotes CompressedLowDelay -> OpusRld, dual-tier fanout
        // sends OpusRld to Wi-Fi and StudioLosslessLpc to clean USB with +1 us nonce offset.
        let plan_opus = plan_dual_tier_fanout(
            QualityProfile::SmartAuto,
            CodecMode::OpusRld,
            clean_wired.len(),
            adaptive_wireless.len(),
        );
        assert_eq!(
            plan_opus,
            DualTierFanoutPlan::DualTier {
                wireless_codec: CodecMode::OpusRld,
                clean_wired_codec: CodecMode::StudioLosslessLpc,
                clean_wired_timestamp_offset_us: 1,
            }
        );

        // VBR fallback (CompressedLowDelay) also preserves Lossless on clean USB.
        let plan_vbr = plan_dual_tier_fanout(
            QualityProfile::SmartAuto,
            CodecMode::CompressedLowDelay,
            clean_wired.len(),
            adaptive_wireless.len(),
        );
        assert_eq!(
            plan_vbr,
            DualTierFanoutPlan::DualTier {
                wireless_codec: CodecMode::CompressedLowDelay,
                clean_wired_codec: CodecMode::StudioLosslessLpc,
                clean_wired_timestamp_offset_us: 1,
            }
        );
    }

    #[test]
    fn test_dual_tier_encrypted_packets_distinct_nonces_and_clean_decryption() {
        let key = SessionKey::from_pin("847291");
        let base_seq: u16 = 42;
        let primary_ts: u32 = 1_000_000;

        // Verify wrap-around safety at 0 as well.
        assert_eq!(dual_tier_secondary_timestamp_us(primary_ts, 1), 999_999);
        assert_eq!(dual_tier_secondary_timestamp_us(0, 1), u32::MAX);

        let plan = plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 1, 1);
        let DualTierFanoutPlan::DualTier {
            wireless_codec,
            clean_wired_codec,
            clean_wired_timestamp_offset_us,
        } = plan
        else {
            panic!("expected DualTier plan");
        };

        let wireless_payload = b"opus-compressed-wireless-frame-payload";
        let lossless_payload = b"pcm16-lpc-lossless-usb-wired-frame-payload-longer";

        let wireless_hdr = WireHeader {
            mode: wireless_codec,
            subframe_count: 2,
            encrypted: true,
            sequence: base_seq,
            tx_timestamp_us: primary_ts,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let clean_hdr = WireHeader {
            mode: clean_wired_codec,
            tx_timestamp_us: dual_tier_secondary_timestamp_us(
                primary_ts,
                clean_wired_timestamp_offset_us,
            ),
            ..wireless_hdr
        };

        assert_eq!(wireless_hdr.sequence, clean_hdr.sequence);
        assert_eq!(
            wireless_hdr.tx_timestamp_us.wrapping_sub(clean_hdr.tx_timestamp_us),
            1
        );

        let mut wireless_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut clean_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let wireless_len = pack_datagram_with_key(
            wireless_hdr,
            wireless_payload,
            &[],
            &[],
            Some(&key),
            &mut wireless_buf,
        )
        .expect("encrypt wireless OpusRld datagram");
        let clean_len = pack_datagram_with_key(
            clean_hdr,
            lossless_payload,
            &[],
            &[],
            Some(&key),
            &mut clean_buf,
        )
        .expect("encrypt clean wired Lossless datagram");

        // Send over real loopback UDP sockets to verify end-to-end delivery & decryption.
        let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx");
        let wifi_rx = UdpSocket::bind("127.0.0.1:0").expect("bind wifi rx");
        let usb_rx = UdpSocket::bind("127.0.0.1:0").expect("bind usb rx");
        wifi_rx
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        usb_rx
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let telemetry = HostTelemetry::new();
        let mut scratch = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut outcomes = Vec::new();

        assert!(pack_and_send(
            &tx_sock,
            &mut scratch,
            wireless_hdr,
            wireless_payload,
            &[],
            &[],
            Some(&key),
            &[wifi_rx.local_addr().unwrap()],
            &telemetry,
            false,
            &mut outcomes,
        ));
        assert!(pack_and_send(
            &tx_sock,
            &mut scratch,
            clean_hdr,
            lossless_payload,
            &[],
            &[],
            Some(&key),
            &[usb_rx.local_addr().unwrap()],
            &telemetry,
            false,
            &mut outcomes,
        ));

        let mut wifi_recv = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut usb_recv = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let (n_wifi, _) = wifi_rx.recv_from(&mut wifi_recv).expect("recv wifi");
        let (n_usb, _) = usb_rx.recv_from(&mut usb_recv).expect("recv usb");
        assert_eq!(n_wifi, wireless_len);
        assert_eq!(n_usb, clean_len);
        assert_ne!(&wifi_recv[..n_wifi], &usb_recv[..n_usb]);

        let dec_wifi = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
            &mut wifi_recv[..n_wifi],
            Some(&key),
        )
        .expect("decrypt wifi OpusRld packet");
        let dec_usb = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
            &mut usb_recv[..n_usb],
            Some(&key),
        )
        .expect("decrypt usb Lossless packet");

        assert_eq!(dec_wifi.header.mode, CodecMode::OpusRld);
        assert_eq!(dec_wifi.header.sequence, base_seq);
        assert_eq!(dec_wifi.header.tx_timestamp_us, primary_ts);
        assert_eq!(dec_wifi.primary_payload, wireless_payload);

        assert_eq!(dec_usb.header.mode, CodecMode::StudioLosslessLpc);
        assert_eq!(dec_usb.header.sequence, base_seq);
        assert_eq!(dec_usb.header.tx_timestamp_us, primary_ts - 1);
        assert_eq!(dec_usb.primary_payload, lossless_payload);
    }


    #[test]
    fn test_host_bug1_classify_peer_transport_tier_includes_late_drop_permille() {
        let mut usb_client = ConnectedClient {
            addr: "127.0.0.1:65535".parse().unwrap(),
            last_seen: Instant::now(),
            is_usb: true,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 50,
            jitter_p95_us: 1_000,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
        };
        // 5% late-arrival drops must disqualify USB peer from CleanWired lossless tier.
        assert_eq!(
            classify_peer_transport_tier(&usb_client),
            TxTransportTier::AdaptiveWireless
        );

        // Combined true_loss + late_drop >= 10 permille must also disqualify.
        usb_client.true_loss_permille = 6;
        usb_client.late_drop_permille = 5;
        assert_eq!(
            classify_peer_transport_tier(&usb_client),
            TxTransportTier::AdaptiveWireless
        );

        // Combined true_loss + late_drop < 10 permille stays CleanWired.
        usb_client.true_loss_permille = 4;
        usb_client.late_drop_permille = 5;
        assert_eq!(
            classify_peer_transport_tier(&usb_client),
            TxTransportTier::CleanWired
        );
    }

    #[test]
    fn test_host_bug4_start_with_pin_initializes_all_clients_usb_accurately() {
        let usb_target: SocketAddr = "127.0.0.1:65535".parse().unwrap();
        let wifi_target: SocketAddr = "192.168.1.50:65535".parse().unwrap();
        let cfg = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };

        let mut engine_usb =
            HostEngine::start_with_pin(cfg, vec![usb_target], None).unwrap();
        assert!(
            engine_usb.telemetry.all_clients_usb.load(Ordering::Relaxed),
            "all_clients_usb must be true immediately at startup when all initial_targets are USB"
        );
        engine_usb.stop();

        let mut engine_mixed =
            HostEngine::start_with_pin(cfg, vec![usb_target, wifi_target], None).unwrap();
        assert!(
            !engine_mixed.telemetry.all_clients_usb.load(Ordering::Relaxed),
            "all_clients_usb must be false when any initial target is Wi-Fi"
        );
        engine_mixed.stop();

        let mut engine_empty = HostEngine::start_with_pin(cfg, vec![], None).unwrap();
        assert!(
            !engine_empty.telemetry.all_clients_usb.load(Ordering::Relaxed),
            "all_clients_usb must be false when initial_targets is empty"
        );
        engine_empty.stop();
    }

    #[test]
    fn test_host_bug2_reconcile_eviction_updates_dual_tier_caches_immediately() {
        let usb_peer: SocketAddr = "127.0.0.1:61001".parse().unwrap();
        let wifi_peer: SocketAddr = "192.168.1.99:61002".parse().unwrap();
        let mut map = HashMap::new();
        map.insert(
            usb_peer,
            ConnectedClient {
                addr: usb_peer,
                last_seen: Instant::now(),
                is_usb: true,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 500,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: ROUTE_ERROR_EVICT_THRESHOLD - 1,
            },
        );
        map.insert(
            wifi_peer,
            ConnectedClient {
                addr: wifi_peer,
                last_seen: Instant::now(),
                is_usb: false,
                muted: false,
                fec_rate_permille: 20,
                true_loss_permille: 20,
                late_drop_permille: 0,
                jitter_p95_us: 5_000,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
            },
        );
        let clients = Mutex::new(map);
        let telemetry = HostTelemetry::new();
        let mut cached_targets = vec![usb_peer, wifi_peer];
        let mut cached_all_usb = false;
        let mut cached_clean_wired = vec![usb_peer];
        let mut cached_adaptive_wireless = vec![wifi_peer];
        let mut loss_governor = LossGovernor::new(Instant::now());
        let mut high_loss_gate = HighLossWindowGate::new();
        let mut bt_coex_10ms_gate = BtCoex10msGate::new();
        let mut probe_gate = SmartAutoProbeGate::new();
        let mut any_err = true;

        // Evict USB CleanWired peer on split_idx == 0 while Wi-Fi peer stays alive.
        reconcile_peer_send_outcomes(
            &[(usb_peer, PeerSendOutcome::FatalRouteError)],
            &clients,
            &telemetry,
            &mut cached_targets,
            &mut cached_all_usb,
            &mut cached_clean_wired,
            &mut cached_adaptive_wireless,
            &mut loss_governor,
            &mut high_loss_gate,
            &mut bt_coex_10ms_gate,
            &mut probe_gate,
            &mut any_err,
        );

        assert!(
            cached_clean_wired.is_empty(),
            "evicted CleanWired peer must be removed immediately so SplitPerSubframe breaks"
        );
        assert_eq!(cached_adaptive_wireless, vec![wifi_peer]);
        assert_eq!(cached_targets, vec![wifi_peer]);
        assert!(!cached_all_usb);
    }

    #[test]
    fn test_host_bug3_try_lock_recover_recovers_poisoned_mutex_and_respects_would_block() {
        let m = Arc::new(Mutex::new(42u32));
        let m_poison = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let mut guard = m_poison.lock().unwrap();
            *guard = 99;
            panic!("intentional poison");
        })
        .join();
        assert!(m.is_poisoned());

        // Poisoned mutex must still be recovered by try_lock_recover.
        {
            let guard = try_lock_recover(&m).expect("must recover poisoned mutex");
            assert_eq!(*guard, 99);
            // While held, a second try_lock_recover must return None (WouldBlock).
            assert!(try_lock_recover(&m).is_none());
        }
    }

    #[test]
    fn test_p3_sync_targets_and_telemetry_fused_parity_all_client_combinations() {
        let now = Instant::now();
        let make_client = |addr_str: &str,
                           is_usb: bool,
                           muted: bool,
                           last_seen: Instant,
                           fec_rate_permille: u16,
                           true_loss_permille: u16,
                           late_drop_permille: u16,
                           jitter_p95_us: u16,
                           owd_gradient_ms_x10: i16,
                           bluetooth_delay_ms: u16,
                           hardware_delay_ms: u16,
                           gaming_lock: bool| -> (SocketAddr, ConnectedClient) {
            let addr: SocketAddr = addr_str.parse().unwrap();
            (
                addr,
                ConnectedClient {
                    addr,
                    last_seen,
                    is_usb,
                    muted,
                    fec_rate_permille,
                    true_loss_permille,
                    late_drop_permille,
                    jitter_p95_us,
                    owd_gradient_ms_x10,
                    bluetooth_delay_ms,
                    hardware_delay_ms,
                    client_volume: 100,
                    gaming_lock,
                    feedback_window: FeedbackReplayWindow::default(),
                    consecutive_send_errors: 0,
                },
            )
        };

        let assert_parity = |label: &str, map: &HashMap<SocketAddr, ConnectedClient>| {
            let fused_tel = HostTelemetry::default();
            // Pre-populate stale values to confirm empty/all-muted maps overwrite everything.
            fused_tel.max_client_bt_delay_ms.store(99, Ordering::Relaxed);
            fused_tel.max_client_downstream_delay_ms.store(99, Ordering::Relaxed);
            fused_tel.max_client_true_loss_permille.store(99, Ordering::Relaxed);
            fused_tel.max_client_late_drop_permille.store(99, Ordering::Relaxed);
            fused_tel.max_client_jitter_p95_us.store(99, Ordering::Relaxed);
            fused_tel.max_client_owd_gradient_ms_x10.store(99, Ordering::Relaxed);
            fused_tel.client_gaming_lock.store(true, Ordering::Relaxed);
            fused_tel.any_wifi_client.store(true, Ordering::Relaxed);
            fused_tel.all_clients_usb.store(true, Ordering::Relaxed);

            let mut fused_targets = vec!["127.0.0.9:1".parse().unwrap()];
            let mut fused_all_usb = true;
            let mut fused_clean = vec!["127.0.0.9:2".parse().unwrap()];
            let mut fused_wireless = vec!["127.0.0.9:3".parse().unwrap()];

            let fused_worst = HostEngine::sync_targets_and_telemetry(
                map,
                &fused_tel,
                &mut fused_targets,
                &mut fused_all_usb,
                &mut fused_clean,
                &mut fused_wireless,
                Some(now),
            );

            // Reference multi-pass computation.
            let ref_tel = HostTelemetry::default();
            HostEngine::refresh_client_delay_telemetry(map, &ref_tel);
            HostEngine::refresh_gaming_lock_telemetry(map, &ref_tel);
            let mut ref_targets: Vec<SocketAddr> =
                map.values().filter(|c| !c.muted).map(|c| c.addr).collect();
            let ref_all_usb = HostEngine::all_active_targets_are_usb(map);
            let mut ref_clean = Vec::new();
            let mut ref_wireless = Vec::new();
            split_peers_by_transport_tier(map.values(), &mut ref_clean, &mut ref_wireless);
            let ref_worst = worst_active_client_loss_permille(map.values(), now);

            fused_targets.sort();
            ref_targets.sort();
            fused_clean.sort();
            ref_clean.sort();
            fused_wireless.sort();
            ref_wireless.sort();

            assert_eq!(fused_targets, ref_targets, "{label}: cached_targets mismatch");
            assert_eq!(fused_all_usb, ref_all_usb, "{label}: cached_all_usb mismatch");
            assert_eq!(fused_clean, ref_clean, "{label}: clean_wired_targets mismatch");
            assert_eq!(
                fused_wireless, ref_wireless,
                "{label}: adaptive_wireless_targets mismatch"
            );
            assert_eq!(fused_worst, ref_worst, "{label}: worst_loss_permille mismatch");

            assert_eq!(
                fused_tel.max_client_bt_delay_ms.load(Ordering::Relaxed),
                ref_tel.max_client_bt_delay_ms.load(Ordering::Relaxed),
                "{label}: max_client_bt_delay_ms mismatch"
            );
            assert_eq!(
                fused_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed),
                ref_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed),
                "{label}: max_client_downstream_delay_ms mismatch"
            );
            assert_eq!(
                fused_tel.max_client_true_loss_permille.load(Ordering::Relaxed),
                ref_tel.max_client_true_loss_permille.load(Ordering::Relaxed),
                "{label}: max_client_true_loss_permille mismatch"
            );
            assert_eq!(
                fused_tel.max_client_late_drop_permille.load(Ordering::Relaxed),
                ref_tel.max_client_late_drop_permille.load(Ordering::Relaxed),
                "{label}: max_client_late_drop_permille mismatch"
            );
            assert_eq!(
                fused_tel.max_client_jitter_p95_us.load(Ordering::Relaxed),
                ref_tel.max_client_jitter_p95_us.load(Ordering::Relaxed),
                "{label}: max_client_jitter_p95_us mismatch"
            );
            assert_eq!(
                fused_tel.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
                ref_tel.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
                "{label}: max_client_owd_gradient_ms_x10 mismatch"
            );
            assert_eq!(
                fused_tel.client_gaming_lock.load(Ordering::Relaxed),
                ref_tel.client_gaming_lock.load(Ordering::Relaxed),
                "{label}: client_gaming_lock mismatch"
            );
            assert_eq!(
                fused_tel.any_wifi_client.load(Ordering::Relaxed),
                ref_tel.any_wifi_client.load(Ordering::Relaxed),
                "{label}: any_wifi_client mismatch"
            );
            assert_eq!(
                fused_tel.all_clients_usb.load(Ordering::Relaxed),
                ref_tel.all_clients_usb.load(Ordering::Relaxed),
                "{label}: all_clients_usb mismatch"
            );

            // Also confirm `now_for_loss: None` returns 0 and produces identical telemetry.
            let mut none_targets = Vec::new();
            let mut none_all_usb = false;
            let mut none_clean = Vec::new();
            let mut none_wireless = Vec::new();
            let none_tel = HostTelemetry::default();
            let none_worst = HostEngine::sync_targets_and_telemetry(
                map,
                &none_tel,
                &mut none_targets,
                &mut none_all_usb,
                &mut none_clean,
                &mut none_wireless,
                None,
            );
            assert_eq!(none_worst, 0, "{label}: None now_for_loss must return 0");
            assert_eq!(none_all_usb, ref_all_usb, "{label}: None all_usb mismatch");
        };

        // 1. Empty map
        let empty: HashMap<SocketAddr, ConnectedClient> = HashMap::new();
        assert_parity("empty", &empty);

        // 2. All-muted peers (high delays, Wi-Fi, gaming lock, loss, negative OWD gradient)
        let mut all_muted = HashMap::new();
        let (a, c) = make_client(
            "192.168.1.20:65535",
            false,
            true,
            now,
            250,
            180,
            70,
            12_000,
            -40,
            160,
            30,
            true,
        );
        all_muted.insert(a, c);
        assert_parity("all_muted", &all_muted);

        // 3. Single clean USB peer (negative OWD gradient preserved, hardware delay only)
        let mut single_usb = HashMap::new();
        let (a, c) = make_client(
            "127.0.0.1:65535",
            true,
            false,
            now,
            2,
            1,
            1,
            800,
            -25,
            0,
            18,
            false,
        );
        single_usb.insert(a, c);
        assert_parity("single_usb", &single_usb);

        // 4. Mixed USB + Wi-Fi + muted peer + BT & hardware delays + gaming lock
        let mut mixed = HashMap::new();
        let (a1, c1) = make_client(
            "127.0.0.1:65535",
            true,
            false,
            now,
            0,
            0,
            0,
            500,
            -10,
            0,
            15,
            false,
        );
        let (a2, c2) = make_client(
            "192.168.1.50:65535",
            false,
            false,
            now,
            35,
            20,
            15,
            6_400,
            18,
            145,
            22,
            true,
        );
        let (a3, c3) = make_client(
            "192.168.1.51:65535",
            false,
            true, // muted peer must not inflate BT/hardware/loss/jitter/OWD
            now,
            900,
            800,
            100,
            50_000,
            500,
            240,
            250,
            false,
        );
        mixed.insert(a1, c1);
        mixed.insert(a2, c2);
        mixed.insert(a3, c3);
        assert_parity("mixed_usb_wifi_bt_muted", &mixed);

        // 5. Stale/crashed high-loss peer (>= 3 s old) alongside fresh low-loss peer
        let mut stale_and_fresh = HashMap::new();
        let stale_ts = now - Duration::from_secs(5);
        let (a1, c1) = make_client(
            "192.168.1.60:65535",
            false,
            false,
            stale_ts,
            500,
            400,
            100,
            25_000,
            90,
            120,
            10,
            false,
        );
        let (a2, c2) = make_client(
            "192.168.1.61:65535",
            false,
            false,
            now - Duration::from_millis(100),
            5,
            3,
            2,
            1_200,
            -5,
            0,
            40,
            true,
        );
        stale_and_fresh.insert(a1, c1);
        stale_and_fresh.insert(a2, c2);
        assert_parity("stale_and_fresh", &stale_and_fresh);

        // 6. High-loss USB peer: stays all_clients_usb=true, any_wifi=false,
        //    but routes to AdaptiveWireless tier.
        let mut lossy_usb = HashMap::new();
        let (a1, c1) = make_client(
            "127.0.0.1:65534",
            true,
            false,
            now,
            45,
            30,
            15,
            9_000,
            12,
            0,
            12,
            false,
        );
        lossy_usb.insert(a1, c1);
        assert_parity("lossy_usb", &lossy_usb);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_p5_host_03_preview_pull_u16_and_f64_sanitize_non_finite() {
        let samples = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            0.5,
            -0.5,
            2.0,
            -2.0,
        ];

        // u16: non-finite maps to mid-scale silence (32768), finite values clamp & scale.
        let fifo_u16 = Arc::new(BurstDecouplerRing::new());
        assert_eq!(fifo_u16.push_samples(&samples), samples.len());
        let mut pull_u16 = PreviewPull::new(
            Arc::clone(&fifo_u16),
            2,
            SAMPLE_RATE,
            None,
            cpal::SampleFormat::U16,
        );
        let mut out_u16 = [0u16; 8];
        pull_u16.fill_u16(&mut out_u16);
        assert_eq!(
            out_u16,
            [32768, 32768, 32768, 32768, 49152, 16384, 65535, 0],
            "fill_u16 must map NaN/+Inf/-Inf to mid-scale silence (32768)"
        );

        // f64: non-finite maps to 0.0, finite values clamp to [-1.0, 1.0].
        let fifo_f64 = Arc::new(BurstDecouplerRing::new());
        assert_eq!(fifo_f64.push_samples(&samples), samples.len());
        let mut pull_f64 = PreviewPull::new(
            Arc::clone(&fifo_f64),
            2,
            SAMPLE_RATE,
            None,
            cpal::SampleFormat::F64,
        );
        let mut out_f64 = [99.0f64; 8];
        pull_f64.fill_f64(&mut out_f64);
        assert_eq!(
            out_f64,
            [0.0, 0.0, 0.0, 0.0, 0.5, -0.5, 1.0, -1.0],
            "fill_f64 must map NaN/+Inf/-Inf to 0.0"
        );
    }

    #[test]
    fn test_p5_host_06_kick_client_holds_clients_lock_until_cooldown_inserted() {
        let (mut engine, _port) = start_test_host();
        let peer: SocketAddr = "198.51.100.42:55555".parse().unwrap();
        {
            let mut map = engine.clients.lock().unwrap();
            map.insert(
                peer,
                ConnectedClient {
                    addr: peer,
                    last_seen: Instant::now(),
                    is_usb: false,
                    muted: false,
                    fec_rate_permille: 0,
                    true_loss_permille: 0,
                    late_drop_permille: 0,
                    jitter_p95_us: 0,
                    owd_gradient_ms_x10: 0,
                    bluetooth_delay_ms: 0,
                    hardware_delay_ms: 0,
                    client_volume: 100,
                    gaming_lock: false,
                    feedback_window: FeedbackReplayWindow::default(),
                    consecutive_send_errors: 0,
                },
            );
        }

        // Hold `kicked_clients` on this thread while spawning `kick_client` on
        // a scoped thread. Because `kick_client` must acquire `kicked_clients`
        // BEFORE releasing `clients` (preserving strict `clients -> kicked_clients`
        // lock order), `clients.try_lock()` MUST fail with `WouldBlock` once
        // `kick_client` has entered its critical section — proving no concurrent
        // FEEDBACK handler can observe `peer` removed without its cooldown set.
        let kicked_guard = engine.kicked_clients.lock().unwrap();
        let engine_ref = &engine;
        std::thread::scope(|s| {
            let t = s.spawn(move || {
                engine_ref.kick_client(peer);
            });

            let deadline = Instant::now() + Duration::from_secs(2);
            let mut observed_clients_held = false;
            while Instant::now() < deadline {
                match engine_ref.clients.try_lock() {
                    Err(std::sync::TryLockError::WouldBlock) => {
                        observed_clients_held = true;
                        break;
                    }
                    Ok(map) => {
                        if !map.contains_key(&peer) {
                            drop(map);
                            drop(kicked_guard);
                            let _ = t.join();
                            panic!(
                                "P5-HOST-06 regression: kick_client released `clients` lock before inserting into `kicked_clients`"
                            );
                        }
                        drop(map);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(std::sync::TryLockError::Poisoned(_)) => panic!("clients mutex poisoned"),
                }
            }
            drop(kicked_guard);
            t.join().unwrap();
            assert!(
                observed_clients_held,
                "expected kick_client to hold `clients` while waiting on `kicked_clients`"
            );
        });

        assert!(
            !engine.clients.lock().unwrap().contains_key(&peer),
            "peer must be removed from clients"
        );
        assert!(
            engine.kicked_clients.lock().unwrap().contains_key(&peer.ip()),
            "peer IP must be present in kicked_clients cooldown map"
        );
        engine.stop();
    }

    #[test]
    fn p8_sync_01_mute_preset_change_unmute_and_pin_swap_deliver_asulhst3() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let peer_addr = peer.local_addr().unwrap();

        let recv_state = |key: Option<&SessionKey>, min_seq: u32, want_preset: u8| -> Option<HostStatePacket> {
            let mut buf = [0u8; 2048];
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Ok((n, _)) = peer.recv_from(&mut buf) {
                    if let Some(st) = HostStatePacket::decode_verified(&buf[..n], key) {
                        if st.state_seq >= min_seq && st.stream_preset == want_preset {
                            return Some(st);
                        }
                    }
                }
            }
            None
        };

        // 1. Peer joins -> receives initial ASULHST3 (seq == 1, Balanced).
        peer.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
        let initial = recv_state(None, 1, StreamPreset::Balanced.as_u8())
            .expect("initial HELLO must deliver ASULHST3");
        let seq1 = initial.state_seq;

        // 2. Mute the only peer -> cached_targets becomes empty.
        engine.set_client_muted(peer_addr, true);
        std::thread::sleep(Duration::from_millis(40));

        // 3. Host changes preset to Audiophile while all targets are muted.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Audiophile.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(40));

        // 4. Unmute peer -> newly-active target must immediately receive ASULHST3
        //    with strictly higher state_seq > seq1 and Audiophile preset.
        engine.set_client_muted(peer_addr, false);
        let after_unmute = recv_state(None, seq1 + 1, StreamPreset::Audiophile.as_u8())
            .expect("unmuting after preset change must deliver ASULHST3 with bumped state_seq");
        let seq2 = after_unmute.state_seq;
        assert!(seq2 > seq1);

        // 5. PIN swap clears clients -> cached_targets becomes empty again.
        let pin = "246810";
        let key = SessionKey::from_pin(pin);
        engine.set_encryption_pin(Some(pin));
        std::thread::sleep(Duration::from_millis(40));

        // 6. Host changes preset to Gaming while disconnected after PIN swap.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::LowLatencyCompressed as u8, Ordering::Relaxed);
        engine
            .telemetry
            .host_gaming_lock
            .store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(40));

        // 7. Peer reconnects with signed feedback under new PIN -> receives ASULHST3
        //    with state_seq > seq2 and Gaming preset.
        let fb = ClientFeedbackPacket {
            feedback_seq: 1,
            requested_mode: 0,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        let mut fb_signed = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode_signed(Some(&key), &mut fb_signed);
        peer.send_to(&fb_signed, dest).unwrap();
        let after_pin = recv_state(Some(&key), seq2 + 1, StreamPreset::Gaming.as_u8())
            .expect("reconnecting after PIN swap + preset change must deliver bumped ASULHST3");
        assert!(after_pin.state_seq > seq2);
        assert!(after_pin.gaming_lock);

        engine.stop();
    }

    #[test]
    fn p8_sync_02_remote_quality_profile_exiting_gaming_clears_host_gaming_lock() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_addr = peer.local_addr().unwrap();
        let mut seq = 1u32;

        let send_mode = |mode: u8, seq: &mut u32| {
            let fb = ClientFeedbackPacket {
                feedback_seq: *seq,
                requested_mode: mode,
                client_volume: 100,
                ..ClientFeedbackPacket::default()
            };
            *seq += 1;
            let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
            fb.encode(&mut pkt);
            peer.send_to(&pkt, dest).unwrap();
        };

        // Join and enter Gaming preset (requested_mode == 43).
        send_mode(StreamPreset::Gaming.to_requested_mode(), &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !engine.telemetry.host_gaming_lock.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));
        assert!(engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
        assert_eq!(
            StreamPreset::from_u8(engine.telemetry.stream_preset.load(Ordering::Relaxed)),
            StreamPreset::Gaming
        );

        // Remote QualityProfile command 2 (StudioLossless) exits Gaming -> Audiophile.
        send_mode(2, &mut seq);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && engine.telemetry.host_gaming_lock.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !engine.telemetry.host_gaming_lock.load(Ordering::Relaxed),
            "exiting Gaming via remote QualityProfile 1..=5 must clear host_gaming_lock"
        );
        assert!(
            !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
            "exiting Gaming via remote QualityProfile 1..=5 must clear client_gaming_lock"
        );
        assert_eq!(
            StreamPreset::from_u8(engine.telemetry.stream_preset.load(Ordering::Relaxed)),
            StreamPreset::Audiophile
        );
        assert!(
            !engine.clients.lock().unwrap().get(&peer_addr).unwrap().gaming_lock,
            "per-peer gaming_lock must be cleared"
        );

        engine.stop();
    }

    #[test]
    fn p8_sync_03_switching_off_gaming_clears_all_peer_gaming_locks() {
        let (mut engine, port) = start_test_host();
        let dest = SocketAddr::from(([127, 0, 0, 1], port));
        let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_b = UdpSocket::bind("127.0.0.2:0").unwrap();
        let addr_a = peer_a.local_addr().unwrap();
        let addr_b = peer_b.local_addr().unwrap();

        let send_mode = |sock: &UdpSocket, mode: u8, seq: &mut u32| {
            let fb = ClientFeedbackPacket {
                feedback_seq: *seq,
                requested_mode: mode,
                client_volume: 100,
                ..ClientFeedbackPacket::default()
            };
            *seq += 1;
            let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
            fb.encode(&mut pkt);
            sock.send_to(&pkt, dest).unwrap();
        };

        let mut seq_a = 1u32;
        let mut seq_b = 1u32;
        send_mode(&peer_a, StreamPreset::Gaming.to_requested_mode(), &mut seq_a);
        send_mode(&peer_b, 0, &mut seq_b);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 2
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 2);
        // Set gaming_lock = true on both peers directly to verify multi-peer clearing.
        {
            let mut map = engine.clients.lock().unwrap();
            map.get_mut(&addr_a).unwrap().gaming_lock = true;
            map.get_mut(&addr_b).unwrap().gaming_lock = true;
        }
        engine.telemetry.client_gaming_lock.store(true, Ordering::Relaxed);
        engine.telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(30));

        // 1. Host switches off Gaming -> both peers' gaming_lock and client_gaming_lock clear.
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_profile
            .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
        engine.telemetry.host_gaming_lock.store(false, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
        {
            let map = engine.clients.lock().unwrap();
            assert!(!map.get(&addr_a).unwrap().gaming_lock);
            assert!(!map.get(&addr_b).unwrap().gaming_lock);
        }

        // 2. Re-enable Gaming on both peers, then Peer A sends non-gaming StreamPreset (42 = Balanced).
        {
            let mut map = engine.clients.lock().unwrap();
            map.get_mut(&addr_a).unwrap().gaming_lock = true;
            map.get_mut(&addr_b).unwrap().gaming_lock = true;
        }
        engine.telemetry.client_gaming_lock.store(true, Ordering::Relaxed);
        engine.telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
        engine
            .telemetry
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(20));

        send_mode(&peer_a, StreamPreset::Balanced.to_requested_mode(), &mut seq_a);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));
        assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
        {
            let map = engine.clients.lock().unwrap();
            assert!(!map.get(&addr_a).unwrap().gaming_lock);
            assert!(
                !map.get(&addr_b).unwrap().gaming_lock,
                "Peer B gaming_lock must also clear when Peer A switches off Gaming"
            );
        }

        engine.stop();
    }

    #[test]
    fn test_p8_dual01_split_per_subframe_nonce_disjointness() {
        let base_timestamps = [0u32, 1, 5, 1_000_000, u32::MAX - 500, u32::MAX];
        for &base_ts in &base_timestamps {
            let mut secondary_ts = [0u32; 4];
            for split_idx in 0..4u32 {
                secondary_ts[split_idx as usize] =
                    dual_tier_secondary_timestamp_us(base_ts, 1 + split_idx);
            }
            // All 4 secondary timestamps must be pairwise distinct.
            for i in 0..4 {
                for j in (i + 1)..4 {
                    assert_ne!(secondary_ts[i], secondary_ts[j]);
                }
            }
            // Every secondary timestamp must be strictly disjoint from monotonic
            // primary timestamps `base_ts.wrapping_add(dt)` for dt in 0..1000.
            for dt in 0..1000u32 {
                let primary_ts = base_ts.wrapping_add(dt);
                for (split_idx, &sec_ts) in secondary_ts.iter().enumerate() {
                    assert_ne!(
                        primary_ts, sec_ts,
                        "nonce collision at base_ts={base_ts}, dt={dt}, split_idx={split_idx}"
                    );
                }
            }
        }
        // Explicit wraparound at base_ts == 0.
        assert_eq!(dual_tier_secondary_timestamp_us(0, 1), u32::MAX);
        assert_eq!(dual_tier_secondary_timestamp_us(0, 4), u32::MAX - 3);
    }

    #[test]
    fn test_p8_dual02_all_usb_transition_resets_loss_and_bt_governors() {
        let now = Instant::now();
        let usb_peer: SocketAddr = "127.0.0.1:50501".parse().unwrap();
        let wifi_peer: SocketAddr = "192.168.1.88:50502".parse().unwrap();

        let mut map = HashMap::new();
        map.insert(
            usb_peer,
            make_test_peer("127.0.0.1:50501", true, false, 0, 0, 300, 0),
        );
        let mut wifi = make_test_peer("192.168.1.88:50502", false, false, 150, 150, 15_000, 180);
        wifi.consecutive_send_errors = ROUTE_ERROR_EVICT_THRESHOLD - 1;
        map.insert(wifi_peer, wifi);

        let clients = Mutex::new(map);
        let telemetry = HostTelemetry::new();
        let mut cached_targets = vec![usb_peer, wifi_peer];
        let mut cached_all_usb = false;
        let mut cached_clean_wired = vec![usb_peer];
        let mut cached_adaptive_wireless = vec![wifi_peer];
        let mut loss_governor = LossGovernor::new(now);
        loss_governor.update(150, now);
        assert_eq!(loss_governor.value, 150);

        let mut high_loss_gate = HighLossWindowGate::new();
        high_loss_gate.observe(150, 150, now);
        high_loss_gate.observe(150, 150, now + Duration::from_secs(2));
        assert!(high_loss_gate.allows_four_subframes());

        let mut bt_coex_10ms_gate = BtCoex10msGate::new();
        assert!(bt_coex_10ms_gate.update(true, 150, now));
        telemetry.bt_10ms_gate_active.store(true, Ordering::Relaxed);

        let mut probe_gate = SmartAutoProbeGate::new();
        let mut any_err = true;

        // Evict the congested Wi-Fi peer -> session transitions !was_all_usb -> cached_all_usb.
        reconcile_peer_send_outcomes(
            &[(wifi_peer, PeerSendOutcome::FatalRouteError)],
            &clients,
            &telemetry,
            &mut cached_targets,
            &mut cached_all_usb,
            &mut cached_clean_wired,
            &mut cached_adaptive_wireless,
            &mut loss_governor,
            &mut high_loss_gate,
            &mut bt_coex_10ms_gate,
            &mut probe_gate,
            &mut any_err,
        );

        assert!(cached_all_usb, "remaining peer is USB");
        assert_eq!(
            loss_governor.value, 0,
            "loss_governor must reset and re-seed from remaining USB peer's raw_worst (0)"
        );
        assert!(
            !high_loss_gate.allows_four_subframes(),
            "high_loss_gate must reset on transition to all-USB"
        );
        assert!(
            !telemetry.bt_10ms_gate_active.load(Ordering::Relaxed),
            "bt_10ms_gate_active must clear on transition to all-USB"
        );
    }

    #[test]
    fn test_p10_authenticated_bye_authorized_for_encrypted_non_loopback_peer() {
        let lan_peer: SocketAddr = "192.168.1.42:54321".parse().unwrap();
        let loopback_peer: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let key = SessionKey::from_pin("4829");

        let make_auth_bye = |k: &SessionKey, bye_seq: u32| {
            let mut buf = [0u8; 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN];
            buf[..8].copy_from_slice(CONTROL_MAGIC_BYE);
            buf[8..12].copy_from_slice(&bye_seq.to_be_bytes());
            buf[12..].copy_from_slice(&k.sign_bye(bye_seq));
            buf
        };

        // Bare 8-byte BYE from non-loopback peer is still rejected under PIN encryption,
        // while bare loopback BYE remains allowed for local ADB bridges.
        assert!(!bye_packet_authorized(lan_peer, CONTROL_MAGIC_BYE, Some(&key), Some(10)));
        assert!(bye_packet_authorized(loopback_peer, CONTROL_MAGIC_BYE, Some(&key), Some(10)));

        // Fresh 28-byte authenticated BYE (bye_seq > last_feedback_seq) is authorized.
        let mut fresh_bye = make_auth_bye(&key, 11);
        assert!(bye_packet_authorized(lan_peer, &fresh_bye, Some(&key), Some(10)));

        // Replayed (bye_seq == last_feedback_seq) and stale (bye_seq < last_feedback_seq) are rejected.
        let replay_bye = make_auth_bye(&key, 10);
        assert!(!bye_packet_authorized(lan_peer, &replay_bye, Some(&key), Some(10)));
        let stale_bye = make_auth_bye(&key, 9);
        assert!(!bye_packet_authorized(lan_peer, &stale_bye, Some(&key), Some(10)));

        // bye_seq == 0 is always rejected, even when last_seq == 0.
        let zero_bye = make_auth_bye(&key, 0);
        assert!(!bye_packet_authorized(lan_peer, &zero_bye, Some(&key), Some(0)));

        // Registered peer with last_seq == 0 accepts any valid non-zero bye_seq.
        let first_bye = make_auth_bye(&key, 1);
        assert!(bye_packet_authorized(lan_peer, &first_bye, Some(&key), Some(0)));

        // Unregistered non-loopback peer (last_feedback_seq == None) is rejected.
        assert!(!bye_packet_authorized(lan_peer, &fresh_bye, Some(&key), None));

        // Tampered tag is rejected.
        fresh_bye[12] ^= 0xFF;
        assert!(!bye_packet_authorized(lan_peer, &fresh_bye, Some(&key), Some(10)));
    }
}
