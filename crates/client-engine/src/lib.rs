use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering,
};
#[cfg(not(target_os = "android"))]
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audioshare_host_engine::{configure_realtime_udp_socket, RealtimeThreadGuard};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::dsp::{
    soft_limit_post_resample, unpack_vu_lr, vu_peak_lr_packed, AudioSnapshotRing,
    BurstDecouplerRing, ClockDriftResampler, TruePeakLimiter,
};
use audioshare_protocol::latency::ClientLatencySnapshot;
#[cfg(not(target_os = "android"))]
use audioshare_protocol::latency::DESKTOP_OUTPUT_BUFFER_MS;
use audioshare_protocol::lpc_lossless::{
    decode_fec_subframe_to_f32, decode_lossless_pcm24_to_f32, decode_lossless_subframe,
    decode_lpc_red_to_f32, decode_vbr_subframe_to_f32, ADPCM_FEC_BYTES, TAG_LPC_RED, TAG_VBR_BFP,
};
use audioshare_protocol::opus_codec::{
    OpusStreamDecoder, MAX_OPUS_NATIVE_FRAME_BYTES, MAX_OPUS_SUBFRAME_BYTES,
    OPUS_FRAME_10MS_STEREO_SAMPLES, OPUS_LOOKAHEAD_MS, TAG_OPUS_RED, TAG_OPUS_RLD,
};
use audioshare_protocol::sequencer::{
    ZeroJitterSequencer, RING_SLOTS, STATUS_EMPTY, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
};
pub use audioshare_protocol::StreamPreset;
use audioshare_protocol::wire::{
    is_legacy_v2_packet, negotiate_capabilities, CapabilityPacket, ClientFeedbackPacket, CodecMode,
    HostStatePacket, ParsedPacket, WireError, CAPABILITY_LEN, CONTROL_FEEDBACK_LEN,
    CONTROL_FEEDBACK_MAGIC, CONTROL_MAGIC_CAPABILITY, HOST_STATE_LEN, HOST_STATE_MAGIC,
    LOCAL_SUPPORTED_CAPS,
};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};

#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

const CONTROL_MAGIC_HELLO: &[u8; 8] = b"ASULTRA1";
const CONTROL_MAGIC_BYE: &[u8; 8] = b"ASULBYE1";

#[inline]
pub(crate) fn send_capability_probe(
    socket: &UdpSocket,
    dst: SocketAddr,
    active_key: Option<&SessionKey>,
) {
    let probe = CapabilityPacket::new(false, false, LOCAL_SUPPORTED_CAPS);
    let mut raw = [0u8; CAPABILITY_LEN];
    probe.encode_signed(active_key, &mut raw);
    let _ = socket.send_to(&raw, dst);
}

#[inline]
pub(crate) fn apply_capability_ack(
    buf: &[u8],
    active_key: Option<&SessionKey>,
    telemetry: &ClientTelemetry,
) -> Option<u32> {
    let Some(pkt) = CapabilityPacket::decode_verified(buf, active_key) else {
        telemetry.auth_failures.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if !pkt.is_host || !pkt.is_ack {
        telemetry.auth_failures.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    Some(negotiate_capabilities(LOCAL_SUPPORTED_CAPS, pkt.cap_bits))
}


mod adb_bridge;
mod clock_sync;
mod codec_dsp;
mod rebind;
mod telemetry;

/// Direct Zero-Dependency Android NDK `libaaudio.so` Hardware MMAP Binding
#[cfg(target_os = "android")]
pub mod android_aaudio;

#[cfg(test)]
mod tests;

use adb_bridge::*;
use clock_sync::*;
use codec_dsp::*;
use rebind::*;
use telemetry::*;

pub use clock_sync::LateDropCushionTracker;
pub use codec_dsp::vu_peak_percent;
pub use telemetry::{
    ClientConfig, ClientStartupOptions, ClientTelemetry, PacketTraceEntry, PacketTraceRing,
    QuantumWorkTracker, PACKET_TRACE_CAPACITY,
};

/// Production RX state-machine primitives exposed behind `--features sim-internals`
/// so deterministic integration tests and debug tools in `audioshare-sim-tests`
/// exercise the exact production logic with zero duplication.
#[cfg(feature = "sim-internals")]
pub mod sim_internals {
    pub use audioshare_protocol::opus_codec::OpusStreamDecoder;
    pub use audioshare_protocol::wire::CodecMode;

    pub use super::clock_sync::{
        clock_loop_observation, decay_adaptive_cushion_for_link,
        decay_adaptive_cushion_synced, decay_expired_scan_shield,
        disarm_non_bt_scan_shield_on_clean_windows, effective_link_ceiling,
        effective_wifi_ceiling, fifo_target_subframes, gaming_base_target_subframes,
        hal_burst_margin_for_link, hal_burst_margin_for_mode, in_flight_wait_for_cushion,
        in_flight_wait_subframes, is_contiguous_clump_continuation, is_link_jittering,
        late_drop_cushion_lift_subframes, max_backlog_over_target_subframes,
        medium_blackout_relock_cushion, needs_stream_resync, plc_emergency_watermark_samples,
        resync_ahead_subframes, resync_behind_subframes, should_advance_client_playhead,
        should_arm_medium_blackout_relock, should_hold_missing_slot,
        should_jump_live_edge_blackout, should_pause_clock_loop, should_relock_medium_blackout,
        spike_cushion_subframes, spike_cushion_subframes_with_hal, spike_hold_duration,
        trim_clean_recovery_backlog_with_hal, trim_post_stall_backlog_with_hal,
        update_pkt_subframe_count, update_scan_shield, ClockAnchorSample, ClockLoopPauseTracker,
        ClockSetpointAnchor, LateDropCushionTracker, LossWindow, OwdTracker,
        ADAPTIVE_DECAY_MAX_FEC_PERMILLE, MEDIUM_BLACKOUT_MIN_RX_SILENCE,
        MEDIUM_BLACKOUT_RELOCK_COOLDOWN, MEDIUM_BLACKOUT_RELOCK_EMPTY_TICKS,
        MEDIUM_BLACKOUT_RELOCK_WINDOW, MIN_BACKLOG_OVER_TARGET_SUBFRAMES,
        PLC_EMERGENCY_WATERMARK_SUBFRAMES, SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS,
        SCAN_SHIELD_DECAY_STEP_SUBFRAMES, SCAN_SHIELD_HOLD, SCAN_SHIELD_MAX_SUBFRAMES,
        SCAN_SHIELD_TRIGGER_EMPTY_TICKS, STREAM_RESYNC_AHEAD_SUBFRAMES,
        STREAM_RESYNC_BEHIND_SUBFRAMES,
    };
    pub use super::codec_dsp::{
        clear_skipped_playhead_slots, decode_compressed_payload, decode_raw_pcm16_payload,
        detect_playhead_codec_switch, heal_packet_fec_with_modes, opus_post_plc_rail_blowup,
        primary_is_opus, reset_on_plc_burst_resync, OpusPacketSlot as OpusRingSlot,
    };
    pub use super::rebind::{
        adaptive_hold_duration, bt_coex_floor_for_link, configured_wifi_floor, is_usb_link, wifi_floor_for_packet,
        wifi_jitter_p95_floor, USB_ADAPTIVE_MAX_SUBFRAMES, USB_ADAPTIVE_MIN_SUBFRAMES,
    };
    pub use super::telemetry::ClientTelemetry;
}

/// Convert an AAudio timestamp snapshot into the milliseconds still queued
/// ahead of the DAC. `AAudioStream_getTimestamp` reports the frame position at
/// the last HAL interrupt, not at "now"; the position must be extrapolated by
/// the elapsed monotonic time before subtracting it from frames written.
/// `sample_rate_hz` is the rate the stream actually opened, which is not
/// necessarily the 48 kHz network rate on a 44.1 kHz Bluetooth route.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn pending_hardware_delay_ms(
    frame_position: i64,
    timestamp_ns: i64,
    now_ns: i64,
    frames_written: i64,
    sample_rate_hz: u32,
) -> Option<u16> {
    if frame_position < 0 || timestamp_ns <= 0 {
        return None;
    }
    let rate = sample_rate_hz.max(8_000) as i64;
    let elapsed_ns = (now_ns - timestamp_ns).clamp(0, 500_000_000);
    let presented_now =
        frame_position.saturating_add(elapsed_ns.saturating_mul(rate) / 1_000_000_000);
    let pending_frames = frames_written.saturating_sub(presented_now).max(0);
    let delay_ms = ((pending_frames * 1000) / rate).clamp(0, 450) as u16;
    Some(delay_ms)
}

/// Numeric value of Android NDK `AAUDIO_PERFORMANCE_MODE_NONE` (normal mixer).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const AAUDIO_PERFORMANCE_MODE_NONE_ID: i32 = 10;

/// Returns `true` when the opened AAudio stream is effectively running on the
/// normal AudioFlinger mixer — either because `PERFORMANCE_MODE_NONE` was
/// explicitly requested (Dolby / system EQ) or because the HAL silently
/// downgraded a low-latency request to `AAUDIO_PERFORMANCE_MODE_NONE`.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_is_effective_normal_mixer(
    normal_mixer_request: bool,
    granted_performance_mode: i32,
) -> bool {
    normal_mixer_request || granted_performance_mode == AAUDIO_PERFORMANCE_MODE_NONE_ID
}

/// Returns `true` when AAudio should start double-buffered (`2 * burst`) rather
/// than using the single-burst raw low-latency floor:
///
/// - Always `true` when `normal_mixer_request` is enabled (Dolby / normal mixer).
/// - `true` for raw Bluetooth routes (`bt_active && !normal_mixer_request`) when
///   AAudio opened a non-MMAP stream (`mmap_used == Some(false)` on API 36+, or
///   non-exclusive sharing mode on earlier Android APIs): shared AudioFlinger
///   A2DP threads consume whole 10-20 ms bursts and starve when single-buffered,
///   whereas `2 * burst` (`1764/2048` at 44.1 kHz) gives AudioFlinger scheduling
///   headroom while keeping Exclusive MMAP (`is_mmap == true`) and non-BT paths
///   untouched.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_should_double_buffer(
    normal_mixer_request: bool,
    bt_active: bool,
    mmap_used: Option<bool>,
    granted_exclusive: bool,
) -> bool {
    if normal_mixer_request {
        return true;
    }
    if !bt_active {
        return false;
    }
    match mmap_used {
        Some(is_mmap) => !is_mmap,
        None => !granted_exclusive,
    }
}

/// AAudio buffer size for a granted profile. The raw low-latency path uses the
/// burst policy below; the normal mixer (`PERFORMANCE_MODE_NONE`) and non-MMAP
/// Bluetooth routes get exactly two bursts so AudioFlinger DMA never runs
/// single-buffered.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_buffer_frames_for_profile(burst: i32, capacity: i32, normal_mixer: bool) -> Option<i32> {
    if burst <= 0 {
        return None;
    }
    if normal_mixer {
        // AAudio grants PERFORMANCE_MODE_NONE on the Dolby/shared-mixer path,
        // where the normal mixer's HAL burst is already 20-40 ms. One burst is
        // not enough for DMA, so give it exactly two bursts; the granted
        // capacity still caps the result. The raw low-latency path keeps the
        // verified burst/capacity policy below unchanged.
        Some((burst * 2).min(capacity.max(burst)))
    } else {
        aaudio_buffer_frames_for_raw_burst(burst, capacity)
    }
}

#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_buffer_frames_for_burst(burst: i32, capacity: i32) -> Option<i32> {
    aaudio_buffer_frames_for_profile(burst, capacity, false)
}

/// Raw low-latency sizing policy, kept as the `normal_mixer = false` branch of
/// [`aaudio_buffer_frames_for_profile`]. A2DP/Bluetooth bursts are commonly
/// 480-960 frames (10-20 ms), so the old unconditional `burst * 3` turned them
/// into 30-60 ms of output latency. Use one burst for large bursts and start
/// small bursts at hardware double-buffering (2x, minimum 192 frames);
/// `tune_buffer_on_xrun()` steps up by one burst on the first XRun.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_buffer_frames_for_raw_burst(burst: i32, capacity: i32) -> Option<i32> {
    if burst <= 0 {
        None
    } else if burst >= 480 {
        Some(burst.min(capacity.max(burst)))
    } else if burst >= 240 {
        // Double-buffer speaker/USB bursts so HAL DMA never runs
        // single-buffered (XRuns on 240/256-frame Android devices).
        Some((burst * 2).min(capacity.max(burst)))
    } else {
        // Start Exclusive/Low-Latency streams at hardware double-buffering (2x
        // burst) instead of the old fixed 3x/256: on a 48 kHz phone a 96-frame
        // burst becomes 192 frames (4.0 ms) and a 192-frame burst becomes 384
        // frames (8.0 ms), instead of 288/576 frames. `tune_buffer_on_xrun()`
        // grows by +1 burst up to 4x/effective capacity if the HAL ever reports
        // an XRun, so the lower starting point stays safe.
        Some((burst * 2).max(192).min(capacity.max(burst)))
    }
}

/// AAudio ring capacity. The Dolby/system-effects path opens with
/// `AAUDIO_PERFORMANCE_MODE_NONE`, where AudioFlinger's normal mixer uses
/// 960-1920-frame bursts. A 960-frame capacity leaves no double-buffering
/// headroom for the larger burst; 1920 frames covers one full 40 ms burst.
/// The raw low-latency path keeps the 960-frame ring that fits 3x speaker
/// bursts and one full Bluetooth burst.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_capacity_frames(normal_mixer: bool) -> i32 {
    if normal_mixer {
        1920
    } else {
        // 2048 frames gives BT A2DP / 96 kHz USB DACs headroom for LatencyTuner
        // growth on XRuns without the old 960-frame ceiling pinning them at 1x.
        2048
    }
}

/// Pure decision core of the AAudio XRun-driven `LatencyTuner`.
///
/// Returns `(prev, target)` when a grown XRun count should step the buffer up
/// by one burst, bounded by `max_auto_buf_frames`. `last_xrun_count` is always
/// advanced to the latest observation (even when no growth is granted) so a
/// single HAL counter jump cannot keep re-arming the tuner. Kept dependency-free
/// so the growth policy is unit-testable off-device; the Android-only
/// `android_aaudio::AAudioOutputGuard::tune_buffer_on_xrun` applies the returned
/// target through AAudio.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_latency_tuner_growth(
    xruns: u32,
    last_xrun_count: &mut u32,
    normal_mixer: bool,
    burst_frames: i32,
    current_buf_frames: i32,
    max_auto_buf_frames: i32,
) -> Option<(i32, i32)> {
    let grew = xruns > *last_xrun_count;
    *last_xrun_count = xruns;
    if !grew || normal_mixer || burst_frames <= 0 {
        return None;
    }
    if current_buf_frames >= max_auto_buf_frames {
        return None;
    }
    let target = (current_buf_frames + burst_frames).min(max_auto_buf_frames);
    if target > current_buf_frames {
        Some((current_buf_frames, target))
    } else {
        None
    }
}

/// Minimum XRun-free cooldown before `AAudioOutputGuard::tune_buffer_on_xrun`
/// steps a previously grown low-latency buffer back down by one burst.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const AAUDIO_SHRINK_COOLDOWN: Duration = Duration::from_secs(20);

/// Pure decision core for conservative AAudio `LatencyTuner` shrink-back.
///
/// When a low-latency stream (`!normal_mixer`) previously grew above
/// `initial_buf_frames` due to transient XRuns and has stayed XRun-free
/// (`xruns == last_xrun_count`) for at least 20 seconds, step the buffer down
/// by one burst, never below `initial_buf_frames`.
#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn aaudio_shrink_target_frames(
    xruns: u32,
    last_xrun_count: u32,
    normal_mixer: bool,
    burst_frames: i32,
    current_buf_frames: i32,
    initial_buf_frames: i32,
    elapsed_since_last_xrun: Duration,
) -> Option<(i32, i32)> {
    if xruns != last_xrun_count
        || normal_mixer
        || burst_frames <= 0
        || current_buf_frames <= initial_buf_frames
        || elapsed_since_last_xrun < AAUDIO_SHRINK_COOLDOWN
    {
        return None;
    }
    let target = (current_buf_frames - burst_frames).max(initial_buf_frames);
    if target < current_buf_frames {
        Some((current_buf_frames, target))
    } else {
        None
    }
}

#[inline]
///   to shared mode, and respects the 300 ms debounce window.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn should_reopen_aaudio_soft(
    want_dolby: bool,
    bt_active: bool,
    route_change: bool,
    reclaim_requested: bool,
    is_exclusive: bool,
    recent_open: bool,
) -> (bool, bool) {
    // Leaving BT for speaker/wired needs no route-only reopen if a prior HAL
    // disconnect already reopened the stream in Exclusive MMAP.
    let bt_route_reopen =
        route_change && !want_dolby && !recent_open && (bt_active || !is_exclusive);
    let exclusive_reclaim =
        reclaim_requested && !want_dolby && !bt_active && !is_exclusive && !recent_open;
    (bt_route_reopen, exclusive_reclaim)
}


#[cfg(not(target_os = "android"))]
type DesktopStreamHandle = (
    cpal::Stream,
    u32,
    Arc<AtomicBool>,
    Arc<AtomicUsize>,
    Arc<AtomicU32>,
);

/// Wait up to `timeout` for `socket` to become readable without busy-spinning.
/// Uses `poll` on Linux/Android/macOS/Unix and Winsock `select` on Windows.
#[inline]
fn wait_udp_readable(socket: &UdpSocket, timeout: Duration) {
    if timeout.is_zero() {
        return;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let _ = unsafe { libc::poll(&mut pfd, 1, ms) };
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        use std::os::fd::AsRawFd;
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        extern "C" {
            fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
        }
        const POLLIN: i16 = 0x0001;
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = PollFd {
            fd: socket.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let _ = unsafe { poll(&mut pfd, 1, ms) };
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::io::AsRawSocket;
        #[repr(C)]
        struct FdSet {
            fd_count: u32,
            fd_array: [usize; 64],
        }
        #[repr(C)]
        struct Timeval {
            tv_sec: i32,
            tv_usec: i32,
        }
        #[link(name = "ws2_32")]
        extern "system" {
            fn select(
                nfds: i32,
                readfds: *mut FdSet,
                writefds: *mut core::ffi::c_void,
                exceptfds: *mut core::ffi::c_void,
                timeout: *const Timeval,
            ) -> i32;
        }
        let mut readfds = FdSet {
            fd_count: 1,
            fd_array: [0; 64],
        };
        readfds.fd_array[0] = socket.as_raw_socket() as usize;
        let tv = Timeval {
            tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
            tv_usec: timeout.subsec_micros() as i32,
        };
        let _ = unsafe {
            select(
                0,
                &mut readfds,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                &tv,
            )
        };
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = socket;
        std::thread::sleep(timeout);
    }
}

pub struct ClientEngine {
    running: Arc<AtomicBool>,
    pub telemetry: Arc<ClientTelemetry>,
    /// Kept only for the rare key swap. The real-time loop caches the key and
    /// reloads it lazily when `key_version` changes, so no mutex is taken on
    /// the per-packet hot path.
    session_key: Arc<Mutex<Option<SessionKey>>>,
    /// Bumped on every key swap so the RX loop knows to refresh its cache.
    key_version: Arc<AtomicU64>,
    active_server_addr: Arc<Mutex<SocketAddr>>,
    pending_rebind_target: Arc<Mutex<Option<SocketAddr>>>,
    packet_trace: Arc<Mutex<PacketTraceRing>>,
    audio_snapshot: Arc<Mutex<AudioSnapshotRing>>,
    adb_bridge: Option<AdbTcpClientBridge>,
    rx_handle: Option<std::thread::JoinHandle<()>>,
}

impl ClientEngine {
    pub fn connect(config: ClientConfig) -> Result<Self, String> {
        Self::connect_with_pin(config, None)
    }

    pub fn connect_with_pin(config: ClientConfig, pin: Option<&str>) -> Result<Self, String> {
        Self::connect_with_pin_and_bt_delay(config, pin, 0)
    }

    pub fn connect_with_pin_and_bt_delay(
        config: ClientConfig,
        pin: Option<&str>,
        initial_bt_delay_ms: u16,
    ) -> Result<Self, String> {
        Self::connect_with_options(
            config,
            pin,
            initial_bt_delay_ms,
            ClientStartupOptions::default(),
        )
    }

    pub fn connect_with_options(
        config: ClientConfig,
        pin: Option<&str>,
        initial_bt_delay_ms: u16,
        options: ClientStartupOptions,
    ) -> Result<Self, String> {
        let running = Arc::new(AtomicBool::new(true));
        // Mirror the RX loop's initial cushion so the debug view has sensible
        // values before the first packet arrives.
        let usb_link = is_usb_link(config.target_buffer_subframes);
        let configured_floor = configured_wifi_floor(config.target_buffer_subframes);
        let initial_floor_subframes =
            bt_coex_floor_for_link(configured_floor, !usb_link && initial_bt_delay_ms > 0);
        let initial_target_subframes = (initial_floor_subframes.ceil() as u32).clamp(4, 12);
        let telemetry = Arc::new(ClientTelemetry {
            packets_received: AtomicU64::new(0),
            primary_frames_played: AtomicU64::new(0),
            fec_healed_frames: AtomicU64::new(0),
            plc_extrapolated_frames: AtomicU64::new(0),
            auth_failures: AtomicU64::new(0),
            clock_drift_ppm: AtomicI32::new(0),
            rt_thread_tid: AtomicI32::new(0),
            preamp_gain_db_tenths: AtomicI32::new(if config.preamp_gain_db.is_finite() {
                (config.preamp_gain_db.clamp(-60.0, 24.0) * 10.0).round() as i32
            } else {
                0
            }),
            eq_bass_db_tenths: AtomicI32::new(options.eq_bass_db_tenths),
            eq_presence_db_tenths: AtomicI32::new(options.eq_presence_db_tenths),
            eq_treble_db_tenths: AtomicI32::new(options.eq_treble_db_tenths),
            channel_role: AtomicU8::new(options.channel_role),
            enable_binaural_crossfeed: AtomicBool::new(options.enable_binaural_crossfeed),
            enable_night_mode: AtomicBool::new(options.enable_night_mode),
            gaming_mode_hard_lock: AtomicBool::new(
                options.gaming_mode_hard_lock || options.latency_preset.enables_gaming_lock(),
            ),
            latency_preset: AtomicU8::new(options.latency_preset.as_u8()),
            host_synced_state_packed: AtomicU64::new(0),
            force_rebind_seq: AtomicU32::new(0),
            enable_dolby_effects: AtomicBool::new(config.dolby_effects),
            reclaim_exclusive_mmap: AtomicBool::new(false),
            downstream_bt_delay_ms: AtomicU16::new(initial_bt_delay_ms),
            downstream_hw_delay_ms: AtomicU16::new(0),
            pending_media_command: AtomicU8::new(options.initial_quality_cmd),
            pending_codec_backend_command: AtomicU8::new(options.default_codec_backend_command),
            pending_bitrate_command: AtomicU8::new(options.initial_bitrate_cmd),
            pending_gaming_lock_command: AtomicU8::new(
                if options.latency_preset != StreamPreset::Balanced {
                    let custom_quality = options.initial_quality_cmd != 0
                        && options.initial_quality_cmd
                            != preset_default_quality_cmd(options.latency_preset);
                    if custom_quality {
                        if options.gaming_mode_hard_lock
                            || options.latency_preset.enables_gaming_lock()
                        {
                            41
                        } else {
                            40
                        }
                    } else {
                        options.latency_preset.to_requested_mode()
                    }
                } else {
                    0
                },
            ),
            host_volume: AtomicU8::new(100),
            max_group_delay_ms: AtomicU16::new(0),
            seconds_since_last_packet: AtomicU16::new(0),
            server_dtx_silent: AtomicBool::new(false),
            network_jitter_us: AtomicU32::new(2500),
            adaptive_buffer_us: AtomicU32::new((initial_floor_subframes * 2500.0) as u32),
            target_buffer_us: AtomicU32::new(initial_target_subframes * 2500),
            buffered_audio_us: AtomicU32::new(0),
            group_sync_extra_us: AtomicU32::new(0),
            packet_interval_us: AtomicU32::new(2500),
            codec_mode: AtomicU8::new(CodecMode::StudioLosslessLpc as u8),
            prebuffer_ready: AtomicBool::new(false),
            client_vu_peak_pct: AtomicU8::new(0),
            client_vu_peak_lr_packed: AtomicU16::new(0),
            late_subframes_dropped: AtomicU64::new(0),
            stream_resyncs: AtomicU64::new(0),
            backlog_trims: AtomicU64::new(0),
            plc_live_frames: AtomicU64::new(0),
            plc_gap_frames: AtomicU64::new(0),
            max_consecutive_plc: AtomicU16::new(0),
            aaudio_xrun_count: AtomicU32::new(0),
            legacy_v2_packets: AtomicU64::new(0),
            protocol_mismatch: AtomicBool::new(false),
            ping_chime_trigger: AtomicBool::new(false),
            channel_check_trigger: AtomicU32::new(0),
            scan_shield_active: AtomicBool::new(false),
            scan_shield_us: AtomicU32::new(0),
            work_duration_p95_us: AtomicU64::new(0),
            packet_trace_enabled: AtomicBool::new(true),
        });

        let clean_pin = pin.map(str::trim).filter(|s| !s.is_empty());
        let session_key = Arc::new(Mutex::new(clean_pin.map(SessionKey::from_pin)));
        let key_version = Arc::new(AtomicU64::new(0));

        // Ephemeral source port avoids hijacking HostEngine on Windows
        // (SO_REUSEADDR let the client bind 65530 while the host was already
        // bound there) and EADDRINUSE on Linux. Both PC and Party hosts unicast
        // replies to our real source port, so the fixed bind is unnecessary.
        // Match the address family of `config.server_addr` so IPv6 hosts work.
        let bind_addr: SocketAddr = if config.server_addr.is_ipv6() {
            SocketAddr::from(([0u16; 8], 0))
        } else {
            SocketAddr::from(([0u8; 4], 0))
        };
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("Failed to bind client UDP socket: {}", e))?;
        configure_realtime_udp_socket(&socket)
            .map_err(|e| format!("Failed to configure real-time client socket: {}", e))?;
        let _ = socket.set_read_timeout(Some(Duration::from_millis(5)));

        // ADB USB mode: adb reverse forwards a loopback TCP stream, not UDP.
        // Bridge it to our UDP socket when the server is loopback and a TCP
        // listener is present; otherwise keep the normal UDP path unchanged.
        let client_port = socket.local_addr().map(|a| a.port()).unwrap_or(0);
        let adb_bridge = if client_port != 0 {
            AdbTcpClientBridge::try_connect(config.server_addr, client_port)
        } else {
            None
        };
        let mut effective_config = config;
        if let Some(ref bridge) = adb_bridge {
            effective_config.server_addr = bridge.local_udp_addr;
        }

        // Only send the bare unauthenticated HELLO when no PIN is active. With
        // a PIN, the RX loop immediately sends a signed ASULCTR3 feedback
        // packet on its first pass (last_gaming_lock_state = None), so a bare
        // HELLO would be rejected by the host and bump `rejected_handshakes`
        // on every legitimate encrypted connection.
        {
            let initial_key_guard = session_key.lock().unwrap_or_else(|e| e.into_inner());
            if initial_key_guard.is_none() {
                let _ = socket.send_to(CONTROL_MAGIC_HELLO, effective_config.server_addr);
            }
            send_capability_probe(
                &socket,
                effective_config.server_addr,
                initial_key_guard.as_ref(),
            );
        }

        let burst_fifo = Arc::new(BurstDecouplerRing::new());
        let running_clone = Arc::clone(&running);
        let telemetry_clone = Arc::clone(&telemetry);
        let key_clone = Arc::clone(&session_key);
        let key_version_clone = Arc::clone(&key_version);
        let packet_trace = Arc::new(Mutex::new(PacketTraceRing::new()));
        let packet_trace_clone = Arc::clone(&packet_trace);
        let audio_snapshot = Arc::new(Mutex::new(AudioSnapshotRing::new()));
        let audio_snapshot_clone = Arc::clone(&audio_snapshot);

        let active_server_addr = Arc::new(Mutex::new(effective_config.server_addr));
        let active_server_addr_clone = Arc::clone(&active_server_addr);
        let pending_rebind_target = Arc::new(Mutex::new(None));
        let pending_rebind_target_clone = Arc::clone(&pending_rebind_target);

        let rx_handle = std::thread::Builder::new()
            .name("as-ultra-client-rx".into())
            .spawn(move || {
                let _rt_guard = RealtimeThreadGuard::enter();
                #[cfg(any(target_os = "linux", target_os = "android"))]
                unsafe {
                    telemetry_clone
                        .rt_thread_tid
                        .store(libc::gettid(), Ordering::Relaxed);
                }

                #[cfg(not(target_os = "android"))]
                let mut _audio_stream: Option<DesktopStreamHandle> = None;

                #[cfg(target_os = "android")]
                let mut _android_aaudio: Option<android_aaudio::AAudioOutputGuard> = None;

                Self::realtime_rx_and_dsp_loop(
                    socket,
                    effective_config,
                    effective_config.server_addr,
                    options,
                    burst_fifo,
                    #[cfg(not(target_os = "android"))]
                    &mut _audio_stream,
                    #[cfg(target_os = "android")]
                    &mut _android_aaudio,
                    running_clone,
                    telemetry_clone,
                    key_clone,
                    key_version_clone,
                    packet_trace_clone,
                    audio_snapshot_clone,
                    active_server_addr_clone,
                    pending_rebind_target_clone,
                );
            })
            .map_err(|e| format!("Failed to spawn client RX thread: {}", e))?;

        // One-shot connect edge log. Never include the PIN itself; only
        // whether one was configured, so a shared report cannot leak it.
        audioshare_protocol::diagnostics::info(
            "client-connect",
            format!(
                "connected to {} (pin={}, target_buffer_subframes={}, dolby={})",
                effective_config.server_addr,
                if clean_pin.is_some() { "set" } else { "none" },
                config.target_buffer_subframes,
                config.dolby_effects,
            ),
        );

        Ok(Self {
            running,
            telemetry,
            session_key,
            key_version,
            active_server_addr,
            pending_rebind_target,
            packet_trace,
            audio_snapshot,
            adb_bridge,
            rx_handle: Some(rx_handle),
        })
    }

    /// Measured p95 active audio-refill quantum work duration in microseconds
    /// (`0` when idle or in DTX silence).
    #[inline]
    pub fn work_duration_p95_us(&self) -> u64 {
        self.telemetry.work_duration_p95_us()
    }

    pub fn set_encryption_pin(&self, pin: Option<&str>) {
        let clean = pin.map(str::trim).filter(|s| !s.is_empty());
        self.set_session_key(clean.map(SessionKey::from_pin));
    }

    /// Swap the AEAD key used for feedback and audio without a lock on the
    /// real-time path. A pre-derived key (e.g. from a QR token) is passed here
    /// so both engines converge on the exact same 32-byte key + salt.
    pub fn set_session_key(&self, key: Option<SessionKey>) {
        let mut guard = self
            .session_key
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut old) = *guard {
            old.zeroize();
        }
        *guard = key;
        drop(guard);
        self.key_version.fetch_add(1, Ordering::Release);
        self.telemetry.auth_failures.store(0, Ordering::Relaxed);
    }

    /// Enable or disable live packet-arrival tracing into the rolling CSV ring
    /// buffer. Enabled by default (batched every 32 packets on the RX thread).
    #[inline]
    pub fn set_packet_trace_enabled(&self, enabled: bool) {
        self.telemetry
            .packet_trace_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Returns whether live packet-arrival tracing is currently enabled.
    #[inline]
    pub fn packet_trace_enabled(&self) -> bool {
        self.telemetry.packet_trace_enabled.load(Ordering::Relaxed)
    }

    /// Export the rolling packet-arrival trace ring in `sim_probe --trace-in`
    /// CSV format (`seq,send_ms,arrival_ms,lost,subframes,codec_mode`).
    pub fn export_trace_csv(&self) -> String {
        self.packet_trace
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .export_csv()
    }

    /// Export the rolling 30-second stereo PCM16 audio snapshot as a complete
    /// RIFF/WAVE file (`48 kHz`, 16-bit stereo).
    pub fn export_snapshot_wav(&self) -> Vec<u8> {
        let mut wav = Vec::new();
        self.audio_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .export_wav(&mut wav);
        wav
    }

    /// Clone a shared handle to the rolling 30-second audio snapshot ring so
    /// callers (e.g. desktop UI) can move WAV serialization off the UI thread.
    pub fn snapshot_ring_handle(&self) -> Arc<Mutex<AudioSnapshotRing>> {
        Arc::clone(&self.audio_snapshot)
    }

    /// Apply a high-level [`StreamPreset`] atomically and queue its wire
    /// command to the host.
    pub fn set_stream_preset(&self, preset: StreamPreset) {
        self.telemetry.set_stream_preset(preset);
    }

    /// Trigger an immediate (<50 ms) UDP socket rebind (e.g. on Wi-Fi roam/wake).
    pub fn request_socket_rebind(&self) {
        self.telemetry.request_socket_rebind();
    }

    /// Plan a Wi-Fi LAN -> USB-C fast-rebind handoff target.
    ///
    /// Validates ADB reverse loopback (`127.0.0.1` / `::1`) and RFC1918 / IPv6
    /// ULA USB tethering gateway addresses, prevents redundant rebinds when
    /// already streaming over loopback or the same `/24` USB tethering subnet,
    /// and rejects unspecified, multicast, broadcast, link-local, or public IPs.
    pub fn plan_usb_handoff_target(
        current_host: IpAddr,
        usb_candidate: IpAddr,
    ) -> Option<IpAddr> {
        if current_host.is_unspecified() || current_host.is_multicast() {
            return None;
        }
        if !Self::is_valid_usb_handoff_ip(usb_candidate) {
            return None;
        }
        if current_host == usb_candidate || current_host.is_loopback() {
            return None;
        }
        if let (IpAddr::V4(cur), IpAddr::V4(cand)) = (current_host, usb_candidate) {
            if cur.is_private()
                && cand.is_private()
                && cur.octets()[..3] == cand.octets()[..3]
            {
                return None;
            }
        }
        Some(usb_candidate)
    }

    fn is_valid_usb_handoff_ip(ip: IpAddr) -> bool {
        if ip.is_unspecified() || ip.is_multicast() {
            return false;
        }
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_broadcast() || v4.is_link_local() {
                    return false;
                }
                v4.is_loopback() || v4.is_private()
            }
            IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
        }
    }

    /// Stage a validated direct-UDP USB-C tethering fast-rebind target and
    /// trigger an immediate UDP socket rebind on the RX loop without touching
    /// any lock on the packet hot path. Returns `None` if `usb_candidate` is
    /// invalid, port `0`, a loopback address (`127.0.0.1` / `::1`, which
    /// requires full `AdbUdpBridge` TCP-to-UDP reconnect rather than direct
    /// UDP socket rebind), or redundant with the current host endpoint.
    pub fn set_rebind_target(&self, usb_candidate: SocketAddr) -> Option<SocketAddr> {
        if usb_candidate.port() == 0 || usb_candidate.ip().is_loopback() {
            return None;
        }
        let current = *self
            .active_server_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let planned_ip = Self::plan_usb_handoff_target(current.ip(), usb_candidate.ip())?;
        let planned = SocketAddr::new(planned_ip, usb_candidate.port());
        *self
            .pending_rebind_target
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(planned);
        self.telemetry.request_socket_rebind();
        Some(planned)
    }

    /// Returns the currently active host endpoint observed by this client.
    pub fn active_server_addr(&self) -> SocketAddr {
        *self
            .active_server_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Trigger a 180 ms 1 kHz Hann-enveloped acoustic role-identification ping
    /// chime mixed cleanly into output according to the active [`ChannelRole`].
    pub fn trigger_ping_chime(&self) {
        self.telemetry
            .ping_chime_trigger
            .store(true, Ordering::Release);
    }

    /// Trigger a per-role raised-cosine room-calibration channel-check cadence
    /// mixed cleanly into output according to the active [`ChannelRole`].
    pub fn trigger_channel_check(&self) {
        self.telemetry
            .channel_check_trigger
            .fetch_add(1, Ordering::Release);
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        self.adb_bridge = None;
        if let Some(h) = self.rx_handle.take() {
            let _ = h.join();
        }
        self.telemetry
            .scan_shield_active
            .store(false, Ordering::Relaxed);
        self.telemetry.scan_shield_us.store(0, Ordering::Relaxed);
        if let Some(ref mut k) = *self.session_key.lock().unwrap_or_else(|e| e.into_inner()) {
            k.zeroize();
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn pull_stereo_to_channels(
        fifo: &BurstDecouplerRing,
        channels: usize,
        frames: usize,
        stereo_scratch: &mut [f32; 2048],
        dither_rng: &mut u32,
        mut write_sample: impl FnMut(usize, f32),
    ) -> bool {
        let ch = channels.max(1);
        let max_chunk_frames = stereo_scratch.len() / 2;
        let mut frame_offset = 0usize;
        let mut all_ok = true;
        while frame_offset < frames {
            let chunk_frames = (frames - frame_offset).min(max_chunk_frames);
            let chunk_samples = chunk_frames * 2;
            let chunk = &mut stereo_scratch[..chunk_samples];
            if !fifo.pop_exact_or_dither(chunk, dither_rng) {
                all_ok = false;
            }
            match ch {
                1 => {
                    for (idx, pair) in (frame_offset..).zip(chunk.as_chunks::<2>().0.iter()) {
                        write_sample(idx, (pair[0] + pair[1]) * 0.5);
                    }
                }
                2 => {
                    for (idx, &s) in (frame_offset * 2..).zip(chunk.iter()) {
                        write_sample(idx, s);
                    }
                }
                _ => {
                    let mut base = frame_offset * ch;
                    for pair in chunk.as_chunks::<2>().0 {
                        write_sample(base, pair[0]);
                        write_sample(base + 1, pair[1]);
                        for extra in 2..ch {
                            write_sample(base + extra, 0.0);
                        }
                        base += ch;
                    }
                }
            }
            frame_offset += chunk_frames;
        }
        all_ok
    }

    #[cfg(not(target_os = "android"))]
    pub fn fill_i16_output(fifo: &BurstDecouplerRing, out: &mut [i16], dither_rng: &mut u32) {
        let mut scratch = [0.0f32; 2048];
        let samples = (out.len() / 2) * 2;
        for out_chunk in out[..samples].chunks_mut(scratch.len()) {
            let src = &mut scratch[..out_chunk.len()];
            let _ = fifo.pop_exact_or_dither(src, dither_rng);
            for (dst, &s) in out_chunk.iter_mut().zip(src.iter()) {
                *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn spawn_desktop_output_sink(
        burst_fifo: Arc<BurstDecouplerRing>,
    ) -> Result<DesktopStreamHandle, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No audio output device available".to_string())?;
        let default_cfg = device
            .default_output_config()
            .map_err(|e| format!("Output config error: {}", e))?;
        let sample_format = default_cfg.sample_format();
        let dev_rate = default_cfg.sample_rate().0.max(8_000);
        let dev_channels = default_cfg.channels().max(1);
        let stream_error = Arc::new(AtomicBool::new(false));
        // The real observed callback period replaces the hardcoded 480-sample
        // fallback used to size the decoupler watermark. Some devices deliver
        // 1024+ frames per callback; assuming 480 starved the refill loop.
        let observed_frames = Arc::new(AtomicUsize::new(0));
        let ring_underruns = Arc::new(AtomicU32::new(0));

        // Prefer a 5 ms fixed callback buffer to cut desktop output latency.
        // Many ALSA/PulseAudio backends reject an unsupported period size, so
        // fall back to 48 kHz default and then to the device's native rate/channels.
        let low_lat_cfg = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Fixed(240),
        };
        let default_stream_cfg = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Default,
        };
        let native_stream_cfg = cpal::StreamConfig {
            channels: dev_channels,
            sample_rate: cpal::SampleRate(dev_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let build_for_cfg = |cfg: &cpal::StreamConfig| -> Result<(cpal::Stream, u32), cpal::BuildStreamError> {
            let fifo = Arc::clone(&burst_fifo);
            let err_flag = Arc::clone(&stream_error);
            let frames_seen = Arc::clone(&observed_frames);
            let underruns = Arc::clone(&ring_underruns);
            let ch = cfg.channels.max(1) as usize;
            let rate = cfg.sample_rate.0;
            let err_cb = move |_: cpal::StreamError| {
                err_flag.store(true, Ordering::Release);
            };
            #[allow(clippy::too_many_arguments)]
            fn build_typed<T: cpal::SizedSample>(
                device: &cpal::Device,
                cfg: &cpal::StreamConfig,
                fifo: Arc<BurstDecouplerRing>,
                frames_seen: Arc<AtomicUsize>,
                underruns: Arc<AtomicU32>,
                ch: usize,
                err_cb: impl FnMut(cpal::StreamError) + Send + 'static,
                mut convert: impl FnMut(f32, &mut u32) -> T + Send + 'static,
            ) -> Result<cpal::Stream, cpal::BuildStreamError> {
                let mut dither_rng = 0x9E37_79B9u32;
                let mut quant_dither_rng = 0x243F_6A88u32;
                let mut scratch = [0.0f32; 2048];
                device.build_output_stream(
                    cfg,
                    move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
                        let frames = out.len() / ch;
                        frames_seen.store(frames, Ordering::Relaxed);
                        let mut local_quant_rng = quant_dither_rng;
                        let ok = if ch == 2 {
                            let mut all_ok = true;
                            for out_chunk in out[..frames * 2].chunks_mut(scratch.len()) {
                                let src = &mut scratch[..out_chunk.len()];
                                if !fifo.pop_exact_or_dither(src, &mut dither_rng) {
                                    all_ok = false;
                                }
                                for (dst, &s) in out_chunk.iter_mut().zip(src.iter()) {
                                    *dst = convert(s, &mut local_quant_rng);
                                }
                            }
                            all_ok
                        } else {
                            ClientEngine::pull_stereo_to_channels(
                                &fifo, ch, frames, &mut scratch, &mut dither_rng,
                                |idx, s| out[idx] = convert(s, &mut local_quant_rng),
                            )
                        };
                        quant_dither_rng = local_quant_rng;
                        if !ok {
                            underruns.fetch_add(1, Ordering::Relaxed);
                        }
                    },
                    err_cb,
                    None,
                )
            }
            let stream = match sample_format {
                cpal::SampleFormat::I16 => build_typed(
                    &device, cfg, fifo, frames_seen, underruns, ch, err_cb, quantize_f32_to_i16_tpdf,
                )?,
                cpal::SampleFormat::U16 => build_typed(
                    &device, cfg, fifo, frames_seen, underruns, ch, err_cb, quantize_f32_to_u16_tpdf,
                )?,
                cpal::SampleFormat::I32 => build_typed(
                    &device, cfg, fifo, frames_seen, underruns, ch, err_cb,
                    |s, _| (f64::from(s.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32,
                )?,
                cpal::SampleFormat::F64 => build_typed(
                    &device, cfg, fifo, frames_seen, underruns, ch, err_cb,
                    quantize_f32_to_f64_clamped,
                )?,
                _ => {
                    let mut dither_rng = 0x9E37_79B9u32;
                    let mut scratch = [0.0f32; 2048];
                    device.build_output_stream(
                        cfg,
                        move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                            let frames = out.len() / ch;
                            frames_seen.store(frames, Ordering::Relaxed);
                            let ok = if ch == 2 {
                                fifo.pop_exact_or_dither(out, &mut dither_rng)
                            } else {
                                Self::pull_stereo_to_channels(
                                    &fifo, ch, frames, &mut scratch, &mut dither_rng,
                                    |idx, s| out[idx] = s,
                                )
                            };
                            if !ok {
                                underruns.fetch_add(1, Ordering::Relaxed);
                            }
                        },
                        err_cb,
                        None,
                    )?
                }
            };
            Ok((stream, rate))
        };

        // Hoist the frame counter out of `build_for_cfg` so every attempt
        // publishes to the same atomic the RX loop reads.

        let (stream, actual_rate) = build_for_cfg(&low_lat_cfg)
            .or_else(|_| build_for_cfg(&default_stream_cfg))
            .or_else(|_| build_for_cfg(&native_stream_cfg))
            .map_err(|e| format!("Failed to open audio output: {}", e))?;

        stream
            .play()
            .map_err(|e| format!("Failed to start audio output: {}", e))?;
        Ok((stream, actual_rate, stream_error, observed_frames, ring_underruns))
    }

    #[allow(clippy::too_many_arguments)]
    fn realtime_rx_and_dsp_loop(
        mut socket: UdpSocket,
        mut config: ClientConfig,
        mut effective_server_addr: SocketAddr,
        startup_options: ClientStartupOptions,
        burst_fifo: Arc<BurstDecouplerRing>,
        #[cfg(not(target_os = "android"))] desktop_stream: &mut Option<DesktopStreamHandle>,
        #[cfg(target_os = "android")] aaudio_guard: &mut Option<android_aaudio::AAudioOutputGuard>,
        running: Arc<AtomicBool>,
        telemetry: Arc<ClientTelemetry>,
        session_key: Arc<Mutex<Option<SessionKey>>>,
        key_version: Arc<AtomicU64>,
        packet_trace: Arc<Mutex<PacketTraceRing>>,
        audio_snapshot: Arc<Mutex<AudioSnapshotRing>>,
        active_server_addr: Arc<Mutex<SocketAddr>>,
        pending_rebind_target: Arc<Mutex<Option<SocketAddr>>>,
    ) {
        let mut sequencer = ZeroJitterSequencer::new();
        let mut resampler = ClockDriftResampler::new();
        let mut limiter = TruePeakLimiter::new(config.preamp_gain_db);
        let mut last_gain_db_tenths: i32 = i32::MIN;
        let mut studio_eq = audioshare_protocol::sync_and_eq::StudioEqualizer::new();
        let mut role_blender = audioshare_protocol::sync_and_eq::ChannelRoleBlender::new();
        let mut ping_chime = audioshare_protocol::sync_and_eq::PingChimeGenerator::new();
        let mut channel_check = audioshare_protocol::sync_and_eq::ChannelCheckGenerator::new();
        let mut last_channel_check_seq: u32 = telemetry.channel_check_trigger.load(Ordering::Acquire);
        let mut crossfeed = audioshare_protocol::sync_and_eq::BauerCrossfeedFilter::new();
        let mut night_compressor = audioshare_protocol::sync_and_eq::NightModeCompressor::new();
        let group_sync = audioshare_protocol::sync_and_eq::GroupSyncEstimator::new();
        // Hold the grown Wi-Fi jitter cushion for 6 s after a single-event
        // spike or isolated PLC, and 8 s after elevated loss, burst FEC heals,
        // or a ring underrun, so Wi-Fi never oscillates back into crackles
        // seconds after recovering while latency still decays promptly.
        let mut cushion_hold_until = Instant::now();
        let mut last_spike_instant: Option<Instant> = None;
        // Created lazily on the first Opus packet. Dropped on DTX/resync and
        // whenever the host switches back to VBR.
        let mut opus_decoder: Option<OpusStreamDecoder> = None;
        // Raw Opus payloads are buffered here and decoded at playhead pop
        // time, so a single reordered Wi-Fi packet (<15 ms before playback)
        // is decoded in strict stream order instead of being permanently
        // discarded by the stateful CELT decoder.
        let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
        let mut opus_tail = OpusDecodedTail::new();
        // Per-slot codec mode recorded at RX time and consumed at playhead pop
        // time so codec-switch declick fires on the EXACT transition frame
        // (not 15-40 ms early at UDP arrival time).
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
        let trace_epoch = Instant::now();
        let mut trace_tracker = LivePacketTraceTracker::default();
        let mut trace_batch = PacketTraceBatch::default();
        let mut snapshot_batch = AudioSnapshotBatch::new();
        let mut trace_was_enabled = telemetry.packet_trace_enabled.load(Ordering::Relaxed);
        let mut last_audio_codec_mode: Option<CodecMode> = None;
        let mut last_played_codec_mode: Option<CodecMode> = None;
        let mut last_observed_ring_underruns: u32 = 0;
        macro_rules! current_ring_underruns {
            () => {{
                #[cfg(target_os = "android")]
                {
                    aaudio_guard
                        .as_ref()
                        .map(|g| g.ring_underrun_count())
                        .unwrap_or(0)
                }
                #[cfg(not(target_os = "android"))]
                {
                    desktop_stream
                        .as_ref()
                        .map(|(_, _, _, _, u)| u.load(Ordering::Relaxed))
                        .unwrap_or(0)
                }
            }};
        }
        let mut backwards_resync_candidate: Option<(u16, u8)> = None;
        let mut consecutive_fec_heals: u32 = 0;
        let mut last_pushed_sample: [f32; 2] = [0.0, 0.0];

        let mut recv_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut raw_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut stream_initialized = false;
        let mut prebuffer_ready = false;
        let mut next_play_seq: u16 = 0;
        let mut latest_rx_seq: u16 = 0;

        let mut last_feedback = Instant::now();
        let mut last_packet_instant = Instant::now();
        let mut last_audio_rx_instant: Option<Instant> = None;
        let mut consecutive_send_route_errors: u32 = 0;
        let mut last_socket_rebind: Option<Instant> = None;
        let mut observed_rebind_seq: u32 = 0;
        let mut staged_handoff_retry: Option<StagedHandoffRetry> = None;
        let mut clean_recovery_windows: u16 = 0;
        let mut clean_recovery_trim_until: Option<Instant> = None;
        let mut cmd_state = RxFeedbackCommandState::new(&startup_options);
        let mut last_host_state_seq: u32 = 0;
        let mut host_state_rev: u16 = 0;
        #[cfg(target_os = "android")]
        let mut last_hw_latency_poll = Instant::now();
        #[cfg(target_os = "android")]
        let mut last_xrun_tune_poll = Instant::now();
        #[cfg(target_os = "android")]
        let mut aaudio_opened_at = Instant::now();
        #[cfg(not(target_os = "android"))]
        let mut last_desktop_open_attempt: Option<Instant> = None;
        #[cfg(target_os = "android")]
        let mut last_dolby_state = telemetry.enable_dolby_effects.load(Ordering::Relaxed);
        #[cfg(target_os = "android")]
        let mut last_bt_active = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
        #[cfg(target_os = "android")]
        let mut last_aaudio_open_attempt: Option<Instant> = None;
        #[cfg(target_os = "android")]
        let mut aaudio_xrun_base: u32 = 0;
        let mut window = LossWindow::default();
        // Auto-adaptive jitter cushion: 3.0 (7.5ms) on 5GHz, auto-expands up to 14.0 (35.0ms) on 2.4GHz!
        // Wired USB tethering has no 2.4 GHz Wi-Fi/BT single-antenna contention, so
        // bypass the 20 ms BT coexistence floor/ceiling boost while still reporting
        // BT downstream latency for video lip-sync.
        let mut usb_link = is_usb_link(config.target_buffer_subframes);
        let mut configured_floor = configured_wifi_floor(config.target_buffer_subframes);
        let mut initial_wifi_floor = bt_coex_floor_for_link(
            configured_floor,
            !usb_link && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0,
        );
        let mut adaptive_wifi_subframes = initial_wifi_floor;
        let mut late_drop_tracker = LateDropCushionTracker::new();
        let mut last_pkt_subframe_count: u8 = 1;
        let mut smaller_pkt_run: u8 = 0;
        // The refill loop targets this watermark. Keeping the last value lets
        // the socket poll below decide whether the decoupler needs audio
        // before the new target is recomputed for this pass.
        let mut last_fifo_watermark =
            resampler.subframes_to_samples(fifo_target_subframes(initial_wifi_floor));
        let mut last_plc_watermark =
            resampler.subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES);
        let mut consecutive_empty_ticks: u16 = 0;
        // Zero-config scan-burst absorption: armed only on Bluetooth or 10 ms
        // (4-subframe) 2.4 GHz streams, cleared on DTX or after the hold expires.
        let mut scan_shield_until: Option<Instant> = None;
        let mut scan_shield_subframes: f32 = 0.0;
        let mut scan_shield_clean_windows: u16 = 0;
        let mut medium_blackout_relock_until: Option<Instant> = None;
        let mut medium_blackout_relock_cooldown_until: Option<Instant> = None;
        let mut pre_blackout_scan_shield_active = false;
        let mut smoothed_host_vol: f32 = 1.0;
        let mut last_aligned_target_subframes: usize = fifo_target_subframes(initial_wifi_floor);
        let mut prev_clock_target_subframes: usize = last_aligned_target_subframes;
        let mut clock_anchor = ClockSetpointAnchor::default();
        let mut clock_pause_tracker = ClockLoopPauseTracker::default();
        let mut last_hal_burst_samples: usize = 480;
        let mut last_hal_burst_sf: f32 = 2.0;
        // Wrap-safe OWD & RFC 3550 Inter-Arrival Jitter Estimator state (microseconds)
        let mut owd_tracker = OwdTracker::new();
        let mut jitter_estimate_us: f32 = 2500.0;
        let mut last_clock_sample = Instant::now();
        // Strictly monotonic feedback sequence: bound into the AEAD nonce so a
        // captured authenticated feedback packet cannot be replayed.
        let mut feedback_seq: u32 = 0;
        // Output at the device's native rate can be 44.1 kHz (A2DP) or more
        // than 48 kHz (USB DAC). Size for up to ~384 kHz so the resampler can
        // never truncate the tail of a subframe.
        let mut resampled_out = vec![0.0f32; 4096];
        let start_instant = Instant::now();
        // Keep the RX socket permanently non-blocking. Toggling O_NONBLOCK
        // per packet required an fcntl pair on every pass and, more importantly,
        // made the first `recv_from` of a pass block for up to 1 ms before the
        // decoupler could be refilled. A short `poll` below provides the wait
        // when the pipeline is idle instead.
        let _ = socket.set_nonblocking(true);
        let _ = socket.set_read_timeout(Some(Duration::from_micros(1000)));
        // Send the current gaming-lock state on the first pass, then refresh it
        // every two seconds so a restarted host converges even if the client
        // never toggles again.
        let mut last_gaming_feedback = Instant::now();
        // Wall-clock pacing for emergency PLC. A concealed subframe advances
        // the playhead in DAC time, so emitting more than one per 2.5 ms slot
        // makes the playhead race ahead of the network at CPU/socket speed.
        // `None` means no concealment is pending (real/FEC audio or resync).
        let mut last_plc_emit: Option<Instant> = None;

        // Cache the AEAD key outside the loop. `key_version` is the only
        // hot-path read; the mutex is touched solely when a key actually
        // changed (PIN/QR swap), which keeps the per-packet path lock-free.
        // Load `key_version` BEFORE locking `session_key` (writer updates the
        // mutex first and bumps `key_version` second), so a concurrent
        // `set_session_key` during thread startup cannot wedge `active_key`
        // on a stale key with the new version.
        let mut cached_key_version = key_version.load(Ordering::Acquire);
        let mut active_key = session_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut negotiated_caps: u32 = 0;
        let mut work_tracker = QuantumWorkTracker::new();

        while running.load(Ordering::Relaxed) {
            let mut pass_now = Instant::now();
            let current_key_version = key_version.load(Ordering::Acquire);
            if current_key_version != cached_key_version {
                cached_key_version = current_key_version;
                if let Some(ref mut old_key) = active_key {
                    old_key.zeroize();
                }
                active_key = session_key
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                negotiated_caps = 0;
                last_host_state_seq = 0;
                last_feedback = pass_now
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or(pass_now);
            }

            macro_rules! prepare_output_reopen {
                () => {{
                    burst_fifo.clear_when_quiescent();
                    prebuffer_ready = false;
                    telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
                    last_plc_emit = None;
                    sequencer.arm_fade_in();
                    last_observed_ring_underruns = 0;
                }};
            }
            macro_rules! finish_output_reopen {
                () => {{
                    reset_resampler_on_output_reopen(&mut resampler);
                    clock_anchor.reset();
                    window.reset();
                    owd_tracker.reset();
                    reset_tracking_on_output_reopen(
                        &telemetry,
                        stream_initialized,
                        &mut late_drop_tracker,
                        &mut trace_batch,
                        &packet_trace,
                        &mut trace_tracker,
                    );
                    if stream_initialized {
                        stream_initialized = false;
                        sequencer.reset();
                        opus_decoder = None;
                        opus_tail.clear();
                        consecutive_empty_ticks = 0;
                        backwards_resync_candidate = None;
                        last_played_codec_mode = None;
                        clear_opus_ring_and_modes(&mut opus_ring, &mut slot_codec_mode);
                        for _ in 0..512 {
                            if socket.recv_from(&mut recv_buf).is_err() {
                                break;
                            }
                        }
                    }
                }};
            }

            #[cfg(not(target_os = "android"))]
            {
                let failed = desktop_stream
                    .as_ref()
                    .map(|(_, _, err, _, _)| err.load(Ordering::Acquire))
                    .unwrap_or(false);
                let retry_due = desktop_stream.is_none()
                    && last_desktop_open_attempt
                        .map(|t| pass_now.saturating_duration_since(t) >= Duration::from_millis(500))
                        .unwrap_or(true);
                if failed || retry_due {
                    *desktop_stream = None;
                    prepare_output_reopen!();
                    if let Ok((stream, rate, err, observed_frames, ring_underruns)) =
                        Self::spawn_desktop_output_sink(Arc::clone(&burst_fifo))
                    {
                        resampler.set_output_sample_rate(rate);
                        *desktop_stream =
                            Some((stream, rate, err, observed_frames, ring_underruns));
                    }
                    let reopened_now = Instant::now();
                    last_desktop_open_attempt = Some(reopened_now);
                    pass_now = reopened_now;
                    finish_output_reopen!();
                }
            }

            // Auto-recover the AAudio stream within 25 ms when the
            // headphones/Bluetooth route changes, or reopen it when the user
            // toggles Dolby/system post-processing. The resampler is pointed
            // at the rate the new stream actually opened, so 44.1 kHz A2DP
            // does not need a second AudioFlinger resampler.
            #[cfg(target_os = "android")]
            {
                let want_dolby = telemetry.enable_dolby_effects.load(Ordering::Relaxed);
                let bt_active = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                let retry_due = aaudio_guard.is_none()
                    && last_aaudio_open_attempt
                        .map(|attempt| {
                            pass_now.saturating_duration_since(attempt) >= Duration::from_millis(500)
                        })
                        .unwrap_or(true);
                let disconnected = aaudio_guard
                    .as_ref()
                    .map(|g| g.needs_reopen())
                    .unwrap_or(false);
                let dolby_changed = want_dolby != last_dolby_state;
                let hard_reason = disconnected || dolby_changed || retry_due;
                // A BT route handoff flips `downstream_bt_delay_ms` twice in
                // quick succession (legacy A2DP estimate arrives, then the
                // hardware timestamp replaces it). Reopening on both flips
                // raced two callback threads on the SPSC ring. Debounce only
                // the route-only reason; a disconnect or user toggle is still
                // handled immediately.
                let route_change = bt_active != last_bt_active;
                let recent_open = last_aaudio_open_attempt
                    .map(|attempt| {
                        pass_now.saturating_duration_since(attempt) < Duration::from_millis(300)
                    })
                    .unwrap_or(false);
                // While Dolby is ON, AAudio is already on the shared normal
                // mixer, and when leaving BT for speaker/wired while already on
                // Exclusive MMAP, skip redundant BT route-only reopens and keep
                // `last_bt_active` synced so later transitions stay clean.
                let is_exclusive = aaudio_guard
                    .as_ref()
                    .map(|g| g.is_exclusive())
                    .unwrap_or(false);
                let skip_bt_route = want_dolby || (!bt_active && is_exclusive);
                if route_change && skip_bt_route && !hard_reason {
                    last_bt_active = bt_active;
                }
                let reclaim_pending = telemetry.reclaim_exclusive_mmap.load(Ordering::Acquire);
                if reclaim_pending && (want_dolby || bt_active || is_exclusive) {
                    telemetry
                        .reclaim_exclusive_mmap
                        .store(false, Ordering::Release);
                }
                let (bt_route_reopen, exclusive_reclaim) = should_reopen_aaudio_soft(
                    want_dolby,
                    bt_active,
                    route_change && !skip_bt_route,
                    reclaim_pending,
                    is_exclusive,
                    recent_open,
                );
                let reopen = hard_reason || bt_route_reopen || exclusive_reclaim;
                if reopen {
                    if exclusive_reclaim || hard_reason {
                        telemetry
                            .reclaim_exclusive_mmap
                            .store(false, Ordering::Release);
                    }
                    // Edge-triggered: reopen is rare, so the one formatted log
                    // line here never touches the 2.5 ms audio hot path.
                    let reason = if disconnected {
                        "disconnected"
                    } else if dolby_changed {
                        "dolby-toggle"
                    } else if bt_route_reopen {
                        "bt-route"
                    } else if exclusive_reclaim {
                        "exclusive-reclaim"
                    } else if retry_due {
                        "no-stream-retry"
                    } else {
                        "unknown"
                    };
                    audioshare_protocol::diagnostics::info(
                        "aaudio",
                        format!(
                            "reopen output: reason={reason} (disconnected={disconnected}, \
                             dolby_changed={dolby_changed}, bt_route_changed={route_change}, \
                             retry_due={retry_due}) dolby={want_dolby} bt_active={bt_active}"
                        ),
                    );
                    last_dolby_state = want_dolby;
                    last_bt_active = bt_active;
                    // Stop and close the previous AAudio stream before opening
                    // the new one. Rust evaluates the assignment's RHS first,
                    // so without this explicit drop `open_with_mode` starts a
                    // second callback thread while the old stream is still
                    // running: two consumers race on the SPSC decoupler, and
                    // the old stream keeps the device busy during an
                    // exclusive-mode reopen.
                    if let Some(prev_guard) = aaudio_guard.as_ref() {
                        aaudio_xrun_base = aaudio_xrun_base.saturating_add(prev_guard.xrun_count());
                    }
                    *aaudio_guard = None;
                    prepare_output_reopen!();
                    *aaudio_guard = android_aaudio::AAudioOutputGuard::open_with_mode(
                        Arc::clone(&burst_fifo),
                        want_dolby,
                        bt_active,
                    );
                    // Re-anchor debounce AFTER the blocking HAL open completes so a
                    // 300+ ms open cannot expire its own 300 ms debounce window.
                    let opened_now = Instant::now();
                    pass_now = opened_now;
                    last_aaudio_open_attempt = Some(opened_now);
                    aaudio_opened_at = opened_now;
                    last_xrun_tune_poll = opened_now;
                    if let Some(guard) = aaudio_guard.as_ref() {
                        resampler.set_output_sample_rate(guard.sample_rate());
                    }
                    finish_output_reopen!();
                    // The previous route's measurement is no longer valid.
                    // Trigger an immediate feedback report so the host clears
                    // stale BT `max_group_delay_ms` instead of echoing it for
                    // up to 500 ms and injecting spurious Group Sync silence.
                    telemetry.downstream_hw_delay_ms.store(0, Ordering::Relaxed);
                    if let Some(earlier) = opened_now.checked_sub(Duration::from_secs(1)) {
                        last_feedback = earlier;
                    }
                }
            }

            // Sample the AAudio hardware timestamp twice a second, and poll the
            // XRun buffer tuner every 100 ms during the first 5 s after open so
            // any initial 1x-burst XRun recovers within ~100 ms instead of 500 ms.
            #[cfg(target_os = "android")]
            {
                if pass_now.saturating_duration_since(last_hw_latency_poll)
                    >= Duration::from_millis(500)
                {
                    last_hw_latency_poll = pass_now;
                    if let Some(delay_ms) = aaudio_guard
                        .as_ref()
                        .and_then(|guard| guard.measure_hardware_latency_ms())
                    {
                        telemetry
                            .downstream_hw_delay_ms
                            .store(delay_ms, Ordering::Relaxed);
                    }
                }
                let tune_interval =
                    if pass_now.saturating_duration_since(aaudio_opened_at) < Duration::from_secs(5)
                    {
                        Duration::from_millis(100)
                    } else {
                        Duration::from_millis(500)
                    };
                if pass_now.saturating_duration_since(last_xrun_tune_poll) >= tune_interval {
                    last_xrun_tune_poll = pass_now;
                    if let Some(guard) = aaudio_guard.as_mut() {
                        telemetry.aaudio_xrun_count.store(
                            aaudio_xrun_base.saturating_add(guard.xrun_count()),
                            Ordering::Relaxed,
                        );
                        // Low-latency streams start at 1x/2x burst; grow by one burst
                        // on a fresh XRun up to 4x/effective capacity.
                        guard.tune_buffer_on_xrun();
                    }
                }
            }

            // `active_key` is cached at the top of the loop and only reloaded
            // when `key_version` changed; never take the mutex here.

            // Tell the host whenever 5 ms hard-lock or StreamPreset changes, and
            // refresh every two seconds so a host restart or reconnect converges
            // without overwriting explicit mid-session quality overrides.
            let gaming_lock_now = telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed);
            let preset_now =
                StreamPreset::from_u8(telemetry.latency_preset.load(Ordering::Relaxed));
            if try_queue_heartbeat_command(
                &mut cmd_state,
                &telemetry.pending_gaming_lock_command,
                gaming_lock_now,
                preset_now,
                pass_now.saturating_duration_since(last_gaming_feedback),
            ) {
                last_gaming_feedback = pass_now;
            }

            // While connecting (0 packets received) or recovering from a
            // prolonged non-DTX silence blackout (>= 3 s), retry
            // handshake/feedback every 150 ms so Wi-Fi roams and host wakes
            // lock on promptly; once streaming, keep the steady 500 ms cadence.
            let current_rebind_seq = telemetry.force_rebind_seq.load(Ordering::Acquire);
            let forced_rebind_requested = current_rebind_seq != observed_rebind_seq;
            let retry_handoff_due = is_staged_handoff_retry_due(staged_handoff_retry, pass_now);
            let dtx_silent_now = telemetry.server_dtx_silent.load(Ordering::Relaxed);
            let since_last_packet = pass_now.saturating_duration_since(last_packet_instant);
            let silence_blackout_now = !dtx_silent_now && since_last_packet >= Duration::from_secs(3);
            if silence_blackout_now {
                last_host_state_seq = 0;
            }
            let feedback_interval = if telemetry.packets_received.load(Ordering::Relaxed) == 0
                || silence_blackout_now
            {
                Duration::from_millis(150)
            } else {
                Duration::from_millis(500)
            };
            let periodic_due = pass_now.saturating_duration_since(last_feedback) >= feedback_interval;
            if periodic_due
                || forced_rebind_requested
                || retry_handoff_due
                || has_pending_outbound_commands(&telemetry)
            {
                telemetry.seconds_since_last_packet.store(
                    since_last_packet.as_secs().min(65535) as u16,
                    Ordering::Relaxed,
                );

                // Only the periodic timer owns the loss window. A command
                // flush must never close a 1 ms partial window (which used to
                // report a single heal as 50-100% loss and trip Smart Auto
                // for three seconds); command packets reuse the last closed
                // window's rate instead.
                let fec_permille = if periodic_due {
                    let closed = window.close();
                    owd_tracker.close_window();

                    // Decay the Wi-Fi cushion only after the stability hold
                    // expires and the link is healthy enough that FEC is
                    // keeping up. Holding for 8 s after elevated loss removes
                    // periodic sawtooth underrun crackles on fluctuating Wi-Fi.
                    let now_fb = pass_now;
                    let dtx_silent = telemetry.server_dtx_silent.load(Ordering::Relaxed);
                    let dtx_or_unready = !prebuffer_ready || dtx_silent;
                    if dtx_silent {
                        scan_shield_until = None;
                        scan_shield_subframes = 0.0;
                        scan_shield_clean_windows = 0;
                    } else if !usb_link && prebuffer_ready {
                        let bt_fb = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                        if now_fb >= cushion_hold_until
                            && closed == 0
                            && consecutive_empty_ticks == 0
                        {
                            scan_shield_clean_windows = scan_shield_clean_windows.saturating_add(1);
                        } else {
                            scan_shield_clean_windows = 0;
                        }
                        if disarm_non_bt_scan_shield_on_clean_windows(
                            bt_fb,
                            scan_shield_clean_windows,
                            &mut scan_shield_until,
                            &mut scan_shield_subframes,
                        ) {
                            scan_shield_clean_windows = 0;
                            clean_recovery_trim_until =
                                Some(now_fb + Duration::from_millis(400));
                        }
                        decay_expired_scan_shield(
                            bt_fb,
                            last_pkt_subframe_count,
                            now_fb,
                            &mut scan_shield_until,
                            &mut scan_shield_subframes,
                            SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
                        );
                    } else {
                        scan_shield_clean_windows = 0;
                    }
                    if closed > ADAPTIVE_DECAY_MAX_FEC_PERMILLE {
                        cushion_hold_until = now_fb + adaptive_hold_duration(usb_link, 6_000);
                        clean_recovery_windows = 0;
                    } else if !dtx_or_unready && now_fb >= cushion_hold_until {
                        if closed == 0 && consecutive_empty_ticks == 0 {
                            clean_recovery_windows = clean_recovery_windows.saturating_add(1);
                        } else {
                            clean_recovery_windows = 0;
                        }
                        let decay_floor = if usb_link {
                            initial_wifi_floor
                        } else {
                            wifi_jitter_p95_floor(
                                initial_wifi_floor,
                                owd_tracker.last_jitter_p95_us(),
                                last_pkt_subframe_count,
                            )
                        };
                        let (next_adaptive, consolidate_trim) = decay_adaptive_cushion_synced(
                            adaptive_wifi_subframes,
                            decay_floor,
                            closed,
                            usb_link,
                            scan_shield_subframes,
                            clean_recovery_windows,
                        );
                        adaptive_wifi_subframes = next_adaptive;
                        if consolidate_trim {
                            clean_recovery_trim_until =
                                Some(now_fb + Duration::from_millis(400));
                            resampler.reset_clock_window();
                            let bt_fb =
                                telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                            if !usb_link && !bt_fb && scan_shield_subframes > next_adaptive {
                                scan_shield_until = None;
                                scan_shield_subframes = 0.0;
                                scan_shield_clean_windows = 0;
                            }
                        }
                    } else {
                        clean_recovery_windows = 0;
                    }
                    trace_batch.flush(&packet_trace);
                    snapshot_batch.flush(&audio_snapshot);
                    last_feedback = now_fb;
                    closed
                } else {
                    window.last_permille()
                };

                // Transport/quality commands take the current packet; a
                // simultaneous codec-backend selection stays pending and is
                // sent on the next loop pass, so neither command is lost.
                let media_cmd = take_pending_command(
                    &telemetry.pending_media_command,
                    &telemetry.pending_bitrate_command,
                    &telemetry.pending_codec_backend_command,
                    &telemetry.pending_gaming_lock_command,
                );
                cmd_state.on_command_taken(media_cmd);

                let gain_db =
                    (telemetry.preamp_gain_db_tenths.load(Ordering::Relaxed) as f32) / 10.0;
                let client_vol = if gain_db <= -40.0 {
                    0u8
                } else {
                    (10.0f32.powf(gain_db / 20.0) * 100.0).clamp(0.0, 100.0) as u8
                };

                // Report the two downstream delays separately. The network
                // jitter buffer is a local, adaptive quantity and must never
                // be fed back into the group-sync loop: doing so makes the
                // host echo a stale buffer depth back to the only client and
                // causes `target_buf` to inflate/collapse every 500ms.
                let bt_delay_ms = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed);
                let raw_hw_delay_ms =
                    fallback_output_delay_ms(telemetry.downstream_hw_delay_ms.load(Ordering::Relaxed));
                let base_target_for_fb = (if gaming_lock_now {
                    gaming_base_target_subframes(last_pkt_subframe_count, jitter_estimate_us)
                } else {
                    adaptive_wifi_subframes
                })
                .max(
                    last_hal_burst_sf
                        + hal_burst_margin_for_mode(last_hal_burst_sf, usb_link, gaming_lock_now),
                );
                let base_fifo_for_fb = fifo_target_subframes(base_target_for_fb);
                let effective_hw_delay_ms = effective_unaligned_delay_ms(
                    base_fifo_for_fb,
                    raw_hw_delay_ms.max(bt_delay_ms),
                );

                feedback_seq = feedback_seq.wrapping_add(1).max(1);
                let fb = ClientFeedbackPacket {
                    fec_rate_permille: fec_permille,
                    bluetooth_delay_ms: bt_delay_ms,
                    hardware_delay_ms: effective_hw_delay_ms,
                    client_volume: client_vol,
                    requested_mode: media_cmd,
                    feedback_seq,
                    true_loss_permille: window.last_true_loss_permille(),
                    late_drop_permille: window.last_late_drop_permille(),
                    jitter_p95_us: owd_tracker.last_jitter_p95_us(),
                    owd_gradient_ms_x10: owd_tracker.last_owd_gradient_ms_x10(),
                    echo_tx_timestamp_us: owd_tracker.last_tx_timestamp_us(),
                    auth_tag: [0u8; 16],
                };
                let mut fb_bytes = [0u8; CONTROL_FEEDBACK_LEN];
                fb.encode_signed(active_key.as_ref(), &mut fb_bytes);

                observed_rebind_seq = current_rebind_seq;
                let staged_handoff_target = if forced_rebind_requested || retry_handoff_due {
                    pending_rebind_target
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .filter(|new_target| {
                            !effective_server_addr.ip().is_loopback()
                                && !new_target.ip().is_loopback()
                                && Self::plan_usb_handoff_target(
                                    effective_server_addr.ip(),
                                    new_target.ip(),
                                )
                                .is_some()
                        })
                } else {
                    None
                };
                if retry_handoff_due && staged_handoff_target.is_none() {
                    staged_handoff_retry = None;
                }
                let route_error_triggered = consecutive_send_route_errors >= 2;
                let can_rebind = !usb_link && !effective_server_addr.ip().is_loopback();
                let rebind_due = staged_handoff_target.is_some()
                    || (can_rebind
                        && (forced_rebind_requested
                            || ((route_error_triggered || silence_blackout_now)
                                && last_socket_rebind
                                    .map(|t| {
                                        pass_now.saturating_duration_since(t)
                                            >= Duration::from_secs(3)
                                    })
                                    .unwrap_or(true))));
                if !rebind_due {
                    match socket.send_to(&fb_bytes, config.server_addr) {
                        Ok(_) => {
                            consecutive_send_route_errors = 0;
                        }
                        Err(ref e) if is_udp_route_error(e) => {
                            consecutive_send_route_errors =
                                consecutive_send_route_errors.saturating_add(1);
                        }
                        Err(_) => {}
                    }
                    if negotiated_caps == 0 {
                        send_capability_probe(&socket, config.server_addr, active_key.as_ref());
                    }
                } else {
                    last_socket_rebind = Some(pass_now);
                    feedback_seq = feedback_seq.wrapping_add(1).max(1);
                    let bye_seq = feedback_seq;
                    match execute_udp_rebind(
                        Some(&socket),
                        staged_handoff_target,
                        &mut config.server_addr,
                        &mut effective_server_addr,
                        &active_server_addr,
                        &mut usb_link,
                        &mut configured_floor,
                        last_pkt_subframe_count,
                        &mut initial_wifi_floor,
                        &mut adaptive_wifi_subframes,
                        active_key.as_ref(),
                        bye_seq,
                        rebind_client_udp_socket,
                    ) {
                        Ok(new_socket) => {
                            on_staged_handoff_bind_succeeded(&mut staged_handoff_retry);
                            socket = new_socket;
                            consecutive_send_route_errors = 0;
                            negotiated_caps = 0;
                            cmd_state.on_socket_rebound(&telemetry, preset_now);
                            last_host_state_seq = 0;
                            fb_bytes = build_post_rebind_feedback(
                                fb,
                                &mut feedback_seq,
                                usb_link,
                                gaming_lock_now,
                                last_pkt_subframe_count,
                                adaptive_wifi_subframes,
                                last_hal_burst_sf,
                                raw_hw_delay_ms,
                                bt_delay_ms,
                                active_key.as_ref(),
                            );
                            if active_key.is_none() {
                                let _ = socket.send_to(CONTROL_MAGIC_HELLO, config.server_addr);
                            }
                            let _ = socket.send_to(&fb_bytes, config.server_addr);
                            send_capability_probe(&socket, config.server_addr, active_key.as_ref());
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                format!(
                                    "rebound UDP socket after {} (dst={})",
                                    if forced_rebind_requested {
                                        "forced network-change rebind"
                                    } else if retry_handoff_due {
                                        "staged handoff retry"
                                    } else if route_error_triggered {
                                        "route error"
                                    } else {
                                        "3s silence blackout"
                                    },
                                    config.server_addr
                                ),
                            );
                        }
                        Err(e) => {
                            let retry_scheduled = on_staged_handoff_bind_failed(
                                staged_handoff_target,
                                observed_rebind_seq,
                                &pending_rebind_target,
                                &mut staged_handoff_retry,
                                pass_now,
                            );
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                if retry_scheduled {
                                    format!(
                                        "UDP socket rebind failed: {} (staged handoff retry scheduled in {}ms)",
                                        e,
                                        STAGED_HANDOFF_RETRY_COOLDOWN.as_millis()
                                    )
                                } else {
                                    format!("UDP socket rebind failed: {}", e)
                                },
                            );
                            // Fall back and send fb_bytes on the existing socket so
                            // the active session stays alive when rebind fails.
                            match socket.send_to(&fb_bytes, config.server_addr) {
                                Ok(_) => {
                                    consecutive_send_route_errors = 0;
                                }
                                Err(ref se) if is_udp_route_error(se) => {
                                    consecutive_send_route_errors =
                                        consecutive_send_route_errors.saturating_add(1);
                                }
                                Err(_) => {}
                            }
                        }
                    }
                }
            }

            // The socket is permanently non-blocking. When the sequencer
            // already holds the next playable subframe (or the decoupler is at
            // the emergency PLC watermark), skip the 1 ms wait below so the
            // refill loop runs before the next network poll.
            let fifo_avail_now = burst_fifo.available_samples();
            let fifo_free_now = burst_fifo.capacity_samples().saturating_sub(fifo_avail_now);
            let min_refill_free_now = resampler.subframes_to_samples(1) + 32;
            let next_idx_now = (next_play_seq as usize) & (RING_SLOTS - 1);
            let has_opus_tail_now = opus_tail.has_seq(next_play_seq);
            let has_opus_ring_now = opus_ring[next_idx_now].seq == Some(next_play_seq);
            let opus_ready_now = has_opus_tail_now || has_opus_ring_now;
            let hold_opus_red_now = should_hold_opus_red_slot(
                has_opus_tail_now,
                has_opus_ring_now,
                opus_ring[next_idx_now].from_red,
                owd_tracker.last_owd_gradient_ms_x10(),
            );
            let has_primary_now =
                sequencer.has_primary(next_play_seq) || (opus_ready_now && !hold_opus_red_now);
            // Drive the non-blocking poll from the EXACT same predicate the
            // refill loop uses to decide whether it can make progress. If the
            // loop will immediately `break` (slot lacks a primary with real
            // audio still queued), blocking is correct and spinning is not.
            let slot_missing_now = sequencer.is_slot_missing(next_play_seq) && !opus_ready_now;
            let missing_delta_now = latest_rx_seq.wrapping_sub(next_play_seq) as i16;
            let in_flight_wait_now =
                in_flight_wait_for_cushion(last_pkt_subframe_count, adaptive_wifi_subframes);
            let live_edge_miss_now = slot_missing_now && missing_delta_now < 0;
            let plc_pace_ok = last_plc_emit
                .map(|t| pass_now.saturating_duration_since(t) >= Duration::from_micros(2_500))
                .unwrap_or(true);
            let can_refill_now = !should_hold_missing_slot(
                !has_primary_now,
                fifo_avail_now,
                last_plc_watermark,
                missing_delta_now,
                in_flight_wait_now,
            ) && (!live_edge_miss_now || plc_pace_ok);
            let refill_poll = stream_initialized
                && prebuffer_ready
                && fifo_avail_now < last_fifo_watermark
                && fifo_free_now >= min_refill_free_now
                && can_refill_now;

            // When refill does not need the CPU and no outbound commands remain
            // queued, wait at most 1 ms (or 10 ms in standby/DTX) for the
            // socket to become readable instead of spinning on non-blocking
            // recv. Skipping the sleep while outbound commands remain queued
            // flushes multi-command startup/rebind bursts in <0.1 ms instead
            // of waiting 10-30 ms per command.
            let polled_udp = should_poll_udp_socket(
                refill_poll,
                has_pending_outbound_commands(&telemetry),
            );
            if polled_udp {
                // During DTX silence or pre-stream standby, wait up to 10 ms in
                // poll() (wakes immediately on POLLIN when the first audio
                // packet arrives) to cut idle mobile wakeups from 1000 Hz to 100 Hz.
                let diag_tone_needs_refill = (ping_chime.is_active()
                    || channel_check.is_active()
                    || telemetry.ping_chime_trigger.load(Ordering::Relaxed)
                    || telemetry.channel_check_trigger.load(Ordering::Acquire)
                        != last_channel_check_seq)
                    && fifo_avail_now < last_fifo_watermark
                    && fifo_free_now >= min_refill_free_now;
                let poll_timeout_ms: i32 = if !diag_tone_needs_refill
                    && (!stream_initialized
                        || telemetry.server_dtx_silent.load(Ordering::Relaxed))
                {
                    10
                } else {
                    1
                };
                wait_udp_readable(&socket, Duration::from_millis(poll_timeout_ms as u64));
            }
            let after_poll_now = if polled_udp { Instant::now() } else { pass_now };
            let mut latest_pass_now = after_poll_now;

            // Route-aware Wi-Fi cushion ceiling (28 sf = 70 ms non-BT 2-sf,
            // 36 sf = 90 ms non-BT 4-sf, 48 sf = 120 ms BT, or up to 110 sf
            // during an active scan-burst shield).
            // Recomputed via `effective_wifi_ceiling` so FEC/RED heals and ring
            // underruns never clamp a grown cushion down to a stale lower cap.
            let bt_pass =
                !usb_link && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
            let adaptive_ceiling = effective_link_ceiling(
                usb_link,
                bt_pass,
                last_pkt_subframe_count,
                after_poll_now,
                &mut scan_shield_until,
                &mut scan_shield_subframes,
                last_hal_burst_sf,
                hal_burst_margin_for_link(last_hal_burst_sf, usb_link),
            )
            .max(initial_wifi_floor);
            // Immediately shed excess cushion when BT disconnects or the 25 s
            // Scan-Burst Shield expires, rather than lingering above the new cap.
            adaptive_wifi_subframes = adaptive_wifi_subframes.min(adaptive_ceiling);

            let mut packets_drained = 0u8;
            let mut raw_rx_drained = 0u16;
            // Only the first audio packet of a drain pass feeds the RFC 3550
            // jitter estimator. A second packet read from the kernel queue a
            // few microseconds later would compare its ~5 µs receive gap
            // against the sender's 5 ms timestamp gap and invent ~5 ms of
            // "jitter" on a perfectly paced link.
            let mut audio_packets_drained = 0u8;
            let pre_batch_empty_ticks = consecutive_empty_ticks;
            let pre_batch_latest_rx_seq = latest_rx_seq;
            let pre_batch_audio_rx_instant = last_audio_rx_instant;
            let mut batch_packets = 0usize;
            let mut batch_was_dtx = false;
            let mut batch_min_seq: u16 = 0;
            let mut batch_max_end_seq: u16 = 0;

            while raw_rx_drained < 256 {
                let Ok((len, src_addr)) = socket.recv_from(&mut recv_buf) else {
                    break;
                };
                raw_rx_drained += 1;
                // Accept audio only from the effective server. In ADB USB mode
                // that is the bridge's loopback UDP endpoint, not the raw
                // `config.server_addr`; filtering against the latter would drop
                // every tunneled packet.
                if src_addr != effective_server_addr {
                    continue;
                }
                packets_drained = packets_drained.saturating_add(1);

                // Handle authenticated Host -> Client Stream Feel / Quality Profile sync (`ASULHST3`)
                if len == HOST_STATE_LEN && &recv_buf[..8] == HOST_STATE_MAGIC {
                    match HostStatePacket::decode_verified(&recv_buf[..len], active_key.as_ref()) {
                        Some(host_state) => {
                            if should_accept_host_state_seq(
                                last_host_state_seq,
                                host_state.state_seq,
                            ) {
                                last_host_state_seq = host_state.state_seq;
                                let preset = StreamPreset::from_u8(host_state.stream_preset);
                                let qp = host_state.quality_profile.min(4);
                                telemetry
                                    .latency_preset
                                    .store(preset.as_u8(), Ordering::Relaxed);
                                telemetry
                                    .gaming_mode_hard_lock
                                    .store(host_state.gaming_lock, Ordering::Relaxed);
                                clear_superseded_host_sync_commands(&telemetry);
                                cmd_state.sync_from_host(preset, host_state.gaming_lock);
                                host_state_rev = host_state_rev.wrapping_add(1).max(1);
                                telemetry.host_synced_state_packed.store(
                                    ClientTelemetry::pack_host_synced_state(
                                        preset.as_u8(),
                                        qp,
                                        host_state.gaming_lock,
                                        host_state_rev,
                                    ),
                                    Ordering::Release,
                                );
                            }
                        }
                        None => {
                            telemetry.auth_failures.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    continue;
                }
                // Handle authenticated Host -> Client capability negotiation ACK (`ASULCAP1`)
                if len >= 8 && &recv_buf[..8] == CONTROL_MAGIC_CAPABILITY {
                    if let Some(caps) =
                        apply_capability_ack(&recv_buf[..len], active_key.as_ref(), &telemetry)
                    {
                        negotiated_caps = caps;
                    }
                    continue;
                }
                // Ignore control packets (ASULTRA1 / ASULCTRL) if received on shared port 65530
                if len >= 8
                    && (&recv_buf[..8] == CONTROL_MAGIC_HELLO
                        || &recv_buf[..8] == CONTROL_FEEDBACK_MAGIC)
                {
                    continue;
                }
                match ParsedPacket::parse_and_decrypt(&mut recv_buf[..len], active_key.as_ref()) {
                    Ok(parsed) => {
                        let base_seq = parsed.header.sequence;
                        if is_stale_silence_heartbeat(
                            parsed.header.mode,
                            stream_initialized,
                            telemetry.server_dtx_silent.load(Ordering::Relaxed),
                            base_seq,
                            latest_rx_seq,
                        ) {
                            continue;
                        }
                        telemetry.protocol_mismatch.store(false, Ordering::Relaxed);
                        let pkt_now = Instant::now();
                        last_packet_instant = pkt_now;
                        latest_pass_now = pkt_now;
                        consecutive_send_route_errors = 0;
                        if telemetry.packet_trace_enabled.load(Ordering::Relaxed) {
                            if !trace_was_enabled {
                                trace_tracker.reset_sequence_epoch();
                                trace_was_enabled = true;
                            }
                            let arrival_ms_now = pkt_now
                                .saturating_duration_since(trace_epoch)
                                .as_secs_f64()
                                * 1000.0;
                            trace_tracker.record_packet_batched(
                                &mut trace_batch,
                                &packet_trace,
                                base_seq,
                                parsed.header.subframe_count,
                                parsed.header.mode,
                                arrival_ms_now,
                            );
                        } else if trace_was_enabled {
                            trace_batch.flush(&packet_trace);
                            trace_was_enabled = false;
                        }

                        telemetry.packets_received.fetch_add(1, Ordering::Relaxed);
                        telemetry
                            .host_volume
                            .store(parsed.header.host_volume.min(100), Ordering::Relaxed);
                        telemetry
                            .max_group_delay_ms
                            .store((parsed.header.stream_id as u16) * 2, Ordering::Relaxed);
                        telemetry.packet_interval_us.store(
                            (parsed.header.subframe_count.max(1) as u32) * 2500,
                            Ordering::Relaxed,
                        );
                        if parsed.header.mode != CodecMode::SilenceHeartbeat {
                            update_pkt_subframe_count(
                                &mut last_pkt_subframe_count,
                                &mut smaller_pkt_run,
                                parsed.header.subframe_count.max(1),
                            );
                        }
                        telemetry
                            .codec_mode
                            .store(parsed.header.mode as u8, Ordering::Relaxed);

                        // DTX heartbeats are not audio: they arrive every
                        // 200 ms and must not feed the RFC 3550 jitter
                        // estimator, which assumes back-to-back 2.5 ms
                        // packets. They still advance both sequence trackers
                        // so a long silence cannot leave `latest_rx_seq`
                        // behind the 16-bit wrap point.
                        if parsed.header.mode == CodecMode::SilenceHeartbeat {
                            telemetry.server_dtx_silent.store(true, Ordering::Relaxed);
                            last_audio_rx_instant = None;
                            batch_was_dtx = true;
                            batch_packets = 0;
                            telemetry.buffered_audio_us.store(0, Ordering::Relaxed);
                            telemetry.client_vu_peak_pct.store(0, Ordering::Relaxed);
                            telemetry.client_vu_peak_lr_packed.store(0, Ordering::Relaxed);
                            // DTX means the burst is over: drop any expanded
                            // scan shield, while keeping the learned Wi-Fi
                            // cushion across pauses so resuming audio never
                            // starves on the first jitter bump.
                            scan_shield_until = None;
                            scan_shield_subframes = 0.0;
                            last_spike_instant = None;
                            medium_blackout_relock_until = None;
                            medium_blackout_relock_cooldown_until = None;
                            pre_blackout_scan_shield_active = false;
                            prebuffer_ready = false;
                            telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
                            last_observed_ring_underruns = current_ring_underruns!();
                            next_play_seq = base_seq;
                            latest_rx_seq = base_seq;
                            owd_tracker.reset();
                            // DTX means the host stopped sending audio. Drop
                            // any buffered slots and PLC history from before
                            // the silence so a later stream restart cannot
                            // replay stale payloads.
                            sequencer.reset();
                            opus_decoder = None;
                            opus_tail.clear();
                            last_plc_emit = None;
                            consecutive_empty_ticks = 0;
                            backwards_resync_candidate = None;
                            consecutive_fec_heals = 0;
                            late_drop_tracker.reset();
                            last_played_codec_mode = None;
                            clock_anchor.reset();
                            trace_batch.flush(&packet_trace);
                            snapshot_batch.flush(&audio_snapshot);
                            trace_tracker.reset_sequence_epoch();
                            clear_opus_ring_and_modes(&mut opus_ring, &mut slot_codec_mode);
                            continue;
                        }

                        last_audio_rx_instant = Some(last_packet_instant);

                        // Log codec mode transitions when the first packet of a
                        // new mode arrives. The actual declick splice is armed
                        // at playhead pop time (using `slot_codec_mode`) so it
                        // lands on the exact transition frame rather than 15-40
                        // ms early while old-codec frames are still playing.
                        if let Some(prev_mode) = last_audio_codec_mode {
                            if prev_mode != parsed.header.mode {
                                audioshare_protocol::diagnostics::info(
                                    "client-rx",
                                    format!(
                                        "codec mode changed: {:?} -> {:?} (base_seq={})",
                                        prev_mode, parsed.header.mode, base_seq
                                    ),
                                );
                            }
                        }
                        last_audio_codec_mode = Some(parsed.header.mode);

                        if !stream_initialized {
                            next_play_seq = base_seq;
                            latest_rx_seq = base_seq;
                            stream_initialized = true;
                        }

                        // Evaluate stream resync BEFORE feeding the RFC 3550
                        // jitter/spike estimator so a host restart or DTX wake
                        // never feeds a bogus 150 ms timestamp jump into
                        // `spike_cushion_subframes` (which previously slammed
                        // `adaptive_wifi_subframes` to its ceiling and held it
                        // through the stability window right before the resync
                        // path cleared `prev_rx_us`).
                        let seq_delta = base_seq.wrapping_sub(next_play_seq) as i16;
                        let fifo_now_subframes =
                            resampler.samples_to_subframes(burst_fifo.available_samples()) as i16;
                        let resync_ahead = resync_ahead_subframes(fifo_now_subframes);
                        let resync_behind = resync_behind_subframes(
                            adaptive_wifi_subframes,
                            consecutive_empty_ticks,
                        );
                        let was_dtx = telemetry.server_dtx_silent.swap(false, Ordering::Relaxed);
                        if was_dtx {
                            batch_was_dtx = true;
                        }
                        let backwards_out_of_window = !was_dtx && seq_delta < resync_behind;
                        let mut trigger_backwards_resync = false;
                        if backwards_out_of_window {
                            if consecutive_empty_ticks >= 40 {
                                // Stream has genuinely stalled for >=100 ms: a
                                // restarted host at a lower base_seq is valid.
                                trigger_backwards_resync = true;
                            } else {
                                // Guard against a single delayed (>80 ms) or
                                // replayed encrypted UDP packet blowing away
                                // the live jitter buffer: require 2 consecutive
                                // forward-advancing packets from the new epoch.
                                let next_streak = match backwards_resync_candidate {
                                    Some((prev_b, count))
                                        if (base_seq.wrapping_sub(prev_b) as i16) > 0
                                            && (base_seq.wrapping_sub(prev_b) as i16) <= 16 =>
                                    {
                                        count.saturating_add(1)
                                    }
                                    _ => 1,
                                };
                                backwards_resync_candidate = Some((base_seq, next_streak));
                                if next_streak >= 2 {
                                    trigger_backwards_resync = true;
                                } else {
                                    let dropped = parsed.header.subframe_count as u32;
                                    window.record_late_drop(dropped);
                                    telemetry
                                        .late_subframes_dropped
                                        .fetch_add(dropped as u64, Ordering::Relaxed);
                                    continue;
                                }
                            }
                        } else {
                            backwards_resync_candidate = None;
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
                            if !was_dtx {
                                // A DTX wake-up legitimately re-anchors the
                                // playhead; only count/log genuine stream
                                // restarts and sequence-tracker losses.
                                telemetry.stream_resyncs.fetch_add(1, Ordering::Relaxed);
                                last_host_state_seq = 0;
                                audioshare_protocol::diagnostics::warn(
                                    "client-rx",
                                    format!(
                                        "stream resync: seq_delta={} base_seq={} next_play_seq={} fifo_subframes={}",
                                        seq_delta, base_seq, next_play_seq, fifo_now_subframes
                                    ),
                                );
                            }
                            batch_packets = 0;
                            sequencer.reset();
                            if !was_dtx || burst_fifo.available_samples() > 0 {
                                burst_fifo.request_clear();
                            }
                            next_play_seq = base_seq;
                            latest_rx_seq = base_seq;
                            prebuffer_ready = false;
                            telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
                            last_plc_emit = None;
                            consecutive_empty_ticks = 0;
                            medium_blackout_relock_until = None;
                            pre_blackout_scan_shield_active = false;
                            backwards_resync_candidate = None;
                            consecutive_fec_heals = 0;
                            owd_tracker.reset();
                            late_drop_tracker.reset();
                            last_audio_rx_instant = None;
                            opus_decoder = None;
                            opus_tail.clear();
                            last_played_codec_mode = None;
                            if was_dtx {
                                resampler.reset_clock_window();
                                resampler.reset_filter_state();
                            } else {
                                resampler.reset_clock_controller();
                                resampler.reset_filter_state();
                            }
                            clock_anchor.reset();
                            trace_batch.flush(&packet_trace);
                            snapshot_batch.flush(&audio_snapshot);
                            trace_tracker.reset_sequence_epoch();
                            clear_opus_ring_and_modes(&mut opus_ring, &mut slot_codec_mode);
                        }

                        // Check whether this packet is a duplicate or already
                        // behind the playhead BEFORE feeding RFC 3550 jitter &
                        // `spike_cushion_subframes`. Otherwise dual-path
                        // (USB+Wi-Fi) or Party (unicast+broadcast) duplicates
                        // invent fake transit spikes and inflate latency.
                        let pkt_end_seq = base_seq
                            .wrapping_add((parsed.header.subframe_count as u16).saturating_sub(1));
                        let pkt_is_late = (pkt_end_seq.wrapping_sub(next_play_seq) as i16) < 0;
                        if !pkt_is_late {
                            if batch_packets == 0 {
                                batch_min_seq = base_seq;
                                batch_max_end_seq = pkt_end_seq;
                            } else {
                                if (base_seq.wrapping_sub(batch_min_seq) as i16) < 0 {
                                    batch_min_seq = base_seq;
                                }
                                if (pkt_end_seq.wrapping_sub(batch_max_end_seq) as i16) > 0 {
                                    batch_max_end_seq = pkt_end_seq;
                                }
                            }
                            batch_packets += 1;
                        }
                        let pkt_is_duplicate = !pkt_is_late && {
                            let base_idx = (base_seq as usize) & (RING_SLOTS - 1);
                            sequencer.has_primary(base_seq)
                                || (opus_ring[base_idx].seq == Some(base_seq)
                                    && !opus_ring[base_idx].from_red)
                        };
                        let pkt_is_reordered_behind_head =
                            (base_seq.wrapping_sub(latest_rx_seq) as i16) < 0;

                        if !pkt_is_late && !pkt_is_duplicate && !pkt_is_reordered_behind_head {
                            // RFC 3550 Inter-Arrival Jitter calculation using sender `tx_timestamp_us`.
                            // Sample only the first fresh audio packet per drain: packets
                            // already queued in the socket would otherwise report a
                            // near-zero receive gap against a full sender interval.
                            audio_packets_drained = audio_packets_drained.saturating_add(1);
                            let rx_now_us = pkt_now
                                .saturating_duration_since(start_instant)
                                .as_micros() as u32;
                            let tx_now_us = parsed.header.tx_timestamp_us;
                            let mut raw_spike_us = 0.0f32;
                            if let Some(raw_delta) = owd_tracker.observe(
                                rx_now_us,
                                tx_now_us,
                                audio_packets_drained == 1,
                            ) {
                                raw_spike_us = raw_delta.min(150_000) as f32;
                                let transit_delta = raw_delta.min(50_000) as f32;
                                jitter_estimate_us +=
                                    (transit_delta - jitter_estimate_us) * (1.0 / 16.0);
                            }
                            telemetry
                                .network_jitter_us
                                .store(jitter_estimate_us.max(0.0) as u32, Ordering::Relaxed);
                            let bt_now = !usb_link
                                && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                            let link_base_floor = if usb_link {
                                USB_ADAPTIVE_MIN_SUBFRAMES
                            } else {
                                configured_floor
                            };
                            let bt_coex_floor = bt_coex_floor_for_link(link_base_floor, bt_now);
                            initial_wifi_floor =
                                wifi_floor_for_packet(bt_coex_floor, last_pkt_subframe_count);
                            // Proactively cushion buffer to >= 2.6x measured network jitter
                            // AND react immediately to single-packet >=12 ms Wi-Fi bar-drop
                            // stalls so the arriving recovery burst lands inside the cushion
                            // instead of triggering a post-stall audio skip.
                            let now_rx = pkt_now;
                            let hal_margin_now =
                                hal_burst_margin_for_link(last_hal_burst_sf, usb_link);
                            let hal_floor_now = last_hal_burst_sf + hal_margin_now;
                            let wifi_ceiling = effective_link_ceiling(
                                usb_link,
                                bt_now,
                                last_pkt_subframe_count,
                                now_rx,
                                &mut scan_shield_until,
                                &mut scan_shield_subframes,
                                last_hal_burst_sf,
                                hal_margin_now,
                            )
                            .max(initial_wifi_floor);
                            let proactive_floor = ((jitter_estimate_us / 2500.0) * 2.6)
                                .clamp(initial_wifi_floor, wifi_ceiling);
                            let spike_floor = if raw_spike_us >= 18_000.0 {
                                spike_cushion_subframes_with_hal(
                                    initial_wifi_floor.max(hal_floor_now),
                                    raw_spike_us,
                                    last_hal_burst_sf,
                                    wifi_ceiling,
                                )
                            } else {
                                initial_wifi_floor
                            };
                            let spike_triggers_shield = !usb_link
                                && if bt_now || last_pkt_subframe_count >= 4 {
                                    raw_spike_us >= 50_000.0
                                } else {
                                    raw_spike_us >= 140_000.0
                                };
                            if spike_triggers_shield {
                                let shield_armed = update_scan_shield(
                                    bt_now,
                                    last_pkt_subframe_count,
                                    ((raw_spike_us / 2500.0).ceil() as u16).max(20),
                                    now_rx,
                                    &mut scan_shield_until,
                                    &mut scan_shield_subframes,
                                );
                                if shield_armed {
                                    adaptive_wifi_subframes =
                                        adaptive_wifi_subframes.max(scan_shield_subframes);
                                }
                            }
                            if raw_spike_us >= 18_000.0 {
                                let hold_dur =
                                    spike_hold_duration(usb_link, now_rx, &mut last_spike_instant);
                                cushion_hold_until = cushion_hold_until.max(now_rx + hold_dur);
                            }
                            adaptive_wifi_subframes = adaptive_wifi_subframes
                                .max(proactive_floor)
                                .max(spike_floor);
                        }

                        // Lazy FEC Decoding: only decode the backup frames that
                        // cover slots that are ACTUALLY missing and still
                        // ahead of the DAC playhead (saves 99.5% of FEC CPU
                        // work!). A 10 ms packet carries four frames across
                        // its two fields, so one lost packet is fully healed.
                        //
                        // Opus RLD has a 2.5 ms codec lookahead, while the
                        // IMA-ADPCM FEC backup has zero lookahead. Splicing
                        // that FEC into an Opus stream would advance the
                        // waveform by one subframe, so Opus gaps are healed by
                        // phase-aligned CELT PLC in `decode_compressed_payload`
                        // instead.
                        let opus_primary =
                            primary_is_opus(parsed.header.mode, parsed.primary_payload);
                        if !opus_primary
                            && (!parsed.fec_n1_payload.is_empty()
                                || !parsed.fec_n2_payload.is_empty())
                        {
                            heal_packet_fec_with_modes(
                                base_seq,
                                next_play_seq,
                                parsed.fec_n1_payload,
                                parsed.fec_n2_payload,
                                &sequencer,
                                Some(&mut slot_codec_mode),
                            );
                        }

                        let mut cursor = 0usize;
                        let mut pkt_max_late_sf = 0u16;
                        let prim = parsed.primary_payload;
                        for sub_idx in 0..(parsed.header.subframe_count as u16) {
                            if cursor + 2 > prim.len() {
                                break;
                            }
                            let sub_len =
                                u16::from_be_bytes([prim[cursor], prim[cursor + 1]]) as usize;
                            cursor += 2;
                            if cursor + sub_len > prim.len() {
                                break;
                            }

                            let s = base_seq.wrapping_add(sub_idx);
                            let seq_delta_to_playhead = s.wrapping_sub(next_play_seq) as i16;
                            // A fragment whose playhead slot has already
                            // passed is genuinely late loss. Count it before
                            // skipping so diagnostics can separate true late
                            // arrivals from generic out-of-window duplicates.
                            if seq_delta_to_playhead < 0 {
                                let payload = &prim[cursor..cursor + sub_len];
                                let native_opus_span = if sub_idx == 0
                                    && cursor + sub_len == prim.len()
                                    && parsed.header.subframe_count > 1
                                    && payload.first() == Some(&TAG_OPUS_RLD)
                                {
                                    parsed.header.subframe_count as u16
                                } else {
                                    1
                                };
                                let (dropped, late_sf) = account_late_primary_entry(
                                    s,
                                    next_play_seq,
                                    native_opus_span,
                                    &mut window,
                                    &mut late_drop_tracker,
                                );
                                telemetry
                                    .late_subframes_dropped
                                    .fetch_add(dropped as u64, Ordering::Relaxed);
                                pkt_max_late_sf = pkt_max_late_sf.max(late_sf);
                                cursor += sub_len;
                                continue;
                            }
                            // Skip redundant work before touching any decoder.
                            // Party-mode broadcast and USB+Wi-Fi active-active
                            // delivery send the same subframe twice. Slots at
                            // or past RING_SLOTS ahead would alias a live slot
                            // in the sequencer/Opus ring and overwrite it.
                            if seq_delta_to_playhead >= RING_SLOTS as i16
                                || sequencer.has_primary(s)
                            {
                                cursor += sub_len;
                                continue;
                            }

                            let payload = &prim[cursor..cursor + sub_len];
                            // A corrupt or truncated Opus frame can carry a
                            // length beyond the native 10 ms scratch buffer.
                            // Drop it rather than slicing past the ring slot or
                            // feeding an oversized payload to the CELT decoder.
                            if payload.first() == Some(&TAG_OPUS_RLD)
                                && sub_len > MAX_OPUS_NATIVE_FRAME_BYTES
                            {
                                cursor += sub_len;
                                continue;
                            }
                            // Decode-at-pop for Opus (2.5 ms, native 5.0 ms, or
                            // native 10.0 ms): buffer raw bytes so reordered
                            // Wi-Fi packets decode losslessly in strict stream
                            // order at the playhead.
                            if payload.first() == Some(&TAG_OPUS_RLD)
                                && sub_len <= MAX_OPUS_NATIVE_FRAME_BYTES
                            {
                                if (s.wrapping_sub(next_play_seq) as i16) >= 0 {
                                    let ring_idx = (s as usize) & (RING_SLOTS - 1);
                                    let slot = &mut opus_ring[ring_idx];
                                    if slot.seq != Some(s) || slot.from_red {
                                        slot.data[..sub_len].copy_from_slice(payload);
                                        slot.len = sub_len as u16;
                                        slot.seq = Some(s);
                                        // A real primary always supersedes any
                                        // earlier RED concealment in this slot
                                        // and clears any stale sequencer slot.
                                        slot.from_red = false;
                                        slot_codec_mode[ring_idx] = Some((s, CodecMode::OpusRld));
                                        sequencer.clear_slot(s);
                                    }
                                    // A native 5.0 ms (2 sf) or 10.0 ms (4 sf)
                                    // Opus frame arrives as one primary entry
                                    // covering `subframe_count` sequence slots.
                                    let single_native_span = sub_idx == 0
                                        && cursor + sub_len == prim.len()
                                        && parsed.header.subframe_count > 1;
                                    let end_seq = if single_native_span {
                                        let span = parsed.header.subframe_count as u16;
                                        for k in 1..span {
                                            let sk = s.wrapping_add(k);
                                            let kidx = (sk as usize) & (RING_SLOTS - 1);
                                            if opus_ring[kidx].seq == Some(sk) {
                                                opus_ring[kidx].seq = None;
                                                opus_ring[kidx].from_red = false;
                                            }
                                            slot_codec_mode[kidx] = Some((sk, CodecMode::OpusRld));
                                            sequencer.clear_slot(sk);
                                        }
                                        s.wrapping_add(span - 1)
                                    } else {
                                        s
                                    };
                                    if (end_seq.wrapping_sub(latest_rx_seq) as i16) > 0 {
                                        latest_rx_seq = end_seq;
                                    }
                                }
                                cursor += sub_len;
                                continue;
                            }

                            let decoded_ok = if matches!(
                                parsed.header.mode,
                                CodecMode::CompressedLowDelay | CodecMode::OpusRld
                            ) {
                                let payload = &prim[cursor..cursor + sub_len];
                                // Opus payloads already returned in the block
                                // above. Pass a temporary `None` here so
                                // arriving VBR packets do not destroy the
                                // playhead's `opus_decoder` 15-40 ms early
                                // while unplayed Opus frames remain queued in
                                // `opus_ring` (line 2794 drops `opus_decoder`
                                // at the exact playhead pop boundary).
                                let mut non_opus_dec: Option<OpusStreamDecoder> = None;
                                decode_compressed_payload(
                                    payload,
                                    s,
                                    &mut non_opus_dec,
                                    &sequencer,
                                    next_play_seq,
                                    &mut pcm_f32,
                                )
                            } else if parsed.header.mode == CodecMode::RawPcm16 {
                                decode_raw_pcm16_payload(
                                    &prim[cursor..cursor + sub_len],
                                    &mut pcm_f32,
                                )
                            } else {
                                let payload = &prim[cursor..cursor + sub_len];
                                // True 24-bit profile: upper-16-bit LPC plus
                                // the exact 8-bit LSB plane. Falls through to
                                // the legacy 16-bit packer for all other tags.
                                if decode_lossless_pcm24_to_f32(payload, &mut pcm_f32) {
                                    true
                                } else {
                                    if decode_lossless_subframe(payload, &mut pcm_i16).is_ok() {
                                        audioshare_protocol::lpc_lossless::i16_subframe_to_f32(
                                            &pcm_i16,
                                            &mut pcm_f32,
                                        );
                                        true
                                    } else {
                                        false
                                    }
                                }
                            };

                            if decoded_ok {
                                let ring_idx = (s as usize) & (RING_SLOTS - 1);
                                opus_ring[ring_idx].seq = None;
                                opus_ring[ring_idx].from_red = false;
                                sequencer.push_primary(s, &pcm_f32);
                                // Opus payloads returned early above; any
                                // non-Opus fallback subframe inside an OpusRld
                                // packet has 0 ms lookahead (VBR/ADPCM).
                                let effective_mode = if parsed.header.mode == CodecMode::OpusRld {
                                    CodecMode::CompressedLowDelay
                                } else {
                                    parsed.header.mode
                                };
                                slot_codec_mode[ring_idx] = Some((s, effective_mode));
                                if (s.wrapping_sub(latest_rx_seq) as i16) > 0 {
                                    latest_rx_seq = s;
                                }
                            }
                            cursor += sub_len;
                        }

                        // Commit 2 (Phase 2b): Exact Opus RED [P-1]/[P-2].
                        // On Wi-Fi the host piggybacks the two prior packed
                        // Opus packets in the FEC fields. Unpack each tagged
                        // blob into every slot still ahead of the playhead so
                        // two consecutive 10 ms packets play back exactly
                        // instead of falling back to phase-locked CELT PLC.
                        // FEC accounting (loss window + fec_healed_frames) is
                        // intentionally deferred to pop time below: counting
                        // at insertion AND at pop would double-count, and
                        // pop-time matches the ADPCM FEC path exactly.
                        let late_lift = late_drop_cushion_lift_subframes(pkt_max_late_sf, usb_link);
                        if late_lift > 0.0 {
                            late_drop_tracker.credit_expand_from_late_packet(pkt_max_late_sf, usb_link);
                            let now_late = pkt_now;
                            let bt_late =
                                telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                            let hal_margin_late =
                                hal_burst_margin_for_link(last_hal_burst_sf, usb_link);
                            let late_ceiling = effective_link_ceiling(
                                usb_link,
                                bt_late,
                                last_pkt_subframe_count,
                                now_late,
                                &mut scan_shield_until,
                                &mut scan_shield_subframes,
                                last_hal_burst_sf,
                                hal_margin_late,
                            )
                            .max(initial_wifi_floor);
                            adaptive_wifi_subframes =
                                (adaptive_wifi_subframes + late_lift).min(late_ceiling);
                            cushion_hold_until = cushion_hold_until
                                .max(now_late + adaptive_hold_duration(usb_link, 4_000));
                        }

                        if parsed.header.mode == CodecMode::OpusRld {
                            for red_blob in
                                [parsed.fec_n1_payload, parsed.fec_n2_payload]
                            {
                                if red_blob.first() == Some(&TAG_OPUS_RED) {
                                    let _ = audioshare_protocol::opus_codec::unpack_opus_red_blob(
                                        red_blob,
                                        |red_seq, red_payload| {
                                            let delta =
                                                red_seq.wrapping_sub(next_play_seq) as i16;
                                            if delta >= 0
                                                && delta < RING_SLOTS as i16
                                                && !sequencer.has_primary(red_seq)
                                                && red_payload.len() <= MAX_OPUS_NATIVE_FRAME_BYTES
                                            {
                                                let ring_idx =
                                                    (red_seq as usize) & (RING_SLOTS - 1);
                                                let slot = &mut opus_ring[ring_idx];
                                                // Keep a genuine primary or an
                                                // earlier RED copy in place.
                                                if slot.seq != Some(red_seq) {
                                                    slot.data[..red_payload.len()]
                                                        .copy_from_slice(red_payload);
                                                    slot.len = red_payload.len() as u16;
                                                    slot.seq = Some(red_seq);
                                                    slot.from_red = true;
                                                    slot_codec_mode[ring_idx] =
                                                        Some((red_seq, CodecMode::OpusRld));
                                                }
                                            }
                                        },
                                    );
                                }
                            }
                        }
                    }
                    Err(WireError::AuthenticationFailed) => {
                        let count = telemetry.auth_failures.fetch_add(1, Ordering::Relaxed) + 1;
                        // Throttle: one line for the first failure and every
                        // 100th after that, so a hostile peer cannot flood the
                        // 128-entry diagnostics ring from the RX loop.
                        if count == 1 || count.is_multiple_of(100) {
                            audioshare_protocol::diagnostics::warn(
                                "client-auth",
                                format!("authentication failed (count={count}, peer={src_addr})"),
                            );
                        }
                    }
                    Err(WireError::InvalidMagic | WireError::PacketTooShort) => {
                        if is_legacy_v2_packet(&recv_buf[..len]) {
                            let count = telemetry
                                .legacy_v2_packets
                                .fetch_add(1, Ordering::Relaxed)
                                + 1;
                            telemetry.protocol_mismatch.store(true, Ordering::Relaxed);
                            if count == 1 || count.is_multiple_of(100) {
                                audioshare_protocol::diagnostics::warn(
                                    "client-rx",
                                    format!(
                                        "legacy wire v2 (0xA4) packet received (count={count}, peer={src_addr}); peer update required"
                                    ),
                                );
                            }
                        }
                    }
                    Err(_) => {}
                }
                if packets_drained >= 128 {
                    break;
                }
            }
            // Recover from a >= 40 ms live-edge blackout AFTER draining the
            // entire UDP batch so we jump cleanly to the newest buffered window
            // (preserving `effective_target` frames of arriving clumps instead
            // of stalling behind packet #1 of a burst).
            if batch_packets > 0 && !batch_was_dtx {
                let now_jump = latest_pass_now;
                let relock_window_active =
                    medium_blackout_relock_until.is_some_and(|until| now_jump < until);
                if pre_batch_empty_ticks >= 16 || relock_window_active {
                    let scan_shield_active =
                        scan_shield_until.is_some_and(|until| now_jump < until);
                    let hal_margin_jump = hal_burst_margin_for_link(last_hal_burst_sf, usb_link);
                    let current_target_fifo_subframes = fifo_target_subframes(
                        adaptive_wifi_subframes.max(last_hal_burst_sf + hal_margin_jump),
                    ) as i16;
                    let relock_cushion = medium_blackout_relock_cushion(
                        initial_wifi_floor,
                        last_hal_burst_sf,
                        hal_margin_jump,
                    );
                    let relock_target_sf = fifo_target_subframes(relock_cushion) as i16;
                    let fifo_now_subframes =
                        resampler.samples_to_subframes(burst_fifo.available_samples()) as i16;
                    let resync_ahead = resync_ahead_subframes(fifo_now_subframes);
                    let seq_delta_min = batch_min_seq.wrapping_sub(next_play_seq) as i16;
                    let seq_delta_max = batch_max_end_seq.wrapping_sub(next_play_seq) as i16;
                    let pre_batch_rx_silence = pre_batch_audio_rx_instant
                        .map_or(Duration::ZERO, |rx_at| {
                            now_jump.saturating_duration_since(rx_at)
                        });
                    let relock_cooldown_active =
                        medium_blackout_relock_cooldown_until.is_some_and(|until| now_jump < until);
                    let medium_relock = should_relock_medium_blackout(
                        pre_batch_empty_ticks,
                        pre_batch_rx_silence,
                        relock_window_active,
                        pre_blackout_scan_shield_active,
                        relock_cooldown_active,
                        seq_delta_max,
                        relock_target_sf,
                        resync_ahead,
                    );
                    let standard_jump = !medium_relock
                        && should_jump_live_edge_blackout(
                            pre_batch_empty_ticks,
                            pre_batch_latest_rx_seq.wrapping_sub(next_play_seq) as i16,
                            seq_delta_min.max(seq_delta_max),
                            current_target_fifo_subframes,
                            resync_ahead,
                            scan_shield_active,
                        );
                    if medium_relock || standard_jump {
                        if medium_relock {
                            scan_shield_until = None;
                            scan_shield_subframes = 0.0;
                            adaptive_wifi_subframes = relock_cushion;
                            late_drop_tracker.reset();
                            cushion_hold_until = now_jump + adaptive_hold_duration(usb_link, 2_000);
                            medium_blackout_relock_until = None;
                            medium_blackout_relock_cooldown_until =
                                Some(now_jump + MEDIUM_BLACKOUT_RELOCK_COOLDOWN);
                            pre_blackout_scan_shield_active = false;
                        } else if !usb_link {
                            let bt_now =
                                telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                            let stall_span =
                                pre_batch_empty_ticks.max(seq_delta_max.max(0) as u16);
                            let shield_armed = update_scan_shield(
                                bt_now,
                                last_pkt_subframe_count,
                                stall_span,
                                now_jump,
                                &mut scan_shield_until,
                                &mut scan_shield_subframes,
                            );
                            if shield_armed {
                                let ceil = effective_link_ceiling(
                                    usb_link,
                                    bt_now,
                                    last_pkt_subframe_count,
                                    now_jump,
                                    &mut scan_shield_until,
                                    &mut scan_shield_subframes,
                                    last_hal_burst_sf,
                                    hal_margin_jump,
                                );
                                adaptive_wifi_subframes = adaptive_wifi_subframes
                                    .max(scan_shield_subframes)
                                    .min(ceil);
                            }
                        }
                        let effective_target = fifo_target_subframes(
                            adaptive_wifi_subframes.max(last_hal_burst_sf + hal_margin_jump),
                        ) as u16;
                        let window_start = batch_max_end_seq.wrapping_sub(effective_target);
                        let mut target = if (window_start.wrapping_sub(batch_min_seq) as i16) > 0 {
                            window_start
                        } else {
                            batch_min_seq
                        };
                        let mut probe = target;
                        loop {
                            let idx = (probe as usize) & (RING_SLOTS - 1);
                            let has_slot = !sequencer.is_slot_missing(probe)
                                || opus_ring[idx].seq == Some(probe);
                            if has_slot || probe == batch_max_end_seq {
                                target = probe;
                                break;
                            }
                            probe = probe.wrapping_add(1);
                        }
                        if (target.wrapping_sub(next_play_seq) as i16) > 0 {
                            opus_tail.clear();
                            clear_skipped_playhead_slots(
                                next_play_seq,
                                target,
                                &sequencer,
                                &mut opus_ring,
                                &mut slot_codec_mode,
                                &mut opus_decoder,
                            );
                            next_play_seq = target;
                            sequencer.arm_declick();
                            consecutive_empty_ticks = 0;
                            pre_blackout_scan_shield_active = false;
                            late_drop_tracker.reset();
                            last_plc_emit = None;
                            resampler.reset_clock_window();
                        }
                    }
                }
            }
            // The HAL burst must be known before the base target and the
            // prebuffer gate are decided: a Dolby/BT burst is many subframes
            // long, so draining it drops the decoupler far below the normal
            // watermark. Pre-buffer that much extra depth and raise the target
            // by the burst's excess over the two-subframe baseline instead of
            // letting emergency PLC fill the gap at CPU speed.
            #[cfg(target_os = "android")]
            let hal_burst_samples = aaudio_guard
                .as_ref()
                .map(|g| (g.frames_per_burst() as usize) * 2)
                .filter(|&s| s > 0)
                .unwrap_or(480);
            #[cfg(not(target_os = "android"))]
            let hal_burst_samples = desktop_stream
                .as_ref()
                .and_then(|(_, _, _, observed, _)| {
                    let frames = observed.load(Ordering::Relaxed);
                    if frames > 0 {
                        Some(frames * 2)
                    } else {
                        None
                    }
                })
                .unwrap_or(480usize);
            if hal_burst_samples.abs_diff(last_hal_burst_samples) >= 120 {
                last_hal_burst_samples = hal_burst_samples;
                resampler.reset_clock_controller();
                clock_anchor.reset();
            }
            let hal_burst_sf = resampler.samples_to_subframes(hal_burst_samples);
            last_hal_burst_sf = hal_burst_sf;
            let gaming_lock = telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed);
            let hal_margin_sf = hal_burst_margin_for_mode(hal_burst_sf, usb_link, gaming_lock);
            // Detect silent `BurstDecouplerRing` partial/empty underruns from
            // the audio callback (invisible to HAL XRun counts because the
            // callback returns CONTINUE with faded/zero-filled samples). When
            // one happens during active playback, expand the adaptive cushion
            // so the decoupler rises out of the underrun zone (`BurstDecouplerRing`
            // handles the consumer-side recovery fade via `needs_recovery_fade`).
            let cur_ring_underruns = current_ring_underruns!();
            let dtx_or_unready = !stream_initialized
                || !prebuffer_ready
                || telemetry.server_dtx_silent.load(Ordering::Relaxed);
            let ring_underrun_delta = if dtx_or_unready {
                0
            } else {
                cur_ring_underruns.wrapping_sub(last_observed_ring_underruns)
            };
            last_observed_ring_underruns = cur_ring_underruns;
            if ring_underrun_delta > 0 {
                let underrun_ceiling = if usb_link {
                    effective_link_ceiling(
                        usb_link,
                        false,
                        last_pkt_subframe_count,
                        latest_pass_now,
                        &mut scan_shield_until,
                        &mut scan_shield_subframes,
                        hal_burst_sf,
                        hal_margin_sf,
                    )
                    .max(initial_wifi_floor)
                } else {
                    adaptive_ceiling
                };
                let growth_base = adaptive_wifi_subframes.max(hal_burst_sf + hal_margin_sf);
                adaptive_wifi_subframes = (growth_base + 2.0).min(underrun_ceiling);
                cushion_hold_until = latest_pass_now + adaptive_hold_duration(usb_link, 6_000);
            }

            // 4. Multi-Phone Group Sync Alignment + Competitive Gaming Hard-Lock
            let relock_cap_active =
                medium_blackout_relock_until.is_some_and(|until| latest_pass_now < until);
            let effective_adaptive = if relock_cap_active {
                adaptive_wifi_subframes.min(medium_blackout_relock_cushion(
                    initial_wifi_floor,
                    hal_burst_sf,
                    hal_margin_sf,
                ))
            } else {
                adaptive_wifi_subframes
            };
            let base_target = (if gaming_lock {
                gaming_base_target_subframes(last_pkt_subframe_count, jitter_estimate_us)
            } else {
                effective_adaptive
            })
            .max(hal_burst_sf + hal_margin_sf);
            let base_fifo_subframes = fifo_target_subframes(base_target);
            let my_downstream_delay_ms = telemetry
                .downstream_bt_delay_ms
                .load(Ordering::Relaxed)
                .max(fallback_output_delay_ms(
                    telemetry.downstream_hw_delay_ms.load(Ordering::Relaxed),
                ));
            let my_effective_delay_ms =
                effective_unaligned_delay_ms(base_fifo_subframes, my_downstream_delay_ms);
            let target_buf = if gaming_lock {
                base_target
            } else {
                group_sync.aligned_target_subframes(
                    base_target,
                    telemetry.max_group_delay_ms.load(Ordering::Relaxed),
                    my_effective_delay_ms,
                )
            };

            let target_fifo_subframes = fifo_target_subframes(target_buf);
            if target_fifo_subframes + 2 <= prev_clock_target_subframes {
                // Group Sync exit or cushion shrink: reset the in-flight clock
                // error window while preserving `clock_anchor` so smooth
                // exponential decay never loses its setpoint mid-step.
                resampler.reset_clock_window();
                arm_clean_recovery_trim_on_target_drop(
                    prev_clock_target_subframes,
                    target_fifo_subframes,
                    latest_pass_now,
                    &mut clean_recovery_trim_until,
                );
            }
            prev_clock_target_subframes = target_fifo_subframes;

            let mut prebuffer_just_became_ready = false;
            if stream_initialized && !telemetry.server_dtx_silent.load(Ordering::Relaxed) {
                let net_now = (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16)
                    .max(0) as f32;
                let fifo_now = resampler.samples_to_subframes(burst_fifo.available_samples());
                let total_now = net_now + fifo_now;

                let group_extra = target_fifo_subframes.saturating_sub(base_fifo_subframes);
                let target_jumped = target_fifo_subframes >= last_aligned_target_subframes + 4;
                last_aligned_target_subframes = target_fifo_subframes;

                // Sequencer only prebuffers the base floor (4..=11 subframes = 10..=27.5 ms)
                // so `seq_delta` never approaches STREAM_RESYNC_AHEAD_SUBFRAMES (180 subframes).
                if !prebuffer_ready && total_now >= base_fifo_subframes as f32 {
                    prebuffer_ready = true;
                    prebuffer_just_became_ready = true;
                    last_observed_ring_underruns = current_ring_underruns!();
                    telemetry.prebuffer_ready.store(true, Ordering::Relaxed);
                    if burst_fifo.available_samples() == 0 {
                        sequencer.arm_fade_in();
                    } else {
                        sequencer.arm_declick();
                    }
                }

                // If Group Sync requires a deeper cushion (e.g. wired client aligning to
                // a 145 ms Bluetooth peer), inject the lead-in cushion directly into
                // `burst_fifo` (which holds up to 32,768 samples = 136 subframes @ 48kHz)
                // ahead of real audio.
                if prebuffer_ready && group_extra > 0
                    && (burst_fifo.available_samples() == 0 || target_jumped)
                    && (net_now + fifo_now) < target_fifo_subframes as f32
                {
                    let pad_subframes = ((target_fifo_subframes as f32) - (net_now + fifo_now)).max(0.0) as usize;
                    let pad_subframes = pad_subframes.min(group_extra);
                    let pad_samples = resampler.subframes_to_samples(pad_subframes);
                    // If real audio is already queued in `burst_fifo`, append
                    // a 32-frame (~0.67 ms) raised-cosine fade-out tail from
                    // the last pushed sample to zero so mid-stream Group Sync
                    // alignment never steps straight into -90 dBFS dither.
                    if burst_fifo.available_samples() > 0
                        && (last_pushed_sample[0].abs() > 1e-4
                            || last_pushed_sample[1].abs() > 1e-4)
                    {
                        const FADE_OUT_FRAMES: usize = 32;
                        let mut tail = [0.0f32; FADE_OUT_FRAMES * 2];
                        for i in 0..FADE_OUT_FRAMES {
                            let alpha = (i as f32) / (FADE_OUT_FRAMES as f32);
                            let w = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
                            tail[i * 2] = last_pushed_sample[0] * w;
                            tail[i * 2 + 1] = last_pushed_sample[1] * w;
                        }
                        let _ = burst_fifo.push_samples(&tail);
                        last_pushed_sample = [0.0, 0.0];
                    }
                    let mut pad_chunk = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let mut remaining = pad_samples;
                    let mut dither_rng = 0x7F4A_7C15u32;
                    while remaining > 0 {
                        let step = remaining.min(pad_chunk.len()) & !1;
                        if step == 0 {
                            break;
                        }
                        audioshare_protocol::dsp::inject_bluetooth_keepalive_dither(
                            &mut pad_chunk[..step],
                            &mut dither_rng,
                        );
                        let pushed = burst_fifo.push_samples(&pad_chunk[..step]);
                        remaining = remaining.saturating_sub(pushed);
                        if pushed < step {
                            // Ring filled before the whole cushion was
                            // injected. Stop rather than looping forever on a
                            // chunk that can no longer be accepted.
                            break;
                        }
                    }
                    if remaining < pad_samples {
                        // Dither padding is not real audio; fade the first real
                        // subframe in so the sequencer does not click at the
                        // padding/audio boundary.
                        sequencer.arm_fade_in();
                    }
                }

                // A deeper group-sync cushion drains naturally through the
                // output callback after the target shrinks. Never pop from the
                // RX thread: `BurstDecouplerRing` is SPSC and the audio
                // callback is its only consumer, so a second `read_idx` writer
                // can rewind or skip samples. The refill loop stops topping up
                // until the surplus is gone.
            }
            telemetry
                .target_buffer_us
                .store((target_fifo_subframes as u32) * 2500, Ordering::Relaxed);
            telemetry.group_sync_extra_us.store(
                (target_fifo_subframes.saturating_sub(base_fifo_subframes) as u32) * 2500,
                Ordering::Relaxed,
            );
            let one_subframe_samples = resampler.subframes_to_samples(1);
            // Reserve at least one full resampled subframe + margin below the
            // physical ring capacity so high-rate USB DACs (192 / 384 kHz) under
            // Group Sync never enter the refill loop when `push_samples` would
            // truncate the tail of `resampled_out`.
            let fifo_capacity = burst_fifo
                .capacity_samples()
                .saturating_sub(one_subframe_samples.saturating_add(16).max(2));
            // Keep at least `hal_margin_sf` (`7.0 sf` = 17.5 ms on BT/Dolby,
            // `5.0 sf` = 12.5 ms on wired low-latency) above one HAL burst so
            // draining a burst still leaves comfortable capture margin above the
            // emergency WSOLA PLC watermark.
            let fifo_watermark = resampler
                .subframes_to_samples(target_fifo_subframes)
                .max(hal_burst_samples + one_subframe_samples * (hal_margin_sf as usize))
                .min(fifo_capacity);
            // Keep emergency PLC watermark >= one normal wired HAL burst
            // (capped at 2 subframes = 5.0 ms) during healthy playback so huge
            // Dolby/BT callbacks stay safely above the emergency watermark
            // between packets. Once an actual stall is underway
            // (`consecutive_empty_ticks > 0`), lift the emergency floor to one
            // full `hal_burst_samples` so BT A2DP (20 ms) and Dolby (26-40 ms)
            // callbacks receive continuous smooth PLC fade-out instead of
            // 25-50 Hz chopped underruns.
            let plc_emergency_watermark = plc_emergency_watermark_samples(
                resampler.subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES),
                hal_burst_samples,
                one_subframe_samples,
                fifo_watermark,
                consecutive_empty_ticks,
                is_link_jittering(
                    adaptive_wifi_subframes,
                    initial_wifi_floor,
                    hal_burst_sf,
                    hal_margin_sf,
                ),
            );
            last_fifo_watermark = fifo_watermark;
            last_plc_watermark = plc_emergency_watermark;

            // Trim any AP-flushed recovery burst BEFORE popping the first
            // subframe so we never play a single 2.5 ms blip of 200 ms-old
            // audio and immediately refill `burst_fifo` from the live edge.
            if stream_initialized
                && prebuffer_ready
                && !telemetry.server_dtx_silent.load(Ordering::Relaxed)
            {
                let fifo_sf = resampler.samples_to_subframes(burst_fifo.available_samples());
                let mut net_sf = (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq)
                    as i16)
                    .max(0) as f32;
                let old_play_seq = next_play_seq;
                let effective_trim_target =
                    target_buf.max(resampler.samples_to_subframes(fifo_watermark));
                let now_trim = latest_pass_now;
                let mut trimmed_now = false;
                if let Some(deadline) = clean_recovery_trim_until {
                    if fifo_sf <= effective_trim_target + 1.0 || now_trim >= deadline {
                        clean_recovery_trim_until = None;
                        trimmed_now = trim_clean_recovery_backlog_with_hal(
                            latest_rx_seq,
                            &mut next_play_seq,
                            &mut net_sf,
                            fifo_sf,
                            effective_trim_target,
                            last_pkt_subframe_count,
                        );
                    }
                } else {
                    trimmed_now = trim_post_stall_backlog_with_hal(
                        latest_rx_seq,
                        &mut next_play_seq,
                        &mut net_sf,
                        fifo_sf,
                        effective_trim_target,
                        last_pkt_subframe_count,
                        hal_burst_sf,
                    );
                }
                if trimmed_now {
                    next_play_seq = snap_trim_target_to_packet_boundary(
                        old_play_seq,
                        next_play_seq,
                        latest_rx_seq,
                        &sequencer,
                        &opus_ring,
                    );
                    telemetry.backlog_trims.fetch_add(1, Ordering::Relaxed);
                    resampler.reset_clock_window();
                    opus_tail.clear();
                    clear_skipped_playhead_slots(
                        old_play_seq,
                        next_play_seq,
                        &sequencer,
                        &mut opus_ring,
                        &mut slot_codec_mode,
                        &mut opus_decoder,
                    );
                    sequencer.arm_declick();
                }
            }

            let mut did_refill = false;
            while stream_initialized
                && prebuffer_ready
                && !telemetry.server_dtx_silent.load(Ordering::Relaxed)
                && burst_fifo.available_samples() < fifo_watermark
                && burst_fifo
                    .capacity_samples()
                    .saturating_sub(burst_fifo.available_samples())
                    >= one_subframe_samples + 32
            {
                // If the slot at `next_play_seq` has no primary yet (empty OR
                // currently only healed by lossy ADPCM FEC; bit-exact Opus RED
                // sets `has_primary_slot`), wait while the FIFO has at least
                // `plc_emergency_watermark` of real audio and
                // `missing_delta < in_flight_wait`. At the live edge
                // (`missing_delta < 0`), hold and pace concealment at 1.0x DAC
                // speed; for known past gaps (`missing_delta >= 0`), conceal
                // immediately without wall-clock sleep so real packets behind
                // the hole refill the decoupler right away.
                let missing_delta = latest_rx_seq.wrapping_sub(next_play_seq) as i16;
                let in_flight_wait =
                    in_flight_wait_for_cushion(last_pkt_subframe_count, adaptive_wifi_subframes);
                let opus_slot_idx = (next_play_seq as usize) & (RING_SLOTS - 1);
                let has_opus_tail = opus_tail.has_seq(next_play_seq);
                let has_opus_ring = opus_ring[opus_slot_idx].seq == Some(next_play_seq);
                let has_opus_slot = has_opus_tail || has_opus_ring;
                // Unless the OWD gradient indicates a rising queue ramp
                // (`owd_tracker.last_owd_gradient_ms_x10() > 20`, i.e. > 2.0 ms/s),
                // wait for an in-flight primary Opus packet while the FIFO has
                // headroom instead of prematurely consuming Opus RED and dropping
                // the arriving primary as a late arrival. During a rising OWD
                // ramp (e.g. 190 ms ramp), pop bit-exact Opus RED immediately so
                // the FIFO keeps maximum shock-absorber depth.
                let hold_opus_red = should_hold_opus_red_slot(
                    has_opus_tail,
                    has_opus_ring,
                    opus_ring[opus_slot_idx].from_red,
                    owd_tracker.last_owd_gradient_ms_x10(),
                );
                let has_primary_slot =
                    sequencer.has_primary(next_play_seq) || (has_opus_slot && !hold_opus_red);
                let slot_missing = sequencer.is_slot_missing(next_play_seq) && !has_opus_slot;
                let live_edge_miss = slot_missing && missing_delta < 0;
                // A concealed live-edge subframe buys exactly one 2.5 ms DAC
                // slot. Never conceal twice inside the same slot at the live
                // edge, or the playhead would race ahead of the network.
                let plc_pace_ok = last_plc_emit
                    .map(|t| t.elapsed() >= Duration::from_micros(2_500))
                    .unwrap_or(true);
                if !plc_pace_ok && live_edge_miss {
                    break;
                }
                if should_hold_missing_slot(
                    !has_primary_slot,
                    burst_fifo.available_samples(),
                    plc_emergency_watermark,
                    missing_delta,
                    in_flight_wait,
                ) {
                    // Wait for the in-flight primary packet before triggering
                    // WSOLA PLC or consuming lossy FEC/RED.
                    break;
                }
                did_refill = true;
                let quantum_work_start = Instant::now();
                // Playhead-aligned codec-switch detection: arm the 1.0 ms
                // raised-cosine declick splice on the exact transition frame
                // when `next_play_seq` crosses between codecs (e.g. Lossless
                // 0 ms lookahead <-> Opus 2.5 ms lookahead).
                let play_slot_mode = if has_opus_slot {
                    Some(CodecMode::OpusRld)
                } else if !slot_missing {
                    match slot_codec_mode[opus_slot_idx] {
                        Some((seq_tag, mode)) if seq_tag == next_play_seq => Some(mode),
                        _ => last_played_codec_mode,
                    }
                } else {
                    None
                };
                if detect_playhead_codec_switch(&mut last_played_codec_mode, play_slot_mode) {
                    sequencer.arm_declick();
                }

                // Set only when this slot's bytes were recovered from Opus RED
                // so the STATUS_PRIMARY_LOSSLESS arm below can reclassify the
                // frame as FEC recovery instead of new primary audio.
                let mut played_from_red = false;
                let status = if let Some(from_red) = opus_tail.pop_seq(next_play_seq, &mut raw_subframe)
                {
                    played_from_red = from_red;
                    sequencer.finalize_external_frame(&mut raw_subframe, false);
                    STATUS_PRIMARY_LOSSLESS
                } else if has_opus_ring {
                    let slot = &mut opus_ring[opus_slot_idx];
                    let len = slot.len as usize;
                    let from_red = slot.from_red;
                    slot.seq = None;
                    if opus_decoder.is_none() {
                        opus_decoder = OpusStreamDecoder::new();
                    }
                    let mut decoded_ok = opus_decoder
                        .as_mut()
                        .map(|d| {
                            decode_opus_ring_slot(
                                d,
                                next_play_seq,
                                &slot.data[..len],
                                from_red,
                                &mut opus_tail,
                                &mut raw_subframe,
                            )
                        })
                        .unwrap_or(false);
                    if decoded_ok
                        && consecutive_empty_ticks > 0
                        && opus_post_plc_rail_blowup(&raw_subframe)
                    {
                        if let Some(d) = opus_decoder.as_mut() {
                            let _ = d.reset();
                            opus_tail.clear();
                            decoded_ok = decode_opus_ring_slot(
                                d,
                                next_play_seq,
                                &slot.data[..len],
                                from_red,
                                &mut opus_tail,
                                &mut raw_subframe,
                            );
                            if decoded_ok && opus_post_plc_rail_blowup(&raw_subframe) {
                                // Inter-frame delta energy still rails on a fresh decoder;
                                // reset again so poisoned oldBandE does not cascade into
                                // subsequent frames, and conceal this 2.5 ms slot smoothly.
                                let _ = d.reset();
                                opus_tail.clear();
                                decoded_ok = false;
                            }
                            if decoded_ok {
                                sequencer.arm_declick();
                            }
                        }
                    }
                    if decoded_ok {
                        played_from_red = from_red;
                        sequencer.finalize_external_frame(&mut raw_subframe, false);
                        STATUS_PRIMARY_LOSSLESS
                    } else {
                        sequencer.pop_next(next_play_seq, &mut raw_subframe)
                    }
                } else if sequencer.is_slot_missing(next_play_seq)
                    && last_played_codec_mode == Some(CodecMode::OpusRld)
                    && opus_decoder.is_some()
                    && should_advance_client_playhead(STATUS_EMPTY, latest_rx_seq, next_play_seq)
                {
                    // Phase-locked CELT PLC right at the playhead ONLY for real
                    // packet-loss holes behind `latest_rx_seq`. At the live edge
                    // calling `decode_plc` advances `last_seq` and locks out the
                    // resuming real Opus frame.
                    if opus_decoder
                        .as_mut()
                        .map(|d| d.decode_plc(next_play_seq, &mut raw_subframe))
                        .unwrap_or(false)
                    {
                        if opus_tail.last_native_end_seq.is_some() {
                            opus_tail.last_native_end_seq = Some(next_play_seq);
                        }
                        sequencer.finalize_external_frame(&mut raw_subframe, true);
                        STATUS_EMPTY
                    } else {
                        sequencer.pop_next(next_play_seq, &mut raw_subframe)
                    }
                } else {
                    let fifo_sf_now =
                        resampler.samples_to_subframes(burst_fifo.available_samples());
                    let plc_probe_seq = next_play_seq.wrapping_add(128);
                    let expand_hold = !usb_link
                        && !has_primary_slot
                        && !slot_missing
                        && plc_pace_ok
                        && missing_delta < in_flight_wait
                        && sequencer.is_slot_missing(plc_probe_seq)
                        && late_drop_tracker
                            .take_expand_step(fifo_sf_now, adaptive_wifi_subframes);
                    if expand_hold {
                        // Insert 1 smooth WSOLA hold frame without advancing
                        // `next_play_seq` so the physical FIFO grows above the
                        // jitter tail instead of staying trapped in ADPCM FEC.
                        sequencer.pop_next(plc_probe_seq, &mut raw_subframe);
                        opus_decoder = None;
                        opus_tail.clear();
                        // Mark via sentinel so playout match skips advancing `next_play_seq`.
                        u32::MAX
                    } else {
                        let st = sequencer.pop_next(next_play_seq, &mut raw_subframe);
                        if st != STATUS_EMPTY {
                            // Leaving Opus for Lossless/VBR: drop stale Opus state so a
                            // later switch back after >82s cannot hit 16-bit wrap lockout.
                            opus_decoder = None;
                            opus_tail.clear();
                        }
                        st
                    }
                };

                let mut was_live_edge = false;
                match status {
                    STATUS_PRIMARY_LOSSLESS | STATUS_HEALED_BY_FEC => {
                        let is_fec = status == STATUS_HEALED_BY_FEC || played_from_red;
                        let played_seq = next_play_seq;
                        if consecutive_empty_ticks > 0 {
                            resampler.reset_clock_window();
                        }
                        next_play_seq = next_play_seq.wrapping_add(1);
                        consecutive_empty_ticks = 0;
                        pre_blackout_scan_shield_active = false;
                        last_plc_emit = (burst_fifo.available_samples() < plc_emergency_watermark)
                            .then(Instant::now);
                        if is_fec {
                            // Exact Opus RED or ADPCM FEC recovery. Only extend
                            // `cushion_hold_until` on burst heals or elevated loss (>1.5%).
                            late_drop_tracker.record_played_concealed(played_seq);
                            window.record_fec();
                            consecutive_fec_heals = consecutive_fec_heals.saturating_add(1);
                            let elevated_loss =
                                window.last_permille() > ADAPTIVE_DECAY_MAX_FEC_PERMILLE;
                            if consecutive_fec_heals >= 2 || elevated_loss {
                                adaptive_wifi_subframes =
                                    (adaptive_wifi_subframes + 0.45).min(adaptive_ceiling);
                                cushion_hold_until =
                                    quantum_work_start + adaptive_hold_duration(usb_link, 6_000);
                            } else {
                                adaptive_wifi_subframes =
                                    (adaptive_wifi_subframes + 0.15).min(adaptive_ceiling);
                            }
                            telemetry.fec_healed_frames.fetch_add(1, Ordering::Relaxed);
                        } else {
                            late_drop_tracker.record_played_primary(played_seq);
                            consecutive_fec_heals = 0;
                            window.record_primary();
                            telemetry
                                .primary_frames_played
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    STATUS_EMPTY => {
                        // Advance past a real packet-loss hole (`latest >= next`)
                        // and hold at the live edge.
                        if should_advance_client_playhead(
                            STATUS_EMPTY,
                            latest_rx_seq,
                            next_play_seq,
                        ) {
                            late_drop_tracker.record_played_concealed(next_play_seq);
                            next_play_seq = next_play_seq.wrapping_add(1);
                        } else {
                            was_live_edge = true;
                        }
                        consecutive_empty_ticks = consecutive_empty_ticks.saturating_add(1);
                        let now_empty = Instant::now();
                        // Start the real-time pacing window only on live-edge
                        // misses; known past gaps refill immediately.
                        last_plc_emit = if was_live_edge {
                            Some(now_empty)
                        } else {
                            None
                        };
                        // Session high-water mark of the PLC burst length;
                        // fetch_max is a single lock-free op, safe on the RT
                        // refill path.
                        telemetry
                            .max_consecutive_plc
                            .fetch_max(consecutive_empty_ticks, Ordering::Relaxed);
                        window.record_plc();
                        // 2.4GHz burst delay exceeded cushion: expand cushion by
                        // +1.0 subframe, clamped to the route-aware ceiling.
                        let bt_now = !usb_link
                            && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                        cushion_hold_until = now_empty + adaptive_hold_duration(usb_link, 4_000);
                        if consecutive_empty_ticks == 1 {
                            pre_blackout_scan_shield_active =
                                scan_shield_until.is_some_and(|until| now_empty < until);
                        }
                        let rx_silence = last_audio_rx_instant
                            .map_or(Duration::ZERO, |rx_at| {
                                now_empty.saturating_duration_since(rx_at)
                            });
                        let relock_cooldown_active = medium_blackout_relock_cooldown_until
                            .is_some_and(|until| now_empty < until);
                        if should_arm_medium_blackout_relock(
                            consecutive_empty_ticks,
                            rx_silence,
                            pre_blackout_scan_shield_active,
                            relock_cooldown_active,
                        ) {
                            medium_blackout_relock_until =
                                Some(now_empty + MEDIUM_BLACKOUT_RELOCK_WINDOW);
                        }
                        let shield_armed = if usb_link {
                            false
                        } else {
                            update_scan_shield(
                                bt_now,
                                last_pkt_subframe_count,
                                consecutive_empty_ticks,
                                now_empty,
                                &mut scan_shield_until,
                                &mut scan_shield_subframes,
                            )
                        };
                        let wifi_ceiling = effective_link_ceiling(
                            usb_link,
                            bt_now,
                            last_pkt_subframe_count,
                            now_empty,
                            &mut scan_shield_until,
                            &mut scan_shield_subframes,
                            hal_burst_sf,
                            hal_margin_sf,
                        )
                        .max(initial_wifi_floor);
                        let growth_base = adaptive_wifi_subframes.max(hal_burst_sf + hal_margin_sf);
                        adaptive_wifi_subframes = (growth_base + 1.0).min(wifi_ceiling);
                        if shield_armed {
                            scan_shield_clean_windows = 0;
                            // Grow cushion immediately so Hit #1's arriving packet clump is
                            // retained in the FIFO and shields Hits #2..#12 of the scan.
                            adaptive_wifi_subframes =
                                adaptive_wifi_subframes.max(scan_shield_subframes);
                        }
                        telemetry
                            .plc_extrapolated_frames
                            .fetch_add(1, Ordering::Relaxed);
                        if was_live_edge {
                            telemetry.plc_live_frames.fetch_add(1, Ordering::Relaxed);
                        } else {
                            telemetry.plc_gap_frames.fetch_add(1, Ordering::Relaxed);
                        }

                        // If Host disconnected or Wi-Fi dropped for >1000ms (400 PLC
                        // subframes), suspend into clean standby. Allowing a full
                        // second absorbs stock-OS Wi-Fi scans and brief slow-network
                        // stalls without wiping the buffer into a resync glitch.
                        if consecutive_empty_ticks >= 400 {
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                format!(
                                    "PLC burst resync: {} consecutive empty ticks ({:.1}ms), resetting stream at seq {}",
                                    consecutive_empty_ticks,
                                    consecutive_empty_ticks as f32 * 2.5,
                                    next_play_seq
                                ),
                            );
                            prebuffer_ready = false;
                            stream_initialized = false;
                            last_host_state_seq = 0;
                            last_plc_emit = None;
                            owd_tracker.reset();
                            opus_tail.clear();
                            last_audio_rx_instant = None;
                            last_played_codec_mode = None;
                            consecutive_empty_ticks = 0;
                            medium_blackout_relock_until = None;
                            pre_blackout_scan_shield_active = false;
                            late_drop_tracker.reset();
                            trace_tracker.reset_sequence_epoch();
                            reset_on_plc_burst_resync(
                                &telemetry,
                                &mut sequencer,
                                &burst_fifo,
                                &mut resampler,
                                &mut clock_anchor,
                                &mut opus_decoder,
                                &mut opus_ring,
                                &mut slot_codec_mode,
                            );
                            break;
                        }
                    }
                    u32::MAX => {
                        // Cushion-expansion WSOLA hold frame: keep `next_play_seq`
                        // parked so the delayed primary arrives into the grown FIFO.
                        last_plc_emit = Some(Instant::now());
                    }
                    _ => {
                        next_play_seq = next_play_seq.wrapping_add(1);
                        consecutive_empty_ticks = 0;
                    }
                }

                // 1. Apply 3-Band Studio Parametric EQ (0.00ms delay, click-free)
                studio_eq.update_if_changed(
                    telemetry.eq_bass_db_tenths.load(Ordering::Relaxed),
                    telemetry.eq_presence_db_tenths.load(Ordering::Relaxed),
                    telemetry.eq_treble_db_tenths.load(Ordering::Relaxed),
                );
                studio_eq.process(&mut raw_subframe);

                // 2. Apply Spatial Channel Role with smooth matrix blending (zero click)
                let role = audioshare_protocol::sync_and_eq::ChannelRole::from_u8(
                    telemetry.channel_role.load(Ordering::Relaxed),
                );
                role_blender.process_in_place(role, &mut raw_subframe);

                // 3. Apply Audiophile Bauer Headphone Crossfeed with smooth wet/dry ramp
                // (bypass on non-Stereo speaker roles so headphone crossfeed
                // never bleeds opposite channels into Mono/Center/Surround).
                crossfeed.process_with_enable(
                    &mut raw_subframe,
                    role == audioshare_protocol::sync_and_eq::ChannelRole::Stereo
                        && telemetry.enable_binaural_crossfeed.load(Ordering::Relaxed),
                );

                // 3b. Apply Night-Mode Upward Whisper Compressor with smooth bypass release
                night_compressor.process_with_enable(
                    &mut raw_subframe,
                    telemetry.enable_night_mode.load(Ordering::Relaxed),
                );

                let gain_tenths = telemetry.preamp_gain_db_tenths.load(Ordering::Relaxed);
                if gain_tenths != last_gain_db_tenths {
                    last_gain_db_tenths = gain_tenths;
                    limiter.set_gain_db((gain_tenths as f32) / 10.0);
                }
                limiter.process_in_place(&mut raw_subframe);

                // Apply Host Master Volume (0..=100%) with a short per-sample
                // ramp so PC volume keys do not step the waveform.
                let host_vol = (telemetry.host_volume.load(Ordering::Relaxed) as f32) / 100.0;
                apply_host_volume(&mut raw_subframe, &mut smoothed_host_vol, host_vol);

                // Mix optional 1 kHz role-identification ping chime and per-role
                // room-calibration channel check cadence (zero-alloc).
                poll_diagnostic_tone_triggers(
                    &telemetry,
                    role,
                    &mut ping_chime,
                    &mut channel_check,
                    &mut last_channel_check_seq,
                );
                ping_chime.mix_into_subframe(&mut raw_subframe);
                channel_check.mix_into_subframe(&mut raw_subframe);

                // Stereo L/R VU peak meter + legacy max-channel VU percentage.
                let vu_lr = vu_peak_lr_packed(&raw_subframe);
                let (vu_l, vu_r) = unpack_vu_lr(vu_lr);
                telemetry
                    .client_vu_peak_lr_packed
                    .store(vu_lr, Ordering::Relaxed);
                telemetry
                    .client_vu_peak_pct
                    .store(vu_l.max(vu_r), Ordering::Relaxed);

                // Feed 30s PCM16 WAV snapshot ring in 16-subframe (40 ms)
                // batches without blocking the RT path (400 Hz -> 25 Hz RMWs).
                snapshot_batch.push(&raw_subframe, &audio_snapshot);

                // Move the popped subframe through the resampler and into the
                // decoupler before measuring either queue. Measuring first
                // counted this subframe in neither `net_subframes` (the
                // playhead had already advanced) nor `fifo_subframes` (not
                // pushed yet), leaving a permanent -1 subframe bias that the
                // clock loop then "corrected" with negative drift.
                let written_frames = resampler.process(&raw_subframe, &mut resampled_out);
                // Hermite cubic interpolation can overshoot the limiter's
                // ceiling by up to +1.8 dBFS under drift/44.1 kHz conversion;
                // round the inter-sample peaks off before the DAC.
                soft_limit_post_resample(&mut resampled_out[..written_frames * 2]);
                if written_frames > 0 {
                    last_pushed_sample = [
                        resampled_out[written_frames * 2 - 2],
                        resampled_out[written_frames * 2 - 1],
                    ];
                }
                burst_fifo.push_samples(&resampled_out[..written_frames * 2]);

                // Measure true network sequencer queue depth (Host Clock vs Client DAC Clock).
                // The decoupler is filled at the output rate, so convert its
                // sample count through the active base ratio instead of
                // assuming 48 kHz.
                let fifo_subframes = resampler.samples_to_subframes(burst_fifo.available_samples());
                let mut net_subframes = (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq)
                    as i16)
                    .max(0) as f32;
                // Cap the post-stall Hold-Playhead backlog at `target_buf + 6`
                // subframes (15ms) instead of the old +16 (40ms), so 24-bit and
                // 2.4GHz streams never accumulate permanent latency after a
                // Wi-Fi stall. Only the sequencer share can be shortened; the
                // decoupler is already feeding the DAC.
                let old_play_seq = next_play_seq;
                let effective_trim_target =
                    target_buf.max(resampler.samples_to_subframes(fifo_watermark));
                let trimmed_now = if clean_recovery_trim_until.is_some() {
                    false
                } else {
                    trim_post_stall_backlog_with_hal(
                        latest_rx_seq,
                        &mut next_play_seq,
                        &mut net_subframes,
                        fifo_subframes,
                        // A large HAL burst legitimately keeps the decoupler deep
                        // between callbacks. Fast-forwarding that depth would
                        // replay real audio and re-trigger PLC, so measure the cap
                        // against the actual filled watermark instead of the bare
                        // network target.
                        effective_trim_target,
                        last_pkt_subframe_count,
                        hal_burst_sf,
                    )
                };
                if trimmed_now {
                    next_play_seq = snap_trim_target_to_packet_boundary(
                        old_play_seq,
                        next_play_seq,
                        latest_rx_seq,
                        &sequencer,
                        &opus_ring,
                    );
                    telemetry.backlog_trims.fetch_add(1, Ordering::Relaxed);
                    resampler.reset_clock_window();
                    // Invalidate every skipped slot in `sequencer`, `opus_ring`,
                    // `opus_tail`, and `slot_codec_mode`, and warm/reset `opus_decoder`.
                    opus_tail.clear();
                    clear_skipped_playhead_slots(
                        old_play_seq,
                        next_play_seq,
                        &sequencer,
                        &mut opus_ring,
                        &mut slot_codec_mode,
                        &mut opus_decoder,
                    );
                    // Fast-forward skipped real audio; splice the next frame
                    // from the last played sample instead of clicking.
                    sequencer.arm_declick();
                }

                let work_us = quantum_work_start
                    .elapsed()
                    .as_micros()
                    .clamp(1, u32::MAX as u128) as u32;
                if let Some(p95_us) = work_tracker.record(work_us) {
                    telemetry
                        .work_duration_p95_us
                        .store(p95_us, Ordering::Relaxed);
                }

                // Never synthesize more than one live-edge PLC subframe per
                // loop pass without first polling the socket again. Known past
                // holes (`!was_live_edge`) advance and immediately refill from
                // real frames already waiting in the sequencer/Opus ring.
                if status == STATUS_EMPTY && was_live_edge {
                    break;
                }
            }
            if !stream_initialized
                || !prebuffer_ready
                || telemetry.server_dtx_silent.load(Ordering::Relaxed)
            {
                work_tracker.reset();
                telemetry.work_duration_p95_us.store(0, Ordering::Relaxed);
                if refill_diagnostic_tones_during_standby(
                    &telemetry,
                    &mut ping_chime,
                    &mut channel_check,
                    &mut last_channel_check_seq,
                    &mut resampler,
                    &mut resampled_out,
                    &burst_fifo,
                    fifo_watermark,
                    one_subframe_samples,
                    &mut last_pushed_sample,
                ) > 0
                {
                    did_refill = true;
                }
            }
            if prebuffer_just_became_ready {
                last_observed_ring_underruns = current_ring_underruns!();
            }

            let post_refill_now = if did_refill {
                Instant::now()
            } else {
                latest_pass_now
            };

            // Feed the clock-drift controller once per pass, using the planned
            // cushion rather than the decoupler level the output callback just
            // drained. A whole AAudio/CPAL burst (4-20 ms on Bluetooth) makes
            // the instantaneous combined depth look permanently low even when
            // the network clock is locked; see `clock_loop_observation`.
            if stream_initialized
                && prebuffer_ready
                && !telemetry.server_dtx_silent.load(Ordering::Relaxed)
                && consecutive_empty_ticks == 0
            {
                let fifo_subframes = resampler.samples_to_subframes(burst_fifo.available_samples());
                let net_subframes = (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq)
                    as i16)
                    .max(0) as f32;
                telemetry.buffered_audio_us.store(
                    ((net_subframes + fifo_subframes).max(0.0) * 2500.0) as u32,
                    Ordering::Relaxed,
                );
                // Sample on a fixed 2.5 ms cadence. Polling at the socket
                // timeout rate injected fake error spikes; the windowed-mean
                // controller assumes evenly spaced observations.
                if post_refill_now.saturating_duration_since(last_clock_sample)
                    >= Duration::from_micros(2_500)
                {
                    // Advance the deadline instead of resetting to "now" so a
                    // few late passes do not accumulate into a slower sample
                    // cadence. After a long stall (suspend/route change) the
                    // accumulated debt is meaningless, so re-anchor once.
                    last_clock_sample += Duration::from_micros(2_500);
                    if post_refill_now.saturating_duration_since(last_clock_sample)
                        > Duration::from_millis(25)
                    {
                        last_clock_sample = post_refill_now;
                    }
                    let wm_subframes = resampler.samples_to_subframes(fifo_watermark);
                    let pkt_interval_ms = (last_pkt_subframe_count.max(1) as f32) * 2.5;
                    let stall_thresh =
                        Duration::from_secs_f32((pkt_interval_ms + 20.0).max(20.0) / 1000.0);
                    let radio_stalled = !usb_link
                        && last_audio_rx_instant.is_some_and(|rx_at| {
                            post_refill_now.saturating_duration_since(rx_at) >= stall_thresh
                        });
                    // Pause clock updates while a shrunken cushion drains to the
                    // new watermark OR while Wi-Fi packet arrival is stalled so
                    // emptying FIFO during a scan never winds integral error negative.
                    if clean_recovery_trim_until.is_some()
                        || clock_pause_tracker.should_pause(
                            fifo_subframes,
                            wm_subframes,
                            net_subframes,
                            last_pkt_subframe_count,
                            radio_stalled,
                        )
                    {
                        resampler.reset_clock_window();
                    } else {
                        let burst_subframes = resampler.samples_to_subframes(hal_burst_samples);
                        let bundle_mean_sf =
                            (last_pkt_subframe_count.saturating_sub(1) as f32) * 0.5;
                        let raw_setpoint =
                            (wm_subframes - 0.5 * burst_subframes + bundle_mean_sf).max(1.0);
                        let anchor_floor = clock_anchor_floor_subframes(
                            gaming_lock,
                            base_target,
                            initial_wifi_floor,
                            hal_burst_sf,
                            hal_margin_sf,
                            wm_subframes,
                        );
                        let base_setpoint =
                            (anchor_floor - 0.5 * burst_subframes + bundle_mean_sf).max(1.0);
                        let obs = clock_loop_observation(net_subframes, fifo_subframes);
                        resampler.set_low_jitter_fast_acq(
                            jitter_estimate_us < 2000.0
                                && owd_tracker.last_jitter_p95_us() < 4_000
                                && consecutive_empty_ticks == 0,
                        );
                        if let Some(clock_setpoint) = clock_anchor.update(
                            ClockAnchorSample {
                                obs,
                                raw_setpoint,
                                base_setpoint,
                                wm_sf: wm_subframes,
                                hal_burst_sf: burst_subframes,
                                pkt_subframes: last_pkt_subframe_count,
                            },
                            &mut resampler,
                        ) {
                            resampler.update_clock_loop(obs, clock_setpoint);
                        }
                    }
                    let ppm =
                        (((resampler.ratio / resampler.base_ratio) - 1.0) * 1_000_000.0) as i32;
                    telemetry.clock_drift_ppm.store(ppm, Ordering::Relaxed);
                }
            }

            // Publish the adaptive cushion and prebuffer state for the live
            // debug views. The audio path itself never reads these atomics.
            telemetry.adaptive_buffer_us.store(
                (adaptive_wifi_subframes.max(0.0) * 2500.0) as u32,
                Ordering::Relaxed,
            );
            telemetry.scan_shield_active.store(
                is_scan_shield_reported_active(
                    scan_shield_until,
                    scan_shield_subframes,
                    post_refill_now,
                ),
                Ordering::Relaxed,
            );
            telemetry.scan_shield_us.store(
                (scan_shield_subframes.max(0.0) * 2500.0) as u32,
                Ordering::Relaxed,
            );
            telemetry
                .prebuffer_ready
                .store(prebuffer_ready, Ordering::Relaxed);
        }
        trace_batch.flush(&packet_trace);
        snapshot_batch.flush(&audio_snapshot);
        telemetry.work_duration_p95_us.store(0, Ordering::Relaxed);
        if let Some(ref mut k) = active_key {
            k.zeroize();
        }
    }
}

impl Drop for ClientEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

