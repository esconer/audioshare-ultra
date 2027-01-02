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
use audioshare_protocol::bundle::{unpack_bundle, BUNDLE_MAGIC, MAX_BUNDLE_SUBFRAMES};
use audioshare_protocol::crypto::{CipherSuite, SessionKey, AEAD_TAG_LEN, NONCE_SALT_LEN};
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
    is_legacy_v2_packet, local_supported_caps, negotiate_capabilities, CapabilityPacket,
    ClientFeedbackPacket, CodecMode, HostStatePacket, ParsedPacket, WireError, WireHeader,
    CAPABILITY_LEN, CAP_CIPHER_AES128_GCM, CONTROL_FEEDBACK_LEN, CONTROL_FEEDBACK_MAGIC,
    CONTROL_MAGIC_CAPABILITY, HEADER_AAD_LEN, HEADER_LEN, HOST_STATE_LEN, HOST_STATE_MAGIC,
    NOW_PLAYING_HEADER_LEN, NOW_PLAYING_MAGIC, NowPlayingPacket,
    MAC_TAG_LEN,
};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};

#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

const CONTROL_MAGIC_HELLO: &[u8; 8] = b"ASULTRA1";
const CONTROL_MAGIC_BYE: &[u8; 8] = b"ASULBYE1";

/// Pre-keyed ChaCha20-Poly1305 and AES-128-GCM decryptor pair created once at
/// session key setup / swap so RX cipher switching has zero heap allocation and
/// zero key-schedule work on the real-time audio path.
pub(crate) struct RxSessionKeyPair {
    chacha: SessionKey,
    aes: SessionKey,
}

impl RxSessionKeyPair {
    #[inline]
    pub(crate) fn from_base(key: SessionKey) -> Self {
        let chacha = key.with_cipher_suite(CipherSuite::ChaCha20Poly1305);
        let aes = chacha.with_cipher_suite(CipherSuite::Aes128Gcm);
        Self { chacha, aes }
    }

    #[inline]
    pub(crate) fn for_suite(&self, suite: CipherSuite) -> &SessionKey {
        match suite {
            CipherSuite::ChaCha20Poly1305 => &self.chacha,
            CipherSuite::Aes128Gcm => &self.aes,
        }
    }

    #[inline]
    pub(crate) fn zeroize(&mut self) {
        self.chacha.zeroize();
        self.aes.zeroize();
    }
}

/// Parse and decrypt an incoming audio datagram using the pre-keyed cipher pair.
///
/// When `aes_negotiated` is `false` (legacy host or client lacking HW AES),
/// strictly uses `ChaCha20Poly1305` (100% v3 wire behavior).
///
/// When `aes_negotiated` is `true`, tries `*preferred_suite` first (O(1)
/// steady-state fast path) and seamlessly falls back to the alternate suite if
/// authentication fails (e.g., mixed-fleet Party Mode join/leave or ACK race).
/// Both AEADs verify the 128-bit tag before modifying the buffer, so a failed
/// first attempt never corrupts ciphertext for the second attempt.
#[inline]
pub(crate) fn parse_and_decrypt_negotiated<'a>(
    datagram: &'a mut [u8],
    key_pair: Option<&RxSessionKeyPair>,
    aes_negotiated: bool,
    preferred_suite: &mut CipherSuite,
) -> Result<ParsedPacket<'a>, WireError> {
    let (header, has_capability_ext) = WireHeader::decode_with_capability_ext(datagram)?;
    let Some(pair) = key_pair else {
        if header.encrypted {
            return Err(WireError::AuthenticationFailed);
        }
        return ParsedPacket::parse(datagram);
    };
    if !header.encrypted {
        return Err(WireError::AuthenticationFailed);
    }
    let payload_len = (header.primary_len as usize)
        + (header.fec_n1_len as usize)
        + (header.fec_n2_len as usize);
    let payload_end = HEADER_LEN + payload_len;
    let header_16: [u8; HEADER_AAD_LEN] = datagram[..HEADER_AAD_LEN]
        .try_into()
        .map_err(|_| WireError::PacketTooShort)?;
    let salt: [u8; NONCE_SALT_LEN] = datagram[payload_end..payload_end + NONCE_SALT_LEN]
        .try_into()
        .map_err(|_| WireError::PacketTooShort)?;
    let tag: [u8; AEAD_TAG_LEN] = datagram[payload_end + NONCE_SALT_LEN..payload_end + MAC_TAG_LEN]
        .try_into()
        .map_err(|_| WireError::PacketTooShort)?;

    let decrypted = if !aes_negotiated {
        *preferred_suite = CipherSuite::ChaCha20Poly1305;
        pair.chacha.decrypt_audio_in_place(
            &header_16,
            &header,
            &salt,
            &mut datagram[HEADER_LEN..payload_end],
            &tag,
        )
    } else {
        let first = *preferred_suite;
        if pair.for_suite(first).decrypt_audio_in_place(
            &header_16,
            &header,
            &salt,
            &mut datagram[HEADER_LEN..payload_end],
            &tag,
        ) {
            true
        } else {
            let fallback = match first {
                CipherSuite::Aes128Gcm => CipherSuite::ChaCha20Poly1305,
                CipherSuite::ChaCha20Poly1305 => CipherSuite::Aes128Gcm,
            };
            if pair.for_suite(fallback).decrypt_audio_in_place(
                &header_16,
                &header,
                &salt,
                &mut datagram[HEADER_LEN..payload_end],
                &tag,
            ) {
                *preferred_suite = fallback;
                true
            } else {
                false
            }
        }
    };
    if !decrypted {
        return Err(WireError::AuthenticationFailed);
    }

    let p_start = HEADER_LEN;
    let p_end = p_start + header.primary_len as usize;
    let f1_end = p_end + header.fec_n1_len as usize;
    let f2_end = f1_end + header.fec_n2_len as usize;
    Ok(ParsedPacket {
        header,
        has_capability_ext,
        primary_payload: &datagram[p_start..p_end],
        fec_n1_payload: &datagram[p_end..f1_end],
        fec_n2_payload: &datagram[f1_end..f2_end],
    })
}

#[inline]
pub(crate) fn send_capability_probe(
    socket: &UdpSocket,
    dst: SocketAddr,
    active_key: Option<&SessionKey>,
) -> [u8; 16] {
    let probe = CapabilityPacket::new(false, false, local_supported_caps());
    let mut raw = [0u8; CAPABILITY_LEN];
    probe.encode_signed(active_key, &mut raw);
    let _ = socket.send_to(&raw, dst);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&raw[16..32]);
    salt
}

#[inline]
#[allow(dead_code)]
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
    Some(negotiate_capabilities(local_supported_caps(), pkt.cap_bits))
}

#[inline]
pub(crate) fn apply_capability_ack_bound(
    buf: &[u8],
    active_key: Option<&SessionKey>,
    telemetry: &ClientTelemetry,
    pending_probe_salt: &mut Option<[u8; 16]>,
) -> Option<u32> {
    let Some(pkt) = CapabilityPacket::decode_verified(buf, active_key) else {
        telemetry.auth_failures.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if !pkt.is_host || !pkt.is_ack {
        telemetry.auth_failures.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if active_key.is_some() {
        // HMAC already verified above; silently ignore duplicate or reordered
        // ACKs whose salt no longer matches the active pending probe without
        // inflating `auth_failures`.
        let expected = (*pending_probe_salt)?;
        if pkt.session_salt != expected {
            return None;
        }
        *pending_probe_salt = None;
    }
    Some(negotiate_capabilities(local_supported_caps(), pkt.cap_bits))
}

/// Zero-allocation extraction of subframe payload slices from a received packet's
/// `primary_payload`.
///
/// - If `prim` starts with [`BUNDLE_MAGIC`] (`0xB3`), unpacks via
///   [`unpack_bundle`] (zero-alloc, zero-copy) and returns `(count, true)`
///   after verifying the bundle count matches `subframe_count`.
///   Malformed or count-mismatched bundles return `(0, true)` and are dropped cleanly.
/// - Otherwise parses the legacy `[u16 BE len][payload]` sequence in-place and
///   returns `(count, false)`, keeping unbundled packets 100% backward compatible.
#[inline]
pub(crate) fn unpack_primary_subframes<'a>(
    prim: &'a [u8],
    subframe_count: u8,
    out: &mut [&'a [u8]; MAX_BUNDLE_SUBFRAMES],
) -> (usize, bool) {
    if prim.first() == Some(&BUNDLE_MAGIC) {
        return match unpack_bundle(prim) {
            Ok(unpacked) => {
                let n = unpacked.count();
                if n != subframe_count as usize {
                    return (0, true);
                }
                out[..n].copy_from_slice(unpacked.as_slice());
                (n, true)
            }
            Err(_) => (0, true),
        };
    }

    let limit = (subframe_count as usize).min(MAX_BUNDLE_SUBFRAMES);
    let mut cursor = 0usize;
    let mut count = 0usize;
    while count < limit {
        if cursor + 2 > prim.len() {
            break;
        }
        let sub_len = u16::from_be_bytes([prim[cursor], prim[cursor + 1]]) as usize;
        cursor += 2;
        if cursor + sub_len > prim.len() {
            break;
        }
        out[count] = &prim[cursor..cursor + sub_len];
        count += 1;
        cursor += sub_len;
    }
    (count, false)
}


mod adb_bridge;
mod clock_sync;
mod codec_dsp;
mod rebind;
mod rx_core;
mod telemetry;
mod udp_batch;

/// Direct Zero-Dependency Android NDK `libaaudio.so` Hardware MMAP Binding
#[cfg(target_os = "android")]
pub mod android_aaudio;

#[cfg(test)]
mod tests;

use adb_bridge::*;
use clock_sync::*;
use codec_dsp::*;
use rebind::*;
pub use rx_core::{
    plc_pace_min_for_link, BatchJumpOutcome, ClockSampleOutcome, FeedbackWindowOutcome,
    PopDecodeOutcome, ResyncDecision, RxCore, RxCoreConfig, RxTargetPlan, TrimOutcome,
    RX_RESAMPLED_OUT_SAMPLES,
};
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
        group_sync_fractional_pad_samples,
        hal_burst_margin_for_link, hal_burst_margin_for_mode, in_flight_wait_for_cushion,
        in_flight_wait_subframes, is_contiguous_clump_continuation, is_link_jittering,
        late_drop_cushion_lift_subframes, max_backlog_over_target_subframes,
        medium_blackout_relock_cushion, needs_stream_resync, plc_emergency_watermark_samples,
        resync_ahead_subframes, resync_behind_subframes, should_advance_client_playhead,
        should_arm_medium_blackout_relock, should_hold_missing_slot,
        should_jump_live_edge_blackout, should_pause_clock_loop, should_relock_medium_blackout,
        spike_cushion_subframes, spike_cushion_subframes_with_hal, spike_hold_duration,
        trim_clean_recovery_backlog_with_hal, trim_post_stall_backlog_with_hal,
        update_pkt_subframe_count, update_scan_shield, usb_clean_floor_subframes,
        ClockAnchorSample, ClockLoopPauseTracker,
        ClockSetpointAnchor, HwLatencyFilter, LateDropCushionTracker, LossWindow, OwdTracker,
        ADAPTIVE_DECAY_MAX_FEC_PERMILLE, MEDIUM_BLACKOUT_MIN_RX_SILENCE,
        MEDIUM_BLACKOUT_RELOCK_COOLDOWN, MEDIUM_BLACKOUT_RELOCK_EMPTY_TICKS,
        MEDIUM_BLACKOUT_RELOCK_WINDOW, MIN_BACKLOG_OVER_TARGET_SUBFRAMES,
        PLC_EMERGENCY_WATERMARK_SUBFRAMES, SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS,
        SCAN_SHIELD_DECAY_STEP_SUBFRAMES, SCAN_SHIELD_HOLD, SCAN_SHIELD_MAX_SUBFRAMES,
        SCAN_SHIELD_TRIGGER_EMPTY_TICKS, STREAM_RESYNC_AHEAD_SUBFRAMES,
        STREAM_RESYNC_BEHIND_SUBFRAMES, USB_CLEAN_FLOOR_SUBFRAMES, USB_CLEAN_STEPDOWN_WINDOWS,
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
    pub use super::rx_core::{
        plc_pace_min_for_link, BatchJumpOutcome, ClockSampleOutcome, FeedbackWindowOutcome,
        PopDecodeOutcome, ResyncDecision, RxCore, RxCoreConfig, RxTargetPlan, TrimOutcome,
        RX_RESAMPLED_OUT_SAMPLES,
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
        Some(burst.saturating_mul(2).min(capacity.max(burst)))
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
        Some(burst.saturating_mul(2).min(capacity.max(burst)))
    } else {
        // Start Exclusive/Low-Latency streams at hardware double-buffering (2x
        // burst) instead of the old fixed 3x/256: on a 48 kHz phone a 96-frame
        // burst becomes 192 frames (4.0 ms) and a 192-frame burst becomes 384
        // frames (8.0 ms), instead of 288/576 frames. `tune_buffer_on_xrun()`
        // grows by +1 burst up to 4x/effective capacity if the HAL ever reports
        // an XRun, so the lower starting point stays safe.
        Some(burst.saturating_mul(2).max(192).min(capacity.max(burst)))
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
    let target = current_buf_frames.saturating_add(burst_frames).min(max_auto_buf_frames);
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
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn should_skip_bt_route_reopen(
    want_dolby: bool,
    bt_active: bool,
    is_exclusive: bool,
    is_double_buffered: bool,
    opened_by_recent_disconnect: bool,
) -> bool {
    want_dolby
        || (!bt_active && is_exclusive)
        || (bt_active && !is_exclusive && is_double_buffered && opened_by_recent_disconnect)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct CallbackStallWatchdog {
    last_count: u64,
    opened_at: Instant,
    stalled_since: Option<Instant>,
    cooldown_until: Option<Instant>,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl CallbackStallWatchdog {
    const STALL_THRESHOLD: Duration = Duration::from_millis(750);
    const REOPEN_COOLDOWN: Duration = Duration::from_millis(1500);

    fn new(now: Instant) -> Self {
        Self {
            last_count: 0,
            opened_at: now,
            stalled_since: None,
            cooldown_until: None,
        }
    }

    fn on_stream_opened(&mut self, now: Instant, initial_count: u64, from_stall_reopen: bool) {
        self.last_count = initial_count;
        self.opened_at = now;
        self.stalled_since = None;
        self.cooldown_until = if from_stall_reopen {
            Some(now + Self::REOPEN_COOLDOWN)
        } else {
            self.cooldown_until.filter(|&until| until > now)
        };
    }

    fn poll(
        &mut self,
        now: Instant,
        callback_count: u64,
        playback_active: bool,
        fifo_has_audio: bool,
    ) -> bool {
        if callback_count != self.last_count {
            self.last_count = callback_count;
            self.stalled_since = None;
            self.cooldown_until = None;
            return false;
        }
        if !playback_active || !fifo_has_audio {
            self.stalled_since = None;
            return false;
        }
        if now.saturating_duration_since(self.opened_at) < Self::STALL_THRESHOLD {
            return false;
        }
        if self.cooldown_until.is_some_and(|until| now < until) {
            return false;
        }
        let since = *self.stalled_since.get_or_insert(now);
        now.saturating_duration_since(since) >= Self::STALL_THRESHOLD
    }
}

#[inline]
fn reported_scan_shield_telemetry(
    gaming_lock: bool,
    scan_shield_until: Option<Instant>,
    scan_shield_subframes: f32,
    now: Instant,
) -> (bool, u32) {
    if gaming_lock {
        return (false, 0);
    }
    let active = is_scan_shield_reported_active(scan_shield_until, scan_shield_subframes, now);
    let us = (scan_shield_subframes.max(0.0) * 2500.0) as u32;
    (active, us)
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
/// Uses nanosecond `ppoll` on Linux/Android, `poll` on other Unix, and
/// Winsock `select` on Windows.
#[inline]
fn wait_udp_readable(socket: &UdpSocket, timeout: Duration) {
    if timeout.is_zero() {
        return;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ts = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: timeout.subsec_nanos() as libc::c_long,
        };
        let _ = unsafe { libc::ppoll(&mut pfd, 1, &ts, core::ptr::null()) };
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
    wifi_fallback_addr: Arc<Mutex<Option<SocketAddr>>>,
    packet_trace: Arc<Mutex<PacketTraceRing>>,
    audio_snapshot: Arc<Mutex<AudioSnapshotRing>>,
    adb_bridge: Option<AdbTcpClientBridge>,
    rx_handle: Option<std::thread::JoinHandle<()>>,
}

/// Returns `true` when a screen-wake / Doze-exit event should replace the UDP
/// socket: if zero packets have arrived yet, non-DTX inbound traffic has been
/// silent for at least 500 ms, or DTX-silent heartbeats (sent every 200 ms)
/// have been absent for at least 1500 ms. Keeping the live socket on active
/// streams prevents `ACTION_SCREEN_ON` from causing unnecessary port churn.
#[inline]
pub(crate) fn should_rebind_on_wake(
    since_last_packet: Duration,
    dtx_silent_now: bool,
    packets_received: u64,
) -> bool {
    let stale_threshold = if dtx_silent_now {
        Duration::from_millis(1500)
    } else {
        Duration::from_millis(500)
    };
    packets_received == 0 || since_last_packet >= stale_threshold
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
            wake_rebind_seq: AtomicU32::new(0),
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
            now_playing: Mutex::new(None),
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
        if adb_bridge.is_none() {
            let _ = udp_batch::enable_kernel_rx_timestamps(&socket);
            let _ = audioshare_protocol::net_qos::apply_udp_dscp(
                &socket,
                audioshare_protocol::net_qos::DscpClass::default(),
            );
        }
        let mut effective_config = config;
        if let Some(ref bridge) = adb_bridge {
            effective_config.server_addr = bridge.local_udp_addr;
        }

        // Only send the bare unauthenticated HELLO when no PIN is active. With
        // a PIN, the RX loop immediately sends a signed ASULCTR3 feedback
        // packet on its first pass (last_gaming_lock_state = None), so a bare
        // HELLO would be rejected by the host and bump `rejected_handshakes`
        // on every legitimate encrypted connection.
        let initial_cap_probe_salt = {
            let initial_key_guard = session_key.lock().unwrap_or_else(|e| e.into_inner());
            if initial_key_guard.is_none() {
                let _ = socket.send_to(CONTROL_MAGIC_HELLO, effective_config.server_addr);
            }
            send_capability_probe(
                &socket,
                effective_config.server_addr,
                initial_key_guard.as_ref(),
            )
        };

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
        let wifi_fallback_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
        let wifi_fallback_addr_clone = Arc::clone(&wifi_fallback_addr);
        let usb_link_lost = adb_bridge
            .as_ref()
            .map(AdbTcpClientBridge::link_lost_handle)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let adb_bridge_stop = adb_bridge.as_ref().map(AdbTcpClientBridge::stop_handle);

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
                    wifi_fallback_addr_clone,
                    usb_link_lost,
                    adb_bridge_stop,
                    initial_cap_probe_salt,
                );
            })
            .map_err(|e| format!("Failed to spawn client RX thread: {}", e))?;

        // One-shot connect edge log. Never include the PIN itself; only
        // whether one was configured, so a shared report cannot leak it.
        audioshare_protocol::diagnostics::info(
            "client-connect",
            format!(
                "connected to {} (pin={}, target_buffer_subframes={}, effective_floor_subframes={}, dolby={})",
                effective_config.server_addr,
                if clean_pin.is_some() { "set" } else { "none" },
                config.target_buffer_subframes,
                initial_floor_subframes,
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
            wifi_fallback_addr,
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

    /// Request a wake/Doze-exit socket freshness check (rebinds only if RX is stale).
    pub fn request_wake_socket_rebind(&self) {
        self.telemetry.request_wake_socket_rebind();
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
        // Preserve the departing LAN Wi-Fi endpoint for warm-standby cord-pull
        // failover when handing off from Wi-Fi -> USB.
        if !is_usb_or_loopback_addr(current) {
            if let Some(valid_fallback) = plan_usb_to_wifi_failover_target(current) {
                *self
                    .wifi_fallback_addr
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(valid_fallback);
            }
        }
        *self
            .pending_rebind_target
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(planned);
        self.telemetry.request_socket_rebind();
        Some(planned)
    }

    /// Cache or clear the warm-standby LAN Wi-Fi fallback target used for
    /// immediate USB -> Wi-Fi cord-pull failover. Rejects loopback, unspecified,
    /// multicast, broadcast, link-local, and port `0` addresses.
    pub fn set_wifi_fallback_target(&self, addr: Option<SocketAddr>) {
        let validated = addr.and_then(plan_usb_to_wifi_failover_target);
        *self
            .wifi_fallback_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = validated;
    }

    /// Returns the currently cached warm-standby Wi-Fi fallback target, if any.
    pub fn wifi_fallback_target(&self) -> Option<SocketAddr> {
        *self
            .wifi_fallback_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Trigger an immediate warm-standby USB -> Wi-Fi cord-pull failover to the
    /// cached `wifi_fallback_addr`. Returns `None` if no valid LAN fallback is
    /// cached.
    pub fn trigger_usb_to_wifi_failover(&self) -> Option<SocketAddr> {
        let fallback = self
            .wifi_fallback_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .and_then(plan_usb_to_wifi_failover_target)?;
        *self
            .pending_rebind_target
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(fallback);
        self.telemetry.request_socket_rebind();
        Some(fallback)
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
        wifi_fallback_addr: Arc<Mutex<Option<SocketAddr>>>,
        usb_link_lost: Arc<AtomicBool>,
        adb_bridge_stop: Option<adb_bridge::AdbBridgeStopHandle>,
        initial_cap_probe_salt: [u8; 16],
    ) {
        let start_instant = Instant::now();
        let mut rx = RxCore::with_burst_fifo(
            RxCoreConfig::production(
                config.target_buffer_subframes,
                telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0,
            ),
            SAMPLE_RATE,
            Arc::clone(&burst_fifo),
            start_instant,
        );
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
        let trace_epoch = Instant::now();
        let mut trace_tracker = LivePacketTraceTracker::default();
        let mut trace_batch = PacketTraceBatch::default();
        let mut snapshot_batch = AudioSnapshotBatch::new();
        let mut trace_was_enabled = telemetry.packet_trace_enabled.load(Ordering::Relaxed);
        let mut last_audio_codec_mode: Option<CodecMode> = None;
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
        let mut last_pushed_sample: [f32; 2] = [0.0, 0.0];

        let mut recv_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut batch_rx: udp_batch::UdpBatchRx<{ udp_batch::UDP_BATCH_SIZE }> =
            udp_batch::UdpBatchRx::new();
        let mut kernel_rx_clock = udp_batch::KernelRxClock::new();
        let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut raw_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let mut last_feedback = Instant::now();
        let mut last_packet_instant = Instant::now();
        let mut consecutive_send_route_errors: u32 = 0;
        let mut last_socket_rebind: Option<Instant> = None;
        let mut blackout_rebind_backoff = RebindBackoff::default_blackout();
        let mut last_blackout_cap_probe: Option<Instant> = None;
        let mut observed_rebind_seq: u32 = 0;
        let mut observed_wake_rebind_seq: u32 = 0;
        let mut pending_wake_rebind_seq: Option<u32> = None;
        let mut rebind_fast_retry_until: Option<Instant> = None;
        let mut staged_handoff_retry: Option<StagedHandoffRetry> = None;
        let mut usb_failover_exhausted = false;
        let mut cmd_state = RxFeedbackCommandState::new(&startup_options);
        let mut last_host_state_seq: u32 = 0;
        let mut last_now_playing_seq: u32 = 0;
        let mut host_state_rev: u16 = 0;
        #[cfg(target_os = "android")]
        let mut last_hw_latency_poll = Instant::now();
        #[cfg(target_os = "android")]
        let mut hw_latency_filter = HwLatencyFilter::new();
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
        let mut callback_stall_watchdog = CallbackStallWatchdog::new(Instant::now());
        #[cfg(target_os = "android")]
        let mut last_disconnected_reopen: Option<Instant> = None;
        #[cfg(target_os = "android")]
        let mut aaudio_xrun_base: u32 = 0;
        let mut last_fifo_watermark =
            rx.resampler.subframes_to_samples(fifo_target_subframes(rx.initial_wifi_floor));
        let mut last_plc_watermark =
            rx.resampler.subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES);
        let mut smoothed_host_vol: f32 = 1.0;
        let mut last_aligned_target_subframes: usize = fifo_target_subframes(rx.initial_wifi_floor);
        let mut last_hal_burst_samples: usize = 480;
        let mut last_hal_burst_sf: f32 = 2.0;
        let mut last_clock_sample = Instant::now();
        // Strictly monotonic feedback sequence: bound into the AEAD nonce so a
        // captured authenticated feedback packet cannot be replayed.
        let mut feedback_seq: u32 = 0;
        // Keep the RX socket permanently non-blocking. Toggling O_NONBLOCK
        // per packet required an fcntl pair on every pass and, more importantly,
        // made the first `recv_from` of a pass block for up to 1 ms before the
        // decoupler could be refilled. A short `ppoll` below provides the wait
        // when the pipeline is idle instead, so `set_read_timeout` is omitted.
        let _ = socket.set_nonblocking(true);
        // Send the current gaming-lock state on the first pass, then refresh it
        // every two seconds so a restarted host converges even if the client
        // never toggles again.
        let mut last_gaming_feedback = Instant::now();
        // Wall-clock pacing for emergency PLC. A concealed subframe advances
        // the playhead in DAC time, so emitting more than one per 2.5 ms slot
        // makes the playhead race ahead of the network at CPU/socket speed.
        // `None` means no concealment is pending (real/FEC audio or resync).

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
        let mut active_key_pair = active_key.clone().map(RxSessionKeyPair::from_base);
        let mut negotiated_caps: u32 = 0;
        let mut pending_cap_probe_salt: Option<[u8; 16]> = Some(initial_cap_probe_salt);
        let mut preferred_rx_suite = CipherSuite::ChaCha20Poly1305;
        let mut work_tracker = QuantumWorkTracker::new();

        while running.load(Ordering::Relaxed) {
            let mut pass_now = Instant::now();
            let current_key_version = key_version.load(Ordering::Acquire);
            if current_key_version != cached_key_version {
                cached_key_version = current_key_version;
                if let Some(ref mut old_key) = active_key {
                    old_key.zeroize();
                }
                if let Some(ref mut old_pair) = active_key_pair {
                    old_pair.zeroize();
                }
                active_key = session_key
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                active_key_pair = active_key.clone().map(RxSessionKeyPair::from_base);
                negotiated_caps = 0;
                pending_cap_probe_salt = None;
                preferred_rx_suite = CipherSuite::ChaCha20Poly1305;
                last_host_state_seq = 0;

                last_now_playing_seq = 0;

                telemetry.set_now_playing(None);
                last_feedback = pass_now
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or(pass_now);
            }

            macro_rules! prepare_output_reopen {
                () => {{
                    rx.prepare_output_reopen();
                    telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
                }};
            }
            macro_rules! finish_output_reopen {
                () => {{
                    reset_resampler_on_output_reopen(&mut rx.resampler);
                    telemetry.clock_drift_ppm.store(0, Ordering::Relaxed);
                    let was_initialized = rx.stream_initialized;
                    reset_tracking_on_output_reopen(
                        &telemetry,
                        was_initialized,
                        &mut rx.late_drop_tracker,
                        &mut trace_batch,
                        &packet_trace,
                        &mut trace_tracker,
                    );
                    if rx.finish_output_reopen() {
                        let mut drained_from_server = false;
                        for _ in 0..512 {
                            let Ok((len, src_addr)) = socket.recv_from(&mut recv_buf) else {
                                break;
                            };
                            if src_addr != effective_server_addr {
                                continue;
                            }
                            // Preserve control packets (`ASULHST3`, `ASULMET1`, `ASULCAP1`) that
                            // arrived during the audio output reopen window while
                            // discarding stale audio frames. Match the main RX loop: only
                            // verified, non-stale audio/heartbeat frames refresh liveness.
                            if len == HOST_STATE_LEN && &recv_buf[..8] == HOST_STATE_MAGIC {
                                match HostStatePacket::decode_verified(
                                    &recv_buf[..len],
                                    active_key.as_ref(),
                                ) {
                                    Some(host_state) => {
                                        if should_accept_host_state_seq(
                                            last_host_state_seq,
                                            host_state.state_seq,
                                        ) {
                                            last_host_state_seq = host_state.state_seq;
                                            let preset =
                                                StreamPreset::from_u8(host_state.stream_preset);
                                            let qp = host_state.quality_profile.min(4);
                                            telemetry
                                                .latency_preset
                                                .store(preset.as_u8(), Ordering::Relaxed);
                                            telemetry
                                                .gaming_mode_hard_lock
                                                .store(host_state.gaming_lock, Ordering::Relaxed);
                                            clear_superseded_host_sync_commands(&telemetry);
                                            cmd_state
                                                .sync_from_host(preset, host_state.gaming_lock);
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
                            } else if len >= NOW_PLAYING_HEADER_LEN && &recv_buf[..8] == NOW_PLAYING_MAGIC {
                                match NowPlayingPacket::decode_verified(
                                    &recv_buf[..len],
                                    active_key.as_ref(),
                                ) {
                                    Some(np) => {
                                        if should_accept_host_state_seq(last_now_playing_seq, np.seq) {
                                            last_now_playing_seq = np.seq;
                                            if np.title.is_empty() && np.artist.is_empty() {
                                                telemetry.set_now_playing(None);
                                            } else {
                                                telemetry.set_now_playing(Some(ClientNowPlaying {
                                                    title: np.title,
                                                    artist: np.artist,
                                                    is_playing: np.is_playing,
                                                }));
                                            }
                                        }
                                    }
                                    None => {
                                        telemetry.auth_failures.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            } else if len >= 8 && &recv_buf[..8] == CONTROL_MAGIC_CAPABILITY {
                                if let Some(caps) = apply_capability_ack_bound(
                                    &recv_buf[..len],
                                    active_key.as_ref(),
                                    &telemetry,
                                    &mut pending_cap_probe_salt,
                                ) {
                                    negotiated_caps = caps;
                                    if (caps & CAP_CIPHER_AES128_GCM) == 0 {
                                        preferred_rx_suite = CipherSuite::ChaCha20Poly1305;
                                    }
                                }
                            } else if len >= 8
                                && (&recv_buf[..8] == CONTROL_MAGIC_HELLO
                                    || &recv_buf[..8] == CONTROL_FEEDBACK_MAGIC)
                            {
                                continue;
                            } else {
                                let aes_negotiated = (negotiated_caps & CAP_CIPHER_AES128_GCM) != 0;
                                if let Ok(parsed) = parse_and_decrypt_negotiated(
                                    &mut recv_buf[..len],
                                    active_key_pair.as_ref(),
                                    aes_negotiated,
                                    &mut preferred_rx_suite,
                                ) {
                                    if !is_stale_silence_heartbeat(
                                        parsed.header.mode,
                                        was_initialized,
                                        telemetry.server_dtx_silent.load(Ordering::Relaxed),
                                        parsed.header.sequence,
                                        rx.latest_rx_seq,
                                    ) {
                                        drained_from_server = true;
                                    }
                                }
                            }
                        }
                        if drained_from_server {
                            last_packet_instant = Instant::now();
                            rebind_fast_retry_until = None;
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
                    let had_stream = desktop_stream.is_some();
                    if had_stream {
                        *desktop_stream = None;
                    }
                    // Always clear the SPSC burst FIFO while no CPAL consumer callback is running.
                    prepare_output_reopen!();
                    let opened =
                        if let Ok((stream, rate, err, observed_frames, ring_underruns)) =
                            Self::spawn_desktop_output_sink(Arc::clone(&burst_fifo))
                        {
                            rx.resampler.set_output_sample_rate(rate);
                            *desktop_stream =
                                Some((stream, rate, err, observed_frames, ring_underruns));
                            true
                        } else {
                            false
                        };
                    let reopened_now = Instant::now();
                    last_desktop_open_attempt = Some(reopened_now);
                    pass_now = reopened_now;
                    if should_run_output_reopen_lifecycle(had_stream, opened) {
                        finish_output_reopen!();
                    }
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
                let playback_active =
                    rx.stream_initialized && rx.prebuffer_ready && !rx.server_dtx_silent;
                let fifo_has_audio =
                    burst_fifo.available_samples() >= rx.resampler.subframes_to_samples(1).max(1);
                let callback_stalled = aaudio_guard.as_ref().is_some_and(|g| {
                    callback_stall_watchdog.poll(
                        pass_now,
                        g.callback_count(),
                        playback_active,
                        fifo_has_audio,
                    )
                });
                let dolby_changed = want_dolby != last_dolby_state;
                let hard_reason = disconnected || callback_stalled || dolby_changed || retry_due;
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
                let opened_by_recent_disconnect = last_disconnected_reopen.is_some_and(|t| {
                    pass_now.saturating_duration_since(t) <= Duration::from_millis(750)
                });
                // While Dolby is ON, AAudio is already on the shared normal
                // mixer, and when leaving BT for speaker/wired while already on
                // Exclusive MMAP, skip redundant BT route-only reopens and keep
                // `last_bt_active` synced so later transitions stay clean.
                let is_exclusive = aaudio_guard
                    .as_ref()
                    .map(|g| g.is_exclusive())
                    .unwrap_or(false);
                let is_double_buffered = aaudio_guard
                    .as_ref()
                    .map(|g| g.is_double_buffered())
                    .unwrap_or(false);
                let skip_bt_route = should_skip_bt_route_reopen(
                    want_dolby,
                    bt_active,
                    is_exclusive,
                    is_double_buffered,
                    opened_by_recent_disconnect,
                );
                if route_change && skip_bt_route && !hard_reason {
                    last_bt_active = bt_active;
                    last_disconnected_reopen = None;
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
                    } else if callback_stalled {
                        "callback-stall"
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
                             callback_stalled={callback_stalled}, dolby_changed={dolby_changed}, \
                             bt_route_changed={route_change}, retry_due={retry_due}) \
                             dolby={want_dolby} bt_active={bt_active}"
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
                    let had_stream = aaudio_guard.is_some();
                    if let Some(prev_guard) = aaudio_guard.as_ref() {
                        aaudio_xrun_base = aaudio_xrun_base.saturating_add(prev_guard.xrun_count());
                    }
                    *aaudio_guard = None;
                    hw_latency_filter.reset();
                    if had_stream {
                        prepare_output_reopen!();
                    }
                    *aaudio_guard = android_aaudio::AAudioOutputGuard::open_with_mode(
                        Arc::clone(&burst_fifo),
                        want_dolby,
                        bt_active,
                    );
                    let opened = aaudio_guard.is_some();
                    // Re-anchor debounce AFTER the blocking HAL open completes so a
                    // 300+ ms open cannot expire its own 300 ms debounce window.
                    let opened_now = Instant::now();
                    pass_now = opened_now;
                    last_aaudio_open_attempt = Some(opened_now);
                    last_disconnected_reopen = if disconnected && opened {
                        Some(opened_now)
                    } else {
                        None
                    };
                    callback_stall_watchdog.on_stream_opened(
                        opened_now,
                        aaudio_guard
                            .as_ref()
                            .map(|g| g.callback_count())
                            .unwrap_or(0),
                        callback_stalled,
                    );
                    if let Some(guard) = aaudio_guard.as_ref() {
                        rx.resampler.set_output_sample_rate(guard.sample_rate());
                    }
                    if should_run_output_reopen_lifecycle(had_stream, opened) {
                        aaudio_opened_at = opened_now;
                        last_xrun_tune_poll = opened_now;
                        finish_output_reopen!();
                        // The previous route's measurement is no longer valid.
                        // Trigger an immediate feedback report so the host clears
                        // stale BT `max_group_delay_ms` instead of echoing it for
                        // up to 500 ms and injecting spurious Group Sync silence.
                        hw_latency_filter.reset();
                        telemetry.downstream_hw_delay_ms.store(0, Ordering::Relaxed);
                        if let Some(earlier) = opened_now.checked_sub(Duration::from_secs(1)) {
                            last_feedback = earlier;
                        }
                    }
                }
            }

            // Sample the AAudio hardware timestamp twice a second, and poll the
            // XRun buffer tuner every 100 ms during the first 5 s after open so
            // any initial 1x-burst XRun recovers within ~100 ms instead of 500 ms.
            #[cfg(target_os = "android")]
            {
                if aaudio_guard.is_none() {
                    hw_latency_filter.reset();
                } else if pass_now.saturating_duration_since(last_hw_latency_poll)
                    >= Duration::from_millis(500)
                {
                    last_hw_latency_poll = pass_now;
                    if let Some(delay_ms) = aaudio_guard
                        .as_ref()
                        .and_then(|guard| guard.measure_hardware_latency_ms())
                    {
                        let filtered_ms = hw_latency_filter.push(delay_ms);
                        telemetry
                            .downstream_hw_delay_ms
                            .store(filtered_ms, Ordering::Relaxed);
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
            rx.gaming_lock = gaming_lock_now;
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
            let dtx_silent_now = telemetry.server_dtx_silent.load(Ordering::Relaxed);
            let since_last_packet = pass_now.saturating_duration_since(last_packet_instant);
            let pkts_rx_now = telemetry.packets_received.load(Ordering::Relaxed);
            let current_rebind_seq = telemetry.force_rebind_seq.load(Ordering::Acquire);
            let net_change_rebind = current_rebind_seq != observed_rebind_seq;
            let current_wake_rebind_seq = telemetry.wake_rebind_seq.load(Ordering::Acquire);
            let wake_seq_changed = current_wake_rebind_seq != observed_wake_rebind_seq;
            let wake_drain_pending = wake_seq_changed
                && pending_wake_rebind_seq != Some(current_wake_rebind_seq);
            let wake_check_requested = wake_seq_changed && !wake_drain_pending;
            if wake_drain_pending {
                pending_wake_rebind_seq = Some(current_wake_rebind_seq);
            } else if wake_check_requested {
                pending_wake_rebind_seq = None;
            }
            let wake_rebind_needed = wake_check_requested
                && should_rebind_on_wake(since_last_packet, dtx_silent_now, pkts_rx_now);
            let mut wake_keepalive_due = false;
            if wake_check_requested && !wake_rebind_needed {
                observed_wake_rebind_seq = current_wake_rebind_seq;
                wake_keepalive_due = true;
                audioshare_protocol::diagnostics::info(
                    "client-rx",
                    format!(
                        "wake/Doze exit check: stream active (last_pkt={}ms, dtx={}), keeping UDP socket",
                        since_last_packet.as_millis(),
                        dtx_silent_now
                    ),
                );
            }
            let forced_rebind_requested = net_change_rebind || wake_rebind_needed;
            let retry_handoff_due = is_staged_handoff_retry_due(staged_handoff_retry, pass_now);
            let has_wifi_fallback = wifi_fallback_addr
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            let adb_link_lost_now = if has_wifi_fallback {
                usb_link_lost.swap(false, Ordering::AcqRel)
            } else {
                false
            };
            if forced_rebind_requested || adb_link_lost_now || consecutive_send_route_errors == 0 {
                usb_failover_exhausted = false;
            }
            let usb_route_error_failover = should_trigger_usb_route_error_failover(
                has_wifi_fallback,
                rx.usb_link,
                consecutive_send_route_errors,
                staged_handoff_retry,
                usb_failover_exhausted,
            );
            let usb_failover_triggered = (adb_link_lost_now || usb_route_error_failover)
                && (rx.usb_link || effective_server_addr.ip().is_loopback());
            let silence_blackout_now = !dtx_silent_now && since_last_packet >= Duration::from_secs(3);
            if silence_blackout_now {
                last_host_state_seq = 0;
                if last_now_playing_seq != 0 {
                    last_now_playing_seq = 0;
                    telemetry.set_now_playing(None);
                }
            }
            let post_rebind_fast_retry =
                rebind_fast_retry_until.is_some_and(|until| pass_now < until);
            let feedback_interval = if pkts_rx_now == 0
                || silence_blackout_now
                || post_rebind_fast_retry
            {
                Duration::from_millis(150)
            } else {
                Duration::from_millis(500)
            };
            let periodic_due = pass_now.saturating_duration_since(last_feedback) >= feedback_interval;
            if periodic_due
                || forced_rebind_requested
                || wake_keepalive_due
                || retry_handoff_due
                || usb_failover_triggered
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
                let (
                    fec_permille,
                    true_loss_permille,
                    late_drop_permille,
                    jitter_p95_us,
                    owd_gradient_ms_x10,
                    raw_echo_tx_timestamp_us,
                ) = if periodic_due {
                    let now_fb = pass_now;
                    let bt_fb = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                    let out = rx.close_feedback_window(now_fb, bt_fb);
                    trace_batch.flush(&packet_trace);
                    snapshot_batch.flush(&audio_snapshot);
                    last_feedback = now_fb;
                    (
                        out.fec_permille,
                        out.true_loss_permille,
                        out.late_drop_permille,
                        out.jitter_p95_us,
                        out.owd_gradient_ms_x10,
                        out.echo_tx_timestamp_us,
                    )
                } else {
                    (
                        rx.loss_window.last_permille(),
                        rx.loss_window.last_true_loss_permille(),
                        rx.loss_window.last_late_drop_permille(),
                        rx.owd_tracker.last_jitter_p95_us(),
                        rx.owd_tracker.last_owd_gradient_ms_x10(),
                        rx.owd_tracker.last_tx_timestamp_us(),
                    )
                };
                // Suppress stale `echo_tx_timestamp_us` when client-side dwell
                // exceeds ~2 packet intervals (20 ms floor), preventing 50-250 ms
                // RX stalls or Wi-Fi scans from inflating host RTT/2 lip-sync.
                let max_echo_dwell = Duration::from_millis(20).max(Duration::from_micros(
                    u64::from(rx.last_pkt_subframe_count.max(1)) * 2_500 * 2,
                ));
                let echo_tx_timestamp_us = if since_last_packet <= max_echo_dwell {
                    raw_echo_tx_timestamp_us
                } else {
                    0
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
                let raw_hw_delay_ms = fallback_output_delay_ms(
                    telemetry.downstream_hw_delay_ms.load(Ordering::Relaxed),
                );
                let hal_margin_for_fb =
                    hal_burst_margin_for_mode(last_hal_burst_sf, rx.usb_link, gaming_lock_now);
                let (_, base_fifo_for_fb) = rx.compute_base_target(
                    gaming_lock_now,
                    last_hal_burst_sf,
                    hal_margin_for_fb,
                    pass_now,
                );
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
                    true_loss_permille,
                    late_drop_permille,
                    jitter_p95_us,
                    owd_gradient_ms_x10,
                    echo_tx_timestamp_us,
                    auth_tag: [0u8; 16],
                };
                let mut fb_bytes = [0u8; CONTROL_FEEDBACK_LEN];
                fb.encode_signed(active_key.as_ref(), &mut fb_bytes);

                observed_rebind_seq = current_rebind_seq;
                if !wake_drain_pending {
                    observed_wake_rebind_seq = current_wake_rebind_seq;
                }
                let cached_wifi_fallback = *wifi_fallback_addr
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let from_usb_or_loopback =
                    rx.usb_link || effective_server_addr.ip().is_loopback();
                let staged_handoff_target = if forced_rebind_requested || retry_handoff_due {
                    pending_rebind_target
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .filter(|new_target| {
                            if from_usb_or_loopback {
                                plan_usb_to_wifi_failover_target(*new_target).is_some()
                            } else {
                                !effective_server_addr.ip().is_loopback()
                                    && !new_target.ip().is_loopback()
                                    && Self::plan_usb_handoff_target(
                                        effective_server_addr.ip(),
                                        new_target.ip(),
                                    )
                                    .is_some()
                            }
                        })
                } else {
                    None
                }
                .or_else(|| {
                    if usb_failover_triggered {
                        cached_wifi_fallback.and_then(plan_usb_to_wifi_failover_target)
                    } else {
                        None
                    }
                });
                if retry_handoff_due && staged_handoff_target.is_none() {
                    staged_handoff_retry = None;
                }
                let route_error_triggered = consecutive_send_route_errors >= 2;
                let can_rebind = !rx.usb_link && !effective_server_addr.ip().is_loopback();
                let rebind_backoff_delay = blackout_rebind_backoff.current_delay();
                let rebind_due = staged_handoff_target.is_some()
                    || (can_rebind
                        && (forced_rebind_requested
                            || ((route_error_triggered
                                || (silence_blackout_now && !wake_drain_pending))
                                && last_socket_rebind
                                    .map(|t| {
                                        pass_now.saturating_duration_since(t) >= rebind_backoff_delay
                                    })
                                    .unwrap_or(true))));
                if !rebind_due {
                    if post_rebind_fast_retry && active_key.is_none() {
                        let _ = socket.send_to(CONTROL_MAGIC_HELLO, config.server_addr);
                    }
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
                        let cap_probe_due = if silence_blackout_now {
                            let interval = blackout_rebind_backoff.probe_interval_during_blackout();
                            last_blackout_cap_probe
                                .map(|t| pass_now.saturating_duration_since(t) >= interval)
                                .unwrap_or(true)
                        } else {
                            true
                        };
                        if cap_probe_due {
                            if silence_blackout_now {
                                last_blackout_cap_probe = Some(pass_now);
                            }
                            pending_cap_probe_salt = Some(send_capability_probe(&socket, config.server_addr, active_key.as_ref()));
                        }
                    }
                } else {
                    last_socket_rebind = Some(pass_now);
                    if staged_handoff_target.is_some() || forced_rebind_requested {
                        blackout_rebind_backoff.reset();
                        last_blackout_cap_probe = None;
                    } else if route_error_triggered || silence_blackout_now {
                        let _ = blackout_rebind_backoff.next_delay();
                        last_blackout_cap_probe = Some(pass_now);
                    }
                    feedback_seq = feedback_seq.wrapping_add(1).max(1);
                    let bye_seq = feedback_seq;
                    match execute_udp_rebind(
                        Some(&socket),
                        staged_handoff_target,
                        &mut config.server_addr,
                        &mut effective_server_addr,
                        &active_server_addr,
                        &mut rx.usb_link,
                        &mut rx.configured_floor,
                        rx.last_pkt_subframe_count,
                        &mut rx.initial_wifi_floor,
                        &mut rx.adaptive_wifi_subframes,
                        active_key.as_ref(),
                        bye_seq,
                        rebind_client_udp_socket,
                    ) {
                        Ok(new_socket) => {
                            observed_wake_rebind_seq = current_wake_rebind_seq;
                            pending_wake_rebind_seq = None;
                            if staged_handoff_target.is_some() {
                                on_staged_handoff_bind_succeeded(&mut staged_handoff_retry);
                            }
                            usb_failover_exhausted = false;
                            if staged_handoff_target.is_some() && !rx.usb_link {
                                if let Some(ref stop) = adb_bridge_stop {
                                    stop.stop();
                                }
                                let bt_active_now = telemetry
                                    .downstream_bt_delay_ms
                                    .load(Ordering::Relaxed)
                                    > 0;
                                if bt_active_now {
                                    let bt_floor = bt_coex_floor_for_link(rx.configured_floor, true);
                                    let wifi_floor = wifi_floor_for_packet(
                                        bt_floor,
                                        rx.last_pkt_subframe_count,
                                    );
                                    rx.initial_wifi_floor = wifi_floor;
                                    rx.adaptive_wifi_subframes =
                                        rx.adaptive_wifi_subframes.max(wifi_floor);
                                }
                            }
                            socket = new_socket;
                            if !rx.usb_link {
                                let _ = udp_batch::enable_kernel_rx_timestamps(&socket);
                            }
                            kernel_rx_clock.reset();
                            reset_rx_loss_window_on_rebind(&mut rx.loss_window);
                            reset_rx_owd_tracker_on_rebind(&mut rx.owd_tracker);
                            reset_rx_jitter_on_rebind(
                                &mut rx.jitter_estimate_us,
                                &telemetry.network_jitter_us,
                            );
                            if rx.on_udp_rebind_checked(Instant::now()) {
                                telemetry.clock_drift_ppm.store(0, Ordering::Relaxed);
                            }
                            consecutive_send_route_errors = 0;
                            negotiated_caps = 0;
                            preferred_rx_suite = CipherSuite::ChaCha20Poly1305;
                            cmd_state.on_socket_rebound(&telemetry, preset_now);
                            if matches!(fb.requested_mode, 20 | 21) {
                                let _ = telemetry.pending_codec_backend_command.compare_exchange(
                                    0,
                                    fb.requested_mode,
                                    Ordering::Relaxed,
                                    Ordering::Relaxed,
                                );
                            }
                            last_host_state_seq = 0;

                            last_now_playing_seq = 0;

                            telemetry.set_now_playing(None);
                            fb_bytes = build_post_rebind_feedback(
                                fb,
                                &mut feedback_seq,
                                rx.usb_link,
                                gaming_lock_now,
                                rx.last_pkt_subframe_count,
                                rx.adaptive_wifi_subframes,
                                last_hal_burst_sf,
                                raw_hw_delay_ms,
                                bt_delay_ms,
                                active_key.as_ref(),
                            );
                            if active_key.is_none() {
                                let _ = socket.send_to(CONTROL_MAGIC_HELLO, config.server_addr);
                            }
                            let _ = socket.send_to(&fb_bytes, config.server_addr);
                            pending_cap_probe_salt = Some(send_capability_probe(&socket, config.server_addr, active_key.as_ref()));
                            last_feedback = pass_now;
                            rebind_fast_retry_until =
                                Some(pass_now + Duration::from_millis(1200));
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                format!(
                                    "rebound UDP socket after {} (dst={})",
                                    if net_change_rebind {
                                        "forced network-change rebind"
                                    } else if wake_rebind_needed {
                                        "wake/Doze exit stale-socket rebind"
                                    } else if retry_handoff_due {
                                        "staged handoff retry"
                                    } else if usb_failover_triggered {
                                        "USB cord-pull failover"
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
                            if !retry_scheduled && (usb_failover_triggered || retry_handoff_due) && rx.usb_link {
                                usb_failover_exhausted = true;
                            }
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
            let min_refill_free_now = rx.resampler.subframes_to_samples(1) + 32;
            let next_idx_now = (rx.next_play_seq as usize) & (RING_SLOTS - 1);
            let has_opus_tail_now = rx.opus_tail.has_seq(rx.next_play_seq);
            let has_opus_ring_now = rx.opus_ring[next_idx_now].seq == Some(rx.next_play_seq);
            let opus_ready_now = has_opus_tail_now || has_opus_ring_now;
            let hold_opus_red_now = should_hold_opus_red_slot(
                has_opus_tail_now,
                has_opus_ring_now,
                rx.opus_ring[next_idx_now].from_red,
                rx.owd_tracker.last_owd_gradient_ms_x10(),
            );
            let has_primary_now =
                rx.sequencer.has_primary(rx.next_play_seq) || (opus_ready_now && !hold_opus_red_now);
            // Drive the non-blocking poll from the EXACT same predicate the
            // refill loop uses to decide whether it can make progress. If the
            // loop will immediately `break` (slot lacks a primary with real
            // audio still queued), blocking is correct and spinning is not.
            let slot_missing_now = rx.sequencer.is_slot_missing(rx.next_play_seq) && !opus_ready_now;
            let missing_delta_now = rx.latest_rx_seq.wrapping_sub(rx.next_play_seq) as i16;
            let in_flight_wait_now = in_flight_wait_for_cushion(
                rx.last_pkt_subframe_count,
                rx.effective_cushion_subframes(gaming_lock_now, pass_now),
            );
            let live_edge_miss_now = slot_missing_now && missing_delta_now < 0;
            let plc_pace_ok = rx
                .last_plc_emit
                .map(|t| {
                    pass_now.saturating_duration_since(t) >= plc_pace_min_for_link(rx.usb_link)
                })
                .unwrap_or(true);
            let can_refill_now = !should_hold_missing_slot(
                !has_primary_now,
                fifo_avail_now,
                last_plc_watermark,
                missing_delta_now,
                in_flight_wait_now,
            ) && (!live_edge_miss_now || plc_pace_ok);
            let refill_poll = rx.stream_initialized
                && rx.prebuffer_ready
                && fifo_avail_now < last_fifo_watermark
                && fifo_free_now >= min_refill_free_now
                && can_refill_now;

            // When refill does not need the CPU and no outbound commands remain
            // queued, wait at most 1 ms (or 10 ms in standby/DTX) for the
            // socket to become readable instead of spinning on non-blocking
            // recv. Skipping the sleep while outbound commands remain queued
            // flushes multi-command startup/rebind bursts in <0.1 ms instead
            // of waiting 10-30 ms per command.
            let polled_udp = !wake_drain_pending
                && should_poll_udp_socket(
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
                    && (!rx.stream_initialized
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
                !rx.usb_link && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
            let adaptive_ceiling = rx
                .link_ceiling(
                    bt_pass,
                    after_poll_now,
                    last_hal_burst_sf,
                    hal_burst_margin_for_link(last_hal_burst_sf, rx.usb_link),
                )
                .max(rx.initial_wifi_floor);
            // Immediately shed excess cushion when BT disconnects or the 25 s
            // Scan-Burst Shield expires, rather than lingering above the new cap.
            rx.adaptive_wifi_subframes = rx.adaptive_wifi_subframes.min(adaptive_ceiling);

            let mut packets_drained = 0u8;
            let mut raw_rx_drained = 0u16;
            // Only the first audio packet of a drain pass feeds the RFC 3550
            // jitter estimator. A second packet read from the kernel queue a
            // few microseconds later would compare its ~5 µs receive gap
            // against the sender's 5 ms timestamp gap and invent ~5 ms of
            // "jitter" on a perfectly paced link.
            let mut audio_packets_drained = 0u8;
            let pre_batch_empty_ticks = rx.consecutive_empty_ticks;
            let pre_batch_latest_rx_seq = rx.latest_rx_seq;
            let pre_batch_audio_rx_instant = rx.last_audio_rx_instant;
            let mut batch_packets = 0usize;
            let mut batch_was_dtx = false;
            let mut batch_min_seq: u16 = 0;
            let mut batch_max_end_seq: u16 = 0;

            'drain: while raw_rx_drained < 256 && packets_drained < 128 {
                let batch_cap = (256u16 - raw_rx_drained)
                    .min((128u8 - packets_drained) as u16)
                    .min(udp_batch::UDP_BATCH_SIZE as u16) as usize;
                let Ok(batch_len) = batch_rx.recv_batch(&socket, batch_cap) else {
                    break;
                };
                if batch_len == 0 {
                    break;
                }
                for batch_idx in 0..batch_len {
                    let pkt_rx_ts_ns = batch_rx.packet_rx_timestamp_ns(batch_idx);
                    let (recv_buf, src_addr_opt, pkt_truncated) = batch_rx.packet_mut(batch_idx);
                    raw_rx_drained += 1;
                    if pkt_truncated {
                        continue;
                    }
                    let Some(src_addr) = src_addr_opt else {
                        continue;
                    };
                    let len = recv_buf.len();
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
                // Handle authenticated/encrypted Host -> Client Now-Playing metadata (`ASULMET1`)
                if len >= NOW_PLAYING_HEADER_LEN && &recv_buf[..8] == NOW_PLAYING_MAGIC {
                    match NowPlayingPacket::decode_verified(&recv_buf[..len], active_key.as_ref()) {
                        Some(np) => {
                            if should_accept_host_state_seq(last_now_playing_seq, np.seq) {
                                last_now_playing_seq = np.seq;
                                if np.title.is_empty() && np.artist.is_empty() {
                                    telemetry.set_now_playing(None);
                                } else {
                                    telemetry.set_now_playing(Some(ClientNowPlaying {
                                        title: np.title,
                                        artist: np.artist,
                                        is_playing: np.is_playing,
                                    }));
                                }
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
                    if let Some(caps) = apply_capability_ack_bound(
                        &recv_buf[..len],
                        active_key.as_ref(),
                        &telemetry,
                        &mut pending_cap_probe_salt,
                    ) {
                        negotiated_caps = caps;
                        if (caps & CAP_CIPHER_AES128_GCM) == 0 {
                            preferred_rx_suite = CipherSuite::ChaCha20Poly1305;
                        }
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
                let aes_negotiated = (negotiated_caps & CAP_CIPHER_AES128_GCM) != 0;
                match parse_and_decrypt_negotiated(
                    &mut recv_buf[..len],
                    active_key_pair.as_ref(),
                    aes_negotiated,
                    &mut preferred_rx_suite,
                ) {
                    Ok(parsed) => {
                        let base_seq = parsed.header.sequence;
                        if is_stale_silence_heartbeat(
                            parsed.header.mode,
                            rx.stream_initialized,
                            telemetry.server_dtx_silent.load(Ordering::Relaxed),
                            base_seq,
                            rx.latest_rx_seq,
                        ) {
                            continue;
                        }
                        telemetry.protocol_mismatch.store(false, Ordering::Relaxed);
                        let pkt_now = Instant::now();
                        last_packet_instant = pkt_now;
                        rebind_fast_retry_until = None;
                        latest_pass_now = pkt_now;
                        consecutive_send_route_errors = 0;
                        blackout_rebind_backoff.reset();
                        last_blackout_cap_probe = None;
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
                        // DTX heartbeats are not audio: they arrive every
                        // 200 ms and must not feed the RFC 3550 jitter
                        // estimator, which assumes back-to-back 2.5 ms
                        // packets. Gate all telemetry and trace-epoch updates
                        // on `enter_dtx_silence` so stale out-of-order
                        // heartbeats behind `latest_rx_seq` cannot clobber
                        // live audio state.
                        if parsed.header.mode == CodecMode::SilenceHeartbeat {
                            if apply_dtx_heartbeat_telemetry(
                                &mut rx,
                                &telemetry,
                                base_seq,
                                &mut batch_was_dtx,
                                &mut batch_packets,
                                current_ring_underruns!(),
                            ) {
                                trace_batch.flush(&packet_trace);
                                snapshot_batch.flush(&audio_snapshot);
                                trace_tracker.reset_sequence_epoch();
                            }
                            continue;
                        }
                        rx.observe_pkt_subframe_count(parsed.header.subframe_count.max(1));
                        telemetry
                            .codec_mode
                            .store(parsed.header.mode as u8, Ordering::Relaxed);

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

                        // Evaluate stream resync BEFORE feeding the RFC 3550
                        // jitter/spike estimator so a host restart or DTX wake
                        // never feeds a bogus 150 ms timestamp jump into
                        // `spike_cushion_subframes`.
                        let resync_decision = rx.evaluate_packet_resync(
                            base_seq,
                            parsed.header.subframe_count,
                            batch_packets,
                            batch_max_end_seq,
                            pkt_now,
                        );
                        match resync_decision {
                            ResyncDecision::DropLate => {
                                let dropped = parsed.header.subframe_count as u32;
                                telemetry
                                    .late_subframes_dropped
                                    .fetch_add(dropped as u64, Ordering::Relaxed);
                                continue;
                            }
                            ResyncDecision::Resynced {
                                was_dtx,
                                seq_delta,
                                fifo_now_subframes,
                            } => {
                                telemetry.server_dtx_silent.store(false, Ordering::Relaxed);
                                if was_dtx {
                                    batch_was_dtx = true;
                                } else {
                                    telemetry.stream_resyncs.fetch_add(1, Ordering::Relaxed);
                                    last_host_state_seq = 0;

                                    last_now_playing_seq = 0;

                                    telemetry.set_now_playing(None);
                                    audioshare_protocol::diagnostics::warn(
                                        "client-rx",
                                        format!(
                                            "stream resync: seq_delta={} base_seq={} next_play_seq={} fifo_subframes={}",
                                            seq_delta, base_seq, rx.next_play_seq, fifo_now_subframes
                                        ),
                                    );
                                }
                                batch_packets = 0;
                                telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
                                telemetry.clock_drift_ppm.store(0, Ordering::Relaxed);
                                trace_batch.flush(&packet_trace);
                                snapshot_batch.flush(&audio_snapshot);
                                trace_tracker.reset_sequence_epoch();
                            }
                            ResyncDecision::Continue => {
                                if telemetry.server_dtx_silent.swap(false, Ordering::Relaxed) {
                                    batch_was_dtx = true;
                                }
                            }
                        }
                        rx.last_audio_rx_instant = Some(last_packet_instant);

                        // Check whether this packet is a duplicate or already
                        // behind the playhead BEFORE feeding RFC 3550 jitter &
                        // `spike_cushion_subframes`.
                        let pkt_end_seq = base_seq
                            .wrapping_add((parsed.header.subframe_count as u16).saturating_sub(1));
                        let pkt_is_late = (pkt_end_seq.wrapping_sub(rx.next_play_seq) as i16) < 0;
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
                            rx.sequencer.has_primary(base_seq)
                                || (rx.opus_ring[base_idx].seq == Some(base_seq)
                                    && !rx.opus_ring[base_idx].from_red)
                        };
                        let pkt_is_reordered_behind_head =
                            (base_seq.wrapping_sub(rx.latest_rx_seq) as i16) < 0;

                        if !pkt_is_late && !pkt_is_duplicate && !pkt_is_reordered_behind_head {
                            audio_packets_drained = audio_packets_drained.saturating_add(1);
                            let pkt_mono_us = pkt_now
                                .saturating_duration_since(start_instant)
                                .as_micros() as u64;
                            let rx_now_us =
                                kernel_rx_clock.resolve_us(pkt_rx_ts_ns, pkt_mono_us) as u32;
                            let bt_now = !rx.usb_link
                                && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                            let _ = rx.observe_packet_timing(
                                rx_now_us,
                                parsed.header.tx_timestamp_us,
                                audio_packets_drained == 1,
                                bt_now,
                                last_hal_burst_sf,
                                pkt_now,
                                true,
                            );
                            telemetry
                                .network_jitter_us
                                .store(rx.jitter_estimate_us.max(0.0) as u32, Ordering::Relaxed);
                        }

                        // Lazy FEC Decoding: only decode backup frames that
                        // cover missing slots ahead of the DAC playhead.
                        let opus_primary =
                            primary_is_opus(parsed.header.mode, parsed.primary_payload);
                        if !opus_primary
                            && (!parsed.fec_n1_payload.is_empty()
                                || !parsed.fec_n2_payload.is_empty())
                        {
                            heal_packet_fec_with_modes(
                                base_seq,
                                rx.next_play_seq,
                                parsed.fec_n1_payload,
                                parsed.fec_n2_payload,
                                &rx.sequencer,
                                Some(&mut rx.slot_codec_mode),
                            );
                        }

                        let mut pkt_max_late_sf = 0u16;
                        let prim = parsed.primary_payload;
                        let mut subframe_slices: [&[u8]; MAX_BUNDLE_SUBFRAMES] =
                            [&[]; MAX_BUNDLE_SUBFRAMES];
                        let (subframe_slice_count, _was_bundled) = unpack_primary_subframes(
                            prim,
                            parsed.header.subframe_count,
                            &mut subframe_slices,
                        );
                        for (sub_idx_usize, &payload) in
                            subframe_slices[..subframe_slice_count].iter().enumerate()
                        {
                            let sub_idx = sub_idx_usize as u16;
                            let sub_len = payload.len();

                            let s = base_seq.wrapping_add(sub_idx);
                            let seq_delta_to_playhead = s.wrapping_sub(rx.next_play_seq) as i16;
                            if seq_delta_to_playhead < 0 {
                                let native_opus_span = if sub_idx == 0
                                    && subframe_slice_count == 1
                                    && parsed.header.subframe_count > 1
                                    && payload.first() == Some(&TAG_OPUS_RLD)
                                {
                                    parsed.header.subframe_count as u16
                                } else {
                                    1
                                };
                                let (dropped, late_sf) = account_late_primary_entry(
                                    s,
                                    rx.next_play_seq,
                                    native_opus_span,
                                    &mut rx.loss_window,
                                    &mut rx.late_drop_tracker,
                                );
                                telemetry
                                    .late_subframes_dropped
                                    .fetch_add(dropped as u64, Ordering::Relaxed);
                                pkt_max_late_sf = pkt_max_late_sf.max(late_sf);
                                continue;
                            }
                            if seq_delta_to_playhead >= RING_SLOTS as i16
                                || rx.sequencer.has_primary(s)
                            {
                                continue;
                            }

                            if payload.first() == Some(&TAG_OPUS_RLD)
                                && sub_len > MAX_OPUS_NATIVE_FRAME_BYTES
                            {
                                continue;
                            }
                            if rx.is_valid_opus_payload(payload) {
                                let single_native_span = sub_idx == 0
                                    && subframe_slice_count == 1
                                    && parsed.header.subframe_count > 1;
                                rx.store_opus_primary(
                                    s,
                                    payload,
                                    parsed.header.subframe_count,
                                    single_native_span,
                                );
                                continue;
                            }
                            let decoded_ok = if matches!(
                                parsed.header.mode,
                                CodecMode::CompressedLowDelay | CodecMode::OpusRld
                            ) {
                                let mut non_opus_dec: Option<OpusStreamDecoder> = None;
                                decode_compressed_payload(
                                    payload,
                                    s,
                                    &mut non_opus_dec,
                                    &rx.sequencer,
                                    rx.next_play_seq,
                                    &mut pcm_f32,
                                )
                            } else if parsed.header.mode == CodecMode::RawPcm16 {
                                decode_raw_pcm16_payload(payload, &mut pcm_f32)
                            } else if decode_lossless_pcm24_to_f32(payload, &mut pcm_f32) {
                                true
                            } else if decode_lossless_subframe(payload, &mut pcm_i16).is_ok() {
                                audioshare_protocol::lpc_lossless::i16_subframe_to_f32(
                                    &pcm_i16,
                                    &mut pcm_f32,
                                );
                                true
                            } else {
                                false
                            };

                            if decoded_ok {
                                let ring_idx = (s as usize) & (RING_SLOTS - 1);
                                rx.opus_ring[ring_idx].seq = None;
                                rx.opus_ring[ring_idx].from_red = false;
                                rx.sequencer.push_primary(s, &pcm_f32);
                                let effective_mode = if parsed.header.mode == CodecMode::OpusRld {
                                    CodecMode::CompressedLowDelay
                                } else {
                                    parsed.header.mode
                                };
                                rx.slot_codec_mode[ring_idx] = Some((s, effective_mode));
                                if (s.wrapping_sub(rx.latest_rx_seq) as i16) > 0 {
                                    rx.latest_rx_seq = s;
                                }
                            }
                        }

                        if pkt_max_late_sf > 0 {
                            let bt_late =
                                telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                            let hal_margin_late =
                                hal_burst_margin_for_link(last_hal_burst_sf, rx.usb_link);
                            rx.apply_late_drop_lift(
                                pkt_max_late_sf,
                                bt_late,
                                last_hal_burst_sf,
                                hal_margin_late,
                                pkt_now,
                            );
                        }

                        if parsed.header.mode == CodecMode::OpusRld {
                            for red_blob in [parsed.fec_n1_payload, parsed.fec_n2_payload] {
                                if red_blob.first() == Some(&TAG_OPUS_RED) {
                                    let _ = audioshare_protocol::opus_codec::unpack_opus_red_blob(
                                        red_blob,
                                        |red_seq, red_payload| {
                                            rx.store_opus_red(red_seq, red_payload);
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
                    break 'drain;
                }
                }
            }
            // Recover from a >= 40 ms live-edge blackout AFTER draining the
            // entire UDP batch so we jump cleanly to the newest buffered window
            // (preserving `effective_target` frames of arriving clumps instead
            // of stalling behind packet #1 of a burst).
            if batch_packets > 0 && !batch_was_dtx {
                let bt_now_jump = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                let hal_margin_jump = hal_burst_margin_for_link(last_hal_burst_sf, rx.usb_link);
                let _ = rx.evaluate_batch_jump(
                    pre_batch_empty_ticks,
                    pre_batch_latest_rx_seq,
                    pre_batch_audio_rx_instant,
                    batch_min_seq,
                    batch_max_end_seq,
                    bt_now_jump,
                    last_hal_burst_sf,
                    hal_margin_jump,
                    latest_pass_now,
                );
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
                rx.resampler.reset_clock_controller();
                telemetry.clock_drift_ppm.store(0, Ordering::Relaxed);
                rx.clock_anchor.reset();
                rx.clock_pause_tracker.reset();
            }
            let hal_burst_sf = rx.resampler.samples_to_subframes(hal_burst_samples);
            last_hal_burst_sf = hal_burst_sf;
            let gaming_lock = telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed);
            rx.gaming_lock = gaming_lock;
            let hal_margin_sf = hal_burst_margin_for_mode(hal_burst_sf, rx.usb_link, gaming_lock);
            // Detect silent `BurstDecouplerRing` partial/empty underruns from
            // the audio callback (invisible to HAL XRun counts because the
            // callback returns CONTINUE with faded/zero-filled samples). When
            // one happens during active playback, expand the adaptive cushion
            // so the decoupler rises out of the underrun zone (`BurstDecouplerRing`
            // handles the consumer-side recovery fade via `needs_recovery_fade`).
            let cur_ring_underruns = current_ring_underruns!();
            let bt_now_target = telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
            rx.observe_ring_underruns(
                cur_ring_underruns,
                bt_now_target,
                hal_burst_sf,
                hal_margin_sf,
                latest_pass_now,
            );

            // 4. Multi-Phone Group Sync Alignment + Competitive Gaming Hard-Lock
            let (base_target, base_fifo_subframes) =
                rx.compute_base_target(gaming_lock, hal_burst_sf, hal_margin_sf, latest_pass_now);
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

            let group_sync_active = !gaming_lock && target_buf > base_target + 0.01;
            let target_fifo_subframes = fifo_target_subframes(target_buf);
            let target_plan = rx.finalize_target_plan(
                hal_burst_samples,
                hal_burst_sf,
                hal_margin_sf,
                base_target,
                base_fifo_subframes,
                target_buf,
                target_fifo_subframes,
                latest_pass_now,
                true,
            );

            let mut prebuffer_just_became_ready = false;
            if rx.stream_initialized && !telemetry.server_dtx_silent.load(Ordering::Relaxed) {
                let net_now = rx.net_subframes();
                let fifo_now = rx.fifo_subframes();

                let target_jumped = target_fifo_subframes >= last_aligned_target_subframes + 4;
                last_aligned_target_subframes = target_fifo_subframes;

                // Sequencer only prebuffers the base floor (4..=11 subframes = 10..=27.5 ms)
                // so `seq_delta` never approaches STREAM_RESYNC_AHEAD_SUBFRAMES (180 subframes).
                if rx.maybe_become_prebuffer_ready(
                    hal_burst_sf,
                    hal_margin_sf,
                    base_fifo_subframes,
                    current_ring_underruns!(),
                ) {
                    prebuffer_just_became_ready = true;
                    telemetry.prebuffer_ready.store(true, Ordering::Relaxed);
                }

                // If Group Sync requires a deeper cushion (e.g. wired client aligning to
                // a 145 ms Bluetooth peer), inject the lead-in cushion directly into
                // `burst_fifo` (which holds up to 32,768 samples = 136 subframes @ 48kHz)
                // ahead of real audio.
                if rx.prebuffer_ready
                    && group_sync_active
                    && (rx.burst_fifo.available_samples() == 0 || target_jumped)
                    && (net_now + fifo_now) < target_buf
                {
                    let one_sf_samples = rx.resampler.subframes_to_samples(1) as f32;
                    let pad_samples = group_sync_fractional_pad_samples(
                        target_buf,
                        base_target,
                        net_now,
                        fifo_now,
                        one_sf_samples,
                    );
                    // If real audio is already queued in `burst_fifo`, append
                    // a 32-frame (~0.67 ms) raised-cosine fade-out tail from
                    // the last pushed sample to zero so mid-stream Group Sync
                    // alignment never steps straight into -90 dBFS dither.
                    if rx.burst_fifo.available_samples() > 0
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
                        let _ = rx.burst_fifo.push_samples(&tail);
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
                        let pushed = rx.burst_fifo.push_samples(&pad_chunk[..step]);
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
                        rx.sequencer.arm_fade_in();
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
            let one_subframe_samples = target_plan.one_subframe_samples;
            let fifo_watermark = target_plan.fifo_watermark;
            // Keep emergency PLC watermark >= one normal wired HAL burst
            // (capped at 2 subframes = 5.0 ms) during healthy playback so huge
            // Dolby/BT callbacks stay safely above the emergency watermark
            // between packets. Once an actual stall is underway
            // (`consecutive_empty_ticks > 0`), lift the emergency floor to one
            // full `hal_burst_samples` so BT A2DP (20 ms) and Dolby (26-40 ms)
            // callbacks receive continuous smooth PLC fade-out instead of
            // 25-50 Hz chopped underruns.
            let plc_emergency_watermark = target_plan.plc_emergency_watermark;
            last_fifo_watermark = fifo_watermark;
            last_plc_watermark = plc_emergency_watermark;

            // Trim any AP-flushed recovery burst BEFORE popping the first
            // subframe so we never play a single 2.5 ms blip of 200 ms-old
            if rx.try_trim_backlog(&target_plan, latest_pass_now, true).is_some() {
                telemetry.backlog_trims.fetch_add(1, Ordering::Relaxed);
            }

            let mut did_refill = false;
            while rx.stream_initialized
                && rx.prebuffer_ready
                && !rx.server_dtx_silent
                && rx.burst_fifo.available_samples() < fifo_watermark
                && rx
                    .burst_fifo
                    .capacity_samples()
                    .saturating_sub(rx.burst_fifo.available_samples())
                    >= one_subframe_samples + 32
            {
                let plc_pace_ok = rx
                    .last_plc_emit
                    .map(|t| t.elapsed() >= plc_pace_min_for_link(rx.usb_link))
                    .unwrap_or(true);
                let bt_now = !rx.usb_link
                    && telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) > 0;
                let quantum_work_start = Instant::now();
                let outcome = rx.pop_and_decode_subframe(
                    &target_plan,
                    bt_now,
                    plc_pace_ok,
                    quantum_work_start,
                    &mut raw_subframe,
                );
                let PopDecodeOutcome::Popped {
                    status,
                    was_live_edge,
                    is_fec,
                    consecutive_empty_ticks,
                    plc_burst_resynced,
                    ..
                } = outcome
                else {
                    break;
                };
                did_refill = true;

                match status {
                    STATUS_PRIMARY_LOSSLESS | STATUS_HEALED_BY_FEC => {
                        if is_fec {
                            telemetry.fec_healed_frames.fetch_add(1, Ordering::Relaxed);
                        } else {
                            telemetry
                                .primary_frames_played
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    STATUS_EMPTY => {
                        telemetry
                            .max_consecutive_plc
                            .fetch_max(consecutive_empty_ticks, Ordering::Relaxed);
                        telemetry
                            .plc_extrapolated_frames
                            .fetch_add(1, Ordering::Relaxed);
                        if was_live_edge {
                            telemetry.plc_live_frames.fetch_add(1, Ordering::Relaxed);
                        } else {
                            telemetry.plc_gap_frames.fetch_add(1, Ordering::Relaxed);
                        }
                        if plc_burst_resynced {
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                format!(
                                    "PLC burst resync: {} consecutive empty ticks ({:.1}ms), resetting stream at seq {}",
                                    consecutive_empty_ticks,
                                    consecutive_empty_ticks as f32 * 2.5,
                                    rx.next_play_seq
                                ),
                            );
                            last_host_state_seq = 0;

                            last_now_playing_seq = 0;

                            telemetry.set_now_playing(None);
                            trace_tracker.reset_sequence_epoch();
                            reset_on_plc_burst_resync(
                                &telemetry,
                                &mut rx.sequencer,
                                &rx.burst_fifo,
                                &mut rx.resampler,
                                &mut rx.clock_anchor,
                                &mut rx.opus_decoder,
                                &mut rx.opus_ring,
                                &mut rx.slot_codec_mode,
                            );
                            rx.complete_plc_burst_resync();
                            break;
                        }
                    }
                    _ => {}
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

                // Apply Host Master Volume (0..=100%) with a short per-sample ramp
                let host_vol = (telemetry.host_volume.load(Ordering::Relaxed) as f32) / 100.0;
                apply_host_volume(&mut raw_subframe, &mut smoothed_host_vol, host_vol);

                // Mix optional 1 kHz role-identification ping chime and channel check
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

                // Feed 30s PCM16 WAV snapshot ring in 16-subframe (40 ms) batches.
                snapshot_batch.push(&raw_subframe, &audio_snapshot);

                let (written_frames, _pushed) = rx.resample_and_push(&raw_subframe);
                if written_frames > 0 {
                    last_pushed_sample = [
                        rx.resampled_out[written_frames * 2 - 2],
                        rx.resampled_out[written_frames * 2 - 1],
                    ];
                }

                if rx.try_trim_backlog(&target_plan, quantum_work_start, false).is_some() {
                    telemetry.backlog_trims.fetch_add(1, Ordering::Relaxed);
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

                if status == STATUS_EMPTY && was_live_edge {
                    break;
                }
            }
            if !rx.stream_initialized || !rx.prebuffer_ready || rx.server_dtx_silent {
                work_tracker.reset();
                telemetry.work_duration_p95_us.store(0, Ordering::Relaxed);
                if refill_diagnostic_tones_during_standby(
                    &telemetry,
                    &mut ping_chime,
                    &mut channel_check,
                    &mut last_channel_check_seq,
                    &mut rx.resampler,
                    &mut rx.resampled_out,
                    &rx.burst_fifo,
                    fifo_watermark,
                    one_subframe_samples,
                    &mut last_pushed_sample,
                ) > 0
                {
                    did_refill = true;
                }
            }
            if prebuffer_just_became_ready {
                rx.last_observed_ring_underruns = current_ring_underruns!();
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
            if rx.stream_initialized
                && rx.prebuffer_ready
                && !rx.server_dtx_silent
                && rx.consecutive_empty_ticks == 0
            {
                let fifo_subframes = rx.fifo_subframes();
                let net_subframes = rx.net_subframes();
                telemetry.buffered_audio_us.store(
                    ((net_subframes + fifo_subframes).max(0.0) * 2500.0) as u32,
                    Ordering::Relaxed,
                );
                // Sample on a fixed 2.5 ms cadence.
                if post_refill_now.saturating_duration_since(last_clock_sample)
                    >= Duration::from_micros(2_500)
                {
                    last_clock_sample += Duration::from_micros(2_500);
                    if post_refill_now.saturating_duration_since(last_clock_sample)
                        > Duration::from_millis(25)
                    {
                        last_clock_sample = post_refill_now;
                    }
                    let wm_subframes = rx.resampler.samples_to_subframes(fifo_watermark);
                    let burst_subframes = rx.resampler.samples_to_subframes(hal_burst_samples);
                    let clock_target_sf = if group_sync_active {
                        target_buf.clamp(base_fifo_subframes as f32, 120.0)
                    } else {
                        wm_subframes
                    };
                    let _ = rx.step_clock_sample_with_group_sync(
                        gaming_lock,
                        base_target,
                        burst_subframes,
                        hal_margin_sf,
                        wm_subframes,
                        clock_target_sf,
                        group_sync_active,
                        post_refill_now,
                    );
                    let ppm = rx.effective_ratio_ppm();
                    telemetry.clock_drift_ppm.store(ppm, Ordering::Relaxed);
                }
            }

            // Publish the adaptive cushion and prebuffer state for the live
            // debug views. The audio path itself never reads these atomics.
            telemetry.adaptive_buffer_us.store(
                (rx.effective_cushion_subframes(gaming_lock, post_refill_now)
                    .max(0.0)
                    * 2500.0) as u32,
                Ordering::Relaxed,
            );
            let (scan_shield_active, scan_shield_us) = reported_scan_shield_telemetry(
                gaming_lock,
                rx.scan_shield_until,
                rx.scan_shield_subframes,
                post_refill_now,
            );
            telemetry
                .scan_shield_active
                .store(scan_shield_active, Ordering::Relaxed);
            telemetry
                .scan_shield_us
                .store(scan_shield_us, Ordering::Relaxed);
            telemetry
                .prebuffer_ready
                .store(rx.prebuffer_ready, Ordering::Relaxed);
        }
        trace_batch.flush(&packet_trace);
        snapshot_batch.flush(&audio_snapshot);
        telemetry.work_duration_p95_us.store(0, Ordering::Relaxed);
        if let Some(ref mut k) = active_key {
            k.zeroize();
        }
        if let Some(ref mut pair) = active_key_pair {
            pair.zeroize();
        }
    }
}

impl Drop for ClientEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Applies DTX silence state/telemetry updates only when `rx.enter_dtx_silence(base_seq)`
/// accepts the heartbeat (ignoring stale out-of-order heartbeats behind `latest_rx_seq`).
/// Returns `true` if the heartbeat was accepted.
#[inline]
pub(crate) fn apply_dtx_heartbeat_telemetry(
    rx: &mut RxCore,
    telemetry: &ClientTelemetry,
    base_seq: u16,
    batch_was_dtx: &mut bool,
    batch_packets: &mut usize,
    ring_underruns: u32,
) -> bool {
    if !rx.enter_dtx_silence(base_seq) {
        return false;
    }
    telemetry
        .codec_mode
        .store(CodecMode::SilenceHeartbeat as u8, Ordering::Relaxed);
    telemetry.server_dtx_silent.store(true, Ordering::Relaxed);
    *batch_was_dtx = true;
    *batch_packets = 0;
    telemetry.buffered_audio_us.store(0, Ordering::Relaxed);
    telemetry.client_vu_peak_pct.store(0, Ordering::Relaxed);
    telemetry.client_vu_peak_lr_packed.store(0, Ordering::Relaxed);
    telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
    telemetry.clock_drift_ppm.store(0, Ordering::Relaxed);
    rx.last_observed_ring_underruns = ring_underruns;
    true
}

#[cfg(test)]
mod aaudio_overflow_tests {
    use super::*;

    #[test]
    fn aaudio_burst_and_tuner_saturate_without_overflow() {
        let burst = i32::MAX / 2 + 10;
        let cap = i32::MAX;
        assert_eq!(aaudio_buffer_frames_for_profile(burst, cap, true), Some(i32::MAX));
        assert_eq!(aaudio_buffer_frames_for_raw_burst(burst, cap), Some(burst));
        assert_eq!(aaudio_buffer_frames_for_raw_burst(burst, i32::MAX - 5), Some(burst));

        let mut last_xruns = 0u32;
        assert_eq!(
            aaudio_latency_tuner_growth(1, &mut last_xruns, false, burst, burst, i32::MAX),
            Some((burst, i32::MAX))
        );
        assert_eq!(last_xruns, 1);

        let mut last_xruns2 = 0u32;
        assert_eq!(
            aaudio_latency_tuner_growth(1, &mut last_xruns2, false, i32::MAX, 100, i32::MAX),
            Some((100, i32::MAX))
        );
        assert_eq!(last_xruns2, 1);
    }
}
