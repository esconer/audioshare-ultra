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
    is_legacy_v2_packet, ClientFeedbackPacket, CodecMode, HostStatePacket, ParsedPacket, WireError,
    CONTROL_FEEDBACK_LEN, CONTROL_FEEDBACK_MAGIC, HOST_STATE_LEN, HOST_STATE_MAGIC,
};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};

#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

const CONTROL_MAGIC_HELLO: &[u8; 8] = b"ASULTRA1";
const CONTROL_MAGIC_BYE: &[u8; 8] = b"ASULBYE1";

#[derive(Debug, Clone, Copy)]
pub struct ClientConfig {
    pub server_addr: SocketAddr,
    pub target_buffer_subframes: f32,
    pub preamp_gain_db: f32,
    /// Android only: open the shared mixer path so OEM post-processing
    /// (Dolby Atmos, Dirac, system equalizers) can process the stream.
    /// `false` asks AAudio for the raw low-latency path and explicitly
    /// disables spatialization. Ignored by the desktop CPAL sink.
    pub dolby_effects: bool,
}

/// Optional DSP, gaming-lock, and codec-backend settings seeded atomically into
/// [`ClientTelemetry`] before the RX thread starts, avoiding a startup race
/// where initial feedback packets advertise default state.
#[derive(Debug, Clone, Copy)]
pub struct ClientStartupOptions {
    pub eq_bass_db_tenths: i32,
    pub eq_presence_db_tenths: i32,
    pub eq_treble_db_tenths: i32,
    pub channel_role: u8,
    pub enable_binaural_crossfeed: bool,
    pub enable_night_mode: bool,
    pub gaming_mode_hard_lock: bool,
    /// Compressed-codec backend command sent at startup (`21` = Opus RLD).
    pub default_codec_backend_command: u8,
    /// High-level streaming preset (`Balanced`, `Gaming`, `Audiophile`).
    pub latency_preset: StreamPreset,
    /// Optional initial quality profile command (`1..=5`, `0` = no change)
    /// applied on connect and restored on socket-rebind reconnect.
    pub initial_quality_cmd: u8,
    /// Optional initial compressed bitrate command (`30..=34`, `0` = no change)
    /// applied on connect and restored on socket-rebind reconnect.
    pub initial_bitrate_cmd: u8,
}

impl Default for ClientStartupOptions {
    fn default() -> Self {
        Self {
            eq_bass_db_tenths: 0,
            eq_presence_db_tenths: 0,
            eq_treble_db_tenths: 0,
            channel_role: 0,
            enable_binaural_crossfeed: false,
            enable_night_mode: false,
            gaming_mode_hard_lock: false,
            default_codec_backend_command: 21,
            latency_preset: StreamPreset::Balanced,
            initial_quality_cmd: 0,
            initial_bitrate_cmd: 0,
        }
    }
}

mod sim_policy {
use super::*;

/// Emergency PLC is allowed only after the output decoupler has less than one
/// 2.5 ms subframe of real audio left. Keeping a full subframe of margin
/// (instead of the old two) stops a slightly late packet from triggering
/// WSOLA while the DAC still has audio it can play.
pub const PLC_EMERGENCY_WATERMARK_SUBFRAMES: usize = 1;

/// Minimum post-stall fast-forward headroom above `target_buf`, in 2.5 ms
/// subframes. The old fixed `+16` allowance let one Wi-Fi stall leave up to
/// 40 ms of permanent playback latency behind; the +6 floor keeps the
/// historical bound for 1-2 subframe framing.
pub const MIN_BACKLOG_OVER_TARGET_SUBFRAMES: f32 = 6.0;

/// Post-stall headroom for the sender's current framing.
///
/// A 20 ms OS capture callback can hand the host two 10 ms packets at once,
/// and Wi-Fi can aggregate them into one 8-subframe arrival. With a fixed +6
/// cap that normal burst was mistaken for a post-stall backlog and
/// `trim_post_stall_backlog` skipped the playhead by 2 subframes (5 ms). Two
/// packets plus one subframe of FIFO rounding/scheduling margin keeps the
/// fast-forward for genuine stalls only.
#[inline]
pub fn max_backlog_over_target_subframes(pkt_subframes: u8) -> f32 {
    let pkt = pkt_subframes.max(1) as f32;
    (pkt * 2.0 + 2.0).max(MIN_BACKLOG_OVER_TARGET_SUBFRAMES)
}

/// Whether the link uses wired USB tethering (no 2.4 GHz Wi-Fi/BT contention).
#[inline]
pub fn is_usb_link(target_buffer_subframes: f32) -> bool {
    target_buffer_subframes <= 2.5
}

/// Configured minimum network cushion before the sender's framing is known.
#[inline]
pub fn configured_wifi_floor(target_buffer_subframes: f32) -> f32 {
    if is_usb_link(target_buffer_subframes) {
        // 15.0 ms USB floor leaves 10.0 ms above the 5.0 ms PLC watermark,
        // absorbing Linux 11-12 ms PipeWire and Windows 10 ms WASAPI quanta
        // with zero PLC flickers.
        6.0
    } else {
        target_buffer_subframes.max(6.0)
    }
}

/// Route-aware Wi-Fi floor: BT+Wi-Fi lifts the floor to 12.0 sf (30.0 ms, +15 ms
/// over the 15 ms Wi-Fi baseline) for 2.4 GHz shared-antenna coexistence stalls,
/// while non-BT Wi-Fi and wired USB keep `configured_floor` unchanged.
#[inline]
pub fn bt_coex_floor_for_link(configured_floor: f32, bt_coex_active: bool) -> f32 {
    if bt_coex_active {
        configured_floor.max(12.0)
    } else {
        configured_floor
    }
}

/// Extra post-drain HAL headroom in subframes above `hal_burst_sf`.
///
/// Large bursts (`>= 15 ms` such as 20 ms BT A2DP and 26.7 ms Dolby) drain
/// 8-10.7 sf per callback, so `+7.0 sf` (`17.5 ms`) keeps the ring safely
/// above the `5.0 ms` PLC watermark across Linux `8-12 ms` PipeWire quanta
/// plus USB scheduling jitter. Smaller wired USB bursts keep `+3.0 sf`
/// (`7.5 ms`) and smaller Wi-Fi bursts keep `+4.0 sf` (`10.0 ms`, aligning a
/// `5.0 ms` HAL burst cleanly with the `6.0 sf` / `15.0 ms` Wi-Fi floor).
#[inline]
pub fn hal_burst_margin_for_link(hal_burst_sf: f32, usb_link: bool) -> f32 {
    if hal_burst_sf >= 6.0 {
        7.0
    } else if usb_link {
        3.0
    } else {
        4.0
    }
}

/// Mode-aware HAL headroom in subframes above `hal_burst_sf`.
///
/// Strictly inside `StreamPreset::Gaming` (`gaming_lock = true`) on clean wired
/// USB links with `hal <= 5 ms` (`hal_burst_sf <= 2.0`), tightens headroom to
/// `2.0 sf` (`5.0 ms`) so `hal_burst_sf + hal_margin_sf = 4.0 sf` (`10.0 ms`)
/// aligns with `gaming_base_target_subframes(1, 0.0)` and prebuffers at `4.0 sf`
/// without affecting Balanced or Audiophile/Hi-Fi modes.
#[inline]
pub fn hal_burst_margin_for_mode(hal_burst_sf: f32, usb_link: bool, gaming_lock: bool) -> f32 {
    if gaming_lock && usb_link && hal_burst_sf <= 2.0 {
        2.0
    } else {
        hal_burst_margin_for_link(hal_burst_sf, usb_link)
    }
}

/// Fast-attack cushion expansion for single-packet Wi-Fi stalls (signal-bar
/// drops, 802.11 MCS rate shifts, and AP recovery bursts).
///
/// Standard RFC 3550 EWMA (1/16 gain) barely moves on an isolated 35-80 ms
/// signal drop, leaving the cushion too small when the AP dumps the queued
/// recovery burst right afterwards (which tripped `trim_post_stall_backlog`
/// and skipped live audio). Expanding immediately on any >=18 ms stall lets
/// the recovery burst land cleanly inside the buffer with zero crack.
/// A stall of `D` ms drains `D` ms of audio from the buffer while the sender
/// keeps transmitting, so the recovery burst is covered by a TOTAL cushion of
/// about `D` plus one subframe of margin. The old formula added 1.15x `D` on
/// top of the floor, which overshot the route's cushion ceiling on a single
/// Wi-Fi hiccup and then took ~90 s to decay back (170 ms -> 70 ms of audible
/// lag after every connect or signal dip).
#[inline]
pub fn spike_cushion_subframes_with_hal(
    initial_floor: f32,
    raw_transit_delta_us: f32,
    hal_burst_sf: f32,
    ceiling: f32,
) -> f32 {
    if raw_transit_delta_us < 18_000.0 {
        return initial_floor;
    }
    let needed_sf = raw_transit_delta_us.min(100_000.0) / 2500.0 + 1.0 + hal_burst_sf.max(0.0);
    needed_sf.clamp(initial_floor, ceiling.max(initial_floor))
}

#[cfg(any(test, feature = "sim-internals"))]
#[inline]
pub fn spike_cushion_subframes(initial_floor: f32, raw_transit_delta_us: f32, ceiling: f32) -> f32 {
    spike_cushion_subframes_with_hal(initial_floor, raw_transit_delta_us, 0.0, ceiling)
}

/// Maximum playhead-behind distance (in 2.5 ms subframes = 50 ms) treated as a
/// moderate Wi-Fi jitter-tail late arrival rather than a stale post-roam or
/// post-blackout burst.
pub(super) const LATE_DROP_MAX_JITTER_SUBFRAMES: u16 = 20;

/// Bounded per-packet adaptive cushion lift (in 2.5 ms subframes) when a
/// genuinely missed primary subframe arrives inside the jitter-tail window.
///
/// Returns `0.0` on USB links or for stale bursts beyond
/// [`LATE_DROP_MAX_JITTER_SUBFRAMES`], and clamps Wi-Fi lifts to `[0.5, 1.0]`
/// subframes (+1.25 ms to +2.5 ms per late packet) so the cushion converges
/// smoothly above the jitter tail without resetting `ClockAnchor` warmup.
#[inline]
pub fn late_drop_cushion_lift_subframes(late_sf: u16, usb_link: bool) -> f32 {
    if usb_link || late_sf == 0 || late_sf > LATE_DROP_MAX_JITTER_SUBFRAMES {
        return 0.0;
    }
    ((late_sf as f32) * 0.5).clamp(0.5, 1.0)
}

/// Maximum pending physical cushion expansion budget (in 2.5 ms subframes = 15 ms)
/// credited from confirmed jitter-tail late arrivals.
pub(super) const LATE_DROP_MAX_EXPAND_BUDGET_SF: u8 = 6;

/// Zero-allocation 32-slot ring tracking recently concealed (FEC/RED/PLC)
/// sequence numbers so late-arrival cushion lifts distinguish genuine
/// jitter-tail misses from late duplicates (Party-mode / dual-path / reorder
/// storms) and stale post-roam bursts.
pub struct LateDropCushionTracker {
    missed_ring: [u32; 32],
    pending_expand_sf: u8,
}

impl Default for LateDropCushionTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LateDropCushionTracker {
    #[inline]
    pub const fn new() -> Self {
        Self {
            missed_ring: [u32::MAX; 32],
            pending_expand_sf: 0,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.missed_ring.fill(u32::MAX);
        self.pending_expand_sf = 0;
    }

    #[inline]
    pub fn record_played_primary(&mut self, seq: u16) {
        self.missed_ring[(seq as usize) & 31] = u32::MAX;
    }

    #[inline]
    pub fn record_played_concealed(&mut self, seq: u16) {
        self.missed_ring[(seq as usize) & 31] = seq as u32;
    }

    /// Returns `Some(late_sf)` if `seq` arrived `1..=LATE_DROP_MAX_JITTER_SUBFRAMES`
    /// behind `next_play_seq` AND was genuinely missed (concealed) at playout.
    /// Clears the slot so a duplicate copy cannot double-count.
    #[inline]
    pub fn consume_missed_late_arrival(&mut self, seq: u16, next_play_seq: u16) -> Option<u16> {
        let delta = seq.wrapping_sub(next_play_seq) as i16;
        if delta >= 0 {
            return None;
        }
        let late_sf = delta.unsigned_abs();
        if late_sf == 0 || late_sf > LATE_DROP_MAX_JITTER_SUBFRAMES {
            return None;
        }
        let slot = &mut self.missed_ring[(seq as usize) & 31];
        if *slot == seq as u32 {
            *slot = u32::MAX;
            Some(late_sf)
        } else {
            None
        }
    }

    /// Credit physical cushion expansion budget when a packet arrives late
    /// inside the jitter-tail window on Wi-Fi.
    #[inline]
    pub fn credit_expand_from_late_packet(&mut self, max_late_sf: u16, usb_link: bool) {
        if !usb_link && max_late_sf > 0 && max_late_sf <= LATE_DROP_MAX_JITTER_SUBFRAMES {
            self.pending_expand_sf = self
                .pending_expand_sf
                .saturating_add(1)
                .min(LATE_DROP_MAX_EXPAND_BUDGET_SF);
        }
    }

    /// Consume 1 subframe of physical cushion expansion budget when actual
    /// `fifo_sf` is still below `adaptive_wifi_subframes`, letting the refill
    /// loop insert one smooth WSOLA hold frame instead of prematurely popping
    /// lossy ADPCM FEC.
    #[inline]
    pub fn take_expand_step(&mut self, fifo_sf: f32, adaptive_wifi_subframes: f32) -> bool {
        if self.pending_expand_sf > 0 && fifo_sf + 1.0 < adaptive_wifi_subframes {
            self.pending_expand_sf -= 1;
            true
        } else {
            false
        }
    }
}

/// Floor that covers one sender packet plus one subframe of margin.
///
/// Tracking the current framing instead of ratcheting upward lets the client
/// return to 2.5/5 ms framing after a SmartAuto excursion into 10 ms mode.
#[inline]
pub fn wifi_floor_for_packet(configured_floor: f32, subframe_count: u8) -> f32 {
    configured_floor.max((subframe_count.max(1) as f32) * 2.0 + 1.0)
}

/// How far the playhead may trail the newest received subframe while the
/// decoupler still holds real audio. Reordering a single 10 ms packet puts the
/// playhead 4 subframes behind the newer packet, so a fixed `< 3` legitimate
/// wait window synthesized PLC while 20+ ms of audio was still queued.
#[inline]
pub fn in_flight_wait_subframes(pkt_subframes: u8) -> i16 {
    ((pkt_subframes.max(1) as i16) * 2).max(3)
}

/// Effective reordering hold window that scales with the active adaptive
/// cushion (up to 76 sf = 190 ms) while keeping `in_flight_wait_subframes(pkt)`
/// as the minimum floor.
#[inline]
pub fn in_flight_wait_for_cushion(pkt_subframes: u8, adaptive_wifi_subframes: f32) -> i16 {
    (adaptive_wifi_subframes.floor() as i16 - 4).clamp(in_flight_wait_subframes(pkt_subframes), 76)
}

/// Decide whether the refill loop must wait instead of consuming a missing or
/// lossy-FEC-only slot at `next_play_seq`.
///
/// Both at the live edge (`missing_delta < 0`) and inside the reordering/FEC
/// window (including slots currently backed only by lossy ADPCM FEC; bit-exact
/// Opus RED slots already satisfy `has_primary_slot`), hold while the decoupler
/// still holds at least `plc_emergency_watermark` of real audio so a slightly
/// reordered primary frame can arrive and replace concealment cleanly. Once the
/// FIFO dips below that watermark, emitting one PLC subframe refills it above
/// the watermark and paces live-edge concealment at exact 1.0x DAC speed
/// instead of walking `next_play_seq` ahead at the 1 ms socket-timeout rate.
#[inline]
pub fn should_hold_missing_slot(
    slot_lacks_primary: bool,
    fifo_samples: usize,
    plc_emergency_watermark: usize,
    missing_delta: i16,
    in_flight_wait: i16,
) -> bool {
    slot_lacks_primary && fifo_samples >= plc_emergency_watermark && missing_delta < in_flight_wait
}

/// Returns `true` when a UDP `send_to` error indicates a broken or roamed
/// network route (e.g. Wi-Fi roam or sleep/wake leaving an ephemeral socket
/// bound to a stale interface/source IP).
pub(super) fn is_udp_route_error(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    if matches!(
        err.kind(),
        ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::ConnectionRefused
            | ErrorKind::NetworkDown
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        if code == libc::ENETDOWN
            || code == libc::EHOSTUNREACH
            || code == libc::ENETUNREACH
            || code == libc::ECONNREFUSED
        {
            return true;
        }
    }
    false
}

/// Rebinds a non-blocking client UDP socket to an ephemeral wildcard address
/// matching `server_addr`'s address family (`0.0.0.0:0` or `[::]:0`) with the
/// same real-time socket options used at startup.
pub(super) fn rebind_client_udp_socket(server_addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let bind_addr: SocketAddr = if server_addr.is_ipv6() {
        SocketAddr::from(([0u16; 8], 0))
    } else {
        SocketAddr::from(([0u8; 4], 0))
    };
    let sock = UdpSocket::bind(bind_addr)?;
    let _ = configure_realtime_udp_socket(&sock);
    sock.set_nonblocking(true)?;
    let _ = sock.set_read_timeout(Some(Duration::from_micros(1000)));
    Ok(sock)
}

/// Executes a UDP socket rebind against `staged_handoff_target.unwrap_or(*config_server_addr)`.
///
/// Commits `config_server_addr`, `effective_server_addr`, `active_server_addr`,
/// `usb_link`, `configured_floor`, `initial_wifi_floor`, and `current_target`
/// only after `bind_fn` succeeds so a failed socket bind never corrupts or
/// bricks an active Wi-Fi session.
#[inline]
fn is_usb_or_loopback_addr(addr: SocketAddr) -> bool {
    addr.ip().is_loopback() || audioshare_host_engine::is_usb_subnet_ip(addr.ip())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_udp_rebind<S, F>(
    departing_socket: Option<&UdpSocket>,
    staged_handoff_target: Option<SocketAddr>,
    config_server_addr: &mut SocketAddr,
    effective_server_addr: &mut SocketAddr,
    active_server_addr: &Mutex<SocketAddr>,
    usb_link: &mut bool,
    configured_floor: &mut f32,
    last_pkt_subframe_count: u8,
    initial_wifi_floor: &mut f32,
    current_target: &mut f32,
    active_key: Option<&SessionKey>,
    bye_seq: u32,
    bind_fn: F,
) -> std::io::Result<S>
where
    F: FnOnce(SocketAddr) -> std::io::Result<S>,
{
    let candidate_target = staged_handoff_target.unwrap_or(*config_server_addr);
    let new_socket = bind_fn(candidate_target)?;
    // Send a best-effort BYE on the departing socket before committing the
    // replacement socket/target so the host immediately evicts the old peer
    // instead of keeping a ghost Wi-Fi client alive across a USB handoff.
    if let Some(old_sock) = departing_socket {
        if let Some(key) = active_key {
            let mut auth_bye = [0u8; 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN];
            auth_bye[..8].copy_from_slice(CONTROL_MAGIC_BYE);
            auth_bye[8..12].copy_from_slice(&bye_seq.to_be_bytes());
            auth_bye[12..].copy_from_slice(&key.sign_bye(bye_seq));
            let _ = old_sock.send_to(&auth_bye, *effective_server_addr);
        } else {
            let _ = old_sock.send_to(CONTROL_MAGIC_BYE, *effective_server_addr);
        }
    }
    if let Some(new_target) = staged_handoff_target {
        *config_server_addr = new_target;
        *effective_server_addr = new_target;
        *active_server_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = new_target;
        let target_is_usb = is_usb_or_loopback_addr(new_target);
        *usb_link = target_is_usb;
        if target_is_usb {
            *configured_floor = USB_ADAPTIVE_MIN_SUBFRAMES;
            let usb_floor =
                wifi_floor_for_packet(USB_ADAPTIVE_MIN_SUBFRAMES, last_pkt_subframe_count)
                    .clamp(USB_ADAPTIVE_MIN_SUBFRAMES, USB_ADAPTIVE_MAX_SUBFRAMES);
            *initial_wifi_floor = usb_floor;
            *current_target = current_target.clamp(usb_floor, USB_ADAPTIVE_MAX_SUBFRAMES);
        } else {
            let wifi_min = configured_floor.max(6.0);
            *configured_floor = wifi_min;
            let wifi_floor = wifi_floor_for_packet(wifi_min, last_pkt_subframe_count);
            *initial_wifi_floor = wifi_floor;
            *current_target = current_target.max(wifi_floor);
        }
    }
    Ok(new_socket)
}

/// Rebuild a freshly signed `ClientFeedbackPacket` immediately after a
/// successful UDP socket rebind so the new link (especially a Wi-Fi -> USB
/// handoff where `usb_link` flipped to `true`) advertises the updated
/// USB-aligned `hardware_delay_ms` and zeroed pre-handoff Wi-Fi loss/jitter.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_post_rebind_feedback(
    mut fb: ClientFeedbackPacket,
    feedback_seq: &mut u32,
    usb_link: bool,
    gaming_lock_now: bool,
    last_pkt_subframe_count: u8,
    adaptive_wifi_subframes: f32,
    last_hal_burst_sf: f32,
    raw_hw_delay_ms: u16,
    bt_delay_ms: u16,
    active_key: Option<&SessionKey>,
) -> [u8; CONTROL_FEEDBACK_LEN] {
    *feedback_seq = feedback_seq.wrapping_add(1).max(1);
    fb.feedback_seq = *feedback_seq;
    if matches!(fb.requested_mode, 20..=22) {
        fb.requested_mode = 0;
    }
    fb.fec_rate_permille = 0;
    fb.true_loss_permille = 0;
    fb.late_drop_permille = 0;
    fb.jitter_p95_us = 0;
    fb.owd_gradient_ms_x10 = 0;
    let base_target_for_fb = (if gaming_lock_now {
        gaming_base_target_subframes(last_pkt_subframe_count, 0.0)
    } else {
        adaptive_wifi_subframes
    })
    .max(
        last_hal_burst_sf
            + hal_burst_margin_for_mode(last_hal_burst_sf, usb_link, gaming_lock_now),
    );
    let base_fifo_for_fb = fifo_target_subframes(base_target_for_fb);
    fb.hardware_delay_ms =
        effective_unaligned_delay_ms(base_fifo_for_fb, raw_hw_delay_ms.max(bt_delay_ms));
    let mut out = [0u8; CONTROL_FEEDBACK_LEN];
    fb.encode_signed(active_key, &mut out);
    out
}

/// Client playhead advance rule on `STATUS_EMPTY`:
/// - Advance past a genuine packet-loss hole (`latest_rx_seq >= next_play_seq`).
/// - Always hold at the live edge (`latest_rx_seq < next_play_seq`) so
///   momentarily delayed packets are NEVER discarded as `late_subframes_dropped`
///   (which previously subtracted 2.5 ms per dip and trapped 20 ms A2DP bursts
///   in a self-sustaining Ghost Cushion loop).
#[inline]
pub fn should_advance_client_playhead(
    status: u32,
    latest_rx_seq: u16,
    next_play_seq: u16,
) -> bool {
    status != STATUS_EMPTY || (latest_rx_seq.wrapping_sub(next_play_seq) as i16) >= 0
}

/// Gaming hard-lock never adds group-sync delay. The target must stay above
/// the sender's packet size plus the one-subframe PLC watermark, otherwise
/// every packet arrival starts from behind and the clock loop has to drain.
/// One measured packet interval (2.5 ms) is already covered by the packet
/// floor; only jitter above that adds cushion.
pub(super) const GAMING_MAX_TARGET_SUBFRAMES: f32 = 8.0;
pub(super) const GAMING_JITTER_MARGIN_GAIN: f32 = 1.4;

#[inline]
pub fn gaming_base_target_subframes(pkt_subframes: u8, jitter_us: f32) -> f32 {
    let packet_subframes = pkt_subframes.max(1);
    let packet_floor = match packet_subframes {
        1 => 4.0, // 10.0 ms: one in-flight packet + 2 subframes above PLC
        2 => 6.0, // 15.0 ms: one pkt of margin above the 2-subframe stream
        n => (n as f32) * 1.5 + 1.0,
    };
    let jitter_extra = ((jitter_us.max(0.0) / 2500.0) * GAMING_JITTER_MARGIN_GAIN
        - GAMING_JITTER_MARGIN_GAIN)
        .max(0.0);
    (packet_floor + jitter_extra).min(GAMING_MAX_TARGET_SUBFRAMES)
}

/// Loss at or below this is treated as a healthy link for cushion decay. FEC
/// heals count as loss in the feedback window, so requiring exactly zero
/// pinned a 35 ms cushion forever on a link with even 0.5% background
/// recovery.
pub const ADAPTIVE_DECAY_MAX_FEC_PERMILLE: u16 = 15;

/// Shrink the adaptive cushion toward the floor after a healthy feedback
/// window. Proportional decay removes most of a large burst-induced cushion in
/// a few seconds; USB links decay faster (`50%`, min `1.0 sf`) back to `6.0 sf`,
/// 100%-clean Wi-Fi (`0‰`) uses `30%` (min `0.50 sf`), and low-FEC Wi-Fi uses
/// `22%` (min `0.30 sf`).
#[inline]
pub fn decay_adaptive_cushion_for_link(
    adaptive: f32,
    floor: f32,
    fec_permille: u16,
    usb_link: bool,
) -> f32 {
    if adaptive <= floor || fec_permille > ADAPTIVE_DECAY_MAX_FEC_PERMILLE {
        return adaptive;
    }
    let step = if usb_link {
        ((adaptive - floor) * 0.50).max(1.0)
    } else if fec_permille == 0 {
        // 100% clean Wi-Fi after hold expiry: recover latency back to baseline faster.
        ((adaptive - floor) * 0.30).max(0.50)
    } else {
        ((adaptive - floor) * 0.22).max(0.30)
    };
    (adaptive - step).max(floor)
}

#[inline]
#[allow(dead_code)]
pub(super) fn decay_adaptive_cushion(adaptive: f32, floor: f32, fec_permille: u16) -> f32 {
    decay_adaptive_cushion_for_link(adaptive, floor, fec_permille, false)
}

/// Synchronized post-spike cushion decay for live Wi-Fi / USB streams.
///
/// Returns `(next_adaptive, consolidate_trim)`:
/// - On USB links, delegates to [`decay_adaptive_cushion_for_link`].
/// - On a genuinely clean Wi-Fi link (`fec_permille == 0`, at least 2
///   consecutive clean 500 ms windows past the stability hold) with large
///   excess cushion (`adaptive - floor > 6.0` sf), collapses `adaptive` to
///   `floor` in a single step and signals `consolidate_trim = true` so the
///   RX loop waits for the decoupler to drain and performs one single
///   declicked trim instead of 8 fragmented 500 ms skips.
/// - Otherwise (low-FEC Wi-Fi `1..=15‰`, active/decaying scan shield before
///   sustained clean confirmation, or small `<= 6.0 sf` excess), caps the
///   per-window step so the clock resampler drains it smoothly without
///   tripping `trim_post_stall_backlog_with_hal` mid-song.
#[inline]
pub fn decay_adaptive_cushion_synced(
    adaptive: f32,
    floor: f32,
    fec_permille: u16,
    usb_link: bool,
    scan_shield_subframes: f32,
    clean_recovery_windows: u16,
) -> (f32, bool) {
    if adaptive <= floor || fec_permille > ADAPTIVE_DECAY_MAX_FEC_PERMILLE {
        return (adaptive, false);
    }
    if usb_link {
        return (
            decay_adaptive_cushion_for_link(adaptive, floor, fec_permille, true),
            false,
        );
    }
    let excess = adaptive - floor;
    if fec_permille == 0 && clean_recovery_windows >= 2 && excess > 6.0 {
        return (floor, true);
    }
    let max_step = if scan_shield_subframes > 0.0 || fec_permille > 0 {
        SCAN_SHIELD_DECAY_STEP_SUBFRAMES * 2.0
    } else {
        0.50
    };
    let raw_next = decay_adaptive_cushion_for_link(adaptive, floor, fec_permille, false);
    let step = (adaptive - raw_next).min(max_step);
    ((adaptive - step).max(floor), false)
}

/// Raises the Wi-Fi adaptive decay floor above recurring AP batching clumps
/// when `OwdTracker`'s 95th-percentile jitter (`jitter_p95_us`) is elevated
/// (`>= 8 ms`), even though the RFC3550 EWMA (`jitter_estimate_us`) ignores
/// batched packets. Leaves clean Wi-Fi (`jitter_p95_us < 8 ms`) untouched.
#[inline]
pub fn wifi_jitter_p95_floor(base_floor: f32, jitter_p95_us: u16, pkt_subframes: u8) -> f32 {
    if jitter_p95_us < 8_000 {
        return base_floor;
    }
    let jitter_sf = (jitter_p95_us as f32) / 2500.0;
    let clump_floor = (jitter_sf * 1.5 + (pkt_subframes.max(1) as f32) + 1.5).min(20.0);
    base_floor.max(clump_floor)
}

pub const USB_ADAPTIVE_MIN_SUBFRAMES: f32 = 6.0;
pub const USB_ADAPTIVE_MAX_SUBFRAMES: f32 = 12.0;

#[inline]
pub fn adaptive_hold_duration(usb_link: bool, wifi_ms: u64) -> Duration {
    if usb_link {
        Duration::from_millis(1_500)
    } else {
        Duration::from_millis(wifi_ms)
    }
}

/// Computes the cushion hold duration for a `>= 18 ms` arrival spike.
/// Isolated spikes keep a 3 s Wi-Fi (1.5 s USB) hold for fast clean recovery;
/// repeat `>= 18 ms` spikes within 10 s extend the hold to 6 s on Wi-Fi (3 s
/// on USB) so periodic Wi-Fi/BT or USB scheduler stalls do not let the cushion
/// collapse between stalls.
#[inline]
pub fn spike_hold_duration(
    usb_link: bool,
    now: Instant,
    last_spike_instant: &mut Option<Instant>,
) -> Duration {
    let is_repeat = last_spike_instant
        .is_some_and(|prev| now.saturating_duration_since(prev) <= Duration::from_secs(10));
    *last_spike_instant = Some(now);
    if usb_link {
        return Duration::from_millis(if is_repeat { 3_000 } else { 1_500 });
    }
    let wifi_ms = if is_repeat { 6_000 } else { 3_000 };
    adaptive_hold_duration(false, wifi_ms)
}

/// Returns `true` when the clock-drift controller should pause and reset its
/// observation window instead of updating `integral_err`:
/// - `fifo_subframes > wm_subframes + 2.0`: a shrunken cushion is draining.
/// - `radio_stalled`: Wi-Fi packet arrival is stalled.
/// - Post-stall AP clump: `net_subframes > pkt + 2.0` AND total buffered depth
///   `fifo_subframes + net_subframes > wm_subframes + pkt + 2.0` (distinguishing
///   true post-stall clump overflow from a single delayed/reordered packet where
///   `fifo_subframes` drained by the same amount that `net_subframes` grew).
#[inline]
#[allow(dead_code)]
pub fn should_pause_clock_loop(
    fifo_subframes: f32,
    wm_subframes: f32,
    net_subframes: f32,
    pkt_subframes: u8,
    radio_stalled: bool,
) -> bool {
    let clump_limit = (pkt_subframes.max(1) as f32) + 2.0;
    let ap_clump = net_subframes > clump_limit
        && (fifo_subframes + net_subframes) > wm_subframes + clump_limit;
    fifo_subframes > wm_subframes + 2.0 || radio_stalled || ap_clump
}

/// Reports scan-shield as active both during the hold window and while the
/// shield cushion is still decaying (`scan_shield_subframes > 0.0`).
#[inline]
pub(super) fn is_scan_shield_reported_active(
    scan_shield_until: Option<Instant>,
    scan_shield_subframes: f32,
    now: Instant,
) -> bool {
    scan_shield_until.is_some_and(|until| now < until) || scan_shield_subframes > 0.0
}

/// Observation fed to the clock-drift controller.
///
/// An AAudio/CPAL callback drains a whole HAL burst (4-20 ms on Bluetooth)
/// from the decoupler at once, so the instantaneous combined depth spends most
/// of each callback period at a structural trough. Feeding that trough to the
/// windowed-min controller makes it compare "post-burst low" against the mean
/// target and wind the integral negative until the sequencer piles up the same
/// burst worth of latency. A peak-hold of the raw decoupler level is equally
/// biased: every whole-subframe refill re-arms the peak between `target + 0.6`
/// and `target + 1.0`, so the windowed minimum never sees the intended
/// watermark and the controller runs permanently fast. Regulate the planned
/// cushion instead: the sequencer backlog plus the decoupler target. Genuine
/// starvation is signalled by `STATUS_EMPTY`/FEC and grows the adaptive target;
/// slowing the resampler by a few hundred ppm cannot replace the missing audio.
#[inline]
pub fn clock_loop_observation(net_subframes: f32, fifo_subframes: f32) -> f32 {
    net_subframes.max(0.0) + fifo_subframes.max(0.0)
}

pub(super) mod rx_state {
    use super::{
        max_backlog_over_target_subframes, ClockDriftResampler, MAX_OPUS_NATIVE_FRAME_BYTES,
        SUBFRAME_STEREO_SAMPLES,
    };

    /// Phase-calibrated setpoint tracker for `ClockDriftResampler`.
    ///
    /// After prebuffer settles (24 ticks = 60 ms), measures the first clean
    /// 200-tick (500 ms) `obs` mean (clamped below at `base_half`) so lockstep
    /// packet/HAL phase differences do not bias `0 ppm` streams away from unity
    /// and deep post-resync watermarks do not pull the anchor above actual fill.
    /// Afterward, tracks downward cushion decay (`raw_setpoint < prev_raw - 0.1`),
    /// upward queue growth (`mean > anchor + 2.5` up to `wm_sf + max_backlog`),
    /// transient inflated anchors above `raw_setpoint`, and under-anchored expanded
    /// scan-shield cushions (`raw_setpoint > base_setpoint + 16.0`).
    #[derive(Clone, Copy)]
    pub struct ClockAnchorSample {
        pub obs: f32,
        pub raw_setpoint: f32,
        pub base_setpoint: f32,
        pub wm_sf: f32,
        pub hal_burst_sf: f32,
        pub pkt_subframes: u8,
    }

    /// Stateful wrapper around [`super::should_pause_clock_loop`] that pauses
    /// on genuine transient AP clumps and radio stalls, but releases the pause
    /// if steady non-stalled excess in `(pkt+2, 2*pkt+5]` persists for
    /// `>= 120` clock ticks (`300 ms`) so the resampler drains it smoothly
    /// instead of deadlocking at `ppm ~= 0`.
    #[derive(Default)]
    pub struct ClockLoopPauseTracker {
        sustained_ap_clump_ticks: u16,
    }

    impl ClockLoopPauseTracker {
        const STEADY_EXCESS_RELEASE_TICKS: u16 = 120;

        #[inline]
        #[allow(dead_code)]
        pub fn reset(&mut self) {
            self.sustained_ap_clump_ticks = 0;
        }

        #[inline]
        pub fn should_pause(
            &mut self,
            fifo_subframes: f32,
            wm_subframes: f32,
            net_subframes: f32,
            pkt_subframes: u8,
            radio_stalled: bool,
        ) -> bool {
            if fifo_subframes > wm_subframes + 2.0 || radio_stalled {
                self.sustained_ap_clump_ticks = 0;
                return true;
            }
            let clump_limit = (pkt_subframes.max(1) as f32) + 2.0;
            let ap_clump = net_subframes > clump_limit
                && (fifo_subframes + net_subframes) > wm_subframes + clump_limit;
            if ap_clump {
                self.sustained_ap_clump_ticks = self.sustained_ap_clump_ticks.saturating_add(1);
                self.sustained_ap_clump_ticks < Self::STEADY_EXCESS_RELEASE_TICKS
            } else {
                self.sustained_ap_clump_ticks = 0;
                false
            }
        }
    }

    #[derive(Default)]
    pub struct ClockSetpointAnchor {
        warmup_skip: u8,
        obs_sum: f64,
        obs_count: u16,
        anchored: Option<f32>,
        prev_raw: Option<f32>,
        win_obs_sum: f64,
        win_obs_count: u16,
    }

    impl ClockSetpointAnchor {
        pub fn reset(&mut self) {
            self.warmup_skip = 0;
            self.obs_sum = 0.0;
            self.obs_count = 0;
            self.anchored = None;
            self.prev_raw = None;
            self.win_obs_sum = 0.0;
            self.win_obs_count = 0;
        }

        pub fn update(
            &mut self,
            sample: ClockAnchorSample,
            resampler: &mut ClockDriftResampler,
        ) -> Option<f32> {
            let max_over = max_backlog_over_target_subframes(sample.pkt_subframes)
                .max(sample.hal_burst_sf + (sample.pkt_subframes.max(1) as f32) + 1.0);
            let upper_bound = (sample.wm_sf + max_over).max(1.0);
            let lower_bound = (sample.base_setpoint - 0.5 * sample.hal_burst_sf - 1.0)
                .max(1.0)
                .min(upper_bound);
            if !sample.obs.is_finite() || !lower_bound.is_finite() || !upper_bound.is_finite() {
                return self.anchored;
            }
            if self.anchored.is_none() {
                resampler.reset_clock_window();
                if let Some(prev_raw) = self.prev_raw {
                    if (sample.raw_setpoint - prev_raw).abs() > 1.5 {
                        self.obs_sum = 0.0;
                        self.obs_count = 0;
                    }
                }
                self.prev_raw = Some(sample.raw_setpoint);
                if self.warmup_skip < 24 {
                    self.warmup_skip += 1;
                    return None;
                }
                self.obs_sum += sample.obs as f64;
                self.obs_count += 1;
                if self.obs_count < 200 {
                    return None;
                }
                let mean0 = (self.obs_sum / 200.0) as f32;
                let capped = mean0.clamp(lower_bound, upper_bound);
                self.anchored = Some(capped);
                self.prev_raw = Some(sample.raw_setpoint);
            }
            let mut anchor = self.anchored?;
            let prev_raw = self.prev_raw.unwrap_or(sample.raw_setpoint);
            let inflated_above_raw =
                anchor > sample.raw_setpoint + (sample.pkt_subframes.max(1) as f32) + 1.0;
            let below_raw =
                sample.raw_setpoint > sample.base_setpoint + 16.0 && anchor + 0.5 < sample.raw_setpoint;
            if sample.raw_setpoint < prev_raw - 0.1 {
                let delta = prev_raw - sample.raw_setpoint;
                anchor = (anchor - delta).max(sample.raw_setpoint.min(sample.base_setpoint));
                self.win_obs_sum = 0.0;
                self.win_obs_count = 0;
            } else if sample.raw_setpoint > anchor + 1.0 || inflated_above_raw || below_raw {
                self.win_obs_sum += sample.obs as f64;
                self.win_obs_count += 1;
                if self.win_obs_count >= 200 {
                    let mean = (self.win_obs_sum / 200.0) as f32;
                    self.win_obs_sum = 0.0;
                    self.win_obs_count = 0;
                    let settled_near_expanded_raw = (below_raw || sample.raw_setpoint > anchor + 1.0)
                        && mean >= sample.raw_setpoint - 2.5
                        && mean > anchor + 0.8;
                    if settled_near_expanded_raw
                        || (mean > anchor + 2.5 && sample.raw_setpoint > anchor + 1.0)
                    {
                        let target_up =
                            mean.min(sample.raw_setpoint).clamp(lower_bound, upper_bound);
                        if target_up > anchor {
                            anchor = target_up;
                            resampler.reset_clock_window();
                        }
                    } else if inflated_above_raw && mean < anchor - 0.6 {
                        let target_down =
                            mean.max(sample.raw_setpoint).clamp(lower_bound, upper_bound);
                        if target_down < anchor {
                            anchor = target_down;
                            resampler.reset_clock_window();
                        }
                    }
                }
            } else {
                self.win_obs_sum = 0.0;
                self.win_obs_count = 0;
            }
            self.anchored = Some(anchor);
            self.prev_raw = Some(sample.raw_setpoint);
            Some(anchor)
        }
    }

    /// Accounting for one 500 ms FEC/loss feedback window.
    ///
    /// The window is deliberately closed only by the periodic timer. Control
    /// commands used to share the send condition and reset the counters, so a
    /// chip tap 1 ms after a heal reported a 50-100% loss rate and tripped the
    /// host's Smart Auto governor for three seconds.
    #[derive(Default)]
    pub struct LossWindow {
        primary: u32,
        fec: u32,
        plc: u32,
        late_drops: u32,
        last_permille: u16,
        last_true_loss_permille: u16,
        last_late_drop_permille: u16,
    }

    impl LossWindow {
        #[inline]
        pub fn record_primary(&mut self) {
            self.primary += 1;
        }

        #[inline]
        pub fn record_fec(&mut self) {
            self.fec += 1;
        }

        /// Record an unrecovered PLC-extrapolated frame. Counts toward both the
        /// legacy combined `fec_rate_permille` and v3 `true_loss_permille`.
        #[inline]
        pub fn record_plc(&mut self) {
            self.fec += 1;
            self.plc += 1;
        }

        /// Record late-arrival subframe drops for v3 `late_drop_permille`.
        #[inline]
        pub fn record_late_drop(&mut self, count: u32) {
            self.late_drops = self.late_drops.saturating_add(count);
        }

        /// Close the window and return the FEC recovery rate in permille.
        #[inline]
        pub fn close(&mut self) -> u16 {
            let primary = u64::from(self.primary);
            let fec = u64::from(self.fec);
            let plc = u64::from(self.plc);
            let late_drops = u64::from(self.late_drops);
            let total = (primary + fec).max(1);
            self.last_permille = ((fec * 1000) / total).min(1000).min(u64::from(u16::MAX)) as u16;
            self.last_true_loss_permille =
                ((plc * 1000) / total).min(1000).min(u64::from(u16::MAX)) as u16;
            let late_denom = (primary + fec + late_drops).max(1);
            self.last_late_drop_permille =
                ((late_drops * 1000) / late_denom).min(1000).min(u64::from(u16::MAX)) as u16;
            self.primary = 0;
            self.fec = 0;
            self.plc = 0;
            self.late_drops = 0;
            self.last_permille
        }

        /// Rate from the most recently closed window. Command-only feedback
        /// packets reuse this instead of sampling a partial window.
        #[inline]
        pub fn last_permille(&self) -> u16 {
            self.last_permille
        }

        #[inline]
        pub fn last_true_loss_permille(&self) -> u16 {
            self.last_true_loss_permille
        }

        #[inline]
        pub fn last_late_drop_permille(&self) -> u16 {
            self.last_late_drop_permille
        }

        /// Discard partial and cached counters across HAL stream reopens so
        /// blocking AAudio/CPAL reopens never report a false loss spike to the host.
        #[inline]
        pub fn reset(&mut self) {
            self.primary = 0;
            self.fec = 0;
            self.plc = 0;
            self.late_drops = 0;
            self.last_permille = 0;
            self.last_true_loss_permille = 0;
            self.last_late_drop_permille = 0;
        }
    }

    /// Wrap-safe One-Way Delay (OWD) & 95th-percentile inter-arrival jitter
    /// tracker across `u32` `±2^31 µs` (~71.58 min) timestamp rollovers.
    ///
    /// Uses wrapping unsigned deltas cast to signed `i32` -> `i64` so neither
    /// `rx_us` nor `tx_us` rollover ever produces a wraparound spike.
    pub struct OwdTracker {
        prev_rx_us: Option<u32>,
        prev_tx_us: u32,
        last_tx_timestamp_us: u32,
        rel_owd_us: i64,
        window_owd_sum: i64,
        window_owd_count: u32,
        window_first_owd_us: Option<i64>,
        prev_window_mean_owd_us: Option<i64>,
        jitter_samples: [u16; 64],
        jitter_write: usize,
        jitter_count: usize,
        last_jitter_p95_us: u16,
        last_owd_gradient_ms_x10: i16,
    }

    impl Default for OwdTracker {
        fn default() -> Self {
            Self::new()
        }
    }

    impl OwdTracker {
        pub const fn new() -> Self {
            Self {
                prev_rx_us: None,
                prev_tx_us: 0,
                last_tx_timestamp_us: 0,
                rel_owd_us: 0,
                window_owd_sum: 0,
                window_owd_count: 0,
                window_first_owd_us: None,
                prev_window_mean_owd_us: None,
                jitter_samples: [0u16; 64],
                jitter_write: 0,
                jitter_count: 0,
                last_jitter_p95_us: 0,
                last_owd_gradient_ms_x10: 0,
            }
        }

        /// Observe a fresh audio packet arrival.
        ///
        /// Returns `Some(raw_transit_delta_us)` when `sample_jitter` is `true`
        /// and a previous packet reference exists. Always updates the wrap-safe
        /// cumulative relative OWD (`rel_owd_us`) so A-MPDU clumps telescope
        /// accurately without leaving permanent OWD bias.
        #[inline]
        pub fn observe(
            &mut self,
            rx_now_us: u32,
            tx_now_us: u32,
            sample_jitter: bool,
        ) -> Option<u32> {
            self.last_tx_timestamp_us = tx_now_us;
            let raw_delta = if let Some(last_r) = self.prev_rx_us {
                let d_rx = (rx_now_us.wrapping_sub(last_r) as i32) as i64;
                let d_tx = (tx_now_us.wrapping_sub(self.prev_tx_us) as i32) as i64;
                let diff = d_rx - d_tx;
                let clamped_diff = diff.clamp(-500_000, 500_000);
                self.rel_owd_us = self.rel_owd_us.saturating_add(clamped_diff);
                if self.window_first_owd_us.is_none() {
                    self.window_first_owd_us = Some(self.rel_owd_us);
                }
                self.window_owd_sum = self.window_owd_sum.saturating_add(self.rel_owd_us);
                self.window_owd_count = self.window_owd_count.saturating_add(1);
                let delta_abs = diff.unsigned_abs().min(u32::MAX as u64) as u32;
                if sample_jitter {
                    self.jitter_samples[self.jitter_write] =
                        delta_abs.min(u16::MAX as u32) as u16;
                    self.jitter_write = (self.jitter_write + 1) & 63;
                    self.jitter_count = (self.jitter_count + 1).min(64);
                    Some(delta_abs)
                } else {
                    None
                }
            } else {
                self.window_first_owd_us = Some(0);
                self.window_owd_count = 1;
                None
            };
            self.prev_rx_us = Some(rx_now_us);
            self.prev_tx_us = tx_now_us;
            raw_delta
        }

        /// Close the current 500 ms feedback window, updating `jitter_p95_us`
        /// and `owd_gradient_ms_x10` without heap allocations.
        #[inline]
        pub fn close_window(&mut self) {
            if self.window_owd_count > 0 {
                let cur_mean = self.window_owd_sum / (self.window_owd_count as i64);
                let delta_us = if let Some(prev_mean) = self.prev_window_mean_owd_us {
                    cur_mean - prev_mean
                } else if let Some(first) = self.window_first_owd_us {
                    cur_mean - first
                } else {
                    0
                };
                self.last_owd_gradient_ms_x10 =
                    (delta_us / 100).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                self.prev_window_mean_owd_us = Some(cur_mean);
                self.window_owd_sum = 0;
                self.window_owd_count = 0;
                self.window_first_owd_us = None;
            } else {
                self.last_owd_gradient_ms_x10 = 0;
            }

            if self.jitter_count > 0 {
                let n = self.jitter_count;
                let mut scratch = [0u16; 64];
                scratch[..n].copy_from_slice(&self.jitter_samples[..n]);
                let idx = (((n * 95).saturating_sub(1)) / 100).min(n - 1);
                let (_, &mut p95, _) = scratch[..n].select_nth_unstable(idx);
                self.last_jitter_p95_us = p95;
            } else {
                self.last_jitter_p95_us = 0;
            }
        }

        #[inline]
        pub fn last_jitter_p95_us(&self) -> u16 {
            self.last_jitter_p95_us
        }

        #[inline]
        pub fn last_owd_gradient_ms_x10(&self) -> i16 {
            self.last_owd_gradient_ms_x10
        }

        #[inline]
        pub fn last_tx_timestamp_us(&self) -> u32 {
            self.last_tx_timestamp_us
        }

        /// Reset timestamp references and OWD accumulators across DTX, resync,
        /// or HAL stream reopens so a host restart never causes an OWD spike.
        #[inline]
        pub fn reset(&mut self) {
            self.prev_rx_us = None;
            self.prev_tx_us = 0;
            self.rel_owd_us = 0;
            self.window_owd_sum = 0;
            self.window_owd_count = 0;
            self.window_first_owd_us = None;
            self.prev_window_mean_owd_us = None;
            self.jitter_write = 0;
            self.jitter_count = 0;
            self.last_jitter_p95_us = 0;
            self.last_owd_gradient_ms_x10 = 0;
        }
    }

    #[derive(Clone)]
    pub struct OpusPacketSlot {
        pub seq: Option<u16>,
        pub len: u16,
        pub data: [u8; MAX_OPUS_NATIVE_FRAME_BYTES],
        /// True when this subframe/frame was recovered from an Opus RED blob in
        /// a neighbour's FEC field instead of arriving as primary audio.
        /// Pop-time accounting uses it to count recovery as FEC, never as
        /// a played primary frame (mirrors the ADPCM FEC path).
        pub from_red: bool,
    }

    impl Default for OpusPacketSlot {
        fn default() -> Self {
            Self {
                seq: None,
                len: 0,
                data: [0u8; MAX_OPUS_NATIVE_FRAME_BYTES],
                from_red: false,
            }
        }
    }

    /// Zero-allocation 3-subframe decoded tail queue for native 5.0 ms (2 sf)
    /// and 10.0 ms (4 sf) Opus frames decoded at playhead pop time.
    pub struct OpusDecodedTail {
        bufs: [[f32; SUBFRAME_STEREO_SAMPLES]; 3],
        native_scratch: [f32; super::OPUS_FRAME_10MS_STEREO_SAMPLES],
        meta: [Option<(u16, bool)>; 3],
        pub last_native_end_seq: Option<u16>,
    }

    impl Default for OpusDecodedTail {
        fn default() -> Self {
            Self::new()
        }
    }

    impl OpusDecodedTail {
        pub const fn new() -> Self {
            Self {
                bufs: [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 3],
                native_scratch: [0.0f32; super::OPUS_FRAME_10MS_STEREO_SAMPLES],
                meta: [None; 3],
                last_native_end_seq: None,
            }
        }

        #[inline]
        pub fn native_scratch_mut(&mut self) -> &mut [f32; super::OPUS_FRAME_10MS_STEREO_SAMPLES] {
            &mut self.native_scratch
        }

        #[inline]
        pub fn commit_native_scratch(
            &mut self,
            seq: u16,
            sf_count: usize,
            from_red: bool,
            out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
        ) {
            out_f32.copy_from_slice(&self.native_scratch[..SUBFRAME_STEREO_SAMPLES]);
            self.clear();
            for k in 1..sf_count {
                let start = k * SUBFRAME_STEREO_SAMPLES;
                if k - 1 < 3 {
                    self.bufs[k - 1].copy_from_slice(
                        &self.native_scratch[start..start + SUBFRAME_STEREO_SAMPLES],
                    );
                    self.meta[k - 1] = Some((seq.wrapping_add(k as u16), from_red));
                }
            }
            self.last_native_end_seq = Some(seq.wrapping_add((sf_count - 1) as u16));
        }

        #[inline]
        pub fn clear(&mut self) {
            self.meta = [None; 3];
            self.last_native_end_seq = None;
        }

        #[inline]
        pub fn has_seq(&self, seq: u16) -> bool {
            self.meta.iter().any(|m| matches!(m, Some((s, _)) if *s == seq))
        }

        #[inline]
        pub fn pop_seq(
            &mut self,
            seq: u16,
            out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
        ) -> Option<bool> {
            for i in 0..3 {
                if let Some((s, from_red)) = self.meta[i] {
                    if s == seq {
                        out.copy_from_slice(&self.bufs[i]);
                        self.meta[i] = None;
                        return Some(from_red);
                    }
                }
            }
            None
        }
    }
}

pub(super) use rx_state::{
    ClockAnchorSample, ClockLoopPauseTracker, ClockSetpointAnchor, LossWindow, OpusDecodedTail,
    OpusPacketSlot, OwdTracker,
};

/// Update `last_played` at the playhead and return `true` if and only if
/// `cur_slot_mode` is a real decoded frame whose codec differs from the
/// previously played codec (e.g. `Lossless16Bit` <-> `OpusRld`).
///
/// Missing/PLC slots pass `None` and leave `last_played` unchanged so CELT PLC
/// keeps tracking the active playhead codec across short drops.
#[inline]
pub fn detect_playhead_codec_switch(
    last_played: &mut Option<CodecMode>,
    cur_slot_mode: Option<CodecMode>,
) -> bool {
    let Some(cur) = cur_slot_mode else {
        return false;
    };
    // Only crossing the OpusRld 2.5 ms lookahead boundary shifts phase.
    // Lossless, RawPcm16, VBR, and ADPCM FEC all share 0.0 ms lookahead, so
    // an FEC heal on a Lossless stream must not trigger a 48-frame DC splice.
    let switched = matches!(
        *last_played,
        Some(prev) if (prev == CodecMode::OpusRld) != (cur == CodecMode::OpusRld)
    );
    *last_played = Some(cur);
    switched
}

/// Post-volume output peak level in percent (0..=100), with a sqrt curve to
/// match the host's VU meter. Pure so the live loop cannot allocate.
#[inline]
pub fn vu_peak_percent(samples: &[f32]) -> u8 {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    (peak.clamp(0.0, 1.0).sqrt() * 100.0).min(100.0) as u8
}

/// Generate a 1-LSB triangular-PDF dither value in `[-1.0, +1.0]` using a
/// fast xorshift32 PRNG so 16-bit DAC quantization noise stays uncorrelated.
#[inline]
pub(super) fn next_tpdf_lsb(rng: &mut u32) -> f32 {
    let mut x = *rng;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *rng = x.max(1);
    // Sum the two independent 16-bit uniforms in integer domain (0..=131_070,
    // exact in f32's 24-bit significand) to save an int->float conversion and
    // three FP ops per sample while preserving the exact [-1.0, +1.0] TPDF.
    (((x & 0xFFFF) + (x >> 16)) as f32) * (1.0 / 65535.0) - 1.0
}

#[inline]
pub(super) fn quantize_f32_to_i16_tpdf(s: f32, rng: &mut u32) -> i16 {
    let scaled = s.clamp(-1.0, 1.0) * 32767.0 + next_tpdf_lsb(rng);
    // Rust's float-to-int cast saturates to [i16::MIN, i16::MAX] and maps NaN -> 0.
    scaled.round() as i16
}

/// Convert interleaved `f32` samples to `i16` with TPDF dither in a single
/// bounds-check-free pass, keeping the PRNG state in a local register.
/// Clamps `+/-Inf` to full scale and maps `NaN` safely to `0`.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn convert_f32_to_i16_tpdf_slice(src: &[f32], dst: &mut [i16], rng: &mut u32) {
    let mut local_rng = *rng;
    for (out, &s) in dst.iter_mut().zip(src.iter()) {
        *out = quantize_f32_to_i16_tpdf(s, &mut local_rng);
    }
    *rng = local_rng;
}

/// Downmix interleaved stereo `f32` frames (`src.len() == 2 * dst.len()`) to
/// mono `i16` with TPDF dither in a single bounds-check-free pass.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn convert_stereo_f32_to_mono_i16_tpdf_slice(
    src: &[f32],
    dst: &mut [i16],
    rng: &mut u32,
) {
    let mut local_rng = *rng;
    for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
        let mono = 0.5 * (frame[0] + frame[1]);
        *out = quantize_f32_to_i16_tpdf(mono, &mut local_rng);
    }
    *rng = local_rng;
}

/// Downmix interleaved stereo `f32` frames (`src.len() == 2 * dst.len()`) to
/// mono `f32` in a single bounds-check-free pass.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn downmix_stereo_to_mono_f32(src: &[f32], dst: &mut [f32]) {
    for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
        *out = 0.5 * (frame[0] + frame[1]);
    }
}

/// Convert mono or interleaved stereo `i16` input frames into mono `f32`
/// without per-sample channel branching or bounds checks.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn convert_i16_to_mono_f32(src: &[i16], channels: usize, dst: &mut [f32]) {
    const INV_I16: f32 = 1.0 / 32768.0;
    const HALF_INV_I16: f32 = 0.5 / 32768.0;
    if channels == 2 {
        for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
            *out = (f32::from(frame[0]) + f32::from(frame[1])) * HALF_INV_I16;
        }
    } else {
        for (out, &s) in dst.iter_mut().zip(src.iter()) {
            *out = f32::from(s) * INV_I16;
        }
    }
}

#[cfg(not(target_os = "android"))]
#[inline]
pub(super) fn quantize_f32_to_u16_tpdf(s: f32, rng: &mut u32) -> u16 {
    if !s.is_finite() {
        return 32768;
    }
    let scaled = s.clamp(-1.0, 1.0) * 32767.0 + 32768.0 + next_tpdf_lsb(rng);
    // Rust's float-to-int cast saturates to [0, u16::MAX].
    scaled.round() as u16
}

#[cfg(not(target_os = "android"))]
#[inline]
pub(super) fn quantize_f32_to_f64_clamped(s: f32, _rng: &mut u32) -> f64 {
    if s.is_finite() {
        f64::from(s.clamp(-1.0, 1.0))
    } else {
        0.0
    }
}

/// Apply the host master volume without a per-subframe step discontinuity.
///
/// A PC volume key changes `host_volume` between two 2.5 ms subframes; applying
/// the new gain instantly leaves a click at the boundary. Ramp the gain over a
/// few milliseconds instead (0.01 per 48 kHz sample is a ~2 ms time constant),
/// and snap back to exact unity once settled so an unused gain stage stays
/// bit-transparent.
#[inline]
pub(super) fn apply_host_volume(samples: &mut [f32], smoothed: &mut f32, target: f32) {
    if (target - 1.0).abs() <= 0.005 && (*smoothed - 1.0).abs() <= 0.001 {
        *smoothed = 1.0;
        return;
    }
    let mut gain = *smoothed;
    // Steady-state non-unity volume (the common case whenever PC volume != 100%):
    // once within the 1e-5 snap threshold, the first frame would snap to `target`
    // anyway, so multiply in a branchless auto-vectorizable loop.
    if (gain - target).abs() <= 1e-5 {
        *smoothed = target;
        let even_len = samples.len() & !1;
        for s in &mut samples[..even_len] {
            *s *= target;
        }
        return;
    }
    for frame in samples.as_chunks_mut::<2>().0 {
        gain += 0.01 * (target - gain);
        if (gain - target).abs() <= 1e-5 {
            gain = target;
        }
        frame[0] *= gain;
        frame[1] *= gain;
    }
    *smoothed = gain;
}

/// Unaligned local pipeline delay in milliseconds (above the 4-subframe / 10 ms
/// minimum FIFO floor) reported to the host for multi-device acoustic sync.
///
/// Including `(base_fifo_subframes - 4) * 2.5 ms` alongside the hardware/BT
/// downstream delay ensures two peers with different adaptive Wi-Fi cushions
/// (e.g. 10 ms USB vs 35 ms 2.4 GHz) still converge to the exact same total
/// acoustic delay (`max_group_delay_ms + 10 ms`). Because `base_fifo_subframes`
/// is computed *before* group-sync alignment, this value is independent of
/// `max_group_delay_ms` and cannot oscillate in a feedback loop.
#[inline]
pub(super) fn effective_unaligned_delay_ms(base_fifo_subframes: usize, downstream_delay_ms: u16) -> u16 {
    let excess_fifo_ms = ((base_fifo_subframes.saturating_sub(4) as u32) * 5) / 2;
    downstream_delay_ms.saturating_add(excess_fifo_ms.min(255) as u16)
}

/// Platform minimum downstream output stage when hardware timestamping is
/// unavailable (e.g. Desktop CPAL or shared-mixer Android routes).
#[inline]
pub(super) fn fallback_output_delay_ms(hw_delay_ms: u16) -> u16 {
    #[cfg(not(target_os = "android"))]
    {
        hw_delay_ms.max(DESKTOP_OUTPUT_BUFFER_MS.round() as u16)
    }
    #[cfg(target_os = "android")]
    {
        if hw_delay_ms > 0 {
            hw_delay_ms
        } else {
            10
        }
    }
}

/// Lower the packet framing count only after a sustained run of smaller
/// packets. `SplitPerSubframe` sends one subframe per datagram when a loud
/// 24-bit frame exceeds the wire budget, so adopting the split size
/// immediately collapsed the client's Wi-Fi floor for a single transient.
#[inline]
pub fn update_pkt_subframe_count(current: &mut u8, smaller_run: &mut u8, incoming: u8) {
    if incoming >= *current {
        *current = incoming;
        *smaller_run = 0;
    } else {
        *smaller_run = smaller_run.saturating_add(1);
        if *smaller_run >= 8 {
            *current = incoming;
            *smaller_run = 0;
        }
    }
}

/// Output decoupler watermark in 2.5 ms subframes (4..=120, up to 300 ms).
///
/// The upper bound used to be 12 (30 ms), which silently capped group-sync
/// alignment: a wired client could never add enough cushion to match a
/// Bluetooth peer. 120 subframes (300 ms) is the deliberate maximum that
/// still fits the 65,536-sample decoupler at the two supported output rates:
/// at 96 kHz `base_ratio` is 0.5, so one subframe is 480 samples and 120
/// subframes are 57,600 samples, leaving 7,936 samples of headroom.
#[inline]
pub fn fifo_target_subframes(target_buf: f32) -> usize {
    // 120 subframes (300 ms) fits the 65,536-sample decoupler even at 96 kHz
    // (120 * 480 = 57,600 samples, leaving 7,936 samples of headroom).
    (target_buf.ceil() as usize).clamp(4, 120)
}

/// Number of subframes of real audio left after the current decoupler
/// watermark and one sender packet are consumed, before emergency PLC starts.
#[cfg(test)]
#[inline]
pub(super) fn plc_jitter_margin_subframes(target_fifo: usize, packet_subframes: usize) -> i32 {
    target_fifo as i32 - PLC_EMERGENCY_WATERMARK_SUBFRAMES as i32 - packet_subframes as i32
}

/// Fast-forward a post-stall backlog so `sequencer + decoupler` stays within
/// `target_buf + max_backlog_over_target_subframes(pkt_subframes)` (with a
/// `3 sf = 7.5 ms` overshoot hysteresis before trimming and a `>= 4 sf = 10 ms`
/// minimum forward skip so minor jitter bumps are absorbed without micro-skips).
///
/// Only the sequencer portion can be shortened (the decoupler is already
/// feeding the DAC), so `keep` is computed from the space left under the cap.
/// It is clamped to the current sequencer depth so a decoupler that is already
/// at the cap can never rewind `next_play_seq` and replay old audio.
#[inline]
#[allow(clippy::too_many_arguments)]
fn trim_backlog_to_margin(
    latest_rx_seq: u16,
    next_play_seq: &mut u16,
    net_subframes: &mut f32,
    fifo_subframes: f32,
    target_buf: f32,
    margin: f32,
    trigger_extra: f32,
    min_keep: f32,
) -> bool {
    if *net_subframes + fifo_subframes <= target_buf + margin + trigger_extra {
        return false;
    }
    let max_net = (target_buf + margin - fifo_subframes).max(min_keep).min(*net_subframes);
    let keep = max_net.floor() as u16;
    let new_next = latest_rx_seq.wrapping_add(1).wrapping_sub(keep);
    if (new_next.wrapping_sub(*next_play_seq) as i16) < 4 {
        return false;
    }
    *next_play_seq = new_next;
    *net_subframes = keep as f32;
    true
}

#[inline]
pub fn trim_post_stall_backlog_with_hal(
    latest_rx_seq: u16,
    next_play_seq: &mut u16,
    net_subframes: &mut f32,
    fifo_subframes: f32,
    target_buf: f32,
    pkt_subframes: u8,
    hal_burst_sf: f32,
) -> bool {
    let max_over = max_backlog_over_target_subframes(pkt_subframes)
        .max(hal_burst_sf + (pkt_subframes.max(1) as f32) + 1.0);
    trim_backlog_to_margin(
        latest_rx_seq, next_play_seq, net_subframes, fifo_subframes, target_buf, max_over, 3.0, 0.0,
    )
}

#[inline]
#[allow(dead_code)]
pub(super) fn trim_post_stall_backlog(
    latest_rx_seq: u16,
    next_play_seq: &mut u16,
    net_subframes: &mut f32,
    fifo_subframes: f32,
    target_buf: f32,
    pkt_subframes: u8,
) -> bool {
    trim_post_stall_backlog_with_hal(
        latest_rx_seq, next_play_seq, net_subframes, fifo_subframes, target_buf, pkt_subframes, 0.0,
    )
}

/// Consolidated single-step clean-recovery trim once the decoupler has drained
/// down to `target_buf + 2.0` after a post-spike cushion collapse.
#[inline]
pub fn trim_clean_recovery_backlog_with_hal(
    latest_rx_seq: u16,
    next_play_seq: &mut u16,
    net_subframes: &mut f32,
    fifo_subframes: f32,
    target_buf: f32,
    pkt_subframes: u8,
) -> bool {
    let keep_margin = ((pkt_subframes.max(1) as f32) * 0.5).max(1.0);
    trim_backlog_to_margin(
        latest_rx_seq, next_play_seq, net_subframes, fifo_subframes, target_buf, keep_margin, 1.5, 1.0,
    )
}

/// Arm the consolidated clean-recovery trim window when `target_fifo_subframes`
/// drops sharply (e.g. Group Sync exit from 76 sf -> 4 sf), preventing a
/// per-packet `trim_post_stall_backlog` fragmentation storm while the deep FIFO
/// drains naturally.
#[inline]
pub(super) fn arm_clean_recovery_trim_on_target_drop(
    prev_clock_target_subframes: usize,
    target_fifo_subframes: usize,
    now: Instant,
    clean_recovery_trim_until: &mut Option<Instant>,
) -> bool {
    if target_fifo_subframes + 2 > prev_clock_target_subframes {
        return false;
    }
    let drop_sf = prev_clock_target_subframes - target_fifo_subframes;
    if drop_sf >= 4 {
        let wait_ms = ((drop_sf as u64 * 5) / 2 + 120).min(450);
        let deadline = now + Duration::from_millis(wait_ms);
        *clean_recovery_trim_until = Some(
            clean_recovery_trim_until.map_or(deadline, |existing| existing.max(deadline)),
        );
        true
    } else {
        false
    }
}

/// Take at most one pending control command for this feedback packet.
///
/// Quality/media commands win the current packet, then the compressed bitrate,
/// then the codec backend, and finally the periodic gaming-lock refresh. Every
/// command has its own slot, so a startup restore of all of them is delivered
/// over consecutive loop passes (the feedback send condition stays true while
/// any slot is non-zero) instead of the later store overwriting the earlier
/// one. Gaming lock is last because it is refreshed every two seconds and must
/// never delay a one-shot user action.
/// Account for a primary entry whose starting sequence `s` is already behind
/// `next_play_seq`. For a single native multi-subframe Opus frame (`span > 1`,
/// e.g. 5.0 ms = 2 sf or 10.0 ms = 4 sf), counts and consumes every covered
/// subframe `k in 0..span` that is behind `next_play_seq` so late-drop metrics
/// and `LateDropCushionTracker::missed_ring` never undercount or leak slots.
#[inline]
pub(super) fn account_late_primary_entry(
    s: u16,
    next_play_seq: u16,
    single_native_opus_span: u16,
    window: &mut LossWindow,
    late_drop_tracker: &mut LateDropCushionTracker,
) -> (u32, u16) {
    let span = single_native_opus_span.max(1);
    let mut dropped: u32 = 0;
    let mut max_late_sf: u16 = 0;
    for k in 0..span {
        let sk = s.wrapping_add(k);
        if (sk.wrapping_sub(next_play_seq) as i16) < 0 {
            dropped += 1;
            if let Some(late_sf) = late_drop_tracker.consume_missed_late_arrival(sk, next_play_seq)
            {
                max_late_sf = max_late_sf.max(late_sf);
            }
        }
    }
    if dropped > 0 {
        window.record_late_drop(dropped);
    }
    (dropped, max_late_sf)
}

/// Returns `true` when any outbound control command slot is non-zero.
#[inline]
pub(super) fn has_pending_outbound_commands(telemetry: &ClientTelemetry) -> bool {
    telemetry.pending_media_command.load(Ordering::Relaxed) != 0
        || telemetry
            .pending_codec_backend_command
            .load(Ordering::Relaxed)
            != 0
        || telemetry.pending_bitrate_command.load(Ordering::Relaxed) != 0
        || telemetry
            .pending_gaming_lock_command
            .load(Ordering::Relaxed)
            != 0
}

/// Returns `true` when the RX loop should sleep in `wait_udp_readable`.
/// Skips sleeping while refill can make progress OR while outbound commands
/// remain queued (each loop pass drains 1 of the 4 atomic slots via
/// `take_pending_command`, so multi-command bursts flush in <0.1 ms with zero
/// busy-spin).
#[inline]
pub(super) fn should_poll_udp_socket(refill_poll: bool, has_pending_commands: bool) -> bool {
    !refill_poll && !has_pending_commands
}

#[inline]
pub(super) fn take_pending_command(
    media: &AtomicU8,
    bitrate: &AtomicU8,
    codec: &AtomicU8,
    gaming: &AtomicU8,
) -> u8 {
    let media_cmd = media.swap(0, Ordering::Relaxed);
    if media_cmd != 0 {
        return media_cmd;
    }
    let bitrate_cmd = bitrate.swap(0, Ordering::Relaxed);
    if bitrate_cmd != 0 {
        return bitrate_cmd;
    }
    let codec_cmd = codec.swap(0, Ordering::Relaxed);
    if codec_cmd != 0 {
        return codec_cmd;
    }
    gaming.swap(0, Ordering::Relaxed)
}

#[inline]
pub(super) fn preset_default_quality_cmd(preset: StreamPreset) -> u8 {
    (preset.default_quality_profile() as u8) + 1
}

/// Tracks the live quality, bitrate, preset, and gaming-lock feedback state on
/// the client RX thread so mid-session overrides are neither clobbered by the
/// 2 s preset refresh nor overwritten with stale connect-time startup options on
/// a UDP socket rebind.
#[derive(Clone, Copy)]
pub(super) struct RxFeedbackCommandState {
    pub(super) active_quality_cmd: u8,
    pub(super) active_bitrate_cmd: u8,
    pub(super) manual_quality_override: bool,
    initial_quality_pending: bool,
    last_gaming_lock_state: Option<bool>,
    last_preset_state: Option<StreamPreset>,
    synced_from_host: bool,
}

impl RxFeedbackCommandState {
    pub(super) fn new(startup: &ClientStartupOptions) -> Self {
        let preset_default = preset_default_quality_cmd(startup.latency_preset);
        let manual_quality_override =
            startup.initial_quality_cmd != 0 && startup.initial_quality_cmd != preset_default;
        Self {
            active_quality_cmd: startup.initial_quality_cmd,
            active_bitrate_cmd: startup.initial_bitrate_cmd,
            manual_quality_override,
            initial_quality_pending: startup.initial_quality_cmd != 0,
            last_gaming_lock_state: None,
            last_preset_state: None,
            synced_from_host: false,
        }
    }

    pub(super) fn poll_heartbeat_command(
        &mut self,
        gaming_lock_now: bool,
        preset_now: StreamPreset,
        elapsed_since_last: Duration,
    ) -> Option<u8> {
        // On initial connect in default (Balanced, gaming_lock=false), seed
        // local state without emitting `40` so the first handshake packet uses
        // `requested_mode = 0` and never demotes a PC host that is in Gaming.
        if self.last_gaming_lock_state.is_none()
            && self.last_preset_state.is_none()
            && !gaming_lock_now
            && preset_now == StreamPreset::Balanced
        {
            self.last_gaming_lock_state = Some(false);
            self.last_preset_state = Some(StreamPreset::Balanced);
            return None;
        }
        let preset_changed = self.last_preset_state != Some(preset_now);
        if self.last_preset_state.is_some_and(|p| p != preset_now) {
            self.manual_quality_override = false;
            self.active_quality_cmd = 0;
            self.initial_quality_pending = false;
            self.synced_from_host = false;
        }
        if self.last_gaming_lock_state == Some(gaming_lock_now)
            && !preset_changed
            && elapsed_since_last < Duration::from_secs(2)
        {
            return None;
        }
        // Only emit a StreamPreset command (42..=44) when the client's preset
        // actually changed; periodic 2 s heartbeats only refresh gaming-lock
        // status (40/41) so they never overwrite a PC host-side Stream Feel change.
        let cmd = if preset_changed
            && !self.manual_quality_override
            && gaming_lock_now == preset_now.enables_gaming_lock()
            && (preset_now != StreamPreset::Balanced
                || self.last_preset_state.is_some_and(|p| p != preset_now))
        {
            preset_now.to_requested_mode()
        } else if gaming_lock_now {
            41
        } else {
            40
        };
        self.last_gaming_lock_state = Some(gaming_lock_now);
        self.last_preset_state = Some(preset_now);
        Some(cmd)
    }

    pub(super) fn on_command_taken(&mut self, cmd: u8) {
        if (1..=5).contains(&cmd) {
            self.active_quality_cmd = cmd;
            self.synced_from_host = false;
            if self.initial_quality_pending {
                self.initial_quality_pending = false;
            } else {
                self.manual_quality_override = true;
            }
        } else if (30..=34).contains(&cmd) {
            self.active_bitrate_cmd = cmd;
        } else if let Some(preset) = StreamPreset::from_requested_mode(cmd) {
            self.manual_quality_override = false;
            self.active_quality_cmd = 0;
            self.initial_quality_pending = false;
            self.synced_from_host = false;
            self.last_preset_state = Some(preset);
            self.last_gaming_lock_state = Some(preset.enables_gaming_lock());
        }
    }

    /// Synchronize local feedback tracking when the host broadcasts an
    /// authoritative `ASULHST3` state update so the client does not echo the
    /// host's own change back.
    pub(super) fn sync_from_host(&mut self, preset: StreamPreset, gaming_lock: bool) {
        self.manual_quality_override = false;
        self.active_quality_cmd = 0;
        self.initial_quality_pending = false;
        self.synced_from_host = true;
        self.last_preset_state = Some(preset);
        self.last_gaming_lock_state = Some(gaming_lock);
    }

    pub(super) fn on_socket_rebound(&mut self, telemetry: &ClientTelemetry, preset_now: StreamPreset) {
        // If current preset/profile came from the host (`ASULHST3`), keep it
        // suppressed across socket rebinds so reconnecting does not emit a
        // synthetic `44` (Audiophile) that downgrades a 24-bit Lossless host.
        if !self.synced_from_host {
            self.last_gaming_lock_state = None;
            self.last_preset_state = None;
        }
        if self.active_quality_cmd != 0
            && (self.manual_quality_override || preset_now == StreamPreset::Balanced)
            && telemetry.pending_media_command.load(Ordering::Relaxed) == 0
        {
            telemetry
                .pending_media_command
                .store(self.active_quality_cmd, Ordering::Relaxed);
        }
        if self.active_bitrate_cmd != 0
            && telemetry.pending_bitrate_command.load(Ordering::Relaxed) == 0
        {
            telemetry
                .pending_bitrate_command
                .store(self.active_bitrate_cmd, Ordering::Relaxed);
        }
    }
}

/// Install a polled heartbeat/preset command into `pending_gaming_lock_command`
/// only if the slot is still empty (`0`), using a CAS so a concurrent UI
/// `set_stream_preset` (`42..=44`) is never clobbered.
#[inline]
pub(super) fn try_install_heartbeat_command(
    pending_gaming_lock_command: &AtomicU8,
    cmd: u8,
) -> bool {
    pending_gaming_lock_command
        .compare_exchange(0, cmd, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Poll `cmd_state` and atomically install the resulting command if
/// `pending_gaming_lock_command` is still `0`. On CAS failure (concurrent UI
/// command), rolls back `cmd_state` and returns `false`.
#[inline]
pub(super) fn try_queue_heartbeat_command(
    cmd_state: &mut RxFeedbackCommandState,
    pending_gaming_lock_command: &AtomicU8,
    gaming_lock_now: bool,
    preset_now: StreamPreset,
    elapsed_since_last: Duration,
) -> bool {
    if pending_gaming_lock_command.load(Ordering::Acquire) != 0 {
        return false;
    }
    let prev_state = *cmd_state;
    let Some(cmd) = cmd_state.poll_heartbeat_command(gaming_lock_now, preset_now, elapsed_since_last)
    else {
        return false;
    };
    if try_install_heartbeat_command(pending_gaming_lock_command, cmd) {
        true
    } else {
        *cmd_state = prev_state;
        false
    }
}

/// Monotonic sequence guard for authenticated `ASULHST3` host state packets.
/// Accepts any initial sequence when `last_seq == 0` (fresh join, blackout,
/// socket rebind, or host-restart resync) and strictly newer wrapping
/// sequences thereafter so delayed or replayed `seq == 1` packets never revert
/// active host state.
#[inline]
pub(super) fn should_accept_host_state_seq(last_seq: u32, incoming_seq: u32) -> bool {
    incoming_seq != 0 && (last_seq == 0 || (incoming_seq.wrapping_sub(last_seq) as i32) > 0)
}

/// Clear stale outbound preset/profile commands superseded by an authoritative
/// `ASULHST3` host state broadcast, leaving non-profile media commands (such as
/// transport `10..=12` or codec backend `20`/`21`) untouched.
#[inline]
pub(super) fn clear_superseded_host_sync_commands(telemetry: &ClientTelemetry) {
    telemetry
        .pending_gaming_lock_command
        .store(0, Ordering::Release);
    let mut cmd = telemetry.pending_media_command.load(Ordering::Acquire);
    while (1..=5).contains(&cmd) || (40..=44).contains(&cmd) {
        match telemetry.pending_media_command.compare_exchange_weak(
            cmd,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(observed) => cmd = observed,
        }
    }
}

/// Allow up to 450 ms (180 subframes, safely inside RING_SLOTS = 256) so
/// 225-394 ms stock-OS Wi-Fi background scans never trigger hard resync storms.
pub const STREAM_RESYNC_AHEAD_SUBFRAMES: i16 = 180;

/// Radio-freeze threshold (50 ms) that arms the temporary scan-burst shield
/// on Bluetooth and 10 ms 2.4 GHz streams, plus high-threshold (120 ms) shield
/// for 2-sf non-BT Wi-Fi so prolonged scan blackouts stop resync cycling.
pub const SCAN_SHIELD_TRIGGER_EMPTY_TICKS: u16 = 20;
pub const SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS: u16 = 48;
pub const SCAN_SHIELD_MAX_SUBFRAMES: f32 = 110.0; // 275 ms
pub const SCAN_SHIELD_HOLD: Duration = Duration::from_secs(25);

#[inline]
pub fn update_scan_shield(
    bt_active: bool,
    pkt_subframes: u8,
    consecutive_empty_ticks: u16,
    now: Instant,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
) -> bool {
    let _ = pkt_subframes;
    let trigger = if bt_active {
        consecutive_empty_ticks >= SCAN_SHIELD_TRIGGER_EMPTY_TICKS
    } else {
        consecutive_empty_ticks >= SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS
    };
    if trigger {
        *shield_until = Some(now + SCAN_SHIELD_HOLD);
        let needed = (consecutive_empty_ticks as f32 + 12.0).min(SCAN_SHIELD_MAX_SUBFRAMES);
        *shield_subframes = shield_subframes.max(needed);
        return true;
    }
    false
}

/// Returns `true` when recovering from a `>= 40 ms` live-edge blackout where
/// jumping `next_play_seq` to `base_seq` avoids replaying a long PLC gap.
/// Suppressed while `scan_shield` is active or while `seq_delta` fits within
/// the active target FIFO depth.
#[inline]
pub fn should_jump_live_edge_blackout(
    consecutive_empty_ticks: u16,
    latest_rx_delta: i16,
    seq_delta: i16,
    target_fifo_subframes: i16,
    resync_ahead: i16,
    scan_shield_active: bool,
) -> bool {
    consecutive_empty_ticks >= 16
        && !scan_shield_active
        && latest_rx_delta < 0
        && seq_delta > target_fifo_subframes
        && seq_delta <= resync_ahead
}

/// Consecutive empty/PLC ticks (200 ms, well past the 60 ms fade-to-silence
/// window) that classify an outage as a medium Wi-Fi roaming blackout rather
/// than a brief jitter stall.
pub const MEDIUM_BLACKOUT_RELOCK_EMPTY_TICKS: u16 = 80;
/// Minimum wall-clock RX packet silence required to classify a blackout as a
/// genuine isolated AP roam (zero audio packets arriving), distinguishing it
/// from both sustained extreme Wi-Fi loss (where late/bursty packets keep
/// trickling in) and periodic off-channel OS Wi-Fi scans (which stall up to
/// ~250-390 ms and re-arm scan_shield immediately on recovery).
pub const MEDIUM_BLACKOUT_MIN_RX_SILENCE: Duration = Duration::from_millis(400);
/// Short post-blackout window so a fresh live-edge clump arriving right after
/// a stale AP flush burst can still snap cleanly to the live edge.
pub const MEDIUM_BLACKOUT_RELOCK_WINDOW: Duration = Duration::from_millis(250);
/// Minimum cooldown after a medium-blackout relock before another relock may
/// arm, preventing repeated cushion collapses during sustained storms or
/// periodic OS Wi-Fi scans.
pub const MEDIUM_BLACKOUT_RELOCK_COOLDOWN: Duration = Duration::from_secs(10);

/// Modest post-roam cushion target (subframes) restored when a medium blackout
/// re-locks to the fresh live edge, clearing 275 ms scan-shield inflation.
#[inline]
pub fn medium_blackout_relock_cushion(
    initial_wifi_floor: f32,
    hal_burst_sf: f32,
    hal_margin_sf: f32,
) -> f32 {
    (initial_wifi_floor + 4.0).max(hal_burst_sf + hal_margin_sf)
}

/// Returns `true` when an empty-tick stall qualifies as a genuine isolated AP
/// roam blackout (both `>= 200 ms` playhead starvation and `>= 400 ms` total
/// RX packet silence, not already inside an active storm `scan_shield`, and
/// outside the post-relock cooldown).
#[inline]
pub fn should_arm_medium_blackout_relock(
    consecutive_empty_ticks: u16,
    rx_silence: Duration,
    pre_blackout_scan_shield_active: bool,
    relock_cooldown_active: bool,
) -> bool {
    !pre_blackout_scan_shield_active
        && !relock_cooldown_active
        && consecutive_empty_ticks >= MEDIUM_BLACKOUT_RELOCK_EMPTY_TICKS
        && rx_silence >= MEDIUM_BLACKOUT_MIN_RX_SILENCE
}

/// Returns `true` when recovering from a genuine isolated medium Wi-Fi roaming
/// blackout (`>= 200 ms` empty ticks AND `>= 400 ms` total RX silence, with no
/// pre-existing storm `scan_shield` and outside the post-relock cooldown) and
/// a fresh arrival clump sits substantially ahead of the post-roam target
/// cushion. Bypasses the roam-induced `scan_shield` so the playhead re-locks
/// cleanly to live instead of staying pinned ~290 ms behind.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn should_relock_medium_blackout(
    pre_batch_empty_ticks: u16,
    pre_batch_rx_silence: Duration,
    relock_window_active: bool,
    pre_blackout_scan_shield_active: bool,
    relock_cooldown_active: bool,
    seq_delta_max: i16,
    relock_target_subframes: i16,
    resync_ahead: i16,
) -> bool {
    if pre_blackout_scan_shield_active || relock_cooldown_active {
        return false;
    }
    let blackout_armed = (pre_batch_empty_ticks >= MEDIUM_BLACKOUT_RELOCK_EMPTY_TICKS
        && pre_batch_rx_silence >= MEDIUM_BLACKOUT_MIN_RX_SILENCE)
        || relock_window_active;
    blackout_armed
        && seq_delta_max > relock_target_subframes.saturating_add(8)
        && seq_delta_max <= resync_ahead
}

/// Consecutive `0‰` clean 500 ms feedback windows (3.0 s) required to disarm a
/// non-BT Wi-Fi `scan_shield` early instead of waiting out the 25 s hold and
/// 1.0 ms/s decay tail. Bluetooth coexistence keeps its full hold window.
pub const SCAN_SHIELD_CLEAN_DISARM_WINDOWS: u16 = 6;

/// Disarm a non-BT `scan_shield` cleanly once `clean_windows` consecutive `0‰`
/// feedback windows have elapsed with zero empty ticks. Returns `true` when an
/// active or decaying non-BT shield was cleared; always leaves BT coex shielded.
#[inline]
pub fn disarm_non_bt_scan_shield_on_clean_windows(
    bt_active: bool,
    clean_windows: u16,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
) -> bool {
    if bt_active || clean_windows < SCAN_SHIELD_CLEAN_DISARM_WINDOWS {
        return false;
    }
    if shield_until.is_some() || *shield_subframes > 0.0 {
        *shield_until = None;
        *shield_subframes = 0.0;
        true
    } else {
        false
    }
}

/// Decay step per 500 ms feedback window once `SCAN_SHIELD_HOLD` expires during
/// active audio (`0.20 sf / 500 ms = 0.40 sf/s = 1.0 ms/s`). Staying below the
/// resampler's inaudible `+1100 ppm` excess-cushion drain rate (`0.44 sf/s`)
/// lets the clock loop drain the extra buffer smoothly without ever tripping
/// `trim_post_stall_backlog_with_hal` mid-song.
pub const SCAN_SHIELD_DECAY_STEP_SUBFRAMES: f32 = 0.20;

#[inline]
pub(super) fn base_wifi_ceiling(bt_active: bool, pkt_subframes: u8) -> f32 {
    if bt_active {
        48.0 // 120 ms: BT keeps its generous scan headroom
    } else if pkt_subframes >= 4 {
        36.0 // 90 ms: non-BT 10 ms framing
    } else {
        28.0 // 70 ms: non-BT 2-subframe Wi-Fi (down from 40 sf / 100 ms)
    }
}

/// Gradually ramp down an expired `scan_shield_subframes` ceiling during active
/// audio so `target_buf` never drops off a cliff and triggers a mid-song hard
/// skip in `trim_post_stall_backlog_with_hal`.
#[inline]
pub fn decay_expired_scan_shield(
    bt_active: bool,
    pkt_subframes: u8,
    now: Instant,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
    step_sf: f32,
) {
    if let Some(until) = *shield_until {
        if now < until {
            return;
        }
        *shield_until = None;
    }
    if *shield_subframes <= 0.0 {
        *shield_subframes = 0.0;
        return;
    }
    let base_cap = base_wifi_ceiling(bt_active, pkt_subframes);
    let next = (*shield_subframes - step_sf.max(0.0)).max(0.0);
    if next <= base_cap {
        *shield_subframes = 0.0;
    } else {
        *shield_subframes = next;
    }
}

#[inline]
pub fn effective_wifi_ceiling(
    bt_active: bool,
    pkt_subframes: u8,
    now: Instant,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
) -> f32 {
    let base_cap = base_wifi_ceiling(bt_active, pkt_subframes);
    if let Some(until) = *shield_until {
        if now >= until {
            // Hold expired: disarm the hold timer but retain `shield_subframes`
            // so `decay_expired_scan_shield` ramps it down smoothly instead of
            // dropping the ceiling off a cliff during live audio.
            *shield_until = None;
        }
    }
    if *shield_subframes > base_cap {
        *shield_subframes
    } else {
        if shield_until.is_none() {
            *shield_subframes = 0.0;
        }
        base_cap
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn effective_link_ceiling(
    usb_link: bool,
    bt_active: bool,
    pkt_subframes: u8,
    now: Instant,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
    hal_burst_sf: f32,
    hal_margin_sf: f32,
) -> f32 {
    if usb_link {
        *shield_until = None;
        *shield_subframes = 0.0;
        return USB_ADAPTIVE_MAX_SUBFRAMES.max(hal_burst_sf + hal_margin_sf + 4.0);
    }
    let wifi_cap =
        effective_wifi_ceiling(bt_active, pkt_subframes, now, shield_until, shield_subframes);
    // Large output HAL bursts (e.g. 20 ms BT A2DP or 26.7 ms Samsung Dolby)
    // consume more of the decoupler than a 5 ms HAL (6.0 sf baseline). Preserving
    // the same net jitter headroom above the HAL floor prevents repeated
    // BacklogTrim -> underrun -> PLC oscillations on Dolby/20 ms HAL routes.
    if bt_active {
        return wifi_cap;
    }
    let hal_extra = (hal_burst_sf + hal_margin_sf - 6.0).max(0.0);
    wifi_cap.max(base_wifi_ceiling(false, pkt_subframes) + hal_extra)
}

/// A packet this far behind the playhead is outside the 35 ms maximum jitter
/// buffer. Treat it as a new stream instead of discarding hundreds of
/// milliseconds of audio after a host restart. 32 subframes = 80 ms.
pub const STREAM_RESYNC_BEHIND_SUBFRAMES: i16 = -32;

#[inline]
#[cfg(any(test, feature = "sim-internals"))]
pub fn needs_stream_resync(seq_delta: i16) -> bool {
    !(STREAM_RESYNC_BEHIND_SUBFRAMES..=STREAM_RESYNC_AHEAD_SUBFRAMES).contains(&seq_delta)
}

/// Maximum forward re-sync jump, bounded by the sequencer ring.
///
/// A decoupler holding a long group-sync cushion used to push the adaptive
/// allowance past `RING_SLOTS`, so a resync jumped to a sequence that aliases
/// an existing slot and stale audio resurfaced. Keep at least four slots of
/// separation from the ring wrap.
#[inline]
pub fn resync_ahead_subframes(fifo_now_subframes: i16) -> i16 {
    STREAM_RESYNC_AHEAD_SUBFRAMES
        .max(fifo_now_subframes.saturating_add(16))
        .min((RING_SLOTS as i16) - 4)
}

/// Whether an arriving packet with `seq_delta > resync_ahead` is a contiguous
/// continuation of an AP-flushed recovery clump already being drained in the
/// current `recv_from` batch.
///
/// Letting contiguous clumps (`<= RING_SLOTS - 4` = 252 subframes) finish
/// draining before `trim_post_stall_backlog_with_hal` runs avoids spurious
/// mid-batch `seq_delta = 184` stream resyncs while guaranteeing newer
/// subframes never exceed the `RING_SLOTS` (256) ring capacity.
#[inline]
pub fn is_contiguous_clump_continuation(
    batch_packets: usize,
    batch_max_end_seq: u16,
    base_seq: u16,
    seq_delta: i16,
) -> bool {
    batch_packets > 0
        && (base_seq.wrapping_sub(batch_max_end_seq) as i16) <= 16
        && seq_delta <= (RING_SLOTS as i16) - 4
}

/// Emergency PLC watermark for the output decoupler, in samples.
///
/// During steady playback (`consecutive_empty_ticks == 0 && !link_jittering`)
/// the burst floor is capped at two subframes so a large Dolby/BT callback
/// never trips PLC on every normal drain. Once a stall begins
/// (`consecutive_empty_ticks >= 1`) or the adaptive Wi-Fi cushion is actively
/// elevated above its baseline floor (`link_jittering`), the floor lifts to
/// one full HAL burst so those callbacks receive continuous, smooth PLC
/// fade-out instead of partial-callback underruns. The result stays below one
/// subframe of FIFO headroom.
#[inline]
pub fn plc_emergency_watermark_samples(
    base_plc_samples: usize,
    hal_burst_samples: usize,
    one_subframe_samples: usize,
    fifo_watermark: usize,
    consecutive_empty_ticks: u16,
    link_jittering: bool,
) -> usize {
    let plc_burst_floor = if link_jittering || consecutive_empty_ticks >= 1 {
        hal_burst_samples
    } else {
        hal_burst_samples.min(one_subframe_samples * 2)
    };
    base_plc_samples
        .max(plc_burst_floor)
        .min(fifo_watermark.saturating_sub(one_subframe_samples).max(2))
}

#[inline]
pub fn is_link_jittering(
    adaptive_wifi_subframes: f32,
    initial_wifi_floor: f32,
    hal_burst_sf: f32,
    hal_margin_sf: f32,
) -> bool {
    adaptive_wifi_subframes > initial_wifi_floor.max(hal_burst_sf + hal_margin_sf) + 1.0
}

/// Dynamic backward resync threshold, bounded by the sequencer ring.
///
/// During an active Wi-Fi background scan or scan-shield window, emergency PLC
/// can advance `next_play_seq` by 40..120+ subframes before the AP flushes its
/// queued pre-scan packets. Scaling the backward threshold with the active
/// Wi-Fi cushion and PLC burst length prevents those delayed retransmits from
/// triggering a hard backwards stream resync storm while keeping the tight -32
/// (-80 ms) host-restart detector during normal steady-state streaming.
#[inline]
pub fn resync_behind_subframes(adaptive_wifi_subframes: f32, consecutive_empty_ticks: u16) -> i16 {
    let cushion_allowance = (adaptive_wifi_subframes.ceil() as i16).saturating_add(16);
    let plc_allowance = (consecutive_empty_ticks as i16).saturating_add(16);
    STREAM_RESYNC_BEHIND_SUBFRAMES
        .min(-cushion_allowance)
        .min(-plc_allowance)
        .max(-((RING_SLOTS as i16) - 4))
}

/// Decode a `CodecMode::RawPcm16` payload.
///
/// The lossless encoder's raw fallback is a tagged 481-byte frame
/// (`TAG_RAW_PCM16` + 480 bytes). A raw-mode sender may also omit the tag and
/// send exactly 480 bytes. Accept both so the mode is not tied to one
/// historical framing choice.
pub fn decode_raw_pcm16_payload(payload: &[u8], out: &mut [f32; SUBFRAME_STEREO_SAMPLES]) -> bool {
    if payload.len() == SUBFRAME_STEREO_SAMPLES * 2 {
        const INV_I16_SCALE: f32 = 1.0 / 32768.0;
        for (dst, &bytes) in out.iter_mut().zip(payload.as_chunks::<2>().0) {
            *dst = (i16::from_le_bytes(bytes) as f32) * INV_I16_SCALE;
        }
        return true;
    }

    let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    if decode_lossless_subframe(payload, &mut pcm_i16).is_ok() {
        audioshare_protocol::lpc_lossless::i16_subframe_to_f32(&pcm_i16, out);
        return true;
    }
    false
}

/// Detects a CELT inter-frame band-energy (`oldBandE`) runaway right after
/// consecutive PLC frames (where a channel hard-rails at `>= 0.999` across
/// `>= 4` samples in a single 2.5 ms subframe).
#[inline]
pub fn opus_post_plc_rail_blowup(subframe: &[f32]) -> bool {
    let mut clipped_l = 0usize;
    let mut clipped_r = 0usize;
    for pair in subframe.as_chunks::<2>().0 {
        clipped_l += usize::from(pair[0].abs() >= 0.999);
        clipped_r += usize::from(pair[1].abs() >= 0.999);
    }
    clipped_l >= 4 || clipped_r >= 4
}

/// True when a compressed packet's primary payload is Opus RLD.
///
/// The header mode is authoritative for current hosts. The payload tag check
/// also covers a packet whose header was switched to `CompressedLowDelay`
/// after an Opus encode failure mid-bundle: its first subframe may still be
/// Opus, and splicing zero-lookahead ADPCM FEC into that stream would jump
/// the waveform by one subframe.
#[inline]
pub fn primary_is_opus(mode: CodecMode, primary_payload: &[u8]) -> bool {
    mode == CodecMode::OpusRld || primary_payload.get(2) == Some(&TAG_OPUS_RLD)
}

/// Returns `true` when `encoded` is a tagged 2.5 ms single-frame CELT Opus
/// payload (`config >= 16`, `(config & 3) == 0`, single frame `c == 0`).
#[inline]
pub(super) fn opus_frame_is_2_5ms(encoded: &[u8]) -> bool {
    if encoded.len() < 2 || encoded[0] != TAG_OPUS_RLD {
        return false;
    }
    let toc = encoded[1];
    let config = toc >> 3;
    config >= 16 && (config & 3) == 0 && (toc & 3) == 0
}

/// Decode a buffered Opus ring slot (native 2.5 ms, 5.0 ms, or 10.0 ms) at
/// playhead pop time. For 5.0 ms (2 sf) or 10.0 ms (4 sf) native frames, the
/// first subframe is returned in `out_f32` and the remaining 1..=3 subframes
/// are queued into `opus_tail` so subsequent playhead pops stay inside Opus
/// without resetting the stateful CELT decoder.
pub(super) fn decode_opus_ring_slot(
    decoder: &mut OpusStreamDecoder,
    seq: u16,
    encoded: &[u8],
    from_red: bool,
    opus_tail: &mut OpusDecodedTail,
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if opus_frame_is_2_5ms(encoded) && encoded.len() <= MAX_OPUS_SUBFRAME_BYTES {
        opus_tail.last_native_end_seq = None;
        return decoder.decode_subframe_at_seq(seq, encoded, out_f32);
    }

    if let Some(prev_end) = opus_tail.last_native_end_seq {
        if (seq.wrapping_sub(prev_end) as i16) <= 0 {
            return false;
        }
    }

    let Some(frames) =
        decoder.decode_frame_at_seq(seq, encoded, opus_tail.native_scratch_mut())
    else {
        return false;
    };
    let sf_count = frames / SUBFRAME_FRAMES;
    if sf_count == 0 || sf_count > 4 {
        return false;
    }
    opus_tail.commit_native_scratch(seq, sf_count, from_red, out_f32);
    true
}

/// Number of skipped Opus subframes immediately preceding `new_play_seq`
/// decoded into a fresh `OpusStreamDecoder` to warm CELT MDCT overlap and
/// band-energy predictors after a `> 4` subframe playhead jump.
pub(super) const OPUS_SKIP_WARMUP_SUBFRAMES: u16 = 4;

/// Returns `true` when at least one non-empty Opus payload exists in the
/// warmup window `[warm_start, new_play_seq)` so lossless or empty-gap skips
/// avoid allocating a fresh `OpusStreamDecoder`.
#[inline]
pub(super) fn has_opus_warmup_slot(warm_start: u16, new_play_seq: u16, opus_ring: &[OpusPacketSlot]) -> bool {
    let mut w = warm_start;
    while w != new_play_seq {
        let idx = (w as usize) & (RING_SLOTS - 1);
        if opus_ring[idx].seq == Some(w) && opus_ring[idx].len > 0 {
            return true;
        }
        w = w.wrapping_add(1);
    }
    false
}

/// Decide whether an Opus RED-recovered slot at `next_play_seq` should be held
/// briefly for an in-flight primary packet before decoding RED.
///
/// Shared by `refill_poll` and the refill loop so the RX thread sleeps cleanly
/// in `wait_udp_readable` whenever the refill loop will hold for the primary.
#[inline]
pub(super) fn should_hold_opus_red_slot(
    has_opus_tail: bool,
    has_opus_ring: bool,
    opus_ring_from_red: bool,
    owd_gradient_ms_x10: i16,
) -> bool {
    !has_opus_tail && has_opus_ring && opus_ring_from_red && owd_gradient_ms_x10 <= 20
}

/// Snap a backlog-trim target sequence to a populated packet boundary so
/// native multi-subframe Opus frames (5 ms = 2 sf, 10 ms = 4 sf) are never
/// split mid-frame into synthetic WSOLA PLC.
///
/// Scans forward across `[target..=latest_rx_seq]` (bounded by `RING_SLOTS`)
/// for the first populated `sequencer` or `opus_ring` slot. If `target` lands
/// inside the trailing multi-subframe Opus packet (`target <= latest_rx_seq`
/// with no populated slot ahead), steps back up to 3 subframes (strictly after
/// `old_play_seq`) to land on that packet's base sequence; never skips past
/// `latest_rx_seq`.
#[inline]
pub(super) fn snap_trim_target_to_packet_boundary(
    old_play_seq: u16,
    target: u16,
    latest_rx_seq: u16,
    sequencer: &ZeroJitterSequencer,
    opus_ring: &[OpusPacketSlot],
) -> u16 {
    let max_forward = (latest_rx_seq.wrapping_sub(target) as i16).min((RING_SLOTS - 1) as i16);
    if max_forward < 0 {
        return target;
    }
    for step in 0..=(max_forward as u16) {
        let probe = target.wrapping_add(step);
        let idx = (probe as usize) & (RING_SLOTS - 1);
        if !sequencer.is_slot_missing(probe) || opus_ring[idx].seq == Some(probe) {
            return probe;
        }
    }
    for back in 1u16..=3 {
        let probe = target.wrapping_sub(back);
        if (probe.wrapping_sub(old_play_seq) as i16) <= 0 {
            break;
        }
        let idx = (probe as usize) & (RING_SLOTS - 1);
        if opus_ring[idx].seq == Some(probe) {
            return probe;
        }
    }
    target
}

/// Invalidate every skipped slot across `[old_play_seq, new_play_seq)` in the
/// sequencer, Opus ring, and per-slot codec-mode table. When a jump skips more
/// than 4 subframes (>10 ms), pre-scan the last 4 skipped slots for a valid
/// Opus payload before allocating a fresh `OpusStreamDecoder` (zero allocation
/// on lossless or empty-gap skips), then warm-recover CELT MDCT overlap and
/// band-energy predictors before clearing all skipped slots.
#[inline]
pub fn clear_skipped_playhead_slots(
    old_play_seq: u16,
    new_play_seq: u16,
    sequencer: &ZeroJitterSequencer,
    opus_ring: &mut [OpusPacketSlot],
    slot_codec_mode: &mut [Option<(u16, CodecMode)>],
    opus_decoder: &mut Option<OpusStreamDecoder>,
) {
    let skipped = new_play_seq.wrapping_sub(old_play_seq) as i16;
    if skipped <= 0 {
        return;
    }
    if skipped > 4 {
        let warmup = (skipped as u16).min(OPUS_SKIP_WARMUP_SUBFRAMES);
        let warm_start = new_play_seq.wrapping_sub(warmup);
        if has_opus_warmup_slot(warm_start, new_play_seq, opus_ring) {
            let mut warmed_decoder = OpusStreamDecoder::new();
            let mut warmed = false;
            if let Some(dec) = warmed_decoder.as_mut() {
                let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut w = warm_start;
                while w != new_play_seq {
                    let idx = (w as usize) & (RING_SLOTS - 1);
                    if opus_ring[idx].seq == Some(w) {
                        let len = opus_ring[idx].len as usize;
                        if len > 0 {
                            let payload = &opus_ring[idx].data[..len];
                            let ok = if opus_frame_is_2_5ms(payload)
                                && len <= MAX_OPUS_SUBFRAME_BYTES
                            {
                                dec.decode_subframe_at_seq(w, payload, &mut discard)
                            } else {
                                let mut native_discard = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
                                dec.decode_frame_at_seq(w, payload, &mut native_discard)
                                    .is_some()
                            };
                            if ok {
                                warmed = true;
                            }
                        }
                    }
                    w = w.wrapping_add(1);
                }
            }
            *opus_decoder = if warmed { warmed_decoder } else { None };
        } else {
            *opus_decoder = None;
        }
    }
    let mut s = old_play_seq;
    while s != new_play_seq {
        sequencer.clear_slot(s);
        let idx = (s as usize) & (RING_SLOTS - 1);
        if opus_ring[idx].seq == Some(s) {
            opus_ring[idx].seq = None;
            opus_ring[idx].from_red = false;
        }
        if matches!(slot_codec_mode[idx], Some((seq_tag, _)) if seq_tag == s) {
            slot_codec_mode[idx] = None;
        }
        s = s.wrapping_add(1);
    }
}

/// Reset client RX stream state when 400 consecutive live-edge empty ticks
/// (1000 ms) trigger a PLC burst resync.
///
/// Uses `BurstDecouplerRing::request_clear()` so any buffered silence/audio is
/// invalidated immediately for `available_samples()` and discarded atomically
/// on the consumer thread without racing `read_idx`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn reset_on_plc_burst_resync(
    telemetry: &ClientTelemetry,
    sequencer: &mut ZeroJitterSequencer,
    burst_fifo: &BurstDecouplerRing,
    resampler: &mut ClockDriftResampler,
    clock_anchor: &mut ClockSetpointAnchor,
    opus_decoder: &mut Option<OpusStreamDecoder>,
    opus_ring: &mut [OpusPacketSlot],
    slot_codec_mode: &mut [Option<(u16, CodecMode)>],
) {
    telemetry.stream_resyncs.fetch_add(1, Ordering::Relaxed);
    telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
    telemetry.buffered_audio_us.store(0, Ordering::Relaxed);
    telemetry.client_vu_peak_pct.store(0, Ordering::Relaxed);
    telemetry.client_vu_peak_lr_packed.store(0, Ordering::Relaxed);
    sequencer.reset();
    burst_fifo.request_clear();
    *opus_decoder = None;
    resampler.reset_clock_controller();
    clock_anchor.reset();
    clear_opus_ring_and_modes(opus_ring, slot_codec_mode);
}

/// Reset both the clock-drift controller and the sinc/anti-aliasing filter
/// state when an audio output stream reopens so stale pre-reopen audio never
/// leaks into the post-reopen fade-in.
#[inline]
pub(super) fn reset_resampler_on_output_reopen(resampler: &mut ClockDriftResampler) {
    resampler.reset_clock_controller();
    resampler.reset_filter_state();
}

/// Compute the clock-anchor floor in subframes while respecting `gaming_lock`
/// and capping at the active `wm_subframes` so BT coex floors never bias
/// Gaming mode upward or invert `ClockSetpointAnchor`'s clamp bounds.
#[inline]
pub(super) fn clock_anchor_floor_subframes(
    gaming_lock: bool,
    base_target: f32,
    initial_wifi_floor: f32,
    hal_burst_sf: f32,
    hal_margin_sf: f32,
    wm_subframes: f32,
) -> f32 {
    (if gaming_lock {
        base_target
    } else {
        initial_wifi_floor.max(hal_burst_sf + hal_margin_sf)
    })
    .min(wm_subframes)
}

/// Returns `true` when an incoming `SilenceHeartbeat` packet is stale/reordered
/// behind the active audio stream's `latest_rx_seq` (using 16-bit signed wrap
/// distance) and must be discarded before updating `last_packet_instant`,
/// `trace_tracker`, or telemetry counters.
#[inline]
pub(super) fn is_stale_silence_heartbeat(
    mode: CodecMode,
    stream_initialized: bool,
    server_dtx_silent: bool,
    base_seq: u16,
    latest_rx_seq: u16,
) -> bool {
    mode == CodecMode::SilenceHeartbeat
        && stream_initialized
        && !server_dtx_silent
        && (base_seq.wrapping_sub(latest_rx_seq) as i16) < 0
}

/// Clear stale buffered-audio telemetry, late-drop expansion credits, and
/// packet-trace sequence epoch when an audio output stream reopens.
#[inline]
pub(super) fn reset_tracking_on_output_reopen(
    telemetry: &ClientTelemetry,
    stream_initialized: bool,
    late_drop_tracker: &mut LateDropCushionTracker,
    trace_batch: &mut PacketTraceBatch,
    packet_trace: &Mutex<PacketTraceRing>,
    trace_tracker: &mut LivePacketTraceTracker,
) {
    telemetry.buffered_audio_us.store(0, Ordering::Relaxed);
    if stream_initialized {
        late_drop_tracker.reset();
        trace_batch.flush(packet_trace);
        trace_tracker.reset_sequence_epoch();
    }
}

/// Poll atomic diagnostic tone triggers (`ping_chime_trigger` and
/// `channel_check_trigger`) and arm the corresponding generators for `role`.
#[inline]
pub(super) fn poll_diagnostic_tone_triggers(
    telemetry: &ClientTelemetry,
    role: audioshare_protocol::sync_and_eq::ChannelRole,
    ping_chime: &mut audioshare_protocol::sync_and_eq::PingChimeGenerator,
    channel_check: &mut audioshare_protocol::sync_and_eq::ChannelCheckGenerator,
    last_channel_check_seq: &mut u32,
) {
    if telemetry.ping_chime_trigger.load(Ordering::Relaxed)
        && telemetry.ping_chime_trigger.swap(false, Ordering::AcqRel)
    {
        ping_chime.trigger(role);
    }
    let check_seq = telemetry.channel_check_trigger.load(Ordering::Acquire);
    if check_seq != *last_channel_check_seq {
        *last_channel_check_seq = check_seq;
        channel_check.trigger(role);
    }
}

/// Poll diagnostic triggers and synthesize zero-base subframes into `burst_fifo`
/// during Smart DTX silence or pre-stream standby without advancing `next_play_seq`.
#[allow(clippy::too_many_arguments)]
pub(super) fn refill_diagnostic_tones_during_standby(
    telemetry: &ClientTelemetry,
    ping_chime: &mut audioshare_protocol::sync_and_eq::PingChimeGenerator,
    channel_check: &mut audioshare_protocol::sync_and_eq::ChannelCheckGenerator,
    last_channel_check_seq: &mut u32,
    resampler: &mut ClockDriftResampler,
    resampled_out: &mut [f32],
    burst_fifo: &BurstDecouplerRing,
    fifo_watermark: usize,
    one_subframe_samples: usize,
    last_pushed_sample: &mut [f32; 2],
) -> usize {
    let role = audioshare_protocol::sync_and_eq::ChannelRole::from_u8(
        telemetry.channel_role.load(Ordering::Relaxed),
    );
    poll_diagnostic_tone_triggers(
        telemetry,
        role,
        ping_chime,
        channel_check,
        last_channel_check_seq,
    );
    let mut synthesized = 0usize;
    while (ping_chime.is_active() || channel_check.is_active())
        && burst_fifo.available_samples() < fifo_watermark
        && burst_fifo
            .capacity_samples()
            .saturating_sub(burst_fifo.available_samples())
            >= one_subframe_samples + 32
    {
        let mut raw_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        ping_chime.mix_into_subframe(&mut raw_subframe);
        channel_check.mix_into_subframe(&mut raw_subframe);

        let vu_lr = vu_peak_lr_packed(&raw_subframe);
        let (vu_l, vu_r) = unpack_vu_lr(vu_lr);
        telemetry
            .client_vu_peak_lr_packed
            .store(vu_lr, Ordering::Relaxed);
        telemetry
            .client_vu_peak_pct
            .store(vu_l.max(vu_r), Ordering::Relaxed);

        let written_frames = resampler.process(&raw_subframe, resampled_out);
        soft_limit_post_resample(&mut resampled_out[..written_frames * 2]);
        if written_frames > 0 {
            *last_pushed_sample = [
                resampled_out[written_frames * 2 - 2],
                resampled_out[written_frames * 2 - 1],
            ];
        }
        let pushed = burst_fifo.push_samples(&resampled_out[..written_frames * 2]);
        if pushed == 0 {
            break;
        }
        synthesized += 1;
    }
    if synthesized > 0 && !ping_chime.is_active() && !channel_check.is_active() {
        telemetry
            .client_vu_peak_lr_packed
            .store(0, Ordering::Relaxed);
        telemetry.client_vu_peak_pct.store(0, Ordering::Relaxed);
    }
    synthesized
}

#[inline]
pub(super) fn clear_opus_ring_and_modes(
    opus_ring: &mut [OpusPacketSlot],
    slot_codec_mode: &mut [Option<(u16, CodecMode)>],
) {
    slot_codec_mode.fill(None);
    for slot in opus_ring {
        slot.seq = None;
        slot.from_red = false;
    }
}


/// Decode a compressed-mode primary payload by its self-identifying tag.
///
/// The host can switch between the pure-Rust VBR codec and Opus live, so the
/// tag is authoritative even when the wire header says
/// `CompressedLowDelay` or `OpusRld`. Dropping the Opus decoder when a
/// non-Opus payload arrives prevents stale codec history from leaking across
/// a backend switch or a stream resync.
///
/// When the payload is Opus, any sequence gap is concealed by the codec's own
/// CELT PLC and delivered straight into the sequencer. Opus RLD carries a
/// 2.5 ms lookahead, so those PLC frames are phase-aligned with the primary
/// stream; the zero-lookahead IMA-ADPCM FEC backup is not (it would jump the
/// waveform by one subframe), so the caller skips that backup for Opus.
pub fn decode_compressed_payload(
    payload: &[u8],
    seq: u16,
    opus_decoder: &mut Option<OpusStreamDecoder>,
    sequencer: &ZeroJitterSequencer,
    next_play_seq: u16,
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if payload.first() == Some(&TAG_OPUS_RLD) {
        if opus_decoder.is_none() {
            *opus_decoder = OpusStreamDecoder::new();
        }
        return opus_decoder
            .as_mut()
            .map(|decoder| {
                decoder.decode_subframe_with_plc(seq, payload, out, |missed_seq, plc_pcm| {
                    // Only fill slots that are still ahead of the playhead and
                    // genuinely empty. A late primary copy may arrive later and
                    // is allowed to replace this concealment.
                    if (missed_seq.wrapping_sub(next_play_seq) as i16) >= 0
                        && sequencer.is_slot_missing(missed_seq)
                    {
                        sequencer.try_heal_with_fec(missed_seq, plc_pcm);
                    }
                })
            })
            .unwrap_or(false);
    }

    // A non-Opus frame means the host switched back to VBR (or sent a legacy
    // ADPCM frame). Reset the Opus decoder so a later switch starts clean.
    *opus_decoder = None;
    if payload.first() == Some(&TAG_VBR_BFP) {
        decode_vbr_subframe_to_f32(payload, out)
    } else {
        // Legacy fallback: older hosts used a raw 124-byte IMA-ADPCM frame as
        // the compressed primary payload. The FEC decoder also reads those.
        decode_fec_subframe_to_f32(payload, out)
    }
}

/// Heal one missing sequencer slot from a 124-byte ADPCM FEC frame.
///
/// Only slots still ahead of the playhead and genuinely missing are touched;
/// a late primary copy can always replace the concealment afterwards.
#[inline]
pub(super) fn heal_fec_slot(
    sequencer: &ZeroJitterSequencer,
    seq: u16,
    next_play_seq: u16,
    payload: &[u8],
    slot_codec_mode: Option<&mut [Option<(u16, CodecMode)>]>,
) {
    let delta = seq.wrapping_sub(next_play_seq) as i16;
    if delta < 0 || delta >= RING_SLOTS as i16 || !sequencer.is_slot_missing(seq) {
        return;
    }
    let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let is_lpc_red = payload.first() == Some(&TAG_LPC_RED);
    let decoded = if is_lpc_red {
        decode_lpc_red_to_f32(payload, &mut pcm_f32)
    } else if decode_fec_subframe_to_f32(payload, &mut pcm_f32) {
        // Legacy 4-bit IMA ADPCM FEC exhibits high-frequency staircase
        // quantization steps (especially at frame onset and when upsampled to
        // 96 kHz). One zero-phase 3-tap symmetric [0.15, 0.70, 0.15] pass
        // removes Nyquist staircase clicks while preserving audio-band phase
        // and amplitude (< 0.01 dB loss at 1 kHz).
        let mut prev_l = pcm_f32[0];
        let mut prev_r = pcm_f32[1];
        for i in 1..(SUBFRAME_FRAMES - 1) {
            let cur_l = pcm_f32[i * 2];
            let cur_r = pcm_f32[i * 2 + 1];
            let next_l = pcm_f32[(i + 1) * 2];
            let next_r = pcm_f32[(i + 1) * 2 + 1];
            pcm_f32[i * 2] = 0.15 * prev_l + 0.70 * cur_l + 0.15 * next_l;
            pcm_f32[i * 2 + 1] = 0.15 * prev_r + 0.70 * cur_r + 0.15 * next_r;
            prev_l = cur_l;
            prev_r = cur_r;
        }
        true
    } else {
        false
    };
    if decoded {
        // `ZeroJitterSequencer::pop_next` performs an 8-frame raised-cosine
        // boundary splice on every `STATUS_HEALED_BY_FEC` entry and exit so
        // lossless <-> LPC-RED / ADPCM transitions never click.
        sequencer.try_heal_with_fec(seq, &pcm_f32);
        if let Some(modes) = slot_codec_mode {
            let idx = (seq as usize) & (RING_SLOTS - 1);
            if idx < modes.len() {
                let mode = if is_lpc_red {
                    CodecMode::StudioLosslessLpc
                } else {
                    CodecMode::CompressedLowDelay
                };
                modes[idx] = Some((seq, mode));
            }
        }
    }
}

/// Heal every complete FEC frame in one FEC field.
///
/// Supports both variable-length stateless Hybrid LPC-RED (`TAG_LPC_RED`)
/// backups and legacy 124-byte ADPCM FEC frames (`step = 1` single or
/// `step = 2` interleaved paired fields). A trailing partial frame is ignored.
pub(super) fn heal_fec_field(
    sequencer: &ZeroJitterSequencer,
    base_seq: u16,
    next_play_seq: u16,
    payload: &[u8],
    first_back: u16,
    step: u16,
    mut slot_codec_mode: Option<&mut [Option<(u16, CodecMode)>]>,
) {
    if payload.first() == Some(&TAG_LPC_RED) {
        heal_fec_slot(
            sequencer,
            base_seq.wrapping_sub(first_back),
            next_play_seq,
            payload,
            slot_codec_mode,
        );
        return;
    }
    let mut remaining = payload;
    let mut back = first_back;
    while remaining.len() >= ADPCM_FEC_BYTES {
        let (chunk, tail) = remaining.split_at(ADPCM_FEC_BYTES);
        heal_fec_slot(
            sequencer,
            base_seq.wrapping_sub(back),
            next_play_seq,
            chunk,
            slot_codec_mode.as_deref_mut(),
        );
        remaining = tail;
        back = back.wrapping_add(step);
    }
}

/// Heal the slots covered by a packet's two FEC fields.
///
/// Normal framing carries one 124-byte frame per field (`N-1` and `N-2`).
/// Four-subframe 2.4 GHz framing carries two frames per field, interleaved:
/// `fec_n1 = [N-1, N-3]` and `fec_n2 = [N-2, N-4]`, so dropping a whole
/// 10 ms packet no longer leaves all four subframes unrecoverable. The
/// interleaving is a compatibility contract: the first frame of each field
/// keeps its legacy N-1/N-2 meaning, so an older client that only knows the
/// 124-byte layout still heals the right slots. A contiguous
/// `[N-1,N-2]`/`[N-3,N-4]` layout would make old clients place N-3 audio in
/// N-2's slot. A trailing partial frame is ignored.
#[allow(dead_code)]
pub(super) fn heal_packet_fec(
    base_seq: u16,
    next_play_seq: u16,
    fec_n1: &[u8],
    fec_n2: &[u8],
    sequencer: &ZeroJitterSequencer,
) {
    heal_packet_fec_with_modes(base_seq, next_play_seq, fec_n1, fec_n2, sequencer, None);
}

pub fn heal_packet_fec_with_modes(
    base_seq: u16,
    next_play_seq: u16,
    fec_n1: &[u8],
    fec_n2: &[u8],
    sequencer: &ZeroJitterSequencer,
    mut slot_codec_mode: Option<&mut [Option<(u16, CodecMode)>]>,
) {
    let paired = fec_n1.first() != Some(&TAG_LPC_RED)
        && fec_n2.first() != Some(&TAG_LPC_RED)
        && fec_n1.len() >= ADPCM_FEC_BYTES * 2;
    let step = if paired { 2 } else { 1 };
    heal_fec_field(
        sequencer,
        base_seq,
        next_play_seq,
        fec_n1,
        1,
        step,
        slot_codec_mode.as_deref_mut(),
    );
    heal_fec_field(
        sequencer,
        base_seq,
        next_play_seq,
        fec_n2,
        2,
        step,
        slot_codec_mode,
    );
}

}
use sim_policy::*;
pub use sim_policy::{vu_peak_percent, LateDropCushionTracker};

/// Production RX state-machine primitives exposed behind `--features sim-internals`
/// so deterministic integration tests and debug tools in `audioshare-sim-tests`
/// exercise the exact production logic with zero duplication.
#[cfg(feature = "sim-internals")]
pub mod sim_internals {
    pub use audioshare_protocol::opus_codec::OpusStreamDecoder;
    pub use audioshare_protocol::wire::CodecMode;

    pub use super::sim_policy::rx_state::OpusPacketSlot as OpusRingSlot;
    pub use super::sim_policy::rx_state::{
        ClockAnchorSample, ClockLoopPauseTracker, ClockSetpointAnchor, LossWindow, OwdTracker,
    };
    pub use super::ClientTelemetry;
    pub use super::LateDropCushionTracker;
    pub use super::sim_policy::{
        PLC_EMERGENCY_WATERMARK_SUBFRAMES,
        MIN_BACKLOG_OVER_TARGET_SUBFRAMES,
        ADAPTIVE_DECAY_MAX_FEC_PERMILLE,
        USB_ADAPTIVE_MIN_SUBFRAMES,
        USB_ADAPTIVE_MAX_SUBFRAMES,
        STREAM_RESYNC_AHEAD_SUBFRAMES,
        STREAM_RESYNC_BEHIND_SUBFRAMES,
        SCAN_SHIELD_TRIGGER_EMPTY_TICKS,
        SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS,
        SCAN_SHIELD_MAX_SUBFRAMES,
        SCAN_SHIELD_HOLD,
        SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
        MEDIUM_BLACKOUT_RELOCK_EMPTY_TICKS,
        MEDIUM_BLACKOUT_MIN_RX_SILENCE,
        MEDIUM_BLACKOUT_RELOCK_WINDOW,
        MEDIUM_BLACKOUT_RELOCK_COOLDOWN,
        max_backlog_over_target_subframes,
        is_usb_link,
        configured_wifi_floor,
        bt_coex_floor_for_link,
        wifi_floor_for_packet,
        hal_burst_margin_for_link,
        hal_burst_margin_for_mode,
        spike_cushion_subframes,
        spike_cushion_subframes_with_hal,
        spike_hold_duration,
        should_pause_clock_loop,
        late_drop_cushion_lift_subframes,
        in_flight_wait_subframes,
        in_flight_wait_for_cushion,
        should_hold_missing_slot,
        should_advance_client_playhead,
        gaming_base_target_subframes,
        decay_adaptive_cushion_for_link,
        decay_adaptive_cushion_synced, wifi_jitter_p95_floor,
        adaptive_hold_duration,
        clock_loop_observation,
        fifo_target_subframes,
        trim_post_stall_backlog_with_hal,
        trim_clean_recovery_backlog_with_hal,
        update_scan_shield,
        disarm_non_bt_scan_shield_on_clean_windows,
        decay_expired_scan_shield,
        should_jump_live_edge_blackout,
        medium_blackout_relock_cushion,
        should_arm_medium_blackout_relock,
        should_relock_medium_blackout,
        effective_wifi_ceiling,
        effective_link_ceiling,
        needs_stream_resync,
        resync_ahead_subframes,
        resync_behind_subframes,
        is_contiguous_clump_continuation,
        plc_emergency_watermark_samples,
        is_link_jittering,
        detect_playhead_codec_switch,
        update_pkt_subframe_count,
        opus_post_plc_rail_blowup,
        primary_is_opus,
        decode_compressed_payload,
        decode_raw_pcm16_payload,
        heal_packet_fec_with_modes,
        clear_skipped_playhead_slots,
        reset_on_plc_burst_resync,
    };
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

/// Default capacity of [`PacketTraceRing`] (~20-30 s of 10-15 ms packets).
pub const PACKET_TRACE_CAPACITY: usize = 2048;

/// One packet-arrival observation recorded on the RX hot path for offline
/// replay via `sim_probe --trace-in`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PacketTraceEntry {
    pub seq: u16,
    pub send_ms: f64,
    pub arrival_ms: f64,
    pub lost: bool,
    pub subframes: u8,
    pub codec_mode: CodecMode,
}

impl Default for PacketTraceEntry {
    fn default() -> Self {
        Self {
            seq: 0,
            send_ms: 0.0,
            arrival_ms: 0.0,
            lost: false,
            subframes: 0,
            codec_mode: CodecMode::StudioLosslessLpc,
        }
    }
}

#[inline]
fn trace_codec_mode_str(mode: CodecMode) -> &'static str {
    match mode {
        CodecMode::StudioLosslessLpc => "lossless_16",
        CodecMode::RawPcm16 => "raw_pcm16",
        CodecMode::CompressedLowDelay | CodecMode::OpusRld => "opus_160k",
        CodecMode::SilenceHeartbeat => "silence_heartbeat",
    }
}

/// Bounded fixed-capacity ring buffer recording packet arrival timings with
/// zero heap allocations on the real-time packet hot path.
pub struct PacketTraceRing {
    entries: Vec<PacketTraceEntry>,
    write_idx: usize,
    len: usize,
}

impl Default for PacketTraceRing {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketTraceRing {
    /// Allocate a fixed-capacity ring of [`PACKET_TRACE_CAPACITY`] slots.
    pub fn new() -> Self {
        Self::with_capacity(PACKET_TRACE_CAPACITY)
    }

    /// Allocate a fixed-capacity ring with `capacity` slots (clamped to >= 1).
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: vec![PacketTraceEntry::default(); cap],
            write_idx: 0,
            len: 0,
        }
    }

    /// Push a single packet arrival entry into the ring without allocating.
    #[inline]
    pub fn push(&mut self, entry: PacketTraceEntry) {
        let cap = self.entries.len();
        self.entries[self.write_idx] = entry;
        let next = self.write_idx + 1;
        self.write_idx = if next == cap { 0 } else { next };
        if self.len < cap {
            self.len += 1;
        }
    }

    /// Push a batch of entries using at most two contiguous `copy_from_slice`
    /// copies to minimize lock hold time during batched trace flushes.
    #[inline]
    pub fn push_slice(&mut self, entries: &[PacketTraceEntry]) {
        let n = entries.len();
        if n == 0 {
            return;
        }
        let cap = self.entries.len();
        if n >= cap {
            self.entries.copy_from_slice(&entries[n - cap..]);
            self.write_idx = 0;
            self.len = cap;
            return;
        }
        let first = (cap - self.write_idx).min(n);
        self.entries[self.write_idx..self.write_idx + first].copy_from_slice(&entries[..first]);
        if first < n {
            let second = n - first;
            self.entries[..second].copy_from_slice(&entries[first..]);
            self.write_idx = second;
        } else {
            let next = self.write_idx + first;
            self.write_idx = if next == cap { 0 } else { next };
        }
        self.len = (self.len + n).min(cap);
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.entries.len()
    }

    /// Iterate recorded entries in chronological (oldest-to-newest) order.
    pub fn iter(&self) -> impl Iterator<Item = &PacketTraceEntry> {
        let cap = self.entries.len();
        let (first, second) = if self.len < cap {
            (&self.entries[..self.len], &self.entries[0..0])
        } else {
            (&self.entries[self.write_idx..], &self.entries[..self.write_idx])
        };
        first.iter().chain(second.iter())
    }

    /// Export all recorded entries in the exact CSV format expected by
    /// `sim_probe --trace-in`.
    pub fn export_csv(&self) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(64 + self.len * 48);
        out.push_str("seq,send_ms,arrival_ms,lost,subframes,codec_mode\n");
        for e in self.iter() {
            let _ = writeln!(
                out,
                "{},{:.3},{:.3},{},{},{}",
                e.seq,
                e.send_ms,
                e.arrival_ms,
                u8::from(e.lost),
                e.subframes,
                trace_codec_mode_str(e.codec_mode),
            );
        }
        out
    }
}

/// Number of trace entries buffered locally on the RX thread before taking a
/// single non-blocking `try_lock` on [`PacketTraceRing`], cutting mutex RMWs
/// by 32× (from 400 Hz down to 12.5 Hz) while keeping tracing enabled by default.
const PACKET_TRACE_BATCH_SIZE: usize = 32;

/// Zero-allocation RX-thread batch buffer for [`PacketTraceRing`].
struct PacketTraceBatch {
    entries: [PacketTraceEntry; PACKET_TRACE_BATCH_SIZE],
    len: usize,
}

impl Default for PacketTraceBatch {
    fn default() -> Self {
        Self {
            entries: [PacketTraceEntry::default(); PACKET_TRACE_BATCH_SIZE],
            len: 0,
        }
    }
}

impl PacketTraceBatch {
    #[inline]
    fn push(&mut self, entry: PacketTraceEntry, ring: &Mutex<PacketTraceRing>) {
        if self.len == PACKET_TRACE_BATCH_SIZE {
            self.flush(ring);
        }
        self.entries[self.len] = entry;
        self.len += 1;
        if self.len == PACKET_TRACE_BATCH_SIZE {
            self.flush(ring);
        }
    }

    #[inline]
    fn flush(&mut self, ring: &Mutex<PacketTraceRing>) {
        if self.len == 0 {
            return;
        }
        if let Ok(mut guard) = ring.try_lock() {
            guard.push_slice(&self.entries[..self.len]);
        }
        self.len = 0;
    }
}

/// Number of 2.5 ms subframes buffered locally on the RX thread before taking
/// a single non-blocking `try_lock` on [`AudioSnapshotRing`], cutting mutex
/// RMWs 16× (from 400 Hz down to 25 Hz = 40 ms batches) with zero RT-path
/// heap allocations.
const AUDIO_SNAPSHOT_BATCH_SIZE: usize = 16;

/// Zero-RT-allocation RX-thread batch buffer for [`AudioSnapshotRing`].
/// Backed by a single pre-allocated boxed slice so the RX loop stack frame
/// stays small on Android threads.
struct AudioSnapshotBatch {
    subframes: Box<[[f32; SUBFRAME_STEREO_SAMPLES]]>,
    len: usize,
}

impl AudioSnapshotBatch {
    fn new() -> Self {
        Self {
            subframes: vec![[0.0f32; SUBFRAME_STEREO_SAMPLES]; AUDIO_SNAPSHOT_BATCH_SIZE]
                .into_boxed_slice(),
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, subframe: &[f32; SUBFRAME_STEREO_SAMPLES], ring: &Mutex<AudioSnapshotRing>) {
        if self.len == AUDIO_SNAPSHOT_BATCH_SIZE {
            self.flush(ring);
        }
        self.subframes[self.len] = *subframe;
        self.len += 1;
        if self.len == AUDIO_SNAPSHOT_BATCH_SIZE {
            self.flush(ring);
        }
    }

    #[inline]
    fn flush(&mut self, ring: &Mutex<AudioSnapshotRing>) {
        if self.len == 0 {
            return;
        }
        if let Ok(mut guard) = ring.try_lock() {
            for sf in &self.subframes[..self.len] {
                guard.push_subframe(sf);
            }
            self.len = 0;
        } else if self.len == AUDIO_SNAPSHOT_BATCH_SIZE {
            // Ring is momentarily contended (e.g. `export_snapshot_wav()` is
            // copying the 30 s WAV buffer). Drop the full batch rather than
            // blocking the RT thread or overflowing `self.subframes`.
            self.len = 0;
        }
    }
}

/// Monotonic live RX packet-trace tracker that synthesizes `lost: true` gap
/// rows without moving the highest-seen sequence backward on out-of-order
/// arrivals and without stepping gaps by the new packet's subframe count.
#[derive(Default)]
struct LivePacketTraceTracker {
    highest_seq: Option<u16>,
    highest_subframes: u8,
    highest_unwrapped: i64,
}

impl LivePacketTraceTracker {
    #[inline]
    fn reset_sequence_epoch(&mut self) {
        self.highest_seq = None;
        self.highest_subframes = 0;
    }

    #[inline]
    fn record_packet_with<F: FnMut(PacketTraceEntry)>(
        &mut self,
        base_seq: u16,
        subframes: u8,
        codec_mode: CodecMode,
        arrival_ms: f64,
        mut emit: F,
    ) {
        let step_sf = subframes.max(1);
        let Some(high_seq) = self.highest_seq else {
            let arrival_unwrapped = (arrival_ms.max(0.0) / 2.5).round() as i64;
            self.highest_unwrapped = self.highest_unwrapped.max(arrival_unwrapped);
            self.highest_seq = Some(base_seq);
            self.highest_subframes = if codec_mode == CodecMode::SilenceHeartbeat {
                0
            } else {
                step_sf
            };
            emit(PacketTraceEntry {
                seq: base_seq,
                send_ms: (self.highest_unwrapped.max(0) as f64) * 2.5,
                arrival_ms,
                lost: false,
                subframes,
                codec_mode,
            });
            return;
        };

        let delta = base_seq.wrapping_sub(high_seq) as i16 as i64;
        let pkt_unwrapped = self.highest_unwrapped.saturating_add(delta).max(0);
        let prev_unwrapped = self.highest_unwrapped;
        let prev_step = self.highest_subframes as i64;

        if codec_mode != CodecMode::SilenceHeartbeat && delta > prev_step && delta <= 64 {
            let mut off = prev_step;
            while off < delta {
                let chunk_sf = ((delta - off).min(step_sf as i64)).max(1) as u8;
                let lost_seq = high_seq.wrapping_add(off as u16);
                emit(PacketTraceEntry {
                    seq: lost_seq,
                    send_ms: ((prev_unwrapped + off).max(0) as f64) * 2.5,
                    arrival_ms,
                    lost: true,
                    subframes: chunk_sf,
                    codec_mode,
                });
                off += chunk_sf as i64;
            }
        }
        emit(PacketTraceEntry {
            seq: base_seq,
            send_ms: (pkt_unwrapped as f64) * 2.5,
            arrival_ms,
            lost: false,
            subframes,
            codec_mode,
        });

        if delta > 0 {
            self.highest_seq = Some(base_seq);
            self.highest_subframes = if codec_mode == CodecMode::SilenceHeartbeat {
                0
            } else {
                step_sf
            };
            self.highest_unwrapped = pkt_unwrapped;
        }
    }

    #[cfg(test)]
    fn record_packet(
        &mut self,
        mut ring: Option<&mut PacketTraceRing>,
        base_seq: u16,
        subframes: u8,
        codec_mode: CodecMode,
        arrival_ms: f64,
    ) {
        self.record_packet_with(base_seq, subframes, codec_mode, arrival_ms, |entry| {
            if let Some(ring) = ring.as_deref_mut() {
                ring.push(entry);
            }
        });
    }

    #[inline]
    fn record_packet_batched(
        &mut self,
        batch: &mut PacketTraceBatch,
        ring: &Mutex<PacketTraceRing>,
        base_seq: u16,
        subframes: u8,
        codec_mode: CodecMode,
        arrival_ms: f64,
    ) {
        self.record_packet_with(base_seq, subframes, codec_mode, arrival_ms, |entry| {
            batch.push(entry, ring);
        });
    }
}

/// Pure decision helper for soft AAudio output reopens (Bluetooth route flips
/// and one-shot Exclusive MMAP reclaim after `AUDIOFOCUS_GAIN`).
///
/// - When `want_dolby` is true, AAudio already runs on the shared normal mixer,
///   so a BT route-only flip does not need a redundant reopen (any real HAL
///   disconnect still sets `disconnected = true` via `aaudio_error_callback`).
/// - Exclusive reclaim fires only on raw non-BT streams currently downgraded
///   to shared mode, and respects the 300 ms debounce window.
#[inline]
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

pub struct ClientTelemetry {
    pub packets_received: AtomicU64,
    pub primary_frames_played: AtomicU64,
    pub fec_healed_frames: AtomicU64,
    pub plc_extrapolated_frames: AtomicU64,
    pub auth_failures: AtomicU64,
    pub clock_drift_ppm: AtomicI32,
    /// Linux/Android kernel TID of the real-time RX/DSP thread for ADPF hints.
    pub rt_thread_tid: AtomicI32,
    pub preamp_gain_db_tenths: AtomicI32,
    pub eq_bass_db_tenths: AtomicI32,
    pub eq_presence_db_tenths: AtomicI32,
    pub eq_treble_db_tenths: AtomicI32,
    pub channel_role: AtomicU8,
    pub enable_binaural_crossfeed: AtomicBool,
    pub enable_night_mode: AtomicBool,
    pub gaming_mode_hard_lock: AtomicBool,
    /// Active [`StreamPreset`] (`0` = Balanced, `1` = Gaming, `2` = Audiophile).
    pub latency_preset: AtomicU8,
    /// Packed latest host-authoritative state received via `ASULHST3`:
    /// `(rev << 16) | (gaming_lock << 12) | (quality_profile << 4) | stream_preset`.
    /// `0` until the first `ASULHST3` packet arrives in the current session.
    pub host_synced_state_packed: AtomicU64,
    /// Monotonic counter bumped by [`Self::request_socket_rebind`] (e.g. from
    /// Android's `NetworkCallback`) to trigger an immediate (<50 ms) UDP socket
    /// rebind instead of waiting for the 3 s silence blackout timer.
    pub force_rebind_seq: AtomicU32,
    /// Android: `true` keeps the shared mixer + OEM post-processing path
    /// (Dolby/Atmos/system EQ); `false` selects the raw low-latency path.
    pub enable_dolby_effects: AtomicBool,
    /// Android: one-shot request from `AUDIOFOCUS_GAIN` to try reclaiming
    /// Exclusive MMAP if the current raw AAudio stream was previously kicked
    /// down to the shared mixer.
    pub reclaim_exclusive_mmap: AtomicBool,
    pub downstream_bt_delay_ms: AtomicU16,
    /// Hardware/DAC latency measured with `AAudioStream_getTimestamp` on
    /// Android. Kept separate from the A2DP codec estimate reported by Kotlin;
    /// consumers use the larger of the two.
    pub downstream_hw_delay_ms: AtomicU16,
    pub pending_media_command: AtomicU8,
    /// Compressed-codec backend selection (20 = pure-Rust VBR, 21 = Opus RLD).
    /// Kept separate from [`Self::pending_media_command`] so restoring the
    /// quality profile and the backend back-to-back cannot overwrite either.
    pub pending_codec_backend_command: AtomicU8,
    /// Compressed bitrate selection (30 = 96, 31 = 160, 32 = 256, 33 = 320
    /// kbps). A third slot keeps a startup restore of quality + bitrate +
    /// backend from collapsing into a single command.
    pub pending_bitrate_command: AtomicU8,
    /// Host framing request for 5 ms gaming lock (40 = off, 41 = on). Kept
    /// separate from the user-action slots so the periodic refresh cannot
    /// overwrite a pending quality/bitrate/codec command.
    pub pending_gaming_lock_command: AtomicU8,
    pub host_volume: AtomicU8,
    pub max_group_delay_ms: AtomicU16,
    pub seconds_since_last_packet: AtomicU16,
    pub server_dtx_silent: AtomicBool,
    /// RFC 3550 inter-arrival jitter estimate in microseconds.
    pub network_jitter_us: AtomicU32,
    /// Adaptive network cushion before group-sync alignment, in microseconds.
    pub adaptive_buffer_us: AtomicU32,
    /// Final clamped FIFO target (including effective group sync), in
    /// microseconds.
    pub target_buffer_us: AtomicU32,
    /// Live combined sequencer + output FIFO depth, in microseconds.
    pub buffered_audio_us: AtomicU32,
    /// Effective group-sync addition after the FIFO clamp, in microseconds.
    pub group_sync_extra_us: AtomicU32,
    /// Sender bundling interval (`subframe_count * 2.5 ms`), in microseconds.
    pub packet_interval_us: AtomicU32,
    /// Wire codec mode of the most recent audio packet.
    pub codec_mode: AtomicU8,
    /// True once the prebuffer has filled enough to start playback.
    pub prebuffer_ready: AtomicBool,
    /// Post-volume output peak level (0..=100%) for the live VU meter.
    pub client_vu_peak_pct: AtomicU8,
    /// Packed stereo L/R VU peak (`(left_pct << 8) | right_pct`, 0..=100 each)
    /// produced by [`vu_peak_lr_packed`].
    pub client_vu_peak_lr_packed: AtomicU16,
    /// Subframe fragments whose playhead slot had already passed when they
    /// arrived (negative sequence delta). Counted separately from generic
    /// out-of-window duplicates so diagnostics can see true late loss.
    pub late_subframes_dropped: AtomicU64,
    /// Genuine stream resyncs (host restart / long stall / 80-PLC burst).
    /// DTX wake-ups re-anchor the playhead but are deliberately excluded.
    pub stream_resyncs: AtomicU64,
    /// Number of post-stall AP-backlog trims that fast-forwarded `next_play_seq`.
    pub backlog_trims: AtomicU64,
    /// Subset of [`Self::plc_extrapolated_frames`] caused by live-edge FIFO dips.
    pub plc_live_frames: AtomicU64,
    /// Subset of [`Self::plc_extrapolated_frames`] caused by missing-sequence
    /// network gaps behind `latest_rx_seq`.
    pub plc_gap_frames: AtomicU64,
    /// High-water mark of consecutive STATUS_EMPTY (PLC) refill ticks.
    pub max_consecutive_plc: AtomicU16,
    /// AAudio underrun (XRun) count reported by the HAL since stream start.
    pub aaudio_xrun_count: AtomicU32,
    /// Count of legacy wire v2 (`0xA4`) packets detected via [`is_legacy_v2_packet`].
    pub legacy_v2_packets: AtomicU64,
    /// Set to `true` when legacy wire v2 (`0xA4`) packets arrive from the host;
    /// cleared automatically once a valid wire v3 (`0xA5`) packet is received.
    pub protocol_mismatch: AtomicBool,
    /// One-shot atomic trigger for the 1 kHz role-identification ping chime.
    pub ping_chime_trigger: AtomicBool,
    /// Monotonic atomic trigger counter for the per-role room calibration channel check cadence.
    pub channel_check_trigger: AtomicU32,
    /// Whether the Wi-Fi background-scan shield hold timer is currently active.
    pub scan_shield_active: AtomicBool,
    /// Current scan-shield ceiling in microseconds (`scan_shield_subframes * 2500`).
    pub scan_shield_us: AtomicU32,
    /// Measured p95 active audio-refill quantum work duration in microseconds
    /// (`0` when idle or in DTX silence), exported to Android ADPF hint sessions.
    pub work_duration_p95_us: AtomicU64,
    /// Fast atomic gate for the RX `packet_trace` ring recorder. Enabled by
    /// default (with 32-entry RX-thread batching to cut mutex RMWs by 32×) so
    /// out-of-the-box CSV export always works; callers may opt out with `false`.
    pub packet_trace_enabled: AtomicBool,
}

impl ClientTelemetry {
    /// Construct a fresh telemetry block with `packet_trace_enabled = true`.
    pub fn new() -> Self {
        Self {
            packets_received: AtomicU64::new(0),
            primary_frames_played: AtomicU64::new(0),
            fec_healed_frames: AtomicU64::new(0),
            plc_extrapolated_frames: AtomicU64::new(0),
            auth_failures: AtomicU64::new(0),
            clock_drift_ppm: AtomicI32::new(0),
            rt_thread_tid: AtomicI32::new(0),
            preamp_gain_db_tenths: AtomicI32::new(0),
            eq_bass_db_tenths: AtomicI32::new(0),
            eq_presence_db_tenths: AtomicI32::new(0),
            eq_treble_db_tenths: AtomicI32::new(0),
            channel_role: AtomicU8::new(0),
            enable_binaural_crossfeed: AtomicBool::new(false),
            enable_night_mode: AtomicBool::new(false),
            gaming_mode_hard_lock: AtomicBool::new(false),
            latency_preset: AtomicU8::new(0),
            host_synced_state_packed: AtomicU64::new(0),
            force_rebind_seq: AtomicU32::new(0),
            enable_dolby_effects: AtomicBool::new(false),
            reclaim_exclusive_mmap: AtomicBool::new(false),
            downstream_bt_delay_ms: AtomicU16::new(0),
            downstream_hw_delay_ms: AtomicU16::new(0),
            pending_media_command: AtomicU8::new(0),
            pending_codec_backend_command: AtomicU8::new(0),
            pending_bitrate_command: AtomicU8::new(0),
            pending_gaming_lock_command: AtomicU8::new(0),
            host_volume: AtomicU8::new(0),
            max_group_delay_ms: AtomicU16::new(0),
            seconds_since_last_packet: AtomicU16::new(0),
            server_dtx_silent: AtomicBool::new(false),
            network_jitter_us: AtomicU32::new(0),
            adaptive_buffer_us: AtomicU32::new(0),
            target_buffer_us: AtomicU32::new(0),
            buffered_audio_us: AtomicU32::new(0),
            group_sync_extra_us: AtomicU32::new(0),
            packet_interval_us: AtomicU32::new(0),
            codec_mode: AtomicU8::new(0),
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
        }
    }

    /// Returns whether live packet-arrival tracing is currently enabled.
    #[inline]
    pub fn packet_trace_enabled(&self) -> bool {
        self.packet_trace_enabled.load(Ordering::Relaxed)
    }
}

impl Default for ClientTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

/// Zero-allocation, RT-safe rolling p95 tracker for audio quantum work duration
/// in microseconds. Keeps a 64-sample ring on the real-time thread and computes
/// exact nearest-rank p95 in O(N) without locking or heap allocation.
pub struct QuantumWorkTracker {
    samples: [u32; 64],
    len: usize,
    cursor: usize,
    since_publish: usize,
    last_p95_us: u64,
}

impl Default for QuantumWorkTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl QuantumWorkTracker {
    const PUBLISH_STRIDE: usize = 8;

    #[inline]
    pub const fn new() -> Self {
        Self {
            samples: [0u32; 64],
            len: 0,
            cursor: 0,
            since_publish: 0,
            last_p95_us: 0,
        }
    }

    /// Record one measured active quantum work duration in microseconds and
    /// return `Some(p95_us)` when a refreshed p95 value should be published.
    #[inline]
    pub fn record(&mut self, duration_us: u32) -> Option<u64> {
        self.samples[self.cursor] = duration_us;
        self.cursor = (self.cursor + 1) & 63;
        if self.len < 64 {
            self.len += 1;
        }
        self.since_publish += 1;
        if self.len == 1 || self.since_publish >= Self::PUBLISH_STRIDE {
            self.since_publish = 0;
            let p95 = self.p95_us();
            self.last_p95_us = p95;
            Some(p95)
        } else {
            None
        }
    }

    /// Exact nearest-rank 95th percentile in microseconds over buffered samples
    /// (`0` when empty).
    #[inline]
    pub fn p95_us(&self) -> u64 {
        let n = self.len;
        if n == 0 {
            return 0;
        }
        let mut scratch = [0u32; 64];
        scratch[..n].copy_from_slice(&self.samples[..n]);
        let p95_idx = ((n * 95).saturating_add(99) / 100)
            .saturating_sub(1)
            .min(n - 1);
        let (_, nth, _) = scratch[..n].select_nth_unstable(p95_idx);
        u64::from(*nth)
    }

    /// Clear buffered samples when entering idle or DTX standby.
    #[inline]
    pub fn reset(&mut self) {
        self.len = 0;
        self.cursor = 0;
        self.since_publish = 0;
        self.last_p95_us = 0;
    }
}

impl ClientTelemetry {
    /// Apply a high-level [`StreamPreset`]: updates `latency_preset`, syncs
    /// `gaming_mode_hard_lock` (`preset.enables_gaming_lock()`), and queues the
    /// Pack an incoming `ASULHST3` state update into a single atomic `u64` for
    /// lock-free JNI / desktop UI consumption:
    /// `(rev << 16) | (gaming_lock << 12) | (quality_profile << 4) | stream_preset`.
    #[inline]
    pub fn pack_host_synced_state(
        stream_preset: u8,
        quality_profile: u8,
        gaming_lock: bool,
        rev: u16,
    ) -> u64 {
        (u64::from(rev) << 16)
            | (u64::from(gaming_lock) << 12)
            | (u64::from(quality_profile & 0x0F) << 4)
            | u64::from(stream_preset & 0x0F)
    }

    /// wire `preset.to_requested_mode()` feedback command to the host.
    pub fn set_stream_preset(&self, preset: StreamPreset) {
        self.latency_preset.store(preset.as_u8(), Ordering::Relaxed);
        self.gaming_mode_hard_lock
            .store(preset.enables_gaming_lock(), Ordering::Relaxed);
        self.pending_gaming_lock_command
            .store(preset.to_requested_mode(), Ordering::Release);
    }

    /// Trigger an immediate (<50 ms) UDP socket rebind on the client RX loop
    /// (e.g. after a Wi-Fi roam or wake event reported by Android's
    /// `NetworkCallback`).
    pub fn request_socket_rebind(&self) {
        self.force_rebind_seq.fetch_add(1, Ordering::Release);
    }

    /// Measured p95 active audio-refill quantum work duration in microseconds
    /// (`0` when idle or in DTX silence).
    #[inline]
    pub fn work_duration_p95_us(&self) -> u64 {
        self.work_duration_p95_us.load(Ordering::Relaxed)
    }

    /// Build a point-in-time breakdown for the live debug views.
    ///
    /// `output_buffer_ms` is the platform's configured output stage: 5 ms on
    /// desktop CPAL, 0 on Android where the AAudio DAC queue is measured.
    pub fn latency_snapshot(&self, output_buffer_ms: f32) -> ClientLatencySnapshot {
        ClientLatencySnapshot {
            packet_interval_ms: self.packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0,
            network_jitter_ms: self.network_jitter_us.load(Ordering::Relaxed) as f32 / 1000.0,
            adaptive_buffer_ms: self.adaptive_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0,
            target_buffer_ms: self.target_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0,
            buffered_audio_ms: self.buffered_audio_us.load(Ordering::Relaxed) as f32 / 1000.0,
            group_sync_extra_ms: self.group_sync_extra_us.load(Ordering::Relaxed) as f32 / 1000.0,
            hardware_delay_ms: self.downstream_hw_delay_ms.load(Ordering::Relaxed),
            bluetooth_delay_ms: self.downstream_bt_delay_ms.load(Ordering::Relaxed),
            output_buffer_ms,
            codec_lookahead_ms: if self.codec_mode.load(Ordering::Relaxed)
                == CodecMode::OpusRld as u8
            {
                OPUS_LOOKAHEAD_MS
            } else {
                0.0
            },
            prebuffer_ready: self.prebuffer_ready.load(Ordering::Relaxed),
            codec_mode: self.codec_mode.load(Ordering::Relaxed),
        }
    }

    /// Pasteable, multi-line point-in-time breakdown for diagnostics reports.
    ///
    /// Field names mirror [`ClientLatencySnapshot`] and the telemetry atomics
    /// so a report can be diffed directly against the live debug views.
    /// `output_buffer_ms` is the same platform output-stage value passed to
    /// [`Self::latency_snapshot`] (5 ms desktop CPAL, 0 on Android).
    pub fn diagnostics_summary(&self, output_buffer_ms: f32) -> String {
        let snap = self.latency_snapshot(output_buffer_ms);
        let max_plc = self.max_consecutive_plc.load(Ordering::Relaxed);
        format!(
            "Client Latency: packet_interval_ms={:.2} network_jitter_ms={:.2} \
             adaptive_buffer_ms={:.2} target_buffer_ms={:.2} buffered_audio_ms={:.2} \
             group_sync_extra_ms={:.2} hardware_delay_ms={} bluetooth_delay_ms={} \
             output_buffer_ms={:.2} codec_lookahead_ms={:.2} prebuffer_ready={} \
             codec_mode={} ({}) estimated_one_way_ms={:.1}\n\
             Client Stream: late_subframes_dropped={} stream_resyncs={} trims={} \
             max_consecutive_plc={} subframes ({:.1}ms) aaudio_xrun_count={} \
             scan_shield_active={} scan_shield_ms={:.1}\n\
             Client Recovery: fec_healed_frames={} plc_extrapolated_frames={} \
             plc_live={} plc_gap={} clock_drift_ppm={} auth_failures={}",
            snap.packet_interval_ms,
            snap.network_jitter_ms,
            snap.adaptive_buffer_ms,
            snap.target_buffer_ms,
            snap.buffered_audio_ms,
            snap.group_sync_extra_ms,
            snap.hardware_delay_ms,
            snap.bluetooth_delay_ms,
            snap.output_buffer_ms,
            snap.codec_lookahead_ms,
            snap.prebuffer_ready,
            snap.codec_mode,
            snap.codec_name(),
            snap.estimated_one_way_ms(),
            self.late_subframes_dropped.load(Ordering::Relaxed),
            self.stream_resyncs.load(Ordering::Relaxed),
            self.backlog_trims.load(Ordering::Relaxed),
            max_plc,
            max_plc as f32 * 2.5,
            self.aaudio_xrun_count.load(Ordering::Relaxed),
            self.scan_shield_active.load(Ordering::Relaxed),
            self.scan_shield_us.load(Ordering::Relaxed) as f32 / 1000.0,
            self.fec_healed_frames.load(Ordering::Relaxed),
            self.plc_extrapolated_frames.load(Ordering::Relaxed),
            self.plc_live_frames.load(Ordering::Relaxed),
            self.plc_gap_frames.load(Ordering::Relaxed),
            self.clock_drift_ppm.load(Ordering::Relaxed),
            self.auth_failures.load(Ordering::Relaxed),
        )
    }
}

/// Interval between ADB reverse-tunnel reconnect attempts after the TCP stream
/// hits EOF or an error (a USB cable yank silently kills `adb reverse`).
const ADB_TCP_RECONNECT_INTERVAL: Duration = Duration::from_millis(400);

/// Upper bound on completing one length-prefixed TCP frame. Each `read` on the
/// tunnel is itself capped by the 200 ms socket read timeout, so the deadline
/// must span several timeout cycles to tolerate a slow/stalled peer.
const ADB_FRAME_READ_DEADLINE: Duration = Duration::from_millis(1_000);

/// Read a 2-byte big-endian frame length prefix while allowing the ADB TCP
/// tunnel to remain idle between frames (`filled == 0`, e.g. when the host
/// mutes the client or pauses audio) without disconnecting every 1.0 s.
/// Once the first byte of a frame arrives (`filled == 1`), enforces
/// `ADB_FRAME_READ_DEADLINE` so a half-open stalled peer still times out.
fn read_frame_len_interruptible<T: Read>(
    reader: &mut T,
    alive: &AtomicBool,
    running: &AtomicBool,
) -> std::io::Result<u16> {
    let mut len_buf = [0u8; 2];
    let mut filled = 0usize;
    let mut partial_deadline: Option<Instant> = None;
    while filled < 2 {
        if !alive.load(Ordering::Relaxed) || !running.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ADB TCP client bridge stopping",
            ));
        }
        match reader.read(&mut len_buf[filled..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "ADB TCP peer closed connection",
                ));
            }
            Ok(n) => {
                filled += n;
                if filled == 1 && partial_deadline.is_none() {
                    partial_deadline = Some(Instant::now() + ADB_FRAME_READ_DEADLINE);
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                if let Some(dl) = partial_deadline {
                    if Instant::now() >= dl {
                        return Err(std::io::Error::new(
                            e.kind(),
                            "timed out waiting for the remainder of an ADB TCP length prefix",
                        ));
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(u16::from_be_bytes(len_buf))
}

/// Fill `buf` completely from `reader`, tolerating `WouldBlock`/`TimedOut`
/// without discarding bytes already read.
///
/// `Read::read_exact` returns on a timeout and leaves partially-filled bytes in
/// `buf`; the old ADB reader ignored that error and restarted the frame into the
/// same buffer, corrupting the big-endian `u16` length prefix. This loop keeps
/// track of how many bytes are already in `buf` and resumes exactly where it stopped.
fn read_exact_interruptible<T: Read>(
    reader: &mut T,
    buf: &mut [u8],
    deadline: Instant,
) -> std::io::Result<()> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "ADB TCP peer closed mid-frame",
                ));
            }
            Ok(n) => filled += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        e.kind(),
                        "timed out waiting for the remainder of an ADB TCP frame",
                    ));
                }
                // Retry, preserving `filled` bytes already in `buf`.
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write one length-prefixed feedback/control frame to the ADB TCP tunnel.
///
/// Transient `WouldBlock`/`TimedOut`/`Interrupted` before any byte of the frame
/// hits the wire drops the stale feedback packet cleanly instead of tearing down
/// the healthy audio RX TCP session. Once a partial frame has been written,
/// finishes it up to `deadline` so big-endian framing is never corrupted.
fn write_adb_feedback_frame<W: Write>(
    writer: &mut W,
    frame: &[u8],
    deadline: Instant,
) -> bool {
    let mut written = 0usize;
    while written < frame.len() {
        match writer.write(&frame[written..]) {
            Ok(0) => return false,
            Ok(n) => written += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                if written == 0 {
                    // Nothing entered the stream yet: drop this stale feedback
                    // packet cleanly without disturbing TCP framing or RX.
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

/// Loopback TCP↔UDP bridge for `adb reverse tcp:P tcp:P`. When the configured
/// server is loopback and a TCP listener is reachable, ClientEngine's UDP
/// datagrams are tunnelled over `TCP_NODELAY` to that listener instead of being
/// sent as plain loopback UDP. Both directions use `[u16_be len][datagram]`.
///
/// The initial connect is synchronous and bounded to 150 ms so plain loopback
/// UDP (no ADB tunnel) falls through immediately. From then on a supervisor
/// thread owns the TCP stream and reconnects every 400 ms on EOF/error until
/// the bridge is dropped.
struct AdbTcpClientBridge {
    running: Arc<AtomicBool>,
    local_udp_addr: SocketAddr,
    active_tcp: Arc<Mutex<Option<TcpStream>>>,
    wake_udp: Option<UdpSocket>,
    supervisor_handle: Option<std::thread::JoinHandle<()>>,
}

impl AdbTcpClientBridge {
    fn try_connect(server_addr: SocketAddr, client_udp_port: u16) -> Option<Self> {
        if !server_addr.ip().is_loopback() {
            return None;
        }
        // On desktop, fail immediately when no ADB reverse TCP listener exists
        // so normal localhost UDP clients/tests do not pay a reconnect-loop
        // penalty. On Android, 127.0.0.1 is exclusively the `adb reverse`
        // USB tunnel (never a local UDP host), so always start the supervisor
        // even if `adb reverse` has not finished setting up yet.
        #[cfg(not(target_os = "android"))]
        let probe = Some(
            TcpStream::connect_timeout(&server_addr, Duration::from_millis(300)).ok()?,
        );
        #[cfg(target_os = "android")]
        let probe = TcpStream::connect_timeout(&server_addr, Duration::from_millis(150)).ok();

        // Stable UDP endpoint handed to ClientEngine. Match the address family
        // of `server_addr` so both `127.0.0.1` and `[::1]` work cleanly across
        // IPv4/IPv6 sockets without cross-family send errors.
        let loopback_ip = if server_addr.is_ipv6() {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        } else {
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let udp_base = UdpSocket::bind(SocketAddr::new(loopback_ip, 0)).ok()?;
        let local_udp_addr = udp_base.local_addr().ok()?;
        // Apply DSCP/WMM marking, then tighten the bridge loopback receive
        // buffer to 64 KB so stale feedback/media commands cannot queue up.
        let _ = configure_realtime_udp_socket(&udp_base);
        let _ = socket2::SockRef::from(&udp_base).set_recv_buffer_size(65_536);
        let wake_udp = udp_base.try_clone().ok();
        // A bounded read lets the supervisor join the per-session out thread
        // promptly on yank/shutdown instead of blocking forever in recv().
        let _ = udp_base.set_read_timeout(Some(Duration::from_millis(200)));

        let running = Arc::new(AtomicBool::new(true));
        let active_tcp = Arc::new(Mutex::new(None));
        let run_supervisor = Arc::clone(&running);
        let active_tcp_sup = Arc::clone(&active_tcp);
        let server_addr_clone = server_addr;
        let supervisor_handle = std::thread::Builder::new()
            .name("as-ultra-adb-cli-supervisor".into())
            .spawn(move || {
                let client_addr = SocketAddr::new(loopback_ip, client_udp_port);
                // Reuse the probe as the first session when already connected.
                let mut pending_stream = probe;
                let mut next_connect = Instant::now();
                let mut first_connect = true;

                while run_supervisor.load(Ordering::Relaxed) {
                    let tcp_reader = if let Some(stream) = pending_stream.take() {
                        stream
                    } else {
                        if Instant::now() < next_connect {
                            std::thread::sleep(Duration::from_millis(20));
                            continue;
                        }
                        match TcpStream::connect_timeout(
                            &server_addr_clone,
                            Duration::from_millis(150),
                        ) {
                            Ok(stream) => stream,
                            Err(_) => {
                                next_connect = Instant::now() + ADB_TCP_RECONNECT_INTERVAL;
                                continue;
                            }
                        }
                    };
                    // Drain stale feedback/media commands queued in `udp_base`
                    // only on reconnects; on the initial connect `ClientEngine`
                    // may already have posted its unauthenticated `HELLO`.
                    if !first_connect && udp_base.set_nonblocking(true).is_ok() {
                        let mut discard = [0u8; MAX_SAFE_UDP_PAYLOAD];
                        while udp_base.recv(&mut discard).is_ok() {}
                        let _ = udp_base.set_nonblocking(false);
                        let _ = udp_base.set_read_timeout(Some(Duration::from_millis(200)));
                    }
                    first_connect = false;
                    let _ = tcp_reader.set_nodelay(true);
                    let _ = socket2::SockRef::from(&tcp_reader).set_send_buffer_size(32_768);
                    let _ = tcp_reader.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = tcp_reader.set_write_timeout(Some(Duration::from_millis(250)));
                    if let Ok(shutdown_handle) = tcp_reader.try_clone() {
                        *active_tcp_sup.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(shutdown_handle);
                    }
                    let (mut tcp_writer, udp_tx, udp_rx) = match (
                        tcp_reader.try_clone(),
                        udp_base.try_clone(),
                        udp_base.try_clone(),
                    ) {
                        (Ok(tw), Ok(utx), Ok(urx)) => (tw, utx, urx),
                        _ => {
                            *active_tcp_sup.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            next_connect = Instant::now() + ADB_TCP_RECONNECT_INTERVAL;
                            continue;
                        }
                    };

                    // One TCP session: two short-lived I/O threads. Either
                    // side ending the session (EOF/error) drops `session_alive`
                    // so the supervisor can join them and reconnect.
                    let session_alive = Arc::new(AtomicBool::new(true));
                    let alive_in = Arc::clone(&session_alive);
                    let run_in = Arc::clone(&run_supervisor);
                    let in_handle = std::thread::Builder::new()
                        .name("as-ultra-adb-cli-in".into())
                        .spawn(move || {
                            let _rt_guard = RealtimeThreadGuard::enter();
                            let mut buffered_tcp = std::io::BufReader::with_capacity(8192, tcp_reader);
                            let mut pkt = [0u8; MAX_SAFE_UDP_PAYLOAD];
                            while alive_in.load(Ordering::Relaxed) && run_in.load(Ordering::Relaxed)
                            {
                                match read_frame_len_interruptible(
                                    &mut buffered_tcp,
                                    &alive_in,
                                    &run_in,
                                ) {
                                    Ok(raw_len) => {
                                        let len = raw_len as usize;
                                        if len == 0 || len > pkt.len() {
                                            break;
                                        }
                                        if read_exact_interruptible(
                                            &mut buffered_tcp,
                                            &mut pkt[..len],
                                            Instant::now() + ADB_FRAME_READ_DEADLINE,
                                        )
                                        .is_err()
                                        {
                                            break;
                                        }
                                        let _ = udp_tx.send_to(&pkt[..len], client_addr);
                                    }
                                    Err(_) => break,
                                }
                            }
                            alive_in.store(false, Ordering::Release);
                        })
                        .ok();

                    let alive_out = Arc::clone(&session_alive);
                    let run_out = Arc::clone(&run_supervisor);
                    let out_handle = std::thread::Builder::new()
                        .name("as-ultra-adb-cli-out".into())
                        .spawn(move || {
                            let _rt_guard = RealtimeThreadGuard::enter();
                            let mut framed = [0u8; 2 + MAX_SAFE_UDP_PAYLOAD];
                            while alive_out.load(Ordering::Relaxed) && run_out.load(Ordering::Relaxed)
                            {
                                match udp_rx.recv(&mut framed[2..]) {
                                    Ok(len) if len > 0 && len <= MAX_SAFE_UDP_PAYLOAD => {
                                        framed[0..2].copy_from_slice(&(len as u16).to_be_bytes());
                                        if !write_adb_feedback_frame(
                                            &mut tcp_writer,
                                            &framed[..2 + len],
                                            Instant::now() + ADB_FRAME_READ_DEADLINE,
                                        ) {
                                            break;
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(ref e)
                                        if e.kind() == std::io::ErrorKind::WouldBlock
                                            || e.kind() == std::io::ErrorKind::TimedOut
                                            || e.kind() == std::io::ErrorKind::Interrupted => {}
                                    Err(_) => break,
                                }
                            }
                            // Session end: wake the paired reader, which may
                            // still be parked in a bounded TCP read. Shutting
                            // down the writer clone breaks that wait so the
                            // supervisor can join and reconnect promptly.
                            let _ = tcp_writer.shutdown(std::net::Shutdown::Both);
                            alive_out.store(false, Ordering::Release);
                        })
                        .ok();

                    while session_alive.load(Ordering::Relaxed) && run_supervisor.load(Ordering::Relaxed)
                    {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    session_alive.store(false, Ordering::Release);
                    if let Some(stream) = active_tcp_sup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                    }
                    if let Some(h) = in_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = out_handle {
                        let _ = udp_base.send_to(&[], local_udp_addr);
                        let _ = h.join();
                    }
                    next_connect = Instant::now() + ADB_TCP_RECONNECT_INTERVAL;
                }
            })
            .ok();

        Some(Self {
            running,
            local_udp_addr,
            active_tcp,
            wake_udp,
            supervisor_handle,
        })
    }
}

impl Drop for AdbTcpClientBridge {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(stream) = self
            .active_tcp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(ref wake) = self.wake_udp {
            let _ = wake.send_to(&[], self.local_udp_addr);
        }
        if let Some(h) = self.supervisor_handle.take() {
            let _ = h.join();
        }
    }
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
        if session_key.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            let _ = socket.send_to(CONTROL_MAGIC_HELLO, effective_config.server_addr);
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
                let staged_handoff_target = if forced_rebind_requested {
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
                            socket = new_socket;
                            consecutive_send_route_errors = 0;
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
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                format!(
                                    "rebound UDP socket after {} (dst={})",
                                    if forced_rebind_requested {
                                        "forced network-change rebind"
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
                            audioshare_protocol::diagnostics::warn(
                                "client-rx",
                                format!("UDP socket rebind failed: {}", e),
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

#[cfg(test)]
mod tests {
    use super::*;
    use audioshare_protocol::opus_codec::OpusFrameSize;

    /// Start a HostEngine on a fresh ephemeral UDP port. The probe/bind gap is
    /// racy when tests run in parallel (including across test binaries), so
    /// retry instead of failing CI on an ephemeral port collision.
    fn start_test_host() -> (audioshare_host_engine::HostEngine, u16) {
        use audioshare_host_engine::{HostConfig, HostEngine};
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
    fn test_adb_tcp_bridge_loopback_end_to_end() {
        use audioshare_host_engine::discovery_and_os::AdbUsbWatcher;

        // Reserve a port free in BOTH UDP and TCP spaces (on busy Windows CI
        // runners an ephemeral UDP port can already be occupied in TCP space).
        let (mut host, port, _adb) = (0..16)
            .find_map(|_| {
                let (h, p) = start_test_host();
                let watcher = AdbUsbWatcher::start(p);
                // Confirm the loopback TCP bridge actually bound `p`.
                if std::net::TcpStream::connect_timeout(
                    &SocketAddr::from(([127, 0, 0, 1], p)),
                    Duration::from_millis(250),
                )
                .is_ok()
                {
                    Some((h, p, watcher))
                } else {
                    drop(watcher);
                    let mut h = h;
                    h.stop();
                    None
                }
            })
            .expect("could not allocate a dual UDP+TCP port for ADB bridge test");

        let mut client = ClientEngine::connect(ClientConfig {
            server_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        })
        .expect("client connect over ADB TCP bridge");
        assert!(client.adb_bridge.is_some(), "loopback TCP bridge was not engaged");

        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline
            && client.telemetry.packets_received.load(Ordering::Relaxed) == 0
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let received = client.telemetry.packets_received.load(Ordering::Relaxed);
        client.stop();
        host.stop();
        assert!(received > 0, "no packets crossed the ADB TCP<->UDP bridge");
    }

    /// A valid PIN connect must not emit a bare HELLO. The host would reject
    /// it and bump `rejected_handshakes` on every legitimate encrypted client,
    /// permanently showing the "check matching PIN & app version" warning.
    #[test]
    fn test_valid_pin_connect_does_not_bump_rejected_handshakes() {
        let (mut host, port) = start_test_host();
        host.set_encryption_pin(Some("4829"));

        let mut client = ClientEngine::connect_with_pin(
            ClientConfig {
                server_addr: SocketAddr::from(([127, 0, 0, 1], port)),
                target_buffer_subframes: 4.0,
                preamp_gain_db: 0.0,
                dolby_effects: false,
            },
            Some("4829"),
        )
        .expect("connect client");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline
            && client.telemetry.packets_received.load(Ordering::Relaxed) < 4
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        let rx = client.telemetry.packets_received.load(Ordering::Relaxed);
        let rej = host.telemetry.rejected_handshakes.load(Ordering::Relaxed);
        client.stop();
        host.stop();
        assert!(rx >= 4, "valid PIN client did not receive audio ({rx} pkts)");
        assert_eq!(rej, 0, "valid PIN connect triggered false rejected_handshakes={rej}");
    }

    /// Accept a connection from a non-blocking listener within `timeout`.
    fn accept_within(
        listener: &std::net::TcpListener,
        timeout: Duration,
        label: &str,
    ) -> (TcpStream, SocketAddr) {
        let deadline = Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok(pair) => return pair,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for connection: {}",
                        label
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("listener.accept failed: {}", e),
            }
        }
    }

    /// Read exactly `buf.len()` bytes from a loopback TCP socket, retrying
    /// Windows' `WouldBlock` (WSAEWOULDBLOCK / timeout mapping) until deadline.
    fn read_exact_within(
        stream: &mut std::net::TcpStream,
        buf: &mut [u8],
        timeout: Duration,
        label: &str,
    ) {
        use std::io::Read;
        let deadline = Instant::now() + timeout;
        let mut filled = 0usize;
        while filled < buf.len() {
            match stream.read(&mut buf[filled..]) {
                Ok(0) => panic!("EOF reading {label}"),
                Ok(n) => filled += n,
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    assert!(Instant::now() < deadline, "timed out reading {label}");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("read {label} failed: {e}"),
            }
        }
    }

    /// Receive one UDP datagram, retrying Windows' `WouldBlock` on timeouts.
    fn recv_udp_within(socket: &UdpSocket, buf: &mut [u8], label: &str) -> usize {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match socket.recv_from(buf) {
                Ok((n, _)) => return n,
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    assert!(Instant::now() < deadline, "timed out receiving {label}");
                }
                Err(e) => panic!("recv {label} failed: {e}"),
            }
        }
    }

    #[test]
    fn test_adb_tcp_bridge_reconnects_after_server_yank() {
        use std::net::TcpListener;

        // Stand-in for `adb reverse tcp:P tcp:P`: a loopback TCP listener.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server_addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        // The UDP side of the client: receives datagrams decapsulated from TCP
        // and sends datagrams that should be tunnelled out over TCP.
        let client_udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        client_udp
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let client_udp_port = client_udp.local_addr().unwrap().port();

        let bridge = AdbTcpClientBridge::try_connect(server_addr, client_udp_port)
            .expect("loopback TCP bridge must engage");

        // --- Socket #1: initial connection (the synchronous probe) -----------
        let (mut server1, _) = accept_within(&listener, Duration::from_secs(2), "socket #1");
        server1
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        // TCP -> UDP: send a framed datagram on socket #1, read the plain
        // datagram back on the client UDP socket.
        let p1 = b"hello-over-adb";
        let mut framed1 = Vec::with_capacity(2 + p1.len());
        framed1.extend_from_slice(&(p1.len() as u16).to_be_bytes());
        framed1.extend_from_slice(p1);
        server1.write_all(&framed1).unwrap();
        let mut udp_buf = [0u8; 256];
        let n = recv_udp_within(&client_udp, &mut udp_buf, "first framed packet");
        assert_eq!(&udp_buf[..n], p1);

        // UDP -> TCP: send a plain datagram to the bridge's stable UDP address
        // and read the framed packet back on socket #1.
        let reply1 = b"pong-over-adb";
        client_udp.send_to(reply1, bridge.local_udp_addr).unwrap();
        let mut len_buf = [0u8; 2];
        read_exact_within(&mut server1, &mut len_buf, Duration::from_secs(2), "reply #1 length");
        let len = u16::from_be_bytes(len_buf) as usize;
        let mut pkt = vec![0u8; len];
        read_exact_within(&mut server1, &mut pkt, Duration::from_secs(2), "reply #1 body");
        assert_eq!(pkt, reply1);

        // --- Simulate a cable yank: drop server socket #1 --------------------
        drop(server1);

        // The supervisor must notice EOF and reconnect every 400 ms with a
        // fresh TCP connection (socket #2) within 2 s.
        let (mut server2, _) = accept_within(&listener, Duration::from_secs(2), "socket #2 reconnect");
        server2
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        // Exchange a second framed packet on the reconnected socket.
        let p2 = b"second-packet-after-yank";
        let mut framed2 = Vec::with_capacity(2 + p2.len());
        framed2.extend_from_slice(&(p2.len() as u16).to_be_bytes());
        framed2.extend_from_slice(p2);
        server2.write_all(&framed2).unwrap();
        let n = recv_udp_within(&client_udp, &mut udp_buf, "second framed packet");
        assert_eq!(&udp_buf[..n], p2);

        let reply2 = b"pong-after-yank";
        client_udp.send_to(reply2, bridge.local_udp_addr).unwrap();
        read_exact_within(&mut server2, &mut len_buf, Duration::from_secs(2), "reply #2 length");
        let len = u16::from_be_bytes(len_buf) as usize;
        let mut pkt = vec![0u8; len];
        read_exact_within(&mut server2, &mut pkt, Duration::from_secs(2), "reply #2 body");
        assert_eq!(pkt, reply2);

        // Drop cleanly: the supervisor and its per-session I/O threads must
        // all join without hanging.
        drop(bridge);
    }

    #[test]
    fn test_client_vu_peak_percent_math() {
        assert_eq!(vu_peak_percent(&[0.0f32; 240]), 0);
        assert_eq!(vu_peak_percent(&[1.0f32; 240]), 100);
        // sqrt curve: 0.25 amplitude -> 50%, not 25%.
        assert_eq!(vu_peak_percent(&[0.25f32; 240]), 50);
        // Non-finite / over-unity samples are clamped, never propagated.
        assert_eq!(vu_peak_percent(&[f32::NAN, f32::INFINITY, 2.0]), 100);
    }

    #[test]
    fn test_signed_sequence_delta_rfc1982() {
        // Late duplicate packet arrived after playback moved ahead
        let next_play_seq = 101u16;
        let late_seq = 99u16;
        let delta = late_seq.wrapping_sub(next_play_seq) as i16;
        assert_eq!(delta, -2);
        assert!(delta < 0, "Duplicate/past packet must have negative delta");

        // Forward sequence wrap-around across 65535 boundary
        let next_play_seq = 65535u16;
        let future_seq = 2u16;
        let delta = future_seq.wrapping_sub(next_play_seq) as i16;
        assert_eq!(delta, 3);
        assert!(
            delta > 0,
            "Future packet across wrap boundary must have positive delta"
        );

        // Past sequence across wrap-around boundary
        let next_play_seq = 2u16;
        let past_seq = 65535u16;
        let delta = past_seq.wrapping_sub(next_play_seq) as i16;
        assert_eq!(delta, -3);
        assert!(
            delta < 0,
            "Past packet across wrap boundary must have negative delta"
        );

        // Normal buffered calculation
        let latest_rx = 50u16;
        let next_play = 46u16;
        let buffered = (latest_rx.wrapping_sub(next_play) as i16).max(0) as f32;
        assert_eq!(buffered, 4.0);

        // Negative buffered (late packet or race condition) clamped to 0
        let latest_rx = 40u16;
        let next_play = 45u16;
        let buffered = (latest_rx.wrapping_sub(next_play) as i16).max(0) as f32;
        assert_eq!(buffered, 0.0);
    }

    #[test]
    fn test_instant_burst_spike_fast_forward() {
        let latest_rx = 100u16;
        let mut next_play = 70u16; // 30 subframes lag (>20ms lag)
        let target_buf = 4.0f32;
        let fifo_subframes = 4.0f32;

        let mut net_subframes = (latest_rx.wrapping_sub(next_play) as i16).max(0) as f32;
        assert_eq!(net_subframes, 30.0);

        trim_post_stall_backlog(
            latest_rx,
            &mut next_play,
            &mut net_subframes,
            fifo_subframes,
            target_buf,
            1,
        );

        // The combined sequencer + decoupler backlog is capped at
        // `target_buf + 6` = 10 subframes; the sequencer keeps the remaining
        // 10 - 4 = 6.
        assert_eq!(net_subframes, 6.0);
        assert_eq!(net_subframes + fifo_subframes, 10.0);
        assert_eq!(next_play, 95);
    }

    #[test]
    fn test_gaming_target_respects_packet_size_and_jitter() {
        // Old gaming target (4 subframes) with the old 2-subframe PLC
        // watermark left zero margin for a 2-subframe Wi-Fi packet, so every
        // late packet triggered WSOLA PLC. Keep this regression explicit.
        let old_margin = fifo_target_subframes(4.0) as i32 - 2 - 2;
        assert_eq!(old_margin, 0);

        // One-subframe USB/desktop framing: 4 subframes (10 ms) leaves
        // (4 - 1) - 1 = 2 subframes (5 ms) above the PLC watermark.
        assert_eq!(gaming_base_target_subframes(1, 2500.0), 4.0);
        let usb_target = fifo_target_subframes(gaming_base_target_subframes(1, 2500.0));
        assert_eq!(usb_target, 4);
        assert_eq!(plc_jitter_margin_subframes(usb_target, 1), 2);

        // Two-subframe Wi-Fi framing: 6 subframes (15 ms) leaves
        // (6 - 1) - 2 = 3 subframes (7.5 ms) of margin.
        assert_eq!(gaming_base_target_subframes(2, 2500.0), 6.0);
        let wifi_target = fifo_target_subframes(gaming_base_target_subframes(2, 2500.0));
        assert_eq!(wifi_target, 6);
        assert_eq!(plc_jitter_margin_subframes(wifi_target, 2), 3);

        // Four-subframe 2.4 GHz framing must not be clamped below its own
        // packet size. 7 subframes (17.5 ms) covers one 10 ms packet plus the
        // PLC watermark and one subframe of scheduling margin.
        assert_eq!(gaming_base_target_subframes(4, 2500.0), 7.0);
        assert_eq!(
            fifo_target_subframes(gaming_base_target_subframes(4, 2500.0)),
            7
        );

        // Excess measured jitter adds cushion above the baseline packet
        // interval, but the hard-lock target never exceeds four packets
        // worth (8 subframes = 20 ms).
        assert!((gaming_base_target_subframes(2, 5000.0) - 7.4).abs() < 1e-4);
        assert_eq!(gaming_base_target_subframes(4, 60_000.0), 8.0);
        assert_eq!(gaming_base_target_subframes(2, 0.0), 6.0);
    }

    #[test]
    fn test_group_sync_target_is_not_capped_at_30ms() {
        // Group sync adds up to 120 subframes (300 ms) to match a Bluetooth
        // peer's output delay. The old 12-subframe clamp silently capped it
        // at 30 ms, and the subsequent 32/64-subframe clamps capped it further.
        assert_eq!(fifo_target_subframes(26.0), 26);
        assert_eq!(fifo_target_subframes(32.0), 32);
        assert_eq!(fifo_target_subframes(40.0), 40);
        assert_eq!(fifo_target_subframes(64.0), 64);
        assert_eq!(fifo_target_subframes(64.5), 65);
        assert_eq!(fifo_target_subframes(100.0), 100);
        assert_eq!(fifo_target_subframes(120.0), 120);
        assert_eq!(fifo_target_subframes(120.5), 120);
        assert_eq!(fifo_target_subframes(200.0), 120);
        assert_eq!(fifo_target_subframes(3.0), 4);
        assert!(
            (120 + 1) * SUBFRAME_STEREO_SAMPLES <= BurstDecouplerRing::new().capacity_samples(),
            "300 ms target plus one pushed subframe must fit the decoupler"
        );
    }

    #[test]
    fn test_fifo_target_64_subframes_fits_ring_at_96khz() {
        let ring = BurstDecouplerRing::new();
        assert_eq!(ring.capacity_samples(), 65_536);

        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(96_000);
        assert_eq!(resampler.base_ratio, 0.5);

        // A 300 ms group-sync target clamps to 120 subframes, which is
        // 57,600 output samples at 96 kHz and fits the 65,536-sample ring.
        let target = fifo_target_subframes(130.0);
        assert_eq!(target, 120);
        let watermark = resampler
            .subframes_to_samples(target)
            .min(ring.capacity_samples() - 2);
        assert_eq!(watermark, 57_600);
        let subframe_samples = resampler.subframes_to_samples(1);
        assert_eq!(subframe_samples, 480);
        assert!(watermark + subframe_samples <= ring.capacity_samples());

        // Refill one output subframe at a time until the watermark is
        // reached; every push must fit without truncation.
        let chunk = vec![0.1f32; subframe_samples];
        let mut pushes = 0;
        while ring.available_samples() < watermark {
            assert_eq!(ring.push_samples(&chunk), subframe_samples);
            pushes += 1;
        }
        assert_eq!(pushes, 120);
        assert_eq!(ring.available_samples(), watermark);
    }

    #[test]
    fn test_split_packet_count_does_not_collapse_wifi_floor() {
        let mut count = 2u8;
        let mut run = 0u8;

        // One split datagram (subframe_count = 1) between normal packets.
        update_pkt_subframe_count(&mut count, &mut run, 1);
        assert_eq!(count, 2, "a single split packet must not change framing");

        update_pkt_subframe_count(&mut count, &mut run, 2);
        assert_eq!(count, 2);
        assert_eq!(run, 0, "a normal packet resets the smaller-packet run");

        // A sustained switch to 1-subframe framing is still adopted.
        for _ in 0..8 {
            update_pkt_subframe_count(&mut count, &mut run, 1);
        }
        assert_eq!(count, 1);

        // Returning to larger framing applies immediately.
        update_pkt_subframe_count(&mut count, &mut run, 2);
        assert_eq!(count, 2);
    }

    #[test]
    fn test_split_packet_does_not_drop_wifi_floor() {
        // USB/gaming floor is now 6.0 subframes (15.0 ms); verify split-packet
        // protection directly against a 4-subframe floor where 1-sf < 2-sf.
        assert_eq!(configured_wifi_floor(2.5), 6.0);
        let configured = 4.0;
        let normal = wifi_floor_for_packet(configured, 2);
        let split = wifi_floor_for_packet(configured, 1);
        assert!(
            split < normal,
            "raw split framing would lower the floor: {split} vs {normal}"
        );

        let mut count = 2u8;
        let mut run = 0u8;
        update_pkt_subframe_count(&mut count, &mut run, 1);
        assert_eq!(
            wifi_floor_for_packet(configured, count),
            normal,
            "a transient split datagram must not collapse the Wi-Fi floor"
        );
    }

    #[test]
    fn test_post_stall_trim_caps_combined_backlog_and_never_rewinds() {
        // Gaming Wi-Fi: 6-subframe target with a full 6-subframe decoupler.
        let mut next_play = 70u16;
        let mut net_subframes = 20.0f32;
        trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2);
        assert_eq!(net_subframes, 6.0);
        assert_eq!(next_play, 95);
        assert_eq!(net_subframes + 6.0, 12.0); // target_buf + 6

        // 2.4GHz normal mode: a 14-subframe target with the decoupler capped
        // at 12. The trim must account for the decoupler, not just reset the
        // sequencer to the target (which would retain 26 subframes).
        let mut next_play = 50u16;
        let mut net_subframes = 30.0f32;
        trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 12.0, 14.0, 2);
        assert_eq!(net_subframes, 8.0);
        assert_eq!(next_play, 93);
        assert_eq!(net_subframes + 12.0, 20.0); // target_buf + 6

        // At or below the cap the playhead and queue are untouched.
        let mut next_play = 90u16;
        let mut net_subframes = 6.0f32;
        trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2);
        assert_eq!(next_play, 90);
        assert_eq!(net_subframes, 6.0);

        // A normal 2-packet Wi-Fi A-MPDU burst (2 + 2 subframes) arriving on
        // top of a full decoupler stays inside target + 6 and must be
        // absorbed by the resampler, not skipped as a post-stall backlog.
        let mut next_play = 97u16;
        let mut net_subframes = 4.0f32;
        trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2);
        assert_eq!(next_play, 97);
        assert_eq!(net_subframes, 4.0);
        assert_eq!(net_subframes + 6.0, 10.0); // <= target_buf + 6

        // Hysteresis: sub-4-sf overshoot (<= target + max_over + 3.0) or < 4 sf skip is absorbed.
        let mut next_play = 98u16;
        let mut net_subframes = 9.0f32;
        assert!(!trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2));
        assert_eq!(next_play, 98);
        assert_eq!(net_subframes, 9.0);

        // Never rewind, even if the FIFO estimate alone exceeds the cap (both <4 skip ignored and >=4 skip forward-only).
        let mut next_play = 99u16;
        let mut net_subframes = 2.0f32;
        assert!(!trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 20.0, 6.0, 2));
        assert_eq!(next_play, 99);
        assert_eq!(net_subframes, 2.0);

        let mut next_play = 95u16;
        let mut net_subframes = 6.0f32;
        assert!(trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 20.0, 6.0, 2));
        assert_eq!(next_play, 101);
        assert_eq!(net_subframes, 0.0);

        // Sequence wrap-around keeps the same forward-only invariant (>= 4 sf skip).
        let mut next_play = 65530u16;
        let mut net_subframes = 10.0f32;
        assert!(trim_post_stall_backlog(3, &mut next_play, &mut net_subframes, 6.0, 6.0, 2));
        assert_eq!(net_subframes, 6.0);
        assert_eq!(next_play, 65534);
    }

    #[test]
    fn test_backlog_cap_scales_with_ten_ms_packets() {
        // 10 ms framing uses 4-subframe packets. A normal 20 ms capture
        // callback or Wi-Fi A-MPDU burst delivers two packets (8 subframes);
        // the old fixed +6 cap mistook that for a stall and skipped 5 ms.
        assert_eq!(max_backlog_over_target_subframes(1), 6.0);
        assert_eq!(max_backlog_over_target_subframes(2), 6.0);
        assert_eq!(max_backlog_over_target_subframes(4), 10.0);

        // Full 11-subframe decoupler + two-packet burst = 19 subframes.
        // target 11 + scaled cap 10 leaves it untouched.
        let mut next_play = 88u16;
        let mut net_subframes = 8.0f32;
        trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 11.0, 11.0, 4);
        assert_eq!(next_play, 88);
        assert_eq!(net_subframes, 8.0);

        // A genuine post-stall backlog still fast-forwards to the new cap.
        let mut next_play = 70u16;
        let mut net_subframes = 30.0f32;
        trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 11.0, 11.0, 4);
        assert_eq!(net_subframes, 10.0);
        assert_eq!(next_play, 91);
        assert_eq!(net_subframes + 11.0, 21.0); // target + 10
    }

    #[test]
    fn test_wifi_floor_tracks_current_packet_framing() {
        // USB/desktop configure a 6-subframe (15 ms) floor to absorb 11-12 ms
        // Linux PipeWire / 10 ms Windows WASAPI capture quanta without PLC.
        let configured = configured_wifi_floor(0.0);
        assert_eq!(configured, 6.0);
        assert_eq!(wifi_floor_for_packet(configured, 1), 6.0);
        assert_eq!(wifi_floor_for_packet(configured, 2), 6.0);
        assert_eq!(wifi_floor_for_packet(configured, 4), 9.0);
        // Returning to 5 ms or 2.5 ms framing lowers the floor immediately
        // instead of leaving it ratcheted at 27.5 ms for the session.
        assert_eq!(wifi_floor_for_packet(configured, 2), 6.0);
        assert_eq!(wifi_floor_for_packet(configured, 1), 6.0);

        // A 2.4 GHz profile keeps its configured floor for small packets but
        // still raises it for 10 ms framing.
        let configured = configured_wifi_floor(8.0);
        assert_eq!(configured, 8.0);
        assert_eq!(wifi_floor_for_packet(configured, 1), 8.0);
        assert_eq!(wifi_floor_for_packet(configured, 2), 8.0);
        assert_eq!(wifi_floor_for_packet(configured, 4), 9.0);
    }

    #[test]
    fn test_non_bt_wifi_floor_ceiling_and_bt_preservation() {
        // Wi-Fi (3.5 configured subframes) and USB (2.5) start at 6 sf = 15.0 ms.
        assert_eq!(configured_wifi_floor(3.5), 6.0);
        assert_eq!(configured_wifi_floor(2.5), 6.0);

        let now = Instant::now();
        let mut until = None;
        let mut shield = 0.0f32;
        // BT keeps its 8 sf floor (restored by `bt_coex_floor`) and 48 sf ceiling.
        assert_eq!(configured_wifi_floor(3.5).max(8.0), 8.0);
        assert_eq!(
            effective_wifi_ceiling(true, 2, now, &mut until, &mut shield),
            48.0
        );
        // Non-BT ceilings: 28 sf = 70 ms (2-sf), 36 sf = 90 ms (4-sf).
        assert_eq!(
            effective_wifi_ceiling(false, 2, now, &mut until, &mut shield),
            28.0
        );
        assert_eq!(
            effective_wifi_ceiling(false, 4, now, &mut until, &mut shield),
            36.0
        );
        // USB links bypass the 2.4 GHz BT coexistence floor and 48 sf ceiling
        // even when Bluetooth earbuds are active on the phone.
        let usb = is_usb_link(2.5);
        assert!(usb);
        assert!(!is_usb_link(3.5));
        assert_eq!(
            bt_coex_floor_for_link(configured_wifi_floor(2.5), !usb),
            6.0
        );
        assert_eq!(
            effective_wifi_ceiling(!usb, 2, now, &mut until, &mut shield),
            28.0
        );
    }

    #[test]
    fn test_effective_link_ceiling_preserves_wifi_jitter_headroom_for_large_hal_bursts() {
        let now = Instant::now();
        let mut until = None;
        let mut shield = 0.0f32;
        // 5 ms HAL (2.0 sf burst + 4.0 sf margin = 6.0 sf baseline) leaves Wi-Fi ceiling unchanged.
        assert_eq!(
            effective_link_ceiling(false, false, 2, now, &mut until, &mut shield, 2.0, 4.0),
            28.0
        );
        // 26.67 ms Dolby HAL (10.67 sf burst + 7.0 sf margin = 17.67 sf) adds +11.67 sf headroom
        // so non-BT Wi-Fi retains the same net jitter margin above the HAL floor.
        let dolby_cap = effective_link_ceiling(
            false,
            false,
            2,
            now,
            &mut until,
            &mut shield,
            10.67,
            7.0,
        );
        assert!((dolby_cap - 39.67).abs() < 0.01, "dolby_cap={dolby_cap}");
        // BT A2DP already carries a 48.0 sf ceiling and is left untouched.
        assert_eq!(
            effective_link_ceiling(false, true, 2, now, &mut until, &mut shield, 8.0, 7.0),
            48.0
        );
    }

    #[test]
    fn test_heal_fec_slot_adpcm_destaircase_reduces_d2_spikes() {
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = ((2.0 * std::f32::consts::PI * 1000.0 * (i as f32) / 48_000.0).sin()
                * 16_384.0) as i16;
            pcm_i16[i * 2] = v;
            pcm_i16[i * 2 + 1] = v;
        }
        let mut adpcm = [0u8; ADPCM_FEC_BYTES];
        audioshare_protocol::lpc_lossless::encode_fec_subframe(&pcm_i16, &mut adpcm);

        let mut raw_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&adpcm, &mut raw_f32));
        let raw_max_d2 = (2..SUBFRAME_FRAMES)
            .map(|i| (raw_f32[i * 2] - 2.0 * raw_f32[(i - 1) * 2] + raw_f32[(i - 2) * 2]).abs())
            .fold(0.0f32, f32::max);

        let mut seq = ZeroJitterSequencer::new();
        heal_fec_slot(&seq, 1, 1, &adpcm, None);
        let mut healed_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(1, &mut healed_f32), STATUS_HEALED_BY_FEC);
        // Skip the 8-frame entry splice so we measure the interior ADPCM waveform.
        let healed_max_d2 = (10..SUBFRAME_FRAMES)
            .map(|i| {
                (healed_f32[i * 2] - 2.0 * healed_f32[(i - 1) * 2] + healed_f32[(i - 2) * 2]).abs()
            })
            .fold(0.0f32, f32::max);
        assert!(
            healed_max_d2 < raw_max_d2,
            "expected ADPCM de-staircase to reduce max d2: healed={healed_max_d2} raw={raw_max_d2}"
        );
    }

    #[test]
    fn test_in_flight_wait_scales_with_packet_size() {
        assert_eq!(in_flight_wait_subframes(1), 3);
        assert_eq!(in_flight_wait_subframes(2), 4);
        assert_eq!(in_flight_wait_subframes(4), 8);

        // One reordered 4-subframe packet leaves a 7-subframe shortfall.
        // The old fixed `< 3` threshold classified it as unrecoverable and
        // synthesized PLC while the decoupler still held 20+ ms.
        let reordered = 7i16;
        assert!(reordered < in_flight_wait_subframes(4));
        assert!(!(reordered < 3));
    }

    #[test]
    fn test_host_volume_ramps_instead_of_stepping() {
        let mut smoothed = 1.0f32;
        let mut first = [1.0f32; 240];
        apply_host_volume(&mut first, &mut smoothed, 0.5);
        // The first sample moves by ~0.005 instead of the old 0.5 step.
        assert!((first[0] - 0.995).abs() < 1e-6);
        assert!(smoothed > 0.5 && smoothed < 1.0);

        let mut previous = smoothed;
        for _ in 0..10 {
            let mut block = [1.0f32; 240];
            apply_host_volume(&mut block, &mut smoothed, 0.5);
            assert!(smoothed <= previous);
            previous = smoothed;
        }
        assert!((smoothed - 0.5).abs() < 0.01);

        // Returning to unity ramps up and snaps to exact bit-transparent 1.0.
        for _ in 0..100 {
            let mut block = [1.0f32; 240];
            apply_host_volume(&mut block, &mut smoothed, 1.0);
        }
        assert_eq!(smoothed, 1.0);
    }

    #[test]
    fn test_live_edge_holds_instead_of_walking_the_playhead() {
        // Both at the live edge and inside the FEC window, concealment is
        // paced by FIFO headroom alone -- not by a wall-clock grace period that
        // let a 1 ms socket timeout synthesize PLC 2.5x faster than the DAC.
        let emergency = 480usize; // 2 subframes / 1 HAL burst
        // Live edge with real audio still queued: hold (does not walk playhead).
        assert!(should_hold_missing_slot(
            true,
            emergency,
            emergency,
            -1,
            in_flight_wait_subframes(2),
        ));
        // Live edge when the FIFO actually dips below emergency headroom: emit
        // one PLC subframe, which refills above emergency -> exact 1.0x pacing.
        assert!(!should_hold_missing_slot(
            true,
            emergency - 2,
            emergency,
            -1,
            in_flight_wait_subframes(2),
        ));
        // Out-of-order hole within FEC window holds while headroom remains.
        assert!(should_hold_missing_slot(
            true,
            emergency,
            emergency,
            3,
            in_flight_wait_subframes(2),
        ));
        // Irrecoverable hole past FEC window conceals immediately.
        assert!(!should_hold_missing_slot(
            true,
            emergency,
            emergency,
            4,
            in_flight_wait_subframes(2),
        ));
        // A present slot never blocks the refill loop.
        assert!(!should_hold_missing_slot(
            false,
            0,
            emergency,
            0,
            in_flight_wait_subframes(2),
        ));
    }

    #[test]
    fn test_jitter_estimator_ignores_batched_packets() {
        // The sender paces 10 ms packets, but the receive loop wakes every
        // 20 ms (desktop timer granularity / Windows power-save), so each
        // drain pass returns two packets back to back. Sampling the second
        // packet compares a ~0 us receive gap with the sender's 10 ms
        // timestamp gap and invents 10 ms of jitter.
        const PACKET_US: u32 = 10_000;
        const DRAIN_US: u32 = 20_000;
        let mut old_jitter = 2500.0f32;
        let mut old_prev: Option<(u32, u32)> = None;
        let mut new_jitter = 2500.0f32;
        let mut new_prev: Option<(u32, u32)> = None;

        for drain in 1..=200u32 {
            let rx_base = drain * DRAIN_US;
            for packet in 0..2u32 {
                // Both packets were sitting in the kernel queue when the
                // loop woke, so their receive timestamps are one microsecond
                // apart regardless of the 10 ms sender spacing.
                let rx = rx_base + packet;
                let tx = rx_base - PACKET_US + packet * PACKET_US;

                // Old behavior: every drained packet updates the estimator
                // and the previous-sample state.
                if let Some((last_rx, last_tx)) = old_prev {
                    let d_rx = rx.wrapping_sub(last_rx) as i32;
                    let d_tx = tx.wrapping_sub(last_tx) as i32;
                    let delta = (d_rx - d_tx).unsigned_abs().min(50_000) as f32;
                    old_jitter += (delta - old_jitter) * (1.0 / 16.0);
                }
                old_prev = Some((rx, tx));

                // Fixed behavior: only the first audio packet of the drain
                // is a real arrival sample.
                if packet == 0 {
                    if let Some((last_rx, last_tx)) = new_prev {
                        let d_rx = rx.wrapping_sub(last_rx) as i32;
                        let d_tx = tx.wrapping_sub(last_tx) as i32;
                        let delta = (d_rx - d_tx).unsigned_abs().min(50_000) as f32;
                        new_jitter += (delta - new_jitter) * (1.0 / 16.0);
                    }
                    new_prev = Some((rx, tx));
                }
            }
        }

        let initial_floor = 6.0f32;
        let old_floor = ((old_jitter / 2500.0) * 2.2).clamp(initial_floor, 14.0);
        let new_floor = ((new_jitter / 2500.0) * 2.2).clamp(initial_floor, 14.0);
        assert!(
            old_jitter > 9_000.0,
            "batched reads should inflate the old estimator, got {old_jitter} us"
        );
        assert!(
            new_jitter < 500.0,
            "first-packet-only sampling should stay stable, got {new_jitter} us"
        );
        assert!(
            old_floor > new_floor + 2.0,
            "old proactive floor {old_floor} should exceed fixed {new_floor}"
        );
    }

    #[test]
    fn test_pending_control_commands_do_not_clobber_each_other() {
        let media = AtomicU8::new(0);
        let bitrate = AtomicU8::new(0);
        let codec = AtomicU8::new(0);
        let gaming = AtomicU8::new(0);

        // Startup restores the quality profile (1..=5), the bitrate (30..=33)
        // and the codec backend (20/21) back-to-back. All must survive.
        media.store(4, Ordering::Relaxed);
        bitrate.store(33, Ordering::Relaxed);
        codec.store(21, Ordering::Relaxed);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 4);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 33);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 21);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 0);

        // A bitrate-only change is sent immediately.
        bitrate.store(30, Ordering::Relaxed);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 30);

        // A media key still takes priority over the other pending controls.
        media.store(11, Ordering::Relaxed);
        bitrate.store(31, Ordering::Relaxed);
        codec.store(20, Ordering::Relaxed);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 11);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 31);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 20);

        // Gaming lock is last: a periodic refresh must not delay a one-shot
        // user command, but it is still delivered when it is the only slot.
        media.store(2, Ordering::Relaxed);
        gaming.store(41, Ordering::Relaxed);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 2);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 41);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 0);

        // The latest toggle wins when both states are pending.
        gaming.store(40, Ordering::Relaxed);
        gaming.store(41, Ordering::Relaxed);
        assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 41);
    }

    #[test]
    fn test_adaptive_wifi_cushion_expansion_and_decay() {
        let mut adaptive_wifi_subframes = 5.5f32;
        let initial_floor = 5.5f32;

        // On FEC heal: +0.35
        adaptive_wifi_subframes = (adaptive_wifi_subframes + 0.35).min(12.0);
        assert!((adaptive_wifi_subframes - 5.85).abs() < 1e-4);

        // On empty gap (PLC): +0.75
        adaptive_wifi_subframes = (adaptive_wifi_subframes + 0.75).min(12.0);
        assert!((adaptive_wifi_subframes - 6.60).abs() < 1e-4);

        // On clean 500ms window: decay by 0.15 down to floor
        adaptive_wifi_subframes = (adaptive_wifi_subframes - 0.15).max(initial_floor);
        assert!((adaptive_wifi_subframes - 6.45).abs() < 1e-4);

        // Ceiling cap at 12.0
        for _ in 0..20 {
            adaptive_wifi_subframes = (adaptive_wifi_subframes + 0.75).min(12.0);
        }
        assert_eq!(adaptive_wifi_subframes, 12.0);
    }

    #[test]
    fn test_adaptive_cushion_decays_under_minor_fec_loss() {
        let floor = 6.0f32;
        let mut adaptive = 14.0f32;

        // 0.5% background FEC recovery = 5 permille. The old `== 0`
        // condition held the cushion at 35 ms forever.
        for _ in 0..40 {
            adaptive = decay_adaptive_cushion(adaptive, floor, 5);
        }
        assert!(
            adaptive < 7.0,
            "minor loss must not pin the cushion: {}",
            adaptive
        );

        // A genuinely lossy window (4%) holds the current cushion.
        assert_eq!(decay_adaptive_cushion(10.0, floor, 40), 10.0);

        // The floor is a hard lower bound.
        let mut at_floor = floor;
        for _ in 0..100 {
            at_floor = decay_adaptive_cushion(at_floor, floor, 0);
        }
        assert_eq!(at_floor, floor);

        // The first healthy step removes most of one subframe, not 0.15.
        let first = decay_adaptive_cushion(14.0, floor, 0);
        assert!(first < 13.2, "first decay step is too slow: {}", first);
    }

    #[test]
    fn test_clock_loop_ignores_output_burst_troughs() {
        // A 20 ms A2DP callback drains six subframes from a six-subframe
        // decoupler at once, then the refill loop observes levels 1..=6.
        // Feeding that sawtooth to the old windowed-min controller made it
        // compare "post-burst low" with the mean target.
        let target = 6.0f32;
        let mut old = ClockDriftResampler::new();
        for _ in 0..200 {
            for level in 1..=6 {
                old.update_clock_loop(level as f32, target);
            }
        }
        let old_ppm = ((old.ratio - 1.0) * 1_000_000.0) as i32;
        assert!(
            old_ppm < -50,
            "trough observation should bias the old loop slow, got {} ppm",
            old_ppm
        );

        // The fixed loop regulates sequencer backlog + target. A network that
        // keeps up keeps the observation at target even while the decoupler
        // dips after every callback, so the ratio stays at the base rate.
        let mut fixed = ClockDriftResampler::new();
        for _ in 0..1200 {
            fixed.update_clock_loop(clock_loop_observation(0.0, target), target);
        }
        let fixed_ppm = ((fixed.ratio - 1.0) * 1_000_000.0) as i32;
        assert_eq!(
            fixed_ppm, 0,
            "structural output bursts must not change the clock ratio"
        );
    }

    #[test]
    fn test_i16_output_conversion_clamping() {
        let f32_samples: [f32; 4] = [1.5, -1.5, 0.0, 0.5];
        let mut i16_samples = [0i16; 4];
        for (dst, &s) in i16_samples.iter_mut().zip(f32_samples.iter()) {
            *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        }
        assert_eq!(i16_samples[0], 32767);
        assert_eq!(i16_samples[1], -32767);
        assert_eq!(i16_samples[2], 0);
        // 0.5 * 32767 = 16383.5 rounds to 16384; truncation used to produce
        // 16383 and bias the zero crossing.
        assert_eq!(i16_samples[3], 16384);
    }

    #[test]
    fn test_aaudio_i16_slice_conversion_clamping_nan_inf_and_mono() {
        let src = [
            1.5f32,
            -1.5,
            0.0,
            0.5,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.5,
        ];
        let mut stereo_out = [0i16; 8];
        let mut rng = 0x1234_5678u32;
        convert_f32_to_i16_tpdf_slice(&src, &mut stereo_out, &mut rng);
        assert!(stereo_out[0] >= 32766, "positive clamp: {}", stereo_out[0]);
        assert!(stereo_out[1] <= -32766, "negative clamp: {}", stereo_out[1]);
        assert!(stereo_out[2].abs() <= 1, "zero dither: {}", stereo_out[2]);
        assert!((stereo_out[3] - 16384).abs() <= 1, "0.5 scale: {}", stereo_out[3]);
        assert_eq!(stereo_out[4], 0, "NaN must map safely to 0");
        assert!(stereo_out[5] >= 32766, "+Inf must clamp to +FS: {}", stereo_out[5]);
        assert!(stereo_out[6] <= -32766, "-Inf must clamp to -FS: {}", stereo_out[6]);
        assert!((stereo_out[7] + 16384).abs() <= 1, "-0.5 scale: {}", stereo_out[7]);

        let mono_src = [1.0f32, 0.0, -1.0, -1.0, f32::NAN, 0.5];
        let mut mono_i16 = [0i16; 3];
        let mut mono_f32 = [0.0f32; 3];
        convert_stereo_f32_to_mono_i16_tpdf_slice(&mono_src, &mut mono_i16, &mut rng);
        downmix_stereo_to_mono_f32(&mono_src, &mut mono_f32);
        assert!((mono_i16[0] - 16384).abs() <= 1);
        assert!(mono_i16[1] <= -32766);
        assert_eq!(mono_i16[2], 0, "NaN stereo pair must downmix safely to 0");
        assert!((mono_f32[0] - 0.5).abs() < 1e-6);
        assert!((mono_f32[1] + 1.0).abs() < 1e-6);
        assert!(mono_f32[2].is_nan());
    }

    #[test]
    fn test_packet_trace_enabled_defaults_true_and_batches_flushes() {
        let tel = ClientTelemetry::new();
        assert!(tel.packet_trace_enabled());
        assert!(ClientTelemetry::default().packet_trace_enabled());
        tel.packet_trace_enabled.store(false, Ordering::Relaxed);
        assert!(!tel.packet_trace_enabled());
        tel.packet_trace_enabled.store(true, Ordering::Relaxed);
        assert!(tel.packet_trace_enabled());

        // Verify out-of-the-box batched recording: 31 packets stay local
        // (zero mutex RMWs), 32nd flushes the batch, and explicit flush
        // drains any trailing partial batch for export_csv().
        let ring = Mutex::new(PacketTraceRing::with_capacity(64));
        let mut tracker = LivePacketTraceTracker::default();
        let mut batch = PacketTraceBatch::default();

        for i in 0..31u16 {
            tracker.record_packet_batched(
                &mut batch,
                &ring,
                i * 2,
                2,
                CodecMode::OpusRld,
                (i as f64) * 5.0,
            );
        }
        assert_eq!(
            ring.lock().unwrap().len(),
            0,
            "first 31 entries must remain in RX-local batch without locking ring"
        );

        tracker.record_packet_batched(&mut batch, &ring, 62, 2, CodecMode::OpusRld, 155.0);
        assert_eq!(
            ring.lock().unwrap().len(),
            PACKET_TRACE_BATCH_SIZE,
            "32nd entry must flush the full batch in a single lock"
        );

        for i in 32..35u16 {
            tracker.record_packet_batched(
                &mut batch,
                &ring,
                i * 2,
                2,
                CodecMode::OpusRld,
                (i as f64) * 5.0,
            );
        }
        assert_eq!(ring.lock().unwrap().len(), PACKET_TRACE_BATCH_SIZE);
        batch.flush(&ring);
        assert_eq!(ring.lock().unwrap().len(), 35);
        let csv = ring.lock().unwrap().export_csv();
        assert_eq!(csv.lines().count(), 36); // header + 35 rows
    }

    #[test]
    fn test_plc_advance_drops_late_primary_instead_of_duplicating() {
        // `pop_next` returned STATUS_EMPTY for slot 101, so the refill loop
        // rendered 2.5 ms of PLC and advanced the playhead to 102. The late
        // primary for 101 must now be rejected as "past"; playing it after its
        // concealed slot would duplicate 2.5 ms and permanently inflate the
        // queue.
        let next_play_after_plc = 102u16;
        let late_seq = 101u16;
        assert!((late_seq.wrapping_sub(next_play_after_plc) as i16) < 0);

        // The next genuinely new packet is still accepted.
        let next_seq = 102u16;
        assert_eq!(next_seq.wrapping_sub(next_play_after_plc) as i16, 0);

        // Sequence wrap-around keeps the same classification.
        let next_play_after_plc = 1u16;
        assert_eq!(0u16.wrapping_sub(next_play_after_plc) as i16, -1);
        assert_eq!(1u16.wrapping_sub(next_play_after_plc) as i16, 0);
    }

    #[test]
    fn test_aaudio_timestamp_extrapolation_prevents_fake_latency() {
        let rate = SAMPLE_RATE as i64;
        let timestamp_ns = 1_000_000_000i64;
        // Timestamp snapshot says frame 48_000 was presented 10ms ago.
        // The DAC has therefore presented ~48_480 frames by "now".
        let now_ns = timestamp_ns + 10_000_000;
        let frames_written = 48_000 + 480 + 240; // 240 frames = 5ms still queued
        let delay = pending_hardware_delay_ms(48_000, timestamp_ns, now_ns, frames_written, 48_000);
        assert_eq!(delay, Some(5));

        // Without extrapolation the same snapshot would report 15ms.
        let unextrapolated = ((frames_written - 48_000) * 1000) / rate;
        assert_eq!(unextrapolated, 15);

        // A 44.1 kHz A2DP stream must use its actual rate. 441 frames of
        // pending audio are 10 ms, not 441 / 48 kHz.
        let delay = pending_hardware_delay_ms(44_100, timestamp_ns, timestamp_ns, 44_541, 44_100);
        assert_eq!(delay, Some(10));

        // A future timestamp (clock anomaly) must not underflow the subtraction.
        let delay = pending_hardware_delay_ms(
            48_000,
            timestamp_ns + 5_000_000,
            timestamp_ns,
            48_100,
            48_000,
        );
        assert_eq!(delay, Some(2));

        // Invalid snapshots are rejected instead of producing fake latency.
        assert_eq!(
            pending_hardware_delay_ms(-1, timestamp_ns, now_ns, 48_000, 48_000),
            None
        );
        assert_eq!(
            pending_hardware_delay_ms(0, 0, now_ns, 48_000, 48_000),
            None
        );

        // Very stale timestamps are bounded so a broken HAL cannot report
        // hundreds of milliseconds of fake hardware latency.
        let stale = pending_hardware_delay_ms(
            0,
            timestamp_ns,
            timestamp_ns + 5_000_000_000,
            48_000,
            48_000,
        );
        assert_eq!(stale, Some(450));
    }

    #[test]
    fn test_aaudio_large_bluetooth_bursts_are_not_tripled() {
        // Small speaker/USB bursts now start at 2x with a 192-frame floor; the
        // XRun tuner grows them if the HAL actually underruns.
        assert_eq!(aaudio_buffer_frames_for_burst(48, 960), Some(192));
        assert_eq!(aaudio_buffer_frames_for_burst(96, 960), Some(192));
        assert_eq!(aaudio_buffer_frames_for_burst(192, 960), Some(384));
        // 240-frame speaker/USB bursts must double-buffer to avoid HAL XRuns.
        assert_eq!(aaudio_buffer_frames_for_burst(240, 960), Some(480));
        assert_eq!(aaudio_buffer_frames_for_burst(480, 960), Some(480));
        assert_eq!(aaudio_buffer_frames_for_burst(960, 960), Some(960));
        assert_eq!(aaudio_buffer_frames_for_burst(0, 960), None);
        assert_eq!(aaudio_buffer_frames_for_burst(-1, 960), None);
    }

    #[test]
    fn test_aaudio_low_latency_2x_sizing() {
        // Exclusive/Low-Latency streams start at hardware double-buffering:
        // a 192-frame burst gets 384 frames (8.0 ms at 48 kHz) instead of the
        // old 3x/576 (12.0 ms), and a 96-frame burst gets the 192-frame floor
        // (4.0 ms) instead of the old 288 (6.0 ms).
        assert_eq!(aaudio_buffer_frames_for_profile(192, 960, false), Some(384));
        assert_eq!(aaudio_buffer_frames_for_profile(96, 960, false), Some(192));
        // The granted capacity still caps the result.
        assert_eq!(aaudio_buffer_frames_for_profile(192, 256, false), Some(256));
        // The normal-mixer path keeps its exact 2x policy, unchanged.
        assert_eq!(aaudio_buffer_frames_for_profile(192, 960, true), Some(384));
    }

    #[test]
    fn test_aaudio_latency_tuner_growth() {
        // Pure decision core of `AAudioOutputGuard::tune_buffer_on_xrun`:
        // grows by one burst per fresh XRun up to 4x/effective capacity.
        let mut last = 0u32;
        assert_eq!(
            aaudio_latency_tuner_growth(1, &mut last, false, 192, 384, 768),
            Some((384, 576))
        );
        assert_eq!(last, 1);
        // No new XRun: no growth, but the observation is still recorded.
        assert_eq!(
            aaudio_latency_tuner_growth(1, &mut last, false, 192, 576, 768),
            None
        );
        assert_eq!(last, 1);
        assert_eq!(
            aaudio_latency_tuner_growth(2, &mut last, false, 192, 576, 768),
            Some((576, 768))
        );
        assert_eq!(last, 2);
        // At the ceiling further XRuns do nothing (but still advance `last`).
        assert_eq!(
            aaudio_latency_tuner_growth(3, &mut last, false, 192, 768, 768),
            None
        );
        assert_eq!(last, 3);
        // Normal mixer and non-positive bursts are never tuned.
        assert_eq!(
            aaudio_latency_tuner_growth(4, &mut last, true, 192, 384, 768),
            None
        );
        assert_eq!(
            aaudio_latency_tuner_growth(5, &mut last, false, 0, 384, 768),
            None
        );
        assert_eq!(last, 5);
    }

    #[test]
    fn test_aaudio_shrink_target_frames() {
        // Below 20 s cooldown: must not shrink.
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, false, 192, 768, 384, Duration::from_secs(19)),
            None
        );
        // At 20 s XRun-free cooldown: step down by 1 burst.
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, false, 192, 768, 384, Duration::from_secs(20)),
            Some((768, 576))
        );
        // Second step down reaches initial_buf_frames floor.
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, false, 192, 576, 384, Duration::from_secs(60)),
            Some((576, 384))
        );
        // Never shrink below initial_buf_frames.
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, false, 192, 384, 384, Duration::from_secs(120)),
            None
        );
        // Clamps partial burst step cleanly to initial_buf_frames.
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, false, 192, 480, 384, Duration::from_secs(60)),
            Some((480, 384))
        );
        // Fresh XRun (xruns != last_xrun_count) or normal_mixer blocks shrink.
        assert_eq!(
            aaudio_shrink_target_frames(3, 2, false, 192, 768, 384, Duration::from_secs(120)),
            None
        );
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, true, 192, 768, 384, Duration::from_secs(120)),
            None
        );
        assert_eq!(
            aaudio_shrink_target_frames(2, 2, false, 0, 768, 384, Duration::from_secs(120)),
            None
        );
    }

    #[test]
    fn test_packet_trace_ring_wrap_around_and_csv() {
        let mut ring = PacketTraceRing::with_capacity(4);
        assert!(ring.is_empty());
        let ptr_before = ring.entries.as_ptr();
        let cap_before = ring.entries.capacity();

        let modes = [
            CodecMode::StudioLosslessLpc,
            CodecMode::RawPcm16,
            CodecMode::CompressedLowDelay,
            CodecMode::OpusRld,
            CodecMode::SilenceHeartbeat,
            CodecMode::StudioLosslessLpc,
        ];
        for (i, &mode) in modes.iter().enumerate() {
            ring.push(PacketTraceEntry {
                seq: 100 + i as u16,
                send_ms: (i as f64) * 10.0,
                arrival_ms: (i as f64) * 10.0 + 3.25,
                lost: i == 4,
                subframes: if mode == CodecMode::SilenceHeartbeat { 0 } else { 4 },
                codec_mode: mode,
            });
        }

        // Fixed buffer pointer & capacity prove zero reallocations on push.
        assert_eq!(ring.entries.as_ptr(), ptr_before);
        assert_eq!(ring.entries.capacity(), cap_before);
        assert_eq!(ring.len(), 4);
        assert_eq!(ring.capacity(), 4);

        let seqs: Vec<u16> = ring.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![102, 103, 104, 105]);

        let csv = ring.export_csv();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "seq,send_ms,arrival_ms,lost,subframes,codec_mode");
        assert_eq!(lines[1], "102,20.000,23.250,0,4,opus_160k");
        assert_eq!(lines[2], "103,30.000,33.250,0,4,opus_160k");
        assert_eq!(lines[3], "104,40.000,43.250,1,0,silence_heartbeat");
        assert_eq!(lines[4], "105,50.000,53.250,0,4,lossless_16");
    }

    #[test]
    fn test_live_packet_trace_tracker_reordering_and_size_switch() {
        let mut ring = PacketTraceRing::with_capacity(32);
        let mut tracker = LivePacketTraceTracker::default();

        // In-order 4-sf packet 100, then reordered 108 (missing 104), then delayed 104, then 112.
        tracker.record_packet(Some(&mut ring), 100, 4, CodecMode::OpusRld, 1.0);
        tracker.record_packet(Some(&mut ring), 108, 4, CodecMode::OpusRld, 2.0);
        tracker.record_packet(Some(&mut ring), 104, 4, CodecMode::OpusRld, 3.0);
        tracker.record_packet(Some(&mut ring), 112, 4, CodecMode::OpusRld, 4.0);

        let entries: Vec<PacketTraceEntry> = ring.iter().copied().collect();
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.seq, e.lost, e.subframes))
                .collect::<Vec<_>>(),
            vec![
                (100, false, 4),
                (104, true, 4),
                (108, false, 4),
                (104, false, 4),
                (112, false, 4),
            ],
            "out-of-order packet 104 must not false-mark 108 as lost when 112 arrives"
        );

        // Packet-size switch (4 sf -> 2 sf) across a gap: 112 (4 sf) covers 112..=115,
        // so 118 (2 sf) starts gap synthesis at 116 (NOT 114).
        let mut ring2 = PacketTraceRing::with_capacity(16);
        let mut tracker2 = LivePacketTraceTracker::default();
        tracker2.record_packet(Some(&mut ring2), 112, 4, CodecMode::OpusRld, 10.0);
        tracker2.record_packet(Some(&mut ring2), 118, 2, CodecMode::OpusRld, 12.0);
        let entries2: Vec<PacketTraceEntry> = ring2.iter().copied().collect();
        assert_eq!(
            entries2
                .iter()
                .map(|e| (e.seq, e.lost, e.subframes))
                .collect::<Vec<_>>(),
            vec![(112, false, 4), (116, true, 2), (118, false, 2)],
        );
    }

    #[test]
    fn test_decay_adaptive_cushion_clean_wifi_uses_faster_step() {
        let floor = 6.0f32;
        let clean = decay_adaptive_cushion_for_link(16.0, floor, 0, false);
        let low_fec = decay_adaptive_cushion_for_link(16.0, floor, 5, false);
        assert!((clean - 13.0).abs() < 1e-4, "expected 30% clean step to 13.0, got {clean}");
        assert!((low_fec - 13.8).abs() < 1e-4, "expected 22% low-FEC step to 13.8, got {low_fec}");
    }

    #[test]
    fn test_aaudio_normal_mixer_double_buffers_dolby_and_bt() {
        // On PERFORMANCE_MODE_NONE (Dolby Atmos / system EQ) the normal mixer
        // needs two bursts of DMA headroom; one burst underruns. The granted
        // capacity still caps the result.
        assert_eq!(
            aaudio_buffer_frames_for_profile(1280, 3840, true),
            Some(2560)
        );
        // A 20 ms A2DP burst of 882 frames fits exactly twice in its 1764-frame
        // granted capacity; the old `burst * 3` policy would have asked for
        // 2646 frames and been clamped away.
        assert_eq!(
            aaudio_buffer_frames_for_profile(882, 1764, true),
            Some(1764)
        );
        // The raw low-latency path is unchanged: large bursts use one burst.
        assert_eq!(
            aaudio_buffer_frames_for_profile(1280, 3840, false),
            Some(1280)
        );
        assert_eq!(
            aaudio_buffer_frames_for_profile(882, 1764, false),
            Some(882)
        );
        // Non-MMAP Bluetooth (Dolby OFF, `bt_active = true`, `mmap = Some(false)`)
        // must double-buffer at `2 * burst` (`1764/2048` for 44.1 kHz A2DP),
        // matching AudioFlinger's scheduling headroom.
        assert!(aaudio_should_double_buffer(false, true, Some(false), false));
        assert_eq!(
            aaudio_buffer_frames_for_profile(
                882,
                2048,
                aaudio_should_double_buffer(false, true, Some(false), false)
            ),
            Some(1764)
        );
        // Pre-API-36 Bluetooth (`mmap = None`) when downgraded off Exclusive also
        // double-buffers; confirmed MMAP Bluetooth and non-BT wired/speaker routes
        // stay untouched (`96`-frame MMAP remains `2 * 96 = 192`).
        assert!(aaudio_should_double_buffer(false, true, None, false));
        assert!(!aaudio_should_double_buffer(false, true, Some(true), true));
        assert!(!aaudio_should_double_buffer(false, false, Some(false), false));
        assert_eq!(
            aaudio_buffer_frames_for_profile(
                96,
                2048,
                aaudio_should_double_buffer(false, false, Some(true), true)
            ),
            Some(192)
        );
        // The legacy wrapper must delegate with `normal_mixer = false`.
        assert_eq!(aaudio_buffer_frames_for_burst(1280, 3840), Some(1280));
    }

    #[test]
    fn test_aaudio_capacity_covers_normal_mixer_burst() {
        // The Dolby path opens PERFORMANCE_MODE_NONE, where the normal mixer
        // can use a 1920-frame (40 ms) burst. The old 960-frame ring was
        // smaller than that burst, causing periodic underruns.
        assert_eq!(aaudio_capacity_frames(true), 1920);
        // The raw low-latency path uses 2048 frames so BT / 96 kHz DACs keep
        // LatencyTuner XRun growth headroom.
        assert_eq!(aaudio_capacity_frames(false), 2048);
    }

    #[test]
    fn test_compressed_payload_auto_detects_opus_and_vbr() {
        use audioshare_protocol::lpc_lossless::{encode_vbr_subframe, MAX_LOSSLESS_SUBFRAME_BYTES};
        use audioshare_protocol::opus_codec::OpusStreamEncoder;

        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
            let t = i as f32 / SAMPLE_RATE as f32;
            pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        let mut opus_encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut opus_payload = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let opus_len = opus_encoder
            .encode_subframe(&pcm, 128, &mut opus_payload)
            .expect("encode Opus");
        assert_eq!(opus_payload[0], TAG_OPUS_RLD);

        let mut decoder = None;
        let sequencer = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_compressed_payload(
            &opus_payload[..opus_len],
            10,
            &mut decoder,
            &sequencer,
            10,
            &mut out
        ));
        assert!(decoder.is_some(), "Opus tag must create the decoder");

        let mut vbr_payload = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let vbr_len = encode_vbr_subframe(&pcm, 160, &mut vbr_payload);
        assert_eq!(vbr_payload[0], TAG_VBR_BFP);
        let mut vbr_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_compressed_payload(
            &vbr_payload[..vbr_len],
            11,
            &mut decoder,
            &sequencer,
            11,
            &mut vbr_out
        ));
        assert!(
            decoder.is_none(),
            "VBR payload must reset stale Opus decoder state"
        );

        // Switching back to Opus must lazily recreate the decoder.
        let mut opus_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_compressed_payload(
            &opus_payload[..opus_len],
            12,
            &mut decoder,
            &sequencer,
            12,
            &mut opus_out
        ));
        assert!(decoder.is_some());
    }

    #[test]
    fn test_opus_gap_is_healed_with_phase_aligned_plc() {
        use audioshare_protocol::lpc_lossless::MAX_LOSSLESS_SUBFRAME_BYTES;
        use audioshare_protocol::opus_codec::OpusStreamEncoder;

        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
            let t = i as f32 / SAMPLE_RATE as f32;
            pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut payload = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let mut decoder = None;
        let mut sequencer = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let len = encoder.encode_subframe(&pcm, 128, &mut payload).unwrap();
        assert!(decode_compressed_payload(
            &payload[..len],
            100,
            &mut decoder,
            &sequencer,
            100,
            &mut out
        ));

        // Packet 103 arrives without 101/102. The decoder's CELT PLC must
        // populate both holes so the playhead never falls back to WSOLA or
        // to the zero-lookahead ADPCM backup.
        let len = encoder.encode_subframe(&pcm, 128, &mut payload).unwrap();
        assert!(decode_compressed_payload(
            &payload[..len],
            103,
            &mut decoder,
            &sequencer,
            100,
            &mut out
        ));
        assert!(!sequencer.is_slot_missing(101));
        assert!(!sequencer.is_slot_missing(102));

        let mut healed = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(sequencer.pop_next(101, &mut healed), STATUS_HEALED_BY_FEC);
        assert!(healed.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn test_opus_raw_buffer_recovers_reordered_wifi_frames() {
        use audioshare_protocol::lpc_lossless::MAX_LOSSLESS_SUBFRAME_BYTES;
        use audioshare_protocol::opus_codec::OpusStreamEncoder;
        use audioshare_protocol::SUBFRAME_FRAMES;

        let mut enc = OpusStreamEncoder::new(128).expect("opus encoder");
        let mut pcm_a = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut pcm_b = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let ta = (i as f32) * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32;
            let tb = (i as f32) * 660.0 * std::f32::consts::TAU / SAMPLE_RATE as f32;
            pcm_a[i * 2] = (ta.sin() * 8000.0) as i16;
            pcm_b[i * 2] = (tb.sin() * 8000.0) as i16;
        }
        let mut raw_a = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let mut raw_b = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len_a = enc.encode_subframe(&pcm_a, 128, &mut raw_a).unwrap();
        let len_b = enc.encode_subframe(&pcm_b, 128, &mut raw_b).unwrap();

        // BEFORE: decode at arrival. Frame N+1 (11) arrives before N (10);
        // the stateful CELT decoder rejects the late real frame 10 forever.
        let mut arrival_decoder = OpusStreamDecoder::new().unwrap();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(arrival_decoder.decode_subframe_at_seq(11, &raw_b[..len_b], &mut out));
        assert!(!arrival_decoder.decode_subframe_at_seq(10, &raw_a[..len_a], &mut out));

        // AFTER: buffer raw bytes and decode in strict playhead order.
        let mut buffered = vec![(11u16, raw_b[..len_b].to_vec()), (10u16, raw_a[..len_a].to_vec())];
        buffered.sort_by_key(|&(seq, _)| seq);
        let mut pop_decoder = OpusStreamDecoder::new().unwrap();
        for (seq, data) in buffered {
            assert!(
                pop_decoder.decode_subframe_at_seq(seq, &data, &mut out),
                "buffered frame {seq} must decode in stream order"
            );
        }
        assert!(out.iter().all(|s| s.is_finite()));
    }

    /// Two consecutive 10 ms Opus packets (8 x 2.5 ms = 20 ms of audio) are
    /// dropped, and the next packet carries them as exact [P-1]/[P-2] RED
    /// blobs. Unpacking + inserting them into the decode-at-pop ring must fill
    /// every hole so playback needs zero PLC frames.
    ///
    /// Limitation: this exercises the deterministic unpack + insert +
    /// in-order pop-decode logic, not the full UDP `ClientEngine` loop (there
    /// is no host-side RED injection hook and this lane does not own builds).
    /// The production insertion checks are mirrored exactly.
    #[test]
    fn test_opus_red_heals_two_consecutive_dropped_ten_ms_packets() {
        use audioshare_protocol::opus_codec::{
            pack_opus_red_blob, unpack_opus_red_blob, OpusStreamEncoder, MAX_OPUS_RED_BYTES,
        };

        #[derive(Clone)]
        struct Slot {
            seq: Option<u16>,
            len: u16,
            data: [u8; MAX_OPUS_SUBFRAME_BYTES],
            from_red: bool,
        }

        const SF_PER_PKT: usize = 4; // 10 ms at 2.5 ms/subframe
        let mut enc = OpusStreamEncoder::new(128).expect("opus encoder");
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
            let t = i as f32 / SAMPLE_RATE as f32;
            pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        // Warm up unconstrained VBR bit reservoir so 4 subframes fit inside one 255 B RED blob.
        let mut warmup_buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        for _ in 0..8 {
            let _ = enc.encode_subframe(&pcm, 128, &mut warmup_buf);
        }

        let mut payloads = [[0u8; MAX_OPUS_SUBFRAME_BYTES]; SF_PER_PKT * 2];
        let mut lens = [0usize; SF_PER_PKT * 2];
        for (buf, len) in payloads.iter_mut().zip(lens.iter_mut()) {
            *len = enc.encode_subframe(&pcm, 128, buf).unwrap();
            assert_eq!(buf[0], TAG_OPUS_RLD);
        }

        // P-2 = 96..=99 -> fec_n2, P-1 = 100..=103 -> fec_n1.
        let p1: Vec<&[u8]> = (4usize..8).map(|i| &payloads[i][..lens[i]]).collect();
        let p2: Vec<&[u8]> = (0usize..4).map(|i| &payloads[i][..lens[i]]).collect();
        let mut blob_n1 = [0u8; MAX_OPUS_RED_BYTES];
        let mut blob_n2 = [0u8; MAX_OPUS_RED_BYTES];
        let n1_len = pack_opus_red_blob(100, &p1, &mut blob_n1).expect("pack P-1 RED");
        let n2_len = pack_opus_red_blob(96, &p2, &mut blob_n2).expect("pack P-2 RED");
        assert_eq!(blob_n1[0], TAG_OPUS_RED);
        assert_eq!(blob_n2[0], TAG_OPUS_RED);

        // Client RX: same checks as the live OpusRld unpack path.
        let next_play_seq = 96u16;
        let sequencer = ZeroJitterSequencer::new();
        let mut ring = vec![
            Slot {
                seq: None,
                len: 0,
                data: [0u8; MAX_OPUS_SUBFRAME_BYTES],
                from_red: false,
            };
            RING_SLOTS
        ];
        let mut inserted = 0usize;
        for blob in [&blob_n1[..n1_len], &blob_n2[..n2_len]] {
            if blob.first() == Some(&TAG_OPUS_RED) {
                let _ = unpack_opus_red_blob(blob, |red_seq, red_payload| {
                    let delta = red_seq.wrapping_sub(next_play_seq) as i16;
                    if delta >= 0
                        && delta < RING_SLOTS as i16
                        && !sequencer.has_primary(red_seq)
                        && red_payload.len() <= MAX_OPUS_SUBFRAME_BYTES
                    {
                        let slot = &mut ring[(red_seq as usize) & (RING_SLOTS - 1)];
                        if slot.seq != Some(red_seq) {
                            slot.data[..red_payload.len()].copy_from_slice(red_payload);
                            slot.len = red_payload.len() as u16;
                            slot.seq = Some(red_seq);
                            slot.from_red = true;
                            inserted += 1;
                        }
                    }
                });
            }
        }
        assert_eq!(inserted, SF_PER_PKT * 2, "both dropped packets must heal");

        // Playhead pops 96..103 in order: every slot is present and marked RED,
        // and the stateful CELT decoder accepts all eight, so no PLC is
        // synthesized for the 20 ms blackout.
        let mut decoder = OpusStreamDecoder::new().unwrap();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut plc_frames = 0usize;
        for seq in 96u16..(96 + (SF_PER_PKT * 2) as u16) {
            let slot = &ring[(seq as usize) & (RING_SLOTS - 1)];
            assert_eq!(slot.seq, Some(seq));
            assert!(slot.from_red, "seq {seq} must be marked RED-recovered");
            if !decoder.decode_subframe_at_seq(seq, &slot.data[..slot.len as usize], &mut out) {
                plc_frames += 1;
            }
        }
        assert_eq!(plc_frames, 0, "RED recovery must avoid all PLC frames");
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn test_primary_is_opus_detects_header_and_payload_tag() {
        let tagged = [0u8, 2, TAG_OPUS_RLD, 0xAA];
        let vbr = [0u8, 2, TAG_VBR_BFP, 0xAA];

        assert!(primary_is_opus(CodecMode::OpusRld, &[]));
        assert!(primary_is_opus(CodecMode::CompressedLowDelay, &tagged));
        assert!(!primary_is_opus(CodecMode::CompressedLowDelay, &vbr));
        assert!(!primary_is_opus(CodecMode::CompressedLowDelay, &[]));
    }

    #[test]
    fn test_stream_resync_thresholds_detect_host_restart() {
        assert!(!needs_stream_resync(0));
        assert!(!needs_stream_resync(180));
        assert!(needs_stream_resync(181));
        assert!(!needs_stream_resync(-32));
        assert!(needs_stream_resync(-33));

        // Host restarted while the playhead was at 150: the new stream starts
        // at sequence 0 and must be accepted immediately, not after 375 ms.
        let next_play = 150u16;
        let new_host_base = 0u16;
        let delta = new_host_base.wrapping_sub(next_play) as i16;
        assert!(needs_stream_resync(delta));

        // A packet still inside the 80 ms window is a late duplicate, not a
        // new stream.
        let late = 140u16;
        let delta = late.wrapping_sub(next_play) as i16;
        assert!(!needs_stream_resync(delta));
    }

    #[test]
    fn test_scan_shield_expands_only_for_bt_or_10ms_mode() {
        let now = Instant::now();
        let mut until = None;
        let mut shield = 0.0f32;

        // Low-latency non-BT 2-sf stream ignores short < 120 ms stalls (caps at 28 sf / 70 ms),
        // then arms scan shield at >= 48 ticks (120 ms) to absorb scan blackouts without resyncing.
        assert!(!update_scan_shield(false, 2, 40, now, &mut until, &mut shield));
        assert_eq!(effective_wifi_ceiling(false, 2, now, &mut until, &mut shield), 28.0);
        assert!(update_scan_shield(false, 2, 48, now, &mut until, &mut shield));
        assert_eq!(effective_wifi_ceiling(false, 2, now, &mut until, &mut shield), 60.0);
        until = None;
        shield = 0.0;

        // Bluetooth stream with a 225 ms (90 sf) scan freeze arms the shield.
        assert!(update_scan_shield(true, 2, 90, now, &mut until, &mut shield));
        let cap = effective_wifi_ceiling(true, 2, now, &mut until, &mut shield);
        assert_eq!(cap, 102.0);

        // After 25 s hold expires during active audio, the hold timer clears
        // without dropping the ceiling off a cliff, then ramps smoothly back to
        // the 48 sf BT baseline ceiling.
        let later = now + SCAN_SHIELD_HOLD + Duration::from_secs(1);
        assert_eq!(effective_wifi_ceiling(true, 2, later, &mut until, &mut shield), 102.0);
        assert!(until.is_none());
        for _ in 0..300 {
            decay_expired_scan_shield(true, 2, later, &mut until, &mut shield, SCAN_SHIELD_DECAY_STEP_SUBFRAMES);
        }
        assert_eq!(effective_wifi_ceiling(true, 2, later, &mut until, &mut shield), 48.0);
        assert_eq!(shield, 0.0);
    }

    #[test]
    fn test_scan_shield_non_bt_4sf_requires_48_ticks() {
        let now = Instant::now();
        let mut until = None;
        let mut shield = 0.0f32;

        // Non-BT 4-sf Wi-Fi must NOT fast-arm at 20..47 empty ticks (50..117.5 ms).
        assert!(!update_scan_shield(false, 4, 20, now, &mut until, &mut shield));
        assert!(!update_scan_shield(false, 4, 47, now, &mut until, &mut shield));
        assert!(until.is_none());
        assert_eq!(shield, 0.0);

        // Non-BT 4-sf Wi-Fi arms at >= 48 empty ticks (120 ms).
        assert!(update_scan_shield(false, 4, 48, now, &mut until, &mut shield));
        assert_eq!(shield, 60.0);

        // BT coex still fast-arms at 20 empty ticks (50 ms).
        let mut bt_until = None;
        let mut bt_shield = 0.0f32;
        assert!(update_scan_shield(true, 4, 20, now, &mut bt_until, &mut bt_shield));
        assert_eq!(bt_shield, 32.0);
    }

    #[test]
    fn test_non_bt_scan_shield_disarms_after_6_clean_windows() {
        let now = Instant::now();
        let mut until = Some(now + SCAN_SHIELD_HOLD);
        let mut shield = 80.0f32;

        // Non-BT shield stays armed through 5 consecutive clean windows.
        for clean in 1..SCAN_SHIELD_CLEAN_DISARM_WINDOWS {
            assert!(!disarm_non_bt_scan_shield_on_clean_windows(
                false,
                clean,
                &mut until,
                &mut shield
            ));
            assert!(until.is_some());
            assert_eq!(shield, 80.0);
        }

        // At 6 consecutive 0‰ clean windows, non-BT shield disarms cleanly.
        assert!(disarm_non_bt_scan_shield_on_clean_windows(
            false,
            SCAN_SHIELD_CLEAN_DISARM_WINDOWS,
            &mut until,
            &mut shield
        ));
        assert!(until.is_none());
        assert_eq!(shield, 0.0);

        // BT coex remains shielded even after 12 consecutive clean windows.
        let mut bt_until = Some(now + SCAN_SHIELD_HOLD);
        let mut bt_shield = 102.0f32;
        assert!(!disarm_non_bt_scan_shield_on_clean_windows(
            true,
            12,
            &mut bt_until,
            &mut bt_shield
        ));
        assert!(bt_until.is_some());
        assert_eq!(bt_shield, 102.0);
    }

    #[test]
    fn test_gaming_usb_hal_margin_tightens_only_for_gaming_small_hal() {
        // Gaming + USB + hal <= 5 ms (2.0 sf): tightened to 2.0 sf so base_target = 4.0 sf (10 ms).
        let gaming_margin = hal_burst_margin_for_mode(2.0, true, true);
        assert_eq!(gaming_margin, 2.0);
        let gaming_target = gaming_base_target_subframes(1, 0.0).max(2.0 + gaming_margin);
        assert_eq!(gaming_target, 4.0);

        // Balanced/Audiophile on USB stays untouched at 3.0 sf.
        assert_eq!(hal_burst_margin_for_mode(2.0, true, false), 3.0);
        // Gaming on Wi-Fi stays untouched at 4.0 sf.
        assert_eq!(hal_burst_margin_for_mode(2.0, false, true), 4.0);
        // Large HAL bursts (>= 15 ms / 6.0 sf) stay untouched at 7.0 sf even in Gaming USB.
        assert_eq!(hal_burst_margin_for_mode(8.0, true, true), 7.0);
    }

    #[test]
    fn test_expired_scan_shield_decays_smoothly_without_trim_and_clears_on_dtx() {
        let now = Instant::now();
        let mut until = None;
        let mut shield = 0.0f32;

        // Arm a 79 sf (197.5 ms) scan shield on a 2-sf non-BT Wi-Fi stream.
        assert!(update_scan_shield(false, 2, 67, now, &mut until, &mut shield));
        assert_eq!(shield, 79.0);
        let mut adaptive = shield;

        // Simulate active playback queued at ~79 sf when the 25 s hold expires.
        let expired = now + SCAN_SHIELD_HOLD + Duration::from_millis(10);
        let mut latest_rx_seq: u16 = 500;
        let mut net_sf: f32 = 50.0;
        let mut fifo_sf: f32 = 29.0; // combined = 79.0 sf

        // Stepping through 500 ms feedback windows: ceiling decays at 0.20 sf/window
        // while the resampler's +1100 ppm excess drain removes 0.22 sf/window.
        // Backlog trim must NEVER fire mid-song.
        let mut trim_count = 0usize;
        for step in 0..260u64 {
            let t = expired + Duration::from_millis(step * 500);
            decay_expired_scan_shield(
                false,
                2,
                t,
                &mut until,
                &mut shield,
                SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
            );
            let ceil = effective_wifi_ceiling(false, 2, t, &mut until, &mut shield);
            adaptive = adaptive.min(ceil);
            // Resampler drains buffered excess smoothly when combined > adaptive.
            if net_sf + fifo_sf > adaptive {
                let drain = 0.22f32.min((net_sf + fifo_sf) - adaptive);
                if net_sf >= drain {
                    net_sf -= drain;
                } else {
                    fifo_sf -= drain - net_sf;
                    net_sf = 0.0;
                }
            }
            latest_rx_seq = latest_rx_seq.wrapping_add(200);
            let mut next_play_seq = latest_rx_seq
                .wrapping_add(1)
                .wrapping_sub(net_sf.round() as u16);
            if trim_post_stall_backlog_with_hal(
                latest_rx_seq,
                &mut next_play_seq,
                &mut net_sf,
                fifo_sf,
                adaptive,
                2,
                2.0,
            ) {
                trim_count += 1;
            }
        }
        assert_eq!(trim_count, 0, "expired scan_shield decay must never trigger hard-skip trims");
        assert_eq!(shield, 0.0, "scan_shield must finish decaying to 0.0");
        assert_eq!(adaptive, 28.0, "adaptive ceiling must settle at 28 sf baseline");

        // Re-arm shield and verify DTX/silence clears it immediately to baseline.
        assert!(update_scan_shield(false, 2, 67, expired, &mut until, &mut shield));
        assert_eq!(shield, 79.0);
        // DTX silence reset path:
        until = None;
        shield = 0.0;
        assert_eq!(effective_wifi_ceiling(false, 2, expired, &mut until, &mut shield), 28.0);
    }

    /// A length prefix split by a timeout (or EINTR) must resume at the byte
    /// already consumed, not restart at offset 0 and corrupt the frame length.
    #[test]
    fn test_adb_bridge_handles_split_length_prefix_across_timeout() {
        enum Step {
            Data(&'static [u8]),
            Err(std::io::ErrorKind),
        }
        struct ScriptedReader {
            steps: std::vec::IntoIter<Step>,
        }
        impl Read for ScriptedReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.steps.next() {
                    Some(Step::Data(data)) => {
                        let n = data.len().min(buf.len());
                        buf[..n].copy_from_slice(&data[..n]);
                        Ok(n)
                    }
                    Some(Step::Err(kind)) => Err(std::io::Error::new(kind, "simulated")),
                    None => Ok(0),
                }
            }
        }

        let mut reader = ScriptedReader {
            steps: vec![
                Step::Data(&[0x00]),
                Step::Err(std::io::ErrorKind::TimedOut),
                Step::Err(std::io::ErrorKind::Interrupted),
                Step::Data(&[0x05]),
                Step::Err(std::io::ErrorKind::WouldBlock),
                Step::Data(&[0x01, 0x02]),
                Step::Data(&[0x03, 0x04, 0x05]),
            ]
            .into_iter(),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut len_buf = [0u8; 2];
        read_exact_interruptible(&mut reader, &mut len_buf, deadline).unwrap();
        assert_eq!(u16::from_be_bytes(len_buf), 5);

        let mut body = [0u8; 5];
        read_exact_interruptible(&mut reader, &mut body, deadline).unwrap();
        assert_eq!(body, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn test_resync_ahead_never_exceeds_ring_slots() {
        let hard_cap = (RING_SLOTS as i16) - 4;
        let base_jump = STREAM_RESYNC_AHEAD_SUBFRAMES.min(hard_cap);
        assert_eq!(resync_ahead_subframes(0), base_jump);
        assert_eq!(resync_ahead_subframes(16), base_jump);
        // The 180-subframe base now dominates until fifo + 16 exceeds it.
        assert_eq!(resync_ahead_subframes(80), base_jump);
        assert_eq!(resync_ahead_subframes(200), 216_i16.min(hard_cap));
        assert_eq!(resync_ahead_subframes(i16::MAX), hard_cap);
        for fifo in 0i16..=i16::MAX {
            assert!(
                resync_ahead_subframes(fifo) <= hard_cap,
                "fifo={fifo} produced an aliasing resync jump"
            );
        }
    }

    #[test]
    fn test_raw_pcm16_accepts_tagged_and_untagged_frames() {
        let mut raw = [0u8; SUBFRAME_STEREO_SAMPLES * 2];
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            let s = ((i as i16) - 120) * 200;
            raw[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
        }

        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_raw_pcm16_payload(&raw, &mut decoded));
        for (i, &sample) in decoded.iter().enumerate() {
            let expected = (((i as i16) - 120) * 200) as f32 / 32768.0;
            assert!((sample - expected).abs() < 1e-7);
        }

        // The lossless encoder's raw fallback carries a 0x00 tag byte.
        let mut tagged = [0u8; 481];
        tagged[1..].copy_from_slice(&raw);
        decoded.fill(0.0);
        assert!(decode_raw_pcm16_payload(&tagged, &mut decoded));
        for (i, &sample) in decoded.iter().enumerate() {
            let expected = (((i as i16) - 120) * 200) as f32 / 32768.0;
            assert!((sample - expected).abs() < 1e-7);
        }

        // Truncated payloads are rejected rather than producing partial audio.
        assert!(!decode_raw_pcm16_payload(
            &raw[..raw.len() - 2],
            &mut decoded
        ));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_i16_output_fills_buffers_larger_than_one_chunk() {
        let ring = BurstDecouplerRing::new();
        let mut input = [0.0f32; 5000];
        for (i, s) in input.iter_mut().enumerate() {
            *s = ((i % 100) as f32 - 50.0) / 100.0;
        }
        assert_eq!(ring.push_samples(&input), input.len());

        let mut out = [i16::MIN; 5000];
        let mut rng = 1u32;
        ClientEngine::fill_i16_output(&ring, &mut out, &mut rng);

        for (i, &sample) in input.iter().enumerate() {
            let expected = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            assert_eq!(out[i], expected, "unfilled sample at {}", i);
        }
    }

    #[test]
    fn test_loss_window_keeps_partial_accounting_until_close() {
        let mut window = LossWindow::default();

        // A command flush must not sample a 1 ms window and report 100% loss.
        window.record_primary();
        window.record_fec();
        assert_eq!(window.last_permille(), 0);
        window.record_primary();

        // The periodic timer closes the window: 1 heal of 3 subframes.
        assert_eq!(window.close(), 333);
        assert_eq!(window.last_permille(), 333);

        // A later command packet reuses the closed rate without resetting
        // the counters of the next window.
        window.record_primary();
        assert_eq!(window.last_permille(), 333);

        // A fully healthy window closes at 0%.
        assert_eq!(window.close(), 0);
        assert_eq!(window.last_permille(), 0);

        // HAL reopen reset must wipe both in-progress and last closed counters.
        window.record_fec();
        assert_eq!(window.close(), 1000);
        window.record_fec();
        window.reset();
        assert_eq!(window.last_permille(), 0);
        assert_eq!(window.close(), 0);
    }

    #[test]
    fn test_heal_packet_fec_maps_paired_and_legacy_layouts() {
        use audioshare_protocol::lpc_lossless::encode_fec_subframe;

        // Four subframes for sequences 96..=99 with distinguishable levels.
        let levels = [1000i16, 2000, 3000, 4000];
        let mut encoded = [[0u8; ADPCM_FEC_BYTES]; 4];
        for (i, level) in levels.iter().enumerate() {
            let pcm = [*level; SUBFRAME_STEREO_SAMPLES];
            encode_fec_subframe(&pcm, &mut encoded[i]);
        }

        // Paired 10 ms layout for base_seq 100, interleaved for backward
        // compatibility: fec_n1 = [N-1(99), N-3(97)],
        // fec_n2 = [N-2(98), N-4(96)].
        let mut n1 = [0u8; ADPCM_FEC_BYTES * 2];
        n1[..ADPCM_FEC_BYTES].copy_from_slice(&encoded[3]);
        n1[ADPCM_FEC_BYTES..].copy_from_slice(&encoded[1]);
        let mut n2 = [0u8; ADPCM_FEC_BYTES * 2];
        n2[..ADPCM_FEC_BYTES].copy_from_slice(&encoded[2]);
        n2[ADPCM_FEC_BYTES..].copy_from_slice(&encoded[0]);

        // Legacy clients read the first frame of each field and must still see
        // N-1/N-2, never N-3 in N-2's slot.
        assert_eq!(&n1[..ADPCM_FEC_BYTES], &encoded[3]);
        assert_eq!(&n2[..ADPCM_FEC_BYTES], &encoded[2]);

        let mut sequencer = ZeroJitterSequencer::new();
        heal_packet_fec(100, 96, &n1, &n2, &sequencer);

        for (i, level) in levels.iter().enumerate() {
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let status = sequencer.pop_next(96 + i as u16, &mut out);
            assert_eq!(status, STATUS_HEALED_BY_FEC, "slot {} not healed", 96 + i);
            let expected = *level as f32 / 32768.0;
            // Sample past the sequencer's 32-frame start fade-in so this test
            // checks the healed FEC level, not the intentional fade ramp.
            let steady = out[SUBFRAME_STEREO_SAMPLES - 2];
            assert!(
                (steady - expected).abs() < 0.02,
                "slot {} expected ~{}, got {}",
                96 + i,
                expected,
                steady
            );
        }

        // Legacy one-frame-per-field layout: fec_n1 = N-1, fec_n2 = N-2.
        let legacy = ZeroJitterSequencer::new();
        heal_packet_fec(100, 98, &encoded[3], &encoded[2], &legacy);
        assert!(legacy.is_slot_missing(96));
        assert!(legacy.is_slot_missing(97));
        assert!(!legacy.is_slot_missing(98));
        assert!(!legacy.is_slot_missing(99));

        // A trailing partial frame is ignored instead of being decoded as a
        // corrupt 124-byte backup.
        let malformed = ZeroJitterSequencer::new();
        let mut partial = [0u8; ADPCM_FEC_BYTES + 17];
        partial[..ADPCM_FEC_BYTES].copy_from_slice(&encoded[3]);
        heal_packet_fec(100, 99, &partial, &[], &malformed);
        assert!(!malformed.is_slot_missing(99));
        assert!(malformed.is_slot_missing(98));
    }

    #[test]
    fn test_effective_unaligned_delay_ms_accounts_for_excess_jitter_and_output_buffer() {
        // Minimum 4 subframes (10 ms) baseline: excess is 0 ms.
        assert_eq!(effective_unaligned_delay_ms(4, 10), 10);
        // Sub-4 clamped to 0 excess.
        assert_eq!(effective_unaligned_delay_ms(2, 10), 10);
        // 6 subframes (15 ms): excess is (6 - 4) * 2.5 ms = 5 ms.
        assert_eq!(effective_unaligned_delay_ms(6, 10), 15);
        // 14 subframes (35 ms): excess is (14 - 4) * 2.5 ms = 25 ms.
        assert_eq!(effective_unaligned_delay_ms(14, 10), 35);
        // 64 subframes (160 ms): excess is (64 - 4) * 2.5 ms = 150 ms.
        assert_eq!(effective_unaligned_delay_ms(64, 20), 170);

        // Desktop output delay fallback when hardware timestamping is 0 ms.
        assert_eq!(fallback_output_delay_ms(0), 5);
        assert_eq!(fallback_output_delay_ms(15), 15);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_pull_stereo_to_channels_mono_stereo_surround_formats() {
        let ring = BurstDecouplerRing::new();
        let input: [f32; 4] = [0.2, 0.4, -0.6, 0.8]; // 2 stereo frames
        assert_eq!(ring.push_samples(&input), 4);

        let mut scratch = [0.0f32; 2048];
        let mut rng = 1u32;

        // 1. Mono downmix (ch = 1): (L + R) * 0.5
        let mut mono = [0.0f32; 2];
        ClientEngine::pull_stereo_to_channels(
            &ring,
            1,
            2,
            &mut scratch,
            &mut rng,
            |idx, s| mono[idx] = s,
        );
        assert!((mono[0] - 0.3).abs() < 1e-6, "mono[0] expected 0.3, got {}", mono[0]);
        assert!((mono[1] - 0.1).abs() < 1e-6, "mono[1] expected 0.1, got {}", mono[1]);

        // Push another 2 frames for stereo test
        ring.push_samples(&input);
        let mut stereo = [0.0f32; 4];
        ClientEngine::pull_stereo_to_channels(
            &ring,
            2,
            2,
            &mut scratch,
            &mut rng,
            |idx, s| stereo[idx] = s,
        );
        assert_eq!(stereo[0], 0.2);
        assert_eq!(stereo[1], 0.4);
        assert_eq!(stereo[2], -0.6);
        assert_eq!(stereo[3], 0.8);

        // Push for 5.1 surround test (ch = 6): L, R populated, 4 extra channels zeroed
        ring.push_samples(&input);
        let mut surround51 = [99.0f32; 12];
        ClientEngine::pull_stereo_to_channels(
            &ring,
            6,
            2,
            &mut scratch,
            &mut rng,
            |idx, s| surround51[idx] = s,
        );
        assert_eq!(surround51[0], 0.2);
        assert_eq!(surround51[1], 0.4);
        assert_eq!(surround51[2], 0.0);
        assert_eq!(surround51[3], 0.0);
        assert_eq!(surround51[4], 0.0);
        assert_eq!(surround51[5], 0.0);
        assert_eq!(surround51[6], -0.6);
        assert_eq!(surround51[7], 0.8);
        assert_eq!(surround51[8], 0.0);

        // Push for 7.1 surround test (ch = 8): L, R populated, 6 extra channels zeroed
        ring.push_samples(&input);
        let mut surround71 = [99.0f32; 16];
        ClientEngine::pull_stereo_to_channels(
            &ring,
            8,
            2,
            &mut scratch,
            &mut rng,
            |idx, s| surround71[idx] = s,
        );
        assert_eq!(surround71[0], 0.2);
        assert_eq!(surround71[1], 0.4);
        for &ch in &surround71[2..8] {
            assert_eq!(ch, 0.0);
        }

        // I32 conversion test
        ring.push_samples(&input);
        let mut i32_out = [0i32; 4];
        ClientEngine::pull_stereo_to_channels(
            &ring,
            2,
            2,
            &mut scratch,
            &mut rng,
            |idx, s| i32_out[idx] = (f64::from(s.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32,
        );
        let expected_i32_0 = (f64::from(input[0]) * 2_147_483_647.0).round() as i32;
        assert_eq!(i32_out[0], expected_i32_0);
    }

    #[test]
    fn test_standby_after_80_empty_ticks_resets_stream_and_recovers_without_loss() {
        // Scenario: Stream starts at seq 100.
        let mut stream_initialized = true;
        let mut prebuffer_ready = true;
        let mut next_play_seq = 100u16;
        let mut latest_rx_seq = 100u16;
        let mut consecutive_empty_ticks = 0u16;

        // 240 empty ticks occur (600 ms packet stall)
        for _ in 0..240 {
            next_play_seq = next_play_seq.wrapping_add(1);
            consecutive_empty_ticks = consecutive_empty_ticks.saturating_add(1);
        }
        assert_eq!(next_play_seq, 340);
        assert_eq!(consecutive_empty_ticks, 240);

        // Standby trigger
        if consecutive_empty_ticks >= 240 {
            prebuffer_ready = false;
            stream_initialized = false; // Fixed: reset stream_initialized
            consecutive_empty_ticks = 0;
        }
        assert!(!prebuffer_ready);
        assert!(!stream_initialized);
        assert_eq!(consecutive_empty_ticks, 0);

        // Packets resume at seq 310 (a 525 ms gap from the original seq 100)
        let resuming_packet_base = 310u16;
        // In the unpatched bug, stream_initialized was left true, so seq_delta = 310 - 340 = -30.
        // Because -30 is not < -32, needs_stream_resync(-30) was false!
        let buggy_delta = resuming_packet_base.wrapping_sub(next_play_seq) as i16;
        assert_eq!(buggy_delta, -30);
        assert!(!needs_stream_resync(buggy_delta), "Old code failed to resync at delta -30");

        // With the fix (stream_initialized == false), stream immediately reinitializes:
        if !stream_initialized {
            next_play_seq = resuming_packet_base;
            latest_rx_seq = resuming_packet_base;
            stream_initialized = true;
        }
        assert!(stream_initialized);
        assert_eq!(next_play_seq, 310);
        assert_eq!(latest_rx_seq, 310);
        assert_eq!(resuming_packet_base.wrapping_sub(next_play_seq) as i16, 0);
    }

    #[test]
    fn test_clock_loop_ignores_refill_overshoot() {
        let target = 4.0f32;

        // A whole-subframe refill at a 1 ms RX cadence starts between
        // `target - 0.4` and `target`, so the post-refill peak sits between
        // `target + 0.6` and `target + 1.0` on every callback. The old
        // peak-hold observation latched that overshoot and drove a permanent
        // positive correction.
        let mut old = ClockDriftResampler::new();
        let mut fifo_peak = target;
        for pass in 0..6000 {
            let fifo = if pass % 3 == 0 {
                target + 0.8
            } else {
                target + 0.4
            };
            if fifo >= fifo_peak {
                fifo_peak = fifo;
            } else {
                fifo_peak = (fifo_peak - 0.005).max(fifo);
            }
            old.update_clock_loop(clock_loop_observation(0.0, fifo_peak), target);
        }
        let old_ppm = ((old.ratio - 1.0) * 1_000_000.0) as i32;
        assert!(
            old_ppm > 70,
            "refill overshoot must bias the old peak-hold loop fast, got {} ppm",
            old_ppm
        );

        // The planned-cushion observation ignores the refill sawtooth: the
        // decoupler is still regulated to `target` by the refill watermark, and
        // only a real sequencer backlog moves the controller.
        let mut fixed = ClockDriftResampler::new();
        for _ in 0..1200 {
            fixed.update_clock_loop(clock_loop_observation(0.0, target), target);
        }
        let fixed_ppm = ((fixed.ratio - 1.0) * 1_000_000.0) as i32;
        assert_eq!(
            fixed_ppm, 0,
            "a locked stream at the refill watermark must not change the clock ratio"
        );

        // A genuine sequencer backlog still produces a fast correction.
        let mut backlog = ClockDriftResampler::new();
        for _ in 0..1200 {
            backlog.update_clock_loop(clock_loop_observation(4.0, target), target);
        }
        let backlog_ppm = ((backlog.ratio - 1.0) * 1_000_000.0) as i32;
        assert!(
            backlog_ppm > 50,
            "real sequencer backlog must still speed the resampler, got {} ppm",
            backlog_ppm
        );
    }

    #[test]
    fn test_group_sync_prebuffer_gating_and_single_consumer_drain() {
        let ring = BurstDecouplerRing::new();
        let resampler = ClockDriftResampler::new();

        // 1. Prebuffer gating: target_fifo_subframes = 32 (80 ms)
        let target_fifo_subframes = 32usize;
        let mut prebuffer_ready = false;

        // At only 6 subframes (15 ms), prebuffer must NOT be ready
        let net_now = 6.0f32;
        let fifo_now = 0.0f32;
        let total_now = net_now + fifo_now;
        if !prebuffer_ready && total_now >= target_fifo_subframes as f32 {
            prebuffer_ready = true;
        }
        assert!(!prebuffer_ready, "must not prebuffer before target is reached");

        // When 32 subframes accumulate, prebuffer engages
        let total_now = 32.0f32;
        if !prebuffer_ready && total_now >= target_fifo_subframes as f32 {
            prebuffer_ready = true;
        }
        assert!(prebuffer_ready, "must prebuffer when target is reached");

        // 2. Excess cushion drains through the audio-callback consumer:
        // Slow peer leaves, target_buf drops from 32 down to 6 subframes.
        // ring currently holds 32 subframes = 32 * 120 = 3840 stereo samples
        let chunk = [0.1f32; SUBFRAME_STEREO_SAMPLES];
        for _ in 0..32 {
            ring.push_samples(&chunk);
        }
        assert_eq!(ring.available_samples(), 32 * SUBFRAME_STEREO_SAMPLES);

        let new_target_buf = 6.0f32;
        let new_target_fifo = fifo_target_subframes(new_target_buf);
        assert_eq!(new_target_fifo, 6);
        let fifo_now = resampler.samples_to_subframes(ring.available_samples());
        assert_eq!(fifo_now, 32.0);

        // The output callback is the ring's single consumer. Draining the
        // surplus there (rather than racing on `read_idx` from the RX thread)
        // brings the decoupler back to the new watermark.
        let keep_samples = resampler.subframes_to_samples(new_target_fifo);
        let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut rng = 1u32;
        while ring.available_samples() > keep_samples + SUBFRAME_STEREO_SAMPLES {
            if !ring.pop_exact_or_dither(&mut discard, &mut rng) {
                break;
            }
        }
        // Retained samples must be within 1 subframe of target (6 subframes).
        let remaining_subframes = resampler.samples_to_subframes(ring.available_samples());
        assert!(remaining_subframes <= 7.0);
        assert!(remaining_subframes >= 6.0);

        // 3. Bluetooth Group Sync targets > 48 subframes (e.g. 58 subframes = 145 ms):
        // Base floor (e.g. 6) triggers prebuffer_ready so sequencer never reaches
        // STREAM_RESYNC_AHEAD_SUBFRAMES (now 180 subframes).
        let base_subframes = 6usize;
        let mut prebuf = false;
        let total_now = 6.0f32;
        if !prebuf && total_now >= base_subframes as f32 {
            prebuf = true;
        }
        assert!(prebuf, "base floor must engage prebuffer_ready to prevent >48 subframe resync loop");
    }

    #[test]
    fn repro_live_edge_hold_spins_with_empty_fifo() {
        // P0-1 regression: at the live edge with an EMPTY decoupler, the slot
        // is genuinely missing and must be concealed so the refill loop makes
        // progress. The old time-based guard held anyway while refill_poll had
        // already switched the socket to nonblocking -> 100% CPU busy-spin.
        assert!(!should_hold_missing_slot(
            true,
            0, // empty FIFO
            240,
            -1,
            in_flight_wait_subframes(2),
        ));
    }

    #[test]
    fn test_large_burst_fifo_stays_above_plc_watermark_after_drain() {
        // Regression: tying `plc_emergency_watermark` to a whole HAL burst made
        // every AAudio drain dip below it, so WSOLA PLC ran unpaced at CPU
        // speed on Dolby (1280-frame) and A2DP (882-frame) routes. The FIFO is
        // preloaded with one burst plus two subframes, so a full drain must
        // still leave real audio above the (one-subframe) emergency watermark.
        let resampler = ClockDriftResampler::new();
        let one_subframe_samples = resampler.subframes_to_samples(1);
        let fifo_capacity = BurstDecouplerRing::new()
            .capacity_samples()
            .saturating_sub(2);

        for hal_frames in [192usize, 256, 882, 1280] {
            let hal_burst_samples = hal_frames * 2;
            let fifo_watermark = resampler
                .subframes_to_samples(fifo_target_subframes(6.0))
                .max(hal_burst_samples + one_subframe_samples * 3)
                .min(fifo_capacity);
            let after_drain = fifo_watermark.saturating_sub(hal_burst_samples);

            let plc_watermark = resampler
                .subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES)
                .max(hal_burst_samples.min(one_subframe_samples * 2))
                .min(fifo_watermark.saturating_sub(one_subframe_samples).max(2));
            assert!(
                plc_watermark <= one_subframe_samples * 2,
                "hal={hal_frames}: PLC watermark {plc_watermark} must stay capped at 2 subframes"
            );
            assert!(
                after_drain >= plc_watermark,
                "hal={hal_frames}: drain left {after_drain} samples below PLC watermark {plc_watermark}"
            );
            if hal_frames <= 240 {
                assert!(
                    plc_watermark >= hal_burst_samples,
                    "hal={hal_frames}: fast wired burst must trigger PLC before ring empties"
                );
            }
            if hal_frames >= 882 {
                // The old un-capped burst watermark would have tripped PLC on every drain.
                let old_watermark = resampler
                    .subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES)
                    .max(hal_burst_samples)
                    .min(fifo_watermark.saturating_sub(one_subframe_samples).max(2));
                assert!(
                    after_drain < old_watermark,
                    "hal={hal_frames}: test must exercise the old failure mode"
                );
            }
        }
    }

    #[test]
    fn test_spike_cushion_expands_immediately_on_wifi_signal_drop() {
        // Normal jitter < 12 ms leaves floor untouched.
        assert_eq!(spike_cushion_subframes(8.0, 5_000.0, 40.0), 8.0);
        // A 40 ms signal-bar stall immediately expands the TOTAL cushion to
        // cover the arriving recovery burst (40/2.5 + 1 = 17 sf = 42.5 ms).
        let grown = spike_cushion_subframes(8.0, 40_000.0, 40.0);
        assert!((16.5..=17.5).contains(&grown), "got {grown}");
        // Respects ceiling on huge stalls.
        assert_eq!(spike_cushion_subframes(8.0, 150_000.0, 40.0), 40.0);
        // A moderate stall never overshoots past the stall length.
        assert!(spike_cushion_subframes(8.0, 20_000.0, 48.0) < 10.0);
    }

    #[test]
    fn test_plc_pacing_caps_concealment_to_realtime() {
        // One concealed subframe buys exactly one 2.5 ms DAC slot. Even if the
        // refill loop runs thousands of times per second, `last_plc_emit`
        // gates concealment to real-time so the playhead cannot race ahead.
        let pace_ok = |last: Option<Instant>| -> bool {
            last.map(|t| t.elapsed() >= Duration::from_micros(2_500))
                .unwrap_or(true)
        };
        let mut last_plc_emit: Option<Instant> = None;
        assert!(
            pace_ok(last_plc_emit),
            "first PLC must be allowed immediately"
        );

        last_plc_emit = Some(Instant::now());
        assert!(!pace_ok(last_plc_emit), "back-to-back PLC must be paced");
        assert!(
            !pace_ok(last_plc_emit),
            "repeated checks stay blocked inside one slot"
        );

        std::thread::sleep(Duration::from_micros(3_000));
        assert!(
            pace_ok(last_plc_emit),
            "PLC resumes after one real-time slot"
        );

        // A real/FEC frame or resync clears the gate so the next genuine gap
        // can be concealed without waiting for the pacing window.
        last_plc_emit = None;
        assert!(pace_ok(last_plc_emit));
    }

    #[test]
    fn repro_clock_observation_is_blind_to_drained_fifo() {
        // P0-2: negative drift drains the decoupler. The old observation adds
        // target_buf instead of the real FIFO depth, so it can NEVER report a
        // queue below the setpoint -> the resampler never slows down.
        let target = 6.0f32;
        let drained_fifo = 2.0f32;
        // BEFORE: the second argument was `target_buf`, so observation was
        // always >= target and a drained FIFO was invisible (6 > 2).
        // AFTER: the second argument is the real FIFO depth (2 < target 6).
        let observation = clock_loop_observation(0.0, drained_fifo);
        assert!(
            observation < target,
            "observation {observation} must fall below setpoint {target} when the FIFO drains"
        );
    }

    /// The pasteable diagnostics summary must expose the new observability
    /// counters (late loss, resyncs, PLC burst high-water mark + ms) alongside
    /// the recovery counters and the latency snapshot fields.
    #[test]
    fn test_client_diagnostics_summary_includes_late_resync_and_plc_burst() {
        // No host needed: RX loop idles on an unused loopback port.
        let mut client = ClientEngine::connect_with_pin(
            ClientConfig {
                server_addr: SocketAddr::from(([127, 0, 0, 1], 9)),
                target_buffer_subframes: 4.0,
                preamp_gain_db: 0.0,
                dolby_effects: false,
            },
            Some("1234"),
        )
        .expect("connect client for diagnostics summary test");

        client
            .telemetry
            .late_subframes_dropped
            .store(7, Ordering::Relaxed);
        client.telemetry.stream_resyncs.store(2, Ordering::Relaxed);
        client.telemetry.backlog_trims.store(4, Ordering::Relaxed);
        client.telemetry.max_consecutive_plc.store(80, Ordering::Relaxed);
        client
            .telemetry
            .aaudio_xrun_count
            .store(3, Ordering::Relaxed);
        client
            .telemetry
            .fec_healed_frames
            .store(11, Ordering::Relaxed);
        client
            .telemetry
            .plc_extrapolated_frames
            .store(13, Ordering::Relaxed);
        client.telemetry.plc_live_frames.store(9, Ordering::Relaxed);
        client.telemetry.plc_gap_frames.store(4, Ordering::Relaxed);
        client.telemetry.clock_drift_ppm.store(-42, Ordering::Relaxed);
        client.telemetry.auth_failures.store(5, Ordering::Relaxed);

        let summary = client.telemetry.diagnostics_summary(5.0);
        assert!(summary.contains("late_subframes_dropped=7"), "{summary}");
        assert!(summary.contains("stream_resyncs=2"), "{summary}");
        assert!(summary.contains("trims=4"), "{summary}");
        assert!(summary.contains("max_consecutive_plc=80"), "{summary}");
        assert!(summary.contains("200.0ms"), "{summary}"); // 80 * 2.5 ms
        assert!(summary.contains("aaudio_xrun_count=3"), "{summary}");
        assert!(summary.contains("fec_healed_frames=11"), "{summary}");
        assert!(summary.contains("plc_extrapolated_frames=13"), "{summary}");
        assert!(summary.contains("plc_live=9"), "{summary}");
        assert!(summary.contains("plc_gap=4"), "{summary}");
        assert!(summary.contains("clock_drift_ppm=-42"), "{summary}");
        assert!(summary.contains("auth_failures=5"), "{summary}");
        // Latency snapshot fields (exact names from ClientLatencySnapshot).
        assert!(summary.contains("output_buffer_ms=5.00"), "{summary}");
        assert!(summary.contains("estimated_one_way_ms="), "{summary}");
        client.stop();
    }

    #[test]
    fn test_client_diagnostics_summary_includes_scan_shield_fields() {
        let mut client = ClientEngine::connect_with_pin(
            ClientConfig {
                server_addr: SocketAddr::from(([127, 0, 0, 1], 9)),
                target_buffer_subframes: 4.0,
                preamp_gain_db: 0.0,
                dolby_effects: false,
            },
            Some("1234"),
        )
        .expect("connect client for scan shield diagnostics test");

        let baseline = client.telemetry.diagnostics_summary(5.0);
        assert!(baseline.contains("scan_shield_active=false"), "{baseline}");
        assert!(baseline.contains("scan_shield_ms=0.0"), "{baseline}");

        client
            .telemetry
            .scan_shield_active
            .store(true, Ordering::Relaxed);
        client
            .telemetry
            .scan_shield_us
            .store(120_000, Ordering::Relaxed);
        let active = client.telemetry.diagnostics_summary(5.0);
        assert!(active.contains("scan_shield_active=true"), "{active}");
        assert!(active.contains("scan_shield_ms=120.0"), "{active}");
        client.stop();
    }

    #[test]
    fn test_late_drop_tracker_lifts_for_missed_jitter_tail_and_ignores_duplicates_and_stale_bursts() {
        let mut tracker = LateDropCushionTracker::new();
        // Primary played cleanly: late duplicate arrival must NOT trigger a lift.
        tracker.record_played_primary(100);
        assert_eq!(tracker.consume_missed_late_arrival(100, 104), None);

        // Concealed via FEC/RED/PLC: late arrival 4 sf behind playhead triggers bounded lift.
        tracker.record_played_concealed(101);
        assert_eq!(tracker.consume_missed_late_arrival(101, 105), Some(4));
        // Second duplicate of same seq must NOT double-count.
        assert_eq!(tracker.consume_missed_late_arrival(101, 105), None);

        // Stale post-roam/blackout packet (> LATE_DROP_MAX_JITTER_SUBFRAMES behind) is ignored.
        tracker.record_played_concealed(110);
        assert_eq!(tracker.consume_missed_late_arrival(110, 145), None);

        // i16::MIN boundary (delta == -32768) must not overflow/panic in debug builds.
        tracker.record_played_concealed(0);
        assert_eq!(tracker.consume_missed_late_arrival(0, 32_768), None);

        // u16 sequence wraparound: seq 65535 arriving when playhead is at 2 is 3 subframes late.
        tracker.record_played_concealed(65_535);
        assert_eq!(tracker.consume_missed_late_arrival(65_535, 2), Some(3));
        assert_eq!(tracker.consume_missed_late_arrival(65_535, 2), None);

        // Bounded lift helper: 0 on USB or out-of-range, bounded [0.5, 1.0] on Wi-Fi.
        assert_eq!(late_drop_cushion_lift_subframes(4, true), 0.0);
        assert_eq!(late_drop_cushion_lift_subframes(0, false), 0.0);
        assert_eq!(late_drop_cushion_lift_subframes(25, false), 0.0);
        assert!((late_drop_cushion_lift_subframes(1, false) - 0.5).abs() < 1e-6);
        assert!((late_drop_cushion_lift_subframes(2, false) - 1.0).abs() < 1e-6);
        assert!((late_drop_cushion_lift_subframes(4, false) - 1.0).abs() < 1e-6);
        assert!((late_drop_cushion_lift_subframes(16, false) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_playhead_codec_switch_fires_on_exact_transition_frame() {
        let mut last_played: Option<CodecMode> = None;

        // First real frame establishes the baseline without a spurious declick.
        assert!(!detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::StudioLosslessLpc)
        ));
        assert_eq!(last_played, Some(CodecMode::StudioLosslessLpc));

        // Same-codec continuation never triggers a declick.
        assert!(!detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::StudioLosslessLpc)
        ));

        // Missing PLC slot leaves `last_played` intact and does not trigger.
        assert!(!detect_playhead_codec_switch(&mut last_played, None));
        assert_eq!(last_played, Some(CodecMode::StudioLosslessLpc));

        // Exact transition frame into Opus triggers declick once.
        assert!(detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::OpusRld)
        ));
        assert_eq!(last_played, Some(CodecMode::OpusRld));

        // Subsequent Opus frames (and Opus PLC gaps) do not re-trigger.
        assert!(!detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::OpusRld)
        ));
        assert!(!detect_playhead_codec_switch(&mut last_played, None));
        assert_eq!(last_played, Some(CodecMode::OpusRld));

        // Switching back to Lossless triggers declick once at the exact boundary.
        assert!(detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::StudioLosslessLpc)
        ));
        assert_eq!(last_played, Some(CodecMode::StudioLosslessLpc));

        // Zero-lookahead FEC/VBR transitions inside a Lossless stream must NOT
        // arm the 48-frame DC-hold declick splice.
        assert!(!detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::CompressedLowDelay)
        ));
        assert!(!detect_playhead_codec_switch(
            &mut last_played,
            Some(CodecMode::StudioLosslessLpc)
        ));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_pull_stereo_to_channels_reports_ring_underrun() {
        let ring = BurstDecouplerRing::new();
        let mut scratch = [0.0f32; 2048];
        let mut rng = 42u32;
        let mut out = [0.0f32; 8];

        // Empty ring reports false (underrun) so the RX loop can arm fade-in
        // and expand the jitter cushion.
        assert!(!ClientEngine::pull_stereo_to_channels(
            &ring,
            2,
            4,
            &mut scratch,
            &mut rng,
            |i, s| out[i] = s,
        ));

        // Recovery after underrun still reports true and applies the
        // consumer-side raised-cosine fade-in over the recovered frames.
        ring.push_samples(&[0.25f32; 8]);
        assert!(ClientEngine::pull_stereo_to_channels(
            &ring,
            2,
            4,
            &mut scratch,
            &mut rng,
            |i, s| out[i] = s,
        ));
        assert!(out[0].abs() < 1e-6 && out[1].abs() < 1e-6);
        assert!((out[6] - 0.25).abs() < 1e-6 && (out[7] - 0.25).abs() < 1e-6);

        // Subsequent steady read passes through unattenuated.
        ring.push_samples(&[0.25f32; 8]);
        assert!(ClientEngine::pull_stereo_to_channels(
            &ring,
            2,
            4,
            &mut scratch,
            &mut rng,
            |i, s| out[i] = s,
        ));
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn test_plc_emergency_watermark_lifts_on_stall_or_jitter() {
        let one_sf = 240usize; // 120 stereo frames @ 48 kHz
        let bt_burst = 1764usize; // 882 stereo frames
        let fifo_wm = bt_burst + one_sf * 5;

        // Steady playback with no jitter keeps the watermark at 2 subframes.
        let steady = plc_emergency_watermark_samples(one_sf, bt_burst, one_sf, fifo_wm, 0, false);
        assert_eq!(steady, one_sf * 2);

        // Lifting immediately on the first empty tick (ticks >= 1) or active link
        // jitter avoids partial-callback underruns on large BT/Dolby bursts.
        let stall_tick1 =
            plc_emergency_watermark_samples(one_sf, bt_burst, one_sf, fifo_wm, 1, false);
        assert_eq!(stall_tick1, bt_burst);

        let stall_tick4 =
            plc_emergency_watermark_samples(one_sf, bt_burst, one_sf, fifo_wm, 4, false);
        assert_eq!(stall_tick4, bt_burst);
    }

    #[test]
    fn test_plc_emergency_watermark_dolby_1280_jitter_gated() {
        let one_sf = 240usize; // 120 stereo frames @ 48 kHz
        let dolby_burst = 2560usize; // 1280 stereo frames (26.67 ms)
        let hal_burst_sf = dolby_burst as f32 / one_sf as f32; // 10.67 sf
        let hal_margin_sf = hal_burst_margin_for_link(hal_burst_sf, false);
        let initial_wifi_floor = 3.5f32;
        let fifo_wm = dolby_burst + one_sf * 5;

        // Baseline (steady, non-jittering) Dolby playback must stay capped at 2 sf
        // so normal 1280-frame HAL drains never trip emergency PLC.
        let steady_jitter =
            is_link_jittering(initial_wifi_floor, initial_wifi_floor, hal_burst_sf, hal_margin_sf);
        assert!(!steady_jitter);
        assert_eq!(
            plc_emergency_watermark_samples(
                one_sf,
                dolby_burst,
                one_sf,
                fifo_wm,
                0,
                steady_jitter,
            ),
            one_sf * 2
        );

        // When adaptive_wifi_subframes exceeds baseline + 1.0 sf (link jittering),
        // the floor lifts to the full 1280-frame Dolby burst even before ticks >= 1.
        let baseline = initial_wifi_floor.max(hal_burst_sf + hal_margin_sf);
        assert!(!is_link_jittering(
            baseline + 1.0,
            initial_wifi_floor,
            hal_burst_sf,
            hal_margin_sf,
        ));
        let jittering = is_link_jittering(
            baseline + 1.1,
            initial_wifi_floor,
            hal_burst_sf,
            hal_margin_sf,
        );
        assert!(jittering);
        assert_eq!(
            plc_emergency_watermark_samples(one_sf, dolby_burst, one_sf, fifo_wm, 0, jittering),
            dolby_burst
        );

        // And on the first empty tick (ticks >= 1), the floor also lifts to the full burst.
        for ticks in 1..=4u16 {
            assert_eq!(
                plc_emergency_watermark_samples(one_sf, dolby_burst, one_sf, fifo_wm, ticks, false),
                dolby_burst,
                "active stall tick {ticks} must lift Dolby watermark to full burst"
            );
        }
    }

    #[test]
    fn test_skip_over_four_subframes_resets_opus_decoder_and_clears_slots() {
        let sequencer = ZeroJitterSequencer::new();
        let frame = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        let mut opus_ring = vec![
            OpusPacketSlot::default();
            RING_SLOTS
        ];
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];

        // Skipping <= 4 subframes preserves the stateful Opus decoder while clearing
        // skipped slots.
        let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
        for s in 10u16..14u16 {
            assert!(sequencer.push_primary(s, &frame));
            let idx = (s as usize) & (RING_SLOTS - 1);
            opus_ring[idx].seq = Some(s);
            opus_ring[idx].from_red = true;
            slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
        }
        clear_skipped_playhead_slots(
            10,
            14,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );
        assert!(opus_decoder.is_some(), "skip of 4 subframes must keep opus_decoder");
        for s in 10u16..14u16 {
            let idx = (s as usize) & (RING_SLOTS - 1);
            assert!(sequencer.is_slot_missing(s));
            assert_eq!(opus_ring[idx].seq, None);
            assert!(!opus_ring[idx].from_red);
            assert_eq!(slot_codec_mode[idx], None);
        }

        // Skipping > 4 subframes (including u16 wraparound) resets opus_decoder = None.
        for offset in 0u16..5u16 {
            let s = 65_534u16.wrapping_add(offset);
            assert!(sequencer.push_primary(s, &frame));
            let idx = (s as usize) & (RING_SLOTS - 1);
            opus_ring[idx].seq = Some(s);
            slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
        }
        clear_skipped_playhead_slots(
            65_534,
            3,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );
        assert!(opus_decoder.is_none(), "skip of 5 subframes must reset opus_decoder");
        for offset in 0u16..5u16 {
            let s = 65_534u16.wrapping_add(offset);
            let idx = (s as usize) & (RING_SLOTS - 1);
            assert!(sequencer.is_slot_missing(s));
            assert_eq!(opus_ring[idx].seq, None);
            assert_eq!(slot_codec_mode[idx], None);
        }
    }

    #[test]
    fn test_blackout_relock_clears_opus_tail_and_preserves_warmed_decoder() {
        use audioshare_protocol::opus_codec::{OpusFrameSize, OpusStreamEncoder};

        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
        let mut encoder = OpusStreamEncoder::new(192).expect("opus encoder");

        let mut frames_5ms = Vec::new();
        for n in 0usize..12 {
            let mut pcm = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
            for i in 0..OpusFrameSize::Ms5.frames_per_channel() {
                let t = ((n * OpusFrameSize::Ms5.frames_per_channel() + i) as f32)
                    / (SAMPLE_RATE as f32);
                let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.35;
                pcm[i * 2] = v;
                pcm[i * 2 + 1] = v;
            }
            let mut buf = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
            let len = encoder
                .encode_frame_f32(&pcm, OpusFrameSize::Ms5, 192, &mut buf)
                .expect("encode 5ms frame");
            frames_5ms.push((buf, len));
        }

        // Populate stale opus_tail from before blackout (seq 100..101).
        let mut opus_tail = OpusDecodedTail::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
        assert!(decode_opus_ring_slot(
            opus_decoder.as_mut().unwrap(),
            100,
            &frames_5ms[0].0[..frames_5ms[0].1],
            false,
            &mut opus_tail,
            &mut out,
        ));
        assert!(opus_tail.has_seq(101));
        assert_eq!(opus_tail.last_native_end_seq, Some(101));

        // Populate skipped warmup slots at seq 116 and 118 (5 ms frames covering 116..120).
        for (slot_seq, frame_idx) in [(116u16, 8usize), (118u16, 9usize)] {
            let idx = (slot_seq as usize) & (RING_SLOTS - 1);
            let (buf, len) = &frames_5ms[frame_idx];
            opus_ring[idx].seq = Some(slot_seq);
            opus_ring[idx].len = *len as u16;
            opus_ring[idx].data[..*len].copy_from_slice(&buf[..*len]);
            slot_codec_mode[idx] = Some((slot_seq, CodecMode::OpusRld));
        }

        // Blackout relock jump from 101 -> 120 must clear opus_tail alongside skipped slots.
        opus_tail.clear();
        clear_skipped_playhead_slots(
            101,
            120,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );

        assert!(!opus_tail.has_seq(101));
        assert_eq!(opus_tail.last_native_end_seq, None);
        assert!(opus_decoder.is_some());

        // First post-jump 5 ms frame at seq 120 decodes cleanly without stale-tail rejection.
        let mut post_jump = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_opus_ring_slot(
            opus_decoder.as_mut().unwrap(),
            120,
            &frames_5ms[10].0[..frames_5ms[10].1],
            false,
            &mut opus_tail,
            &mut post_jump,
        ));
        assert_eq!(opus_tail.last_native_end_seq, Some(121));
        assert!(opus_tail.has_seq(121));
    }

    #[test]
    fn test_loss_window_close_widens_to_u64_without_overflow() {
        let mut w = LossWindow::default();
        w.record_primary();
        w.record_fec();
        w.record_late_drop(u32::MAX);
        let permille = w.close();
        assert_eq!(permille, 500);
        assert_eq!(w.last_late_drop_permille(), 999);
    }

    #[test]
    fn test_skip_over_four_subframes_warms_opus_decoder_from_skipped_slots() {
        use audioshare_protocol::opus_codec::OpusStreamEncoder;
        use audioshare_protocol::SUBFRAME_FRAMES;

        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![
            OpusPacketSlot::default();
            RING_SLOTS
        ];
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
        let mut encoder = OpusStreamEncoder::new(160).expect("opus encoder");

        let mut encoded_frames = Vec::new();
        for n in 0usize..12 {
            let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((n * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
                let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.4;
                pcm[i * 2] = v;
                pcm[i * 2 + 1] = v;
            }
            let mut buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
            let len = encoder
                .encode_subframe_f32(&pcm, 160, &mut buf)
                .expect("encode opus subframe");
            encoded_frames.push((buf, len));
        }

        for offset in 0u16..10 {
            let s = 100u16.wrapping_add(offset);
            let idx = (s as usize) & (RING_SLOTS - 1);
            let (buf, len) = &encoded_frames[offset as usize];
            opus_ring[idx].seq = Some(s);
            opus_ring[idx].len = *len as u16;
            opus_ring[idx].data[..*len].copy_from_slice(&buf[..*len]);
            slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
        }

        let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
        clear_skipped_playhead_slots(
            100,
            110,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );

        for offset in 0u16..10 {
            let s = 100u16.wrapping_add(offset);
            let idx = (s as usize) & (RING_SLOTS - 1);
            assert_eq!(opus_ring[idx].seq, None);
            assert_eq!(slot_codec_mode[idx], None);
        }
        assert!(
            opus_decoder.is_some(),
            "skip > 4 with valid skipped Opus frames must warm-recover opus_decoder"
        );

        let mut ref_dec = OpusStreamDecoder::new().expect("ref decoder");
        let mut ref_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (idx, (buf, len)) in encoded_frames.iter().enumerate().take(11) {
            assert!(ref_dec.decode_subframe_at_seq(
                100u16.wrapping_add(idx as u16),
                &buf[..*len],
                &mut ref_out
            ));
        }
        let mut warm_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let (buf10, len10) = &encoded_frames[10];
        assert!(opus_decoder
            .as_mut()
            .unwrap()
            .decode_subframe_at_seq(110, &buf10[..*len10], &mut warm_out));

        let mut cold_dec = OpusStreamDecoder::new().expect("cold decoder");
        let mut cold_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(cold_dec.decode_subframe_at_seq(110, &buf10[..*len10], &mut cold_out));

        let warm_err: f32 = warm_out
            .iter()
            .zip(ref_out.iter())
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>()
            .sqrt();
        let cold_err: f32 = cold_out
            .iter()
            .zip(ref_out.iter())
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>()
            .sqrt();
        assert!(
            warm_err < cold_err * 0.25,
            "warmed decoder error ({warm_err:.5}) must be far below cold reset error ({cold_err:.5})"
        );
    }

    #[test]
    fn test_skip_over_four_subframes_warms_opus_across_u16_wraparound() {
        use audioshare_protocol::opus_codec::OpusStreamEncoder;
        use audioshare_protocol::SUBFRAME_FRAMES;

        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![
            OpusPacketSlot::default();
            RING_SLOTS
        ];
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
        let mut encoder = OpusStreamEncoder::new(160).expect("opus encoder");

        // Skip 12 subframes across u16 wraparound: 65_530..6 (wrapped).
        let old_seq = 65_530u16;
        let new_seq = old_seq.wrapping_add(12); // 6
        let mut encoded_frames = Vec::new();
        for n in 0usize..13 {
            let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((n * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
                let v = (t * 523.25 * std::f32::consts::TAU).sin() * 0.35;
                pcm[i * 2] = v;
                pcm[i * 2 + 1] = v;
            }
            let mut buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
            let len = encoder
                .encode_subframe_f32(&pcm, 160, &mut buf)
                .expect("encode opus subframe");
            encoded_frames.push((buf, len));
        }

        for offset in 0u16..12 {
            let s = old_seq.wrapping_add(offset);
            let idx = (s as usize) & (RING_SLOTS - 1);
            let (buf, len) = &encoded_frames[offset as usize];
            opus_ring[idx].seq = Some(s);
            opus_ring[idx].len = *len as u16;
            opus_ring[idx].data[..*len].copy_from_slice(&buf[..*len]);
            slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
        }

        assert!(has_opus_warmup_slot(
            new_seq.wrapping_sub(OPUS_SKIP_WARMUP_SUBFRAMES),
            new_seq,
            &opus_ring
        ));

        let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
        clear_skipped_playhead_slots(
            old_seq,
            new_seq,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );

        assert!(
            opus_decoder.is_some(),
            "wraparound skip > 4 must warm-recover opus_decoder"
        );
        for offset in 0u16..12 {
            let s = old_seq.wrapping_add(offset);
            let idx = (s as usize) & (RING_SLOTS - 1);
            assert_eq!(opus_ring[idx].seq, None);
            assert_eq!(slot_codec_mode[idx], None);
        }

        let mut warm_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let (buf12, len12) = &encoded_frames[12];
        assert!(opus_decoder
            .as_mut()
            .unwrap()
            .decode_subframe_at_seq(new_seq, &buf12[..*len12], &mut warm_out));
        let peak = warm_out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.15, "warmed wraparound decode peak {peak:.4} too low");
    }

    #[test]
    fn test_skip_over_four_subframes_empty_gap_skips_decoder_alloc_and_resets() {
        let sequencer = ZeroJitterSequencer::new();
        let frame = [0.2f32; SUBFRAME_STEREO_SAMPLES];
        let mut opus_ring = vec![
            OpusPacketSlot::default();
            RING_SLOTS
        ];
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];

        // Case 1: Empty blackout gap (no Opus slots in warmup window) -> pre-scan false, resets to None.
        let warm_start = 250u16.wrapping_sub(OPUS_SKIP_WARMUP_SUBFRAMES);
        assert!(!has_opus_warmup_slot(warm_start, 250, &opus_ring));
        let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
        clear_skipped_playhead_slots(
            200,
            250,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );
        assert!(
            opus_decoder.is_none(),
            "empty gap must reset opus_decoder to None without warming"
        );

        // Case 2: Lossless-only skipped slots (sequencer populated, opus_ring empty) -> pre-scan false.
        for s in 300u16..310u16 {
            assert!(sequencer.push_primary(s, &frame));
            let idx = (s as usize) & (RING_SLOTS - 1);
            slot_codec_mode[idx] = Some((s, CodecMode::StudioLosslessLpc));
        }
        assert!(!has_opus_warmup_slot(
            310u16.wrapping_sub(OPUS_SKIP_WARMUP_SUBFRAMES),
            310,
            &opus_ring
        ));
        let mut opus_decoder_lossless = None;
        clear_skipped_playhead_slots(
            300,
            310,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder_lossless,
        );
        assert!(opus_decoder_lossless.is_none());
        for s in 300u16..310u16 {
            assert!(sequencer.is_slot_missing(s));
            assert_eq!(slot_codec_mode[(s as usize) & (RING_SLOTS - 1)], None);
        }
    }

    #[test]
    fn test_contiguous_ap_clump_continuation_guard() {
        // Empty batch (fresh jump / first packet) must NOT be treated as a clump.
        assert!(!is_contiguous_clump_continuation(0, 180, 184, 184));

        // Contiguous clump packets at seq_delta 184..=252 stay allowed so recv_from
        // finishes draining before trim_post_stall_backlog_with_hal runs.
        assert!(is_contiguous_clump_continuation(40, 183, 184, 184));
        assert!(is_contiguous_clump_continuation(42, 240, 252, 252));

        // Small reordering/gap <= 16 sf inside the clump (including u16 wraparound)
        // stays contiguous.
        assert!(is_contiguous_clump_continuation(10, 65_530, 5, 190));

        // Beyond RING_SLOTS - 4 (252) would drop newer subframes in the ring, so
        // it MUST trigger stream resync.
        assert!(!is_contiguous_clump_continuation(50, 252, 253, 253));

        // Disjoint forward jump (> 16 sf gap from batch_max_end_seq) must resync.
        assert!(!is_contiguous_clump_continuation(10, 100, 184, 184));
    }

    #[test]
    fn test_plc_burst_resync_clears_burst_fifo_via_request_clear() {
        let telemetry = ClientTelemetry::default();
        telemetry.prebuffer_ready.store(true, Ordering::Relaxed);
        telemetry.buffered_audio_us.store(25_000, Ordering::Relaxed);
        telemetry.client_vu_peak_pct.store(50, Ordering::Relaxed);

        let mut sequencer = ZeroJitterSequencer::new();
        assert!(sequencer.push_primary(12, &[0.5f32; SUBFRAME_STEREO_SAMPLES]));

        let burst_fifo = BurstDecouplerRing::new();
        assert_eq!(burst_fifo.push_samples(&[0.4f32; 480]), 480);
        assert_eq!(burst_fifo.available_samples(), 480);

        let mut resampler = ClockDriftResampler::new();
        let mut clock_anchor = ClockSetpointAnchor::default();
        let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
        let mut opus_ring = vec![
            OpusPacketSlot {
                seq: Some(12),
                len: 4,
                data: [0u8; MAX_OPUS_NATIVE_FRAME_BYTES],
                from_red: false,
            };
            RING_SLOTS
        ];
        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![Some((12, CodecMode::OpusRld)); RING_SLOTS];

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

        assert_eq!(telemetry.stream_resyncs.load(Ordering::Relaxed), 1);
        assert!(!telemetry.prebuffer_ready.load(Ordering::Relaxed));
        assert_eq!(telemetry.buffered_audio_us.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.client_vu_peak_pct.load(Ordering::Relaxed), 0);
        assert!(sequencer.is_slot_missing(12));
        assert!(opus_decoder.is_none());
        assert_eq!(opus_ring[12].seq, None);
        assert_eq!(slot_codec_mode[12], None);

        // SPSC-safe clear immediately reports 0 available samples to RX and
        // consumer pops comfort dither instead of stale 0.4 audio.
        assert_eq!(burst_fifo.available_samples(), 0);
        let mut out = [0.0f32; 64];
        let mut rng = 123u32;
        assert!(!burst_fifo.pop_exact_or_dither(&mut out, &mut rng));
        assert!(out.iter().all(|s| s.abs() < 1e-3));
    }

    #[test]
    fn test_backwards_resync_guard_handles_u16_wraparound() {
        // Playhead just wrapped past 65535 -> 10; delayed packet at 65480 has seq_delta = -66.
        let next_play_seq: u16 = 10;
        let delayed_a: u16 = 65_480;
        let delayed_b: u16 = 65_482;
        let resync_behind = resync_behind_subframes(8.0, 0); // -32
        assert_eq!(resync_behind, -32);
        assert!((delayed_a.wrapping_sub(next_play_seq) as i16) < resync_behind);

        let mut candidate: Option<(u16, u8)> = None;
        let streak1 = match candidate {
            Some((prev, count))
                if (delayed_a.wrapping_sub(prev) as i16) > 0
                    && (delayed_a.wrapping_sub(prev) as i16) <= 16 =>
            {
                count.saturating_add(1)
            }
            _ => 1,
        };
        candidate = Some((delayed_a, streak1));
        assert_eq!(streak1, 1);

        let streak2 = match candidate {
            Some((prev, count))
                if (delayed_b.wrapping_sub(prev) as i16) > 0
                    && (delayed_b.wrapping_sub(prev) as i16) <= 16 =>
            {
                count.saturating_add(1)
            }
            _ => 1,
        };
        assert_eq!(streak2, 2);
    }
    #[test]
    fn test_should_reopen_aaudio_soft_dolby_skip_and_exclusive_reclaim() {
        // Dolby ON skips redundant BT route-only reopen.
        assert_eq!(
            should_reopen_aaudio_soft(true, true, true, false, false, false),
            (false, false)
        );
        // Dolby OFF still reopens on BT route flip outside debounce.
        assert_eq!(
            should_reopen_aaudio_soft(false, true, true, false, false, false),
            (true, false)
        );
        assert_eq!(
            should_reopen_aaudio_soft(false, true, true, false, false, true),
            (false, false)
        );
        // Exclusive reclaim fires only when !dolby && !bt && !is_exclusive && !recent_open.
        assert_eq!(
            should_reopen_aaudio_soft(false, false, false, true, false, false),
            (false, true)
        );
        assert_eq!(
            should_reopen_aaudio_soft(false, false, false, true, true, false),
            (false, false)
        );
        assert_eq!(
            should_reopen_aaudio_soft(false, true, false, true, false, false),
            (false, false)
        );
        assert_eq!(
            should_reopen_aaudio_soft(true, false, false, true, false, false),
            (false, false)
        );
        // Leaving BT when the disconnect reopen already granted Exclusive MMAP
        // must not trigger a redundant second reopen.
        assert_eq!(
            should_reopen_aaudio_soft(false, false, true, false, true, false),
            (false, false)
        );
        // Leaving BT while still stuck in shared mode still reopens to claim Exclusive.
        assert_eq!(
            should_reopen_aaudio_soft(false, false, true, false, false, false),
            (true, false)
        );
    }

    #[test]
    fn test_is_udp_route_error_classifies_roam_errors() {
        use std::io::{Error, ErrorKind};
        assert!(is_udp_route_error(&Error::from(ErrorKind::HostUnreachable)));
        assert!(is_udp_route_error(&Error::from(ErrorKind::NetworkUnreachable)));
        assert!(is_udp_route_error(&Error::from(ErrorKind::ConnectionRefused)));
        assert!(is_udp_route_error(&Error::from(ErrorKind::NetworkDown)));
        assert!(!is_udp_route_error(&Error::from(ErrorKind::WouldBlock)));
        assert!(!is_udp_route_error(&Error::from(ErrorKind::TimedOut)));
    }

    #[test]
    fn test_live_edge_plc_holds_playhead_so_resuming_packets_are_not_dropped() {
        // Live-edge hold: `latest_rx_seq < next_play_seq` holds playhead so
        // delayed packets are never discarded as `late_subframes_dropped`.
        assert!(!should_advance_client_playhead(STATUS_EMPTY, 100, 101));
        assert!(!should_advance_client_playhead(STATUS_EMPTY, 65535, 0));
        // Packet-loss hole: newer packet already buffered -> always advance past hole.
        assert!(should_advance_client_playhead(STATUS_EMPTY, 101, 101));
        assert!(should_advance_client_playhead(STATUS_EMPTY, 105, 101));
        assert!(should_advance_client_playhead(STATUS_EMPTY, 2, 65535));
        // Real / FEC frames always advance.
        assert!(should_advance_client_playhead(
            STATUS_PRIMARY_LOSSLESS,
            90,
            101,
        ));
        assert!(should_advance_client_playhead(
            STATUS_HEALED_BY_FEC,
            90,
            101,
        ));
    }

    /// p2 Commit 4 §5: BT delay must be seeded before the RX thread spawns.
    #[test]
    fn test_connect_with_pin_and_bt_delay_seeds_downstream_and_cushion() {
        let mut client = ClientEngine::connect_with_pin_and_bt_delay(
            ClientConfig {
                server_addr: SocketAddr::from(([127, 0, 0, 1], 65500)),
                target_buffer_subframes: 4.0,
                preamp_gain_db: 0.0,
                dolby_effects: false,
            },
            None,
            185,
        )
        .expect("connect client with seeded BT delay");
        assert_eq!(
            client.telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed),
            185
        );
        assert!(client.telemetry.adaptive_buffer_us.load(Ordering::Relaxed) >= 20_000);
        client.stop();

        // Wired USB bypasses the 8.0 sf Wi-Fi+BT coexistence floor while
        // still seeding `downstream_bt_delay_ms` for host lip-sync.
        let mut usb_client = ClientEngine::connect_with_pin_and_bt_delay(
            ClientConfig {
                server_addr: SocketAddr::from(([127, 0, 0, 1], 65500)),
                target_buffer_subframes: 2.0,
                preamp_gain_db: 0.0,
                dolby_effects: false,
            },
            None,
            185,
        )
        .expect("connect USB client with seeded BT delay");
        assert_eq!(
            usb_client
                .telemetry
                .downstream_bt_delay_ms
                .load(Ordering::Relaxed),
            185
        );
        assert_eq!(
            usb_client
                .telemetry
                .adaptive_buffer_us
                .load(Ordering::Relaxed),
            15_000
        );
        usb_client.stop();
    }

    #[test]
    fn test_usb_margins_ceiling_decay_and_bt_trim_guard() {
        assert_eq!(hal_burst_margin_for_link(2.0, true), 3.0);
        assert_eq!(hal_burst_margin_for_link(2.0, false), 4.0);
        assert_eq!(hal_burst_margin_for_link(8.0, true), 7.0);

        let now = Instant::now();
        let mut until = None;
        let mut shield = 0.0f32;
        // Normal wired USB (hal_burst_sf = 2.0, margin = 3.0) stays capped at 12.0 sf.
        assert_eq!(
            effective_link_ceiling(true, true, 4, now, &mut until, &mut shield, 2.0, 3.0),
            USB_ADAPTIVE_MAX_SUBFRAMES
        );
        // 20 ms BT over USB (hal_burst_sf = 8.0, margin = 7.0) lifts ceiling to 19.0 sf.
        assert_eq!(
            effective_link_ceiling(true, true, 4, now, &mut until, &mut shield, 8.0, 7.0),
            19.0
        );
        // Fast USB decay reaches 6.0 sf floor within 4 healthy windows.
        let mut usb_buf = USB_ADAPTIVE_MAX_SUBFRAMES;
        for _ in 0..4 {
            usb_buf = decay_adaptive_cushion_for_link(usb_buf, 6.0, 0, true);
        }
        assert_eq!(usb_buf, 6.0);

        // 20 ms BT burst (hal_burst_sf = 8.0) must not trigger false trim.
        let mut next_play = 100u16;
        let mut net_sf = 2.0f32;
        assert!(!trim_post_stall_backlog_with_hal(
            101,
            &mut next_play,
            &mut net_sf,
            15.0,
            10.0,
            2,
            8.0,
        ));
        assert_eq!(next_play, 100);
    }

    #[test]
    fn test_write_adb_feedback_drops_transient_stall_without_aborting() {
        struct TimeoutWriter;
        impl Write for TimeoutWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "stalled",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut w = TimeoutWriter;
        assert!(write_adb_feedback_frame(
            &mut w,
            &[0, 4, 1, 2, 3, 4],
            Instant::now() + Duration::from_millis(50)
        ));
        let mut rng = 0x1234_5678u32;
        assert!(quantize_f32_to_i16_tpdf(2.0, &mut rng) >= 32766);
        assert!(quantize_f32_to_i16_tpdf(-2.0, &mut rng) <= -32766);
    }

    #[test]
    fn test_cushion_wait_clock_anchor_and_hal_trim_margin() {
        // 1. Reorder wait scales with adaptive cushion up to 76 sf while
        // respecting pkt-based floor.
        assert_eq!(in_flight_wait_for_cushion(2, 8.0), 4);
        assert_eq!(in_flight_wait_for_cushion(4, 16.0), 12);
        assert_eq!(in_flight_wait_for_cushion(2, 40.0), 36);
        assert_eq!(in_flight_wait_for_cushion(2, 100.0), 76);
        assert_eq!(in_flight_wait_for_cushion(4, 2.0), in_flight_wait_subframes(4));

        // 2. ClockSetpointAnchor: 24-tick warmup + 200-tick calibration, ignores
        // upward setpoint jumps, and tracks downward cushion decay.
        let mut anchor = ClockSetpointAnchor::default();
        let mut resampler = ClockDriftResampler::new();
        let sample = |obs, raw_setpoint| ClockAnchorSample {
            obs,
            raw_setpoint,
            base_setpoint: 12.0,
            wm_sf: 14.0,
            hal_burst_sf: 3.0,
            pkt_subframes: 2,
        };
        for _ in 0..24 {
            assert!(anchor.update(sample(13.5, 16.0), &mut resampler).is_none());
        }
        for _ in 0..199 {
            assert!(anchor.update(sample(13.5, 16.0), &mut resampler).is_none());
        }
        let anchored0 = anchor
            .update(sample(13.5, 16.0), &mut resampler)
            .expect("calibrated after 24 + 200 ticks");
        assert!((anchored0 - 13.5).abs() < 1e-4);

        // Upward raw_setpoint spike (e.g. spike cushion jump) must NOT inflate anchor.
        let after_spike = anchor.update(sample(13.5, 24.0), &mut resampler).unwrap();
        assert!((after_spike - anchored0).abs() < 1e-4);

        // Downward decay from 24.0 -> 22.0 pulls anchor down by 2.0, bounded below.
        let after_decay = anchor.update(sample(13.5, 22.0), &mut resampler).unwrap();
        assert!((after_decay - 12.0).abs() < 1e-4);

        anchor.reset();
        assert!(anchor.update(sample(14.0, 16.0), &mut resampler).is_none());

        // 2b. WinObs2_5 upward tracking: 200 ticks with raw_setpoint > anchor + 1.0
        // and mean(obs) > anchor + 2.5 raises anchor to raw_setpoint.min(mean).
        let win_sample = |obs, raw_setpoint, wm_sf| ClockAnchorSample {
            obs,
            raw_setpoint,
            base_setpoint: 12.0,
            wm_sf,
            hal_burst_sf: 3.0,
            pkt_subframes: 2,
        };
        let mut win_anchor = ClockSetpointAnchor::default();
        for _ in 0..224 {
            let _ = win_anchor.update(win_sample(13.0, 14.0, 15.0), &mut resampler);
        }
        let base_a = win_anchor.update(win_sample(13.0, 14.0, 15.0), &mut resampler).unwrap();
        assert!((base_a - 13.0).abs() < 1e-4);

        // Mean of 15.0 (only +2.0 <= +2.5) must NOT lift anchor after 200 ticks.
        for _ in 0..200 {
            let a = win_anchor.update(win_sample(15.0, 20.0, 21.0), &mut resampler).unwrap();
            assert!((a - 13.0).abs() < 1e-4);
        }
        // Interrupting with downward decay (raw_setpoint drops >= 0.1) resets the 200-tick window.
        let mut reset_win_anchor = ClockSetpointAnchor::default();
        for _ in 0..224 {
            let _ = reset_win_anchor.update(win_sample(13.0, 14.05, 15.0), &mut resampler);
        }
        for _ in 0..150 {
            let _ = reset_win_anchor.update(win_sample(17.0, 14.05, 20.0), &mut resampler);
        }
        let reset_a = reset_win_anchor
            .update(win_sample(17.0, 13.85, 20.0), &mut resampler)
            .unwrap();
        assert!((reset_a - 12.8).abs() < 1e-4);
        // Now 199 ticks at obs = 17.0 stay at 12.8,
        // and the 200th tick lifts anchor cleanly to 17.0 (bounded by upper_bound).
        for _ in 0..199 {
            let a = reset_win_anchor
                .update(win_sample(17.0, 18.0, 20.0), &mut resampler)
                .unwrap();
            assert!((a - 12.8).abs() < 1e-4);
        }
        let lifted_a = reset_win_anchor
            .update(win_sample(17.0, 18.0, 20.0), &mut resampler)
            .unwrap();
        assert!((lifted_a - 17.0).abs() < 1e-4);

        // 2b2. Settling back down when an anchor got transiently inflated above raw_setpoint,
        // and lifting an under-anchored expanded scan-shield cushion without affecting +-500 ppm drift.
        let mut settle_anchor = ClockSetpointAnchor::default();
        for _ in 0..224 {
            let _ = settle_anchor.update(win_sample(114.0, 108.0, 110.0), &mut resampler);
        }
        for _ in 0..198 {
            let a = settle_anchor.update(win_sample(111.0, 108.0, 110.0), &mut resampler).unwrap();
            assert!((a - 114.0).abs() < 1e-4);
        }
        let settled = settle_anchor.update(win_sample(111.0, 108.0, 110.0), &mut resampler).unwrap();
        assert!((settled - 111.015).abs() < 1e-3);

        let mut shield_anchor = ClockSetpointAnchor::default();
        for _ in 0..224 {
            let _ = shield_anchor.update(win_sample(66.0, 69.5, 70.0), &mut resampler);
        }
        for _ in 0..198 {
            let a = shield_anchor.update(win_sample(68.2, 69.5, 70.0), &mut resampler).unwrap();
            assert!((a - 66.0).abs() < 1e-4);
        }
        let lifted_shield = shield_anchor.update(win_sample(68.2, 69.5, 70.0), &mut resampler).unwrap();
        assert!((lifted_shield - 68.189).abs() < 1e-3);

        // 2c. base_half lower clamp: post-resync deep wm_sf=110 must NOT pull anchor
        // up to (110 - 8 - 1) = 101; low obs clamps to (base_setpoint - 0.5*hal_burst - 1).
        let mut bh_anchor = ClockSetpointAnchor::default();
        let deep_wm_sample = |obs| ClockAnchorSample {
            obs,
            raw_setpoint: 106.0,
            base_setpoint: 16.0,
            wm_sf: 110.0,
            hal_burst_sf: 8.0,
            pkt_subframes: 2,
        };
        for _ in 0..223 {
            assert!(bh_anchor.update(deep_wm_sample(58.0), &mut resampler).is_none());
        }
        let bh_a = bh_anchor.update(deep_wm_sample(58.0), &mut resampler).unwrap();
        assert!((bh_a - 58.0).abs() < 1e-4);

        let mut low_bh_anchor = ClockSetpointAnchor::default();
        for _ in 0..223 {
            assert!(low_bh_anchor.update(deep_wm_sample(5.0), &mut resampler).is_none());
        }
        let low_bh_a = low_bh_anchor.update(deep_wm_sample(5.0), &mut resampler).unwrap();
        assert!((low_bh_a - 11.0).abs() < 1e-4);

        // 3. HAL-aware trim margin (`hal_burst_sf + pkt + 1.0`) prevents false
        // backlog trims during normal 48->44.1 HAL bursts while trimming real excess.
        let mut next_play = 100u16;
        let mut net_sf = 9.0f32;
        assert!(!trim_post_stall_backlog_with_hal(
            110,
            &mut next_play,
            &mut net_sf,
            15.0,
            15.85,
            2,
            8.0,
        ));
        assert_eq!(next_play, 100);

        let mut net_excess = 16.0f32;
        assert!(trim_post_stall_backlog_with_hal(
            115,
            &mut next_play,
            &mut net_excess,
            15.0,
            15.85,
            2,
            8.0,
        ));
        assert!(next_play > 100);
    }

    #[test]
    fn test_live_edge_blackout_jump_respects_shield_and_target_fifo() {
        // Fires when >= 16 empty ticks, shield inactive, behind latest_rx,
        // and seq_delta exceeds the active target FIFO depth.
        assert!(should_jump_live_edge_blackout(16, -4, 37, 36, 180, false));

        // Suppressed when scan_shield is active.
        assert!(!should_jump_live_edge_blackout(16, -4, 37, 36, 180, true));

        // Suppressed when seq_delta fits within the current target FIFO depth
        // (e.g. expanded 36-sf or 48-sf cushion).
        assert!(!should_jump_live_edge_blackout(16, -4, 36, 36, 180, false));
        assert!(!should_jump_live_edge_blackout(24, -4, 48, 48, 180, false));

        // Suppressed before 16 empty ticks or above resync_ahead.
        assert!(!should_jump_live_edge_blackout(15, -4, 37, 36, 180, false));
        assert!(!should_jump_live_edge_blackout(16, -4, 181, 36, 180, false));
    }

    #[test]
    fn test_medium_blackout_relock_and_bt_coex_floor() {
        let roam_silence = Duration::from_millis(420);
        // True isolated roam blackout (>= 80 empty ticks AND >= 400 ms total RX silence)
        // arms and re-locks even after roam-induced scan_shield inflated.
        assert!(should_arm_medium_blackout_relock(
            80,
            roam_silence,
            false,
            false
        ));
        assert!(should_relock_medium_blackout(
            80,
            roam_silence,
            false,
            false,
            false,
            128,
            12,
            180
        ));
        // Also fires during the 250 ms post-blackout window after a stale AP flush burst.
        assert!(should_relock_medium_blackout(
            0,
            Duration::from_millis(10),
            true,
            false,
            false,
            128,
            12,
            180
        ));
        // Suppressed below 80 ticks without active window, or when backlog is small / above resync_ahead.
        assert!(!should_relock_medium_blackout(
            79,
            roam_silence,
            false,
            false,
            false,
            128,
            12,
            180
        ));
        assert!(!should_relock_medium_blackout(
            80,
            roam_silence,
            false,
            false,
            false,
            20,
            12,
            180
        ));
        assert!(!should_relock_medium_blackout(
            80,
            roam_silence,
            false,
            false,
            false,
            181,
            12,
            180
        ));

        // BT coex floor lifts to 12.0 sf (30 ms) only when BT is active; non-BT unchanged.
        assert_eq!(bt_coex_floor_for_link(6.0, true), 12.0);
        assert_eq!(bt_coex_floor_for_link(6.0, false), 6.0);
    }

    #[test]
    fn test_opus_post_plc_rail_blowup_detector() {
        let mut clean = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for pair in clean.as_chunks_mut::<2>().0 {
            pair[0] = 0.985;
            pair[1] = -0.985;
        }
        assert!(!opus_post_plc_rail_blowup(&clean));

        // Brief 3-sample peak stays below the 4-sample hard-rail threshold.
        for i in 0..3 {
            clean[i * 2 + 1] = 1.0;
        }
        assert!(!opus_post_plc_rail_blowup(&clean));

        // Sustained >= 4 full-scale rail samples on either channel triggers blowup detection.
        clean[3 * 2 + 1] = -1.0;
        assert!(opus_post_plc_rail_blowup(&clean));
    }

    #[test]
    fn test_medium_blackout_relock_blocks_mid_storm_extreme_loss_allows_isolated_roam() {
        // Mid-storm 28% Wi-Fi loss or periodic OS Wi-Fi scan (<= 390 ms stall):
        // RX silence < 400 ms -> must NOT arm or relock.
        let trickle_silence = Duration::from_millis(390);
        assert!(!should_arm_medium_blackout_relock(
            96,
            trickle_silence,
            false,
            false
        ));
        assert!(!should_relock_medium_blackout(
            96,
            trickle_silence,
            false,
            false,
            false,
            120,
            12,
            180
        ));

        // Mid-storm with pre-existing scan_shield already active before the stall:
        // even a >= 420 ms silence gap must NOT collapse scan_shield or relock.
        let deep_silence = Duration::from_millis(420);
        assert!(!should_arm_medium_blackout_relock(
            120,
            deep_silence,
            true,
            false
        ));
        assert!(!should_relock_medium_blackout(
            120,
            deep_silence,
            true,
            true,
            false,
            128,
            12,
            180
        ));

        // Post-relock cooldown blocks repeated mid-storm relocks.
        assert!(!should_arm_medium_blackout_relock(
            120,
            deep_silence,
            false,
            true
        ));
        assert!(!should_relock_medium_blackout(
            120,
            deep_silence,
            true,
            false,
            true,
            128,
            12,
            180
        ));

        // Genuine isolated >= 400 ms AP roam blackout (zero RX packets, no pre-blackout
        // scan_shield, outside cooldown) arms and relocks cleanly.
        for roam_ms in [400u64, 420u64] {
            let silence = Duration::from_millis(roam_ms);
            assert!(should_arm_medium_blackout_relock(100, silence, false, false));
            assert!(should_relock_medium_blackout(
                100,
                silence,
                false,
                false,
                false,
                128,
                12,
                180
            ));
        }
    }
    #[test]
    fn test_owd_tracker_wrap_safe_u32_rollover_and_jitter_p95() {
        let mut tracker = OwdTracker::new();
        // Start right before u32::MAX on both rx and tx clocks.
        let mut rx = u32::MAX - 25_000;
        let mut tx = u32::MAX - 10_000;
        assert_eq!(tracker.observe(rx, tx, true), None);

        // 20 packets spaced by exact 5000 us across both u32 rollovers -> 0 jitter, 0 gradient.
        for _ in 0..20 {
            rx = rx.wrapping_add(5_000);
            tx = tx.wrapping_add(5_000);
            let delta = tracker.observe(rx, tx, true).expect("delta after first");
            assert_eq!(delta, 0, "wraparound must never produce a spike");
        }
        tracker.close_window();
        assert_eq!(tracker.last_jitter_p95_us(), 0);
        assert_eq!(tracker.last_owd_gradient_ms_x10(), 0);
        assert_eq!(tracker.last_tx_timestamp_us(), tx);

        // Next window: queuing delay builds by +3000 us (+3.0 ms -> +30 ms*10).
        rx = rx.wrapping_add(5_000 + 3_000);
        tx = tx.wrapping_add(5_000);
        assert_eq!(tracker.observe(rx, tx, true), Some(3_000));
        for _ in 0..19 {
            rx = rx.wrapping_add(5_000);
            tx = tx.wrapping_add(5_000);
            assert_eq!(tracker.observe(rx, tx, true), Some(0));
        }
        tracker.close_window();
        assert_eq!(tracker.last_owd_gradient_ms_x10(), 30);

        for _ in 0..4 {
            rx = rx.wrapping_add(5_000 + 1_500);
            tx = tx.wrapping_add(5_000);
            assert_eq!(tracker.observe(rx, tx, true), Some(1_500));
        }
        tracker.close_window();
        assert!(tracker.last_jitter_p95_us() >= 1_500);
    }

    #[test]
    fn test_loss_window_v3_and_feedback_packet_fields() {
        let mut win = LossWindow::default();
        for _ in 0..80 {
            win.record_primary();
        }
        for _ in 0..15 {
            win.record_fec();
        }
        for _ in 0..5 {
            win.record_plc();
        }
        win.record_late_drop(10);
        let fec_pm = win.close();
        assert_eq!(fec_pm, 200); // (15 + 5) / 100
        assert_eq!(win.last_true_loss_permille(), 50); // 5 / 100
        assert_eq!(win.last_late_drop_permille(), 90); // 10 / 110 = 90.9 -> 90

        let fb = ClientFeedbackPacket {
            fec_rate_permille: fec_pm,
            bluetooth_delay_ms: 40,
            hardware_delay_ms: 12,
            client_volume: 85,
            requested_mode: 1,
            feedback_seq: 7,
            true_loss_permille: win.last_true_loss_permille(),
            late_drop_permille: win.last_late_drop_permille(),
            jitter_p95_us: 1_850,
            owd_gradient_ms_x10: -15,
            echo_tx_timestamp_us: 0xDEAD_BEEF,
            auth_tag: [0u8; 16],
        };
        let mut wire = [0u8; CONTROL_FEEDBACK_LEN];
        fb.encode_signed(None, &mut wire);
        assert_eq!(&wire[..8], CONTROL_FEEDBACK_MAGIC);
        let decoded = ClientFeedbackPacket::decode_verified(&wire, None).expect("v3 decode");
        assert_eq!(decoded.true_loss_permille, 50);
        assert_eq!(decoded.late_drop_permille, 90);
        assert_eq!(decoded.jitter_p95_us, 1_850);
        assert_eq!(decoded.owd_gradient_ms_x10, -15);
        assert_eq!(decoded.echo_tx_timestamp_us, 0xDEAD_BEEF);
    }

    #[test]
    fn test_legacy_v2_packet_sets_protocol_mismatch_telemetry() {
        // Construct a valid 16-byte legacy 0xA4 packet with CRC-16 over bytes 0..14.
        let mut v2 = [0u8; 16];
        v2[0] = 0xA4;
        v2[1] = 0x08;
        let mut crc: u16 = 0xFFFF;
        for &b in &v2[..14] {
            crc ^= (b as u16) << 8;
            for _ in 0..8 {
                if (crc & 0x8000) != 0 {
                    crc = (crc << 1) ^ 0x1021;
                } else {
                    crc <<= 1;
                }
            }
        }
        v2[14..16].copy_from_slice(&crc.to_be_bytes());
        assert!(is_legacy_v2_packet(&v2));
        assert!(ParsedPacket::parse_and_decrypt(&mut v2.clone(), None).is_err());

        let telemetry = ClientTelemetry::default();
        assert!(!telemetry.protocol_mismatch.load(Ordering::Relaxed));
        if is_legacy_v2_packet(&v2) {
            telemetry.legacy_v2_packets.fetch_add(1, Ordering::Relaxed);
            telemetry.protocol_mismatch.store(true, Ordering::Relaxed);
        }
        assert_eq!(telemetry.legacy_v2_packets.load(Ordering::Relaxed), 1);
        assert!(telemetry.protocol_mismatch.load(Ordering::Relaxed));
    }

    #[test]
    fn test_native_5ms_and_10ms_opus_and_u16_red_decode() {
        use audioshare_protocol::opus_codec::{
            pack_opus_red_blob, unpack_opus_red_blob, OpusStreamEncoder, MAX_OPUS_RED_BYTES,
        };

        let mut enc = OpusStreamEncoder::new(320).expect("opus encoder");
        let mut dec = OpusStreamDecoder::new().expect("opus decoder");
        let mut tail = OpusDecodedTail::new();

        for (frame_size, expected_sf) in [
            (OpusFrameSize::Ms5, 2usize),
            (OpusFrameSize::Ms10, 4usize),
        ] {
            let samples = frame_size.stereo_samples();
            let mut pcm = vec![0.0f32; samples];
            for f in 0..frame_size.frames_per_channel() {
                let s = ((f as f32) * 0.08).sin() * 0.4;
                pcm[f * 2] = s;
                pcm[f * 2 + 1] = -s;
            }
            let mut encoded = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
            let enc_len = enc
                .encode_frame_f32(&pcm, frame_size, 320, &mut encoded)
                .expect("native opus encode");
            assert!(enc_len > 2 && enc_len <= MAX_OPUS_NATIVE_FRAME_BYTES);

            // Pack into u16 TAG_OPUS_RED blob and verify unpack preserves full payload.
            let mut red_blob = [0u8; MAX_OPUS_RED_BYTES];
            let red_len = pack_opus_red_blob(200, &[&encoded[..enc_len]], &mut red_blob)
                .expect("pack native opus red");
            let mut unpacked_len = 0usize;
            let mut unpacked_payload = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
            assert!(unpack_opus_red_blob(&red_blob[..red_len], |seq, payload| {
                assert_eq!(seq, 200);
                unpacked_len = payload.len();
                unpacked_payload[..payload.len()].copy_from_slice(payload);
            }));
            assert_eq!(unpacked_len, enc_len);

            // Decode via decode_opus_ring_slot and verify all subframes pop cleanly.
            let _ = dec.reset();
            tail.clear();
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_opus_ring_slot(
                &mut dec,
                200,
                &unpacked_payload[..unpacked_len],
                true,
                &mut tail,
                &mut out,
            ));
            for k in 1..expected_sf {
                let sk = 200u16.wrapping_add(k as u16);
                assert!(tail.has_seq(sk));
                assert_eq!(tail.pop_seq(sk, &mut out), Some(true));
            }
            assert!(!tail.has_seq(200u16.wrapping_add(expected_sf as u16)));
        }
    }

    #[test]
    fn test_hybrid_lpc_red_fec_healing_and_raised_cosine_boundary_blend() {
        use audioshare_protocol::lpc_lossless::{encode_lpc_red_subframe, MAX_LOSSLESS_SUBFRAME_BYTES};

        let mut seq_buf = ZeroJitterSequencer::new();
        let make_pcm = |sf_idx: usize| -> ([i16; SUBFRAME_STEREO_SAMPLES], [f32; SUBFRAME_STEREO_SAMPLES]) {
            let mut pi = [0i16; SUBFRAME_STEREO_SAMPLES];
            let mut pf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((sf_idx * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
                let l = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                let r = (t * 660.0 * std::f32::consts::TAU).sin() * 0.5;
                pi[i * 2] = (l * 32_767.0) as i16;
                pi[i * 2 + 1] = (r * 32_767.0) as i16;
                pf[i * 2] = (pi[i * 2] as f32) / 32_768.0;
                pf[i * 2 + 1] = (pi[i * 2 + 1] as f32) / 32_768.0;
            }
            (pi, pf)
        };

        let (_p0_i, p0_f) = make_pcm(0);
        let (p1_i, _p1_f) = make_pcm(1);
        let (p2_i, _p2_f) = make_pcm(2);
        let (_p3_i, p3_f) = make_pcm(3);

        // Primary slots 10 and 13 arrive; slots 11 (9-bit LPC-RED) and 12 (exact LPC-RED) are lost.
        seq_buf.push_primary(10, &p0_f);
        seq_buf.push_primary(13, &p3_f);

        let mut red_exact = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
        let exact_len = encode_lpc_red_subframe(&p2_i, None, MAX_LOSSLESS_SUBFRAME_BYTES + 2, &mut red_exact)
            .expect("exact lpc red");
        assert_eq!(red_exact[0], TAG_LPC_RED);
        assert_eq!(red_exact[1], 0);

        let mut red_9bit = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
        let q9_len = encode_lpc_red_subframe(&p1_i, None, 220, &mut red_9bit)
            .expect("9-bit lpc red");
        assert_eq!(red_9bit[0], TAG_LPC_RED);

        let mut slot_modes: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
        // Packet base_seq = 13 carries fec_n1 = slot 12 (exact) and fec_n2 = slot 11 (9-bit).
        heal_packet_fec_with_modes(
            13,
            10,
            &red_exact[..exact_len],
            &red_9bit[..q9_len],
            &seq_buf,
            Some(&mut slot_modes),
        );
        assert_eq!(slot_modes[12 & (RING_SLOTS - 1)], Some((12, CodecMode::StudioLosslessLpc)));
        assert_eq!(slot_modes[11 & (RING_SLOTS - 1)], Some((11, CodecMode::StudioLosslessLpc)));

        // Pop 10 (primary) -> 11 (LPC-RED) -> 12 (LPC-RED) -> 13 (primary) and verify click-free boundaries.
        let mut prev_tail = [0.0f32; 2];
        for (idx, expected_seq) in (10u16..=13).enumerate() {
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let st = seq_buf.pop_next(expected_seq, &mut out);
            if expected_seq == 11 || expected_seq == 12 {
                assert_eq!(st, STATUS_HEALED_BY_FEC);
            } else {
                assert_eq!(st, STATUS_PRIMARY_LOSSLESS);
            }
            if idx > 0 {
                let jump_l = (out[0] - prev_tail[0]).abs();
                let jump_r = (out[1] - prev_tail[1]).abs();
                assert!(
                    jump_l < 0.06 && jump_r < 0.06,
                    "boundary click at seq {expected_seq}: jump=({jump_l:.4}, {jump_r:.4})"
                );
            }
            prev_tail = [
                out[SUBFRAME_STEREO_SAMPLES - 2],
                out[SUBFRAME_STEREO_SAMPLES - 1],
            ];
        }
    }

    #[test]
    fn test_studio_dsp_primitives_vu_lr_snapshot_wav_and_ping_chime() {
        use audioshare_protocol::sync_and_eq::{ChannelRole, PingChimeGenerator};

        // 1. Stereo L/R VU peak packing
        let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            frame[i * 2] = 0.25;
            frame[i * 2 + 1] = -0.75;
        }
        let packed = vu_peak_lr_packed(&frame);
        assert_eq!(unpack_vu_lr(packed), (25, 75));

        // 2. AudioSnapshotRing WAV export
        let mut ring = AudioSnapshotRing::new();
        ring.push_subframe(&frame);
        let mut wav = Vec::new();
        ring.export_wav(&mut wav);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + SUBFRAME_STEREO_SAMPLES * 2);

        // 3. PingChimeGenerator honoring ChannelRole::LeftMono across Hann peak
        let mut chime = PingChimeGenerator::new();
        chime.trigger(ChannelRole::LeftMono);
        let mut max_l = 0u8;
        let mut max_r = 0u8;
        for _ in 0..72 {
            let mut silent = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            chime.mix_into_subframe(&mut silent);
            let (lp, rp) = unpack_vu_lr(vu_peak_lr_packed(&silent));
            max_l = max_l.max(lp);
            max_r = max_r.max(rp);
        }
        assert!((45..=50).contains(&max_l), "left chime peak={max_l}");
        assert_eq!(max_r, 0, "LeftMono chime must leave right channel silent");
    }

    #[test]
    fn test_trigger_channel_check_bumps_atomic_and_mixes_cleanly() {
        use audioshare_protocol::sync_and_eq::{ChannelCheckGenerator, ChannelRole};

        let telemetry = Arc::new(ClientTelemetry::new());
        telemetry
            .channel_role
            .store(ChannelRole::RightMono as u8, Ordering::Relaxed);
        let engine = ClientEngine {
            running: Arc::new(AtomicBool::new(false)),
            telemetry: Arc::clone(&telemetry),
            session_key: Arc::new(Mutex::new(None)),
            key_version: Arc::new(AtomicU64::new(0)),
            active_server_addr: Arc::new(Mutex::new(SocketAddr::from(([127, 0, 0, 1], 65530)))),
            pending_rebind_target: Arc::new(Mutex::new(None)),
            packet_trace: Arc::new(Mutex::new(PacketTraceRing::new())),
            audio_snapshot: Arc::new(Mutex::new(AudioSnapshotRing::new())),
            adb_bridge: None,
            rx_handle: None,
        };

        assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), 0);
        engine.trigger_channel_check();
        assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), 1);
        engine.trigger_channel_check();
        assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), 2);

        // Simulate RX loop trigger check + zero-alloc mix on the active role.
        let mut gen = ChannelCheckGenerator::new();
        let mut last_seq = 0u32;
        let cur_seq = telemetry.channel_check_trigger.load(Ordering::Acquire);
        assert_ne!(cur_seq, last_seq);
        last_seq = cur_seq;
        let role = ChannelRole::from_u8(telemetry.channel_role.load(Ordering::Relaxed));
        gen.trigger(role);

        let subframes = ChannelCheckGenerator::total_frames_for_role(role) / SUBFRAME_FRAMES;
        let mut max_l = 0u8;
        let mut max_r = 0u8;
        for _ in 0..subframes {
            let mut silent = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            gen.mix_into_subframe(&mut silent);
            let (lp, rp) = unpack_vu_lr(vu_peak_lr_packed(&silent));
            max_l = max_l.max(lp);
            max_r = max_r.max(rp);
        }
        assert!(!gen.is_active());
        assert_eq!(max_l, 0, "RightMono channel check must keep Left silent");
        assert!((40..=50).contains(&max_r), "RightMono peak={max_r}");
        assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), last_seq);
    }

    #[test]
    fn test_clock_loop_pause_tracker_releases_steady_post_recovery_excess() {
        let mut tracker = ClockLoopPauseTracker::default();
        // Genuine transient AP clump pauses for < 120 ticks (300 ms).
        for _ in 0..119 {
            assert!(tracker.should_pause(8.0, 8.0, 10.0, 4, false));
        }
        // Sustained steady excess in (pkt+2, 2*pkt+5] releases so resampler drains it.
        assert!(!tracker.should_pause(8.0, 8.0, 10.0, 4, false));
        assert!(!tracker.should_pause(8.0, 8.0, 9.5, 4, false));
        // Radio stall immediately re-pauses and resets counter.
        assert!(tracker.should_pause(8.0, 8.0, 10.0, 4, true));
        assert!(tracker.should_pause(8.0, 8.0, 10.0, 4, false));
    }

    #[test]
    fn test_clock_setpoint_anchor_does_not_ratchet_up_onto_steady_excess_above_floor() {
        let mut anchor = ClockSetpointAnchor::default();
        let mut resampler = ClockDriftResampler::new();
        let make = |obs: f32, raw_sp: f32, wm: f32| ClockAnchorSample {
            obs,
            raw_setpoint: raw_sp,
            base_setpoint: 9.0,
            wm_sf: wm,
            hal_burst_sf: 2.0,
            pkt_subframes: 4,
        };
        for _ in 0..224 {
            let _ = anchor.update(make(9.5, 9.5, 10.0), &mut resampler);
        }
        let base = anchor.update(make(9.5, 9.5, 10.0), &mut resampler).unwrap();
        assert!((base - 9.5).abs() < 1e-4);
        // Steady excess obs=19.0 while raw_setpoint stays at floor=9.5 must NOT lift anchor.
        for _ in 0..400 {
            let sp = anchor.update(make(19.0, 9.5, 10.0), &mut resampler).unwrap();
            assert!((sp - 9.5).abs() < 1e-4, "anchor ratcheted up to {sp}");
        }
    }

    #[test]
    fn test_clock_setpoint_anchor_tracks_expanded_cushion_without_deadzone_windup() {
        let mut anchor = ClockSetpointAnchor::default();
        let mut resampler = ClockDriftResampler::new();
        let make = |obs: f32, raw_sp: f32, wm: f32| ClockAnchorSample {
            obs,
            raw_setpoint: raw_sp,
            base_setpoint: 7.0,
            wm_sf: wm,
            hal_burst_sf: 2.0,
            pkt_subframes: 2,
        };
        for _ in 0..224 {
            let _ = anchor.update(make(15.5, 15.5, 16.0), &mut resampler);
        }
        let base = anchor.update(make(15.5, 15.5, 16.0), &mut resampler).unwrap();
        assert!((base - 15.5).abs() < 1e-4);
        // Cushion expands to 18.5 and queue depth settles at 17.8 (+2.3 above anchor,
        // within 2.5 sf of raw_setpoint; previously trapped in the <2.5 dead-zone
        // causing +285..+552 ppm windup).
        for _ in 0..199 {
            let a = anchor.update(make(17.8, 18.5, 19.0), &mut resampler).unwrap();
            assert!((a - 15.5).abs() < 1e-4);
        }
        let lifted = anchor.update(make(17.8, 18.5, 19.0), &mut resampler).unwrap();
        assert!((lifted - 17.8).abs() < 1e-3, "expected anchor to lift to 17.8, got {lifted}");
    }

    #[test]
    fn test_wifi_jitter_p95_floor_leaves_clean_wifi_unchanged_and_shields_clumpy_ap() {
        // Clean Wi-Fi (< 8 ms p95) stays at base_floor.
        assert_eq!(wifi_jitter_p95_floor(7.0, 0, 2), 7.0);
        assert_eq!(wifi_jitter_p95_floor(7.0, 5_000, 2), 7.0);
        // Clumpy AP (17.16 ms p95 = 6.86 sf) lifts floor to ~13.8 sf (~34.5 ms).
        let clumpy = wifi_jitter_p95_floor(7.0, 17_159, 2);
        assert!(
            (13.0..=15.0).contains(&clumpy),
            "expected ~13.8 sf for 17.16 ms p95, got {clumpy}"
        );
        // Extreme jitter is capped at 20.0 sf (50 ms).
        assert_eq!(wifi_jitter_p95_floor(7.0, 50_000, 2), 20.0);
    }

    #[test]
    fn test_decay_adaptive_cushion_synced_avoids_cliff_and_consolidates_clean_recovery() {
        // Low-FEC or scan-shield-active window caps step to avoid mid-song trim cliffs.
        let (next_low_fec, consolidate) =
            decay_adaptive_cushion_synced(60.0, 9.0, 5, false, 60.0, 0);
        assert!(!consolidate);
        assert!(
            (60.0 - next_low_fec) <= 0.41,
            "low-FEC decay step too steep: {}",
            60.0 - next_low_fec
        );
        // Sustained 100% clean Wi-Fi past stability hold consolidates large excess in one step.
        let (collapsed, consolidate) =
            decay_adaptive_cushion_synced(60.0, 9.0, 0, false, 60.0, 2);
        assert!(consolidate);
        assert_eq!(collapsed, 9.0);
        // Small excess (<= 6 sf) drains smoothly without consolidation trim.
        let (small_next, small_consolidate) =
            decay_adaptive_cushion_synced(13.0, 9.0, 0, false, 0.0, 3);
        assert!(!small_consolidate);
        assert!((13.0 - small_next) <= 0.51);
    }

    #[test]
    fn test_aaudio_silent_hal_downgrade_gets_double_buffered() {
        // Requesting LOW_LATENCY (normal_mixer_request = false) when HAL silently
        // downgrades to AAUDIO_PERFORMANCE_MODE_NONE (10) must double-buffer (2x burst).
        let eff_downgraded = aaudio_is_effective_normal_mixer(false, AAUDIO_PERFORMANCE_MODE_NONE_ID);
        assert!(eff_downgraded);
        let dbl = aaudio_should_double_buffer(eff_downgraded, false, Some(false), false);
        assert!(dbl);
        assert_eq!(aaudio_buffer_frames_for_profile(960, 3840, dbl), Some(1920));

        // Granted LOW_LATENCY (12) on non-BT large burst stays single-buffered (1x burst).
        let eff_ll = aaudio_is_effective_normal_mixer(false, 12);
        assert!(!eff_ll);
        let no_dbl = aaudio_should_double_buffer(eff_ll, false, Some(true), true);
        assert!(!no_dbl);
        assert_eq!(aaudio_buffer_frames_for_profile(960, 3840, no_dbl), Some(960));
    }

    #[test]
    fn test_stream_preset_and_force_rebind_telemetry_helpers() {
        let opts = ClientStartupOptions::default();
        assert_eq!(opts.latency_preset, StreamPreset::Balanced);
        assert_eq!(opts.initial_quality_cmd, 0);
        assert_eq!(opts.initial_bitrate_cmd, 0);

        let tel = ClientTelemetry::default();
        tel.set_stream_preset(StreamPreset::Gaming);
        assert_eq!(
            StreamPreset::from_u8(tel.latency_preset.load(Ordering::Relaxed)),
            StreamPreset::Gaming
        );
        assert!(tel.gaming_mode_hard_lock.load(Ordering::Relaxed));
        assert_eq!(
            tel.pending_gaming_lock_command.load(Ordering::Relaxed),
            StreamPreset::Gaming.to_requested_mode()
        );

        tel.set_stream_preset(StreamPreset::Audiophile);
        assert!(!tel.gaming_mode_hard_lock.load(Ordering::Relaxed));
        assert_eq!(
            tel.pending_gaming_lock_command.load(Ordering::Relaxed),
            StreamPreset::Audiophile.to_requested_mode()
        );

        assert_eq!(tel.force_rebind_seq.load(Ordering::Relaxed), 0);
        tel.request_socket_rebind();
        tel.request_socket_rebind();
        assert_eq!(tel.force_rebind_seq.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn test_plan_usb_handoff_target_wifi_to_adb_loopback() {
        let wifi_ip: IpAddr = "192.168.1.42".parse().unwrap();
        let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
        let adb_v6: IpAddr = "::1".parse().unwrap();

        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, adb_v4),
            Some(adb_v4)
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, adb_v6),
            Some(adb_v6)
        );
    }

    #[test]
    fn test_plan_usb_handoff_target_wifi_to_usb_tethering_subnet() {
        let wifi_ip: IpAddr = "192.168.1.42".parse().unwrap();
        let tether_192: IpAddr = "192.168.42.129".parse().unwrap();
        let tether_10: IpAddr = "10.0.12.1".parse().unwrap();
        let tether_172: IpAddr = "172.16.8.1".parse().unwrap();
        let tether_ula: IpAddr = "fd12:3456:789a::1".parse().unwrap();

        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, tether_192),
            Some(tether_192)
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, tether_10),
            Some(tether_10)
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, tether_172),
            Some(tether_172)
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, tether_ula),
            Some(tether_ula)
        );
    }

    #[test]
    fn test_plan_usb_handoff_target_already_on_usb_noop() {
        let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
        let adb_v6: IpAddr = "::1".parse().unwrap();
        let tether_gw: IpAddr = "192.168.42.129".parse().unwrap();
        let tether_peer: IpAddr = "192.168.42.1".parse().unwrap();

        // Already on ADB loopback -> no-op even if a tether candidate appears
        assert_eq!(ClientEngine::plan_usb_handoff_target(adb_v4, adb_v4), None);
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(adb_v4, tether_gw),
            None
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(adb_v6, adb_v4),
            None
        );
        // Already on the exact USB tether IP or same /24 USB tether subnet -> no-op
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(tether_gw, tether_gw),
            None
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(tether_gw, tether_peer),
            None
        );
    }

    #[test]
    fn test_plan_usb_handoff_target_rejects_invalid_and_non_private_ips() {
        let wifi_ip: IpAddr = "192.168.1.42".parse().unwrap();
        let invalid_candidates: [&str; 9] = [
            "0.0.0.0",
            "::",
            "224.0.0.1",
            "ff02::1",
            "255.255.255.255",
            "169.254.1.1",
            "8.8.8.8",
            "1.1.1.1",
            "2001:4860:4860::8888",
        ];
        for raw in invalid_candidates {
            let cand: IpAddr = raw.parse().unwrap();
            assert_eq!(
                ClientEngine::plan_usb_handoff_target(wifi_ip, cand),
                None,
                "expected invalid USB candidate {raw} to be rejected"
            );
        }

        // Unspecified or multicast current host is also rejected
        let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(
            ClientEngine::plan_usb_handoff_target("0.0.0.0".parse().unwrap(), adb_v4),
            None
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target("224.0.0.251".parse().unwrap(), adb_v4),
            None
        );
    }

    #[test]
    fn test_bh_pc_01_set_rebind_target_rejects_loopback_consistently() {
        let initial: SocketAddr = "10.255.255.1:65530".parse().unwrap();
        let mut client = ClientEngine::connect(ClientConfig {
            server_addr: initial,
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        })
        .expect("connect");

        let adb_v4: SocketAddr = "127.0.0.1:65530".parse().unwrap();
        let adb_v6: SocketAddr = "[::1]:65530".parse().unwrap();

        // Planning still recognizes ADB loopback for full AdbUdpBridge reconnects.
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(initial.ip(), adb_v4.ip()),
            Some(adb_v4.ip())
        );
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(initial.ip(), adb_v6.ip()),
            Some(adb_v6.ip())
        );

        // Direct UDP fast-rebind must reject loopback targets consistently.
        assert_eq!(client.set_rebind_target(adb_v4), None);
        assert_eq!(client.set_rebind_target(adb_v6), None);
        assert_eq!(
            client.telemetry.force_rebind_seq.load(Ordering::Acquire),
            0,
            "rejected loopback target must not trigger a spurious socket rebind"
        );
        assert_eq!(client.active_server_addr(), initial);
        client.stop();
    }

    #[test]
    fn test_bh_pc_02_set_rebind_target_succeeds_when_target_buffer_le_2_5() {
        let initial: SocketAddr = "10.255.255.1:65530".parse().unwrap();
        let usb_tether: SocketAddr = "192.168.42.129:65530".parse().unwrap();
        let mut client = ClientEngine::connect(ClientConfig {
            server_addr: initial,
            target_buffer_subframes: 2.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        })
        .expect("connect");

        // Let the RX loop start up cleanly before staging the USB handoff target.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(client.set_rebind_target(usb_tether), Some(usb_tether));

        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if client.active_server_addr() == usb_tether {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let active = client.active_server_addr();
        client.stop();
        assert_eq!(
            active, usb_tether,
            "set_rebind_target must not be dropped when target_buffer_subframes <= 2.5"
        );
    }

    #[test]
    fn test_bh_pc_03_immediate_set_rebind_target_after_connect_not_swallowed() {
        let initial: SocketAddr = "10.255.255.1:65530".parse().unwrap();
        let usb_tether: SocketAddr = "192.168.42.129:65530".parse().unwrap();
        for iter in 0..8 {
            let mut client = ClientEngine::connect(ClientConfig {
                server_addr: initial,
                target_buffer_subframes: 4.0,
                preamp_gain_db: 0.0,
            dolby_effects: false,
            })
            .expect("connect");

            // Invoke immediately with zero delay to catch the startup race.
            assert_eq!(client.set_rebind_target(usb_tether), Some(usb_tether));

            let deadline = Instant::now() + Duration::from_millis(600);
            while Instant::now() < deadline {
                if client.active_server_addr() == usb_tether {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let active = client.active_server_addr();
            client.stop();
            assert_eq!(
                active, usb_tether,
                "immediate set_rebind_target after connect() was swallowed on iteration {iter}"
            );
        }
    }

    #[test]
    fn test_bh_pc_05_failed_rebind_preserves_live_addr_and_success_commits_usb_link() {
        let wifi_addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();
        let ipv6_ula: SocketAddr = "[fd12:3456:789a::1]:65530".parse().unwrap();
        let usb_tether: SocketAddr = "192.168.42.129:65530".parse().unwrap();

        let mut config_addr = wifi_addr;
        let mut effective_addr = wifi_addr;
        let active_addr = Mutex::new(wifi_addr);
        let mut usb_link = false;
        let mut configured_floor = 6.0;
        let last_pkt_subframe_count = 2;
        let mut initial_wifi_floor = 12.0; // BT coex floor while on Wi-Fi
        let mut current_target = 14.0;

        // 1. Failed bind must NOT mutate server addresses, usb_link, floor, or target.
        let mut attempted_target = None;
        let err_res: std::io::Result<usize> = execute_udp_rebind(
            None,
            Some(ipv6_ula),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            last_pkt_subframe_count,
            &mut initial_wifi_floor,
            &mut current_target,
            None,
            1,
            |target| {
                attempted_target = Some(target);
                Err(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "simulated IPv6 disabled",
                ))
            },
        );
        assert!(err_res.is_err());
        assert_eq!(attempted_target, Some(ipv6_ula));
        assert_eq!(config_addr, wifi_addr);
        assert_eq!(effective_addr, wifi_addr);
        assert_eq!(*active_addr.lock().unwrap(), wifi_addr);
        assert!(!usb_link);
        assert_eq!(configured_floor, 6.0);
        assert_eq!(initial_wifi_floor, 12.0);
        assert_eq!(current_target, 14.0);

        // 2. Ordinary rebind (no staged USB target) preserves usb_link=false and BT floor.
        let roam_res = execute_udp_rebind(
            None,
            None,
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            last_pkt_subframe_count,
            &mut initial_wifi_floor,
            &mut current_target,
            None,
            2,
            |target| {
                assert_eq!(target, wifi_addr);
                Ok(7usize)
            },
        );
        assert_eq!(roam_res.unwrap(), 7);
        assert_eq!(config_addr, wifi_addr);
        assert_eq!(effective_addr, wifi_addr);
        assert!(!usb_link);
        assert_eq!(initial_wifi_floor, 12.0);
        assert_eq!(current_target, 14.0);

        // 3. Successful USB handoff bind commits all endpoints, flips usb_link=true,
        // applies USB floor, and clamps current_target into [6.0, USB_ADAPTIVE_MAX_SUBFRAMES].
        let ok_res = execute_udp_rebind(
            None,
            Some(usb_tether),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            last_pkt_subframe_count,
            &mut initial_wifi_floor,
            &mut current_target,
            None,
            3,
            |target| {
                assert_eq!(target, usb_tether);
                Ok(99usize)
            },
        );
        assert_eq!(ok_res.unwrap(), 99);
        assert_eq!(config_addr, usb_tether);
        assert_eq!(effective_addr, usb_tether);
        assert_eq!(*active_addr.lock().unwrap(), usb_tether);
        assert!(usb_link, "usb_link must become true after USB handoff bind");
        assert_eq!(configured_floor, USB_ADAPTIVE_MIN_SUBFRAMES);
        assert_eq!(
            initial_wifi_floor,
            USB_ADAPTIVE_MIN_SUBFRAMES,
            "initial_wifi_floor must drop to USB floor after USB handoff"
        );
        assert_eq!(current_target, USB_ADAPTIVE_MAX_SUBFRAMES);
    }

    #[test]
    fn test_rx_feedback_command_state_preserves_manual_override_and_rebound_live_prefs() {
        let startup = ClientStartupOptions {
            latency_preset: StreamPreset::Gaming,
            initial_quality_cmd: 3, // LowLatencyCompressed (matches Gaming)
            initial_bitrate_cmd: 31, // 160 kbps
            ..ClientStartupOptions::default()
        };
        let mut state = RxFeedbackCommandState::new(&startup);
        let tel = ClientTelemetry::default();

        // Initial preset heartbeat sends Gaming (43); draining initial_quality_cmd (3)
        // must not trip manual_quality_override.
        assert_eq!(
            state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(0)),
            Some(StreamPreset::Gaming.to_requested_mode())
        );
        state.on_command_taken(3);
        assert!(!state.manual_quality_override);
        state.on_command_taken(31);

        // Runtime manual switch to StudioLossless (2) and 320 kbps (33):
        state.on_command_taken(2);
        state.on_command_taken(33);
        assert!(state.manual_quality_override);

        // 2 s heartbeat must refresh gaming lock (41), NOT overwrite manual quality with 43.
        assert_eq!(
            state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(3)),
            Some(41)
        );

        // Socket rebind replays the live quality (2) and bitrate (33), not startup (3, 31).
        state.on_socket_rebound(&tel, StreamPreset::Gaming);
        assert_eq!(tel.pending_media_command.load(Ordering::Relaxed), 2);
        assert_eq!(tel.pending_bitrate_command.load(Ordering::Relaxed), 33);
        assert_eq!(
            state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(0)),
            Some(41)
        );

        // Explicitly applying a new preset clears the manual override.
        // Subsequent 2 s periodic heartbeats only refresh gaming-lock (40/41) so
        // they never overwrite a PC host-side Stream Feel change.
        state.on_command_taken(StreamPreset::Audiophile.to_requested_mode());
        assert!(!state.manual_quality_override);
        assert_eq!(state.active_quality_cmd, 0);
        assert_eq!(
            state.poll_heartbeat_command(false, StreamPreset::Audiophile, Duration::from_secs(3)),
            Some(40)
        );
        // Host-synced state suppresses echo back to the host.
        state.sync_from_host(StreamPreset::Gaming, true);
        assert_eq!(
            state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(0)),
            None
        );

        // Host-synced Audiophile (including 24-bit Lossless) must NOT emit a
        // synthetic `44` on socket rebind that would downgrade the host to 16-bit.
        state.sync_from_host(StreamPreset::Audiophile, false);
        state.on_socket_rebound(&tel, StreamPreset::Audiophile);
        assert_eq!(
            state.poll_heartbeat_command(false, StreamPreset::Audiophile, Duration::from_secs(0)),
            None
        );

        // Fresh default join (Balanced, gaming_lock=false) must NOT emit `40`
        // on initial connect so it never clobbers a host in Gaming preset.
        let mut fresh = RxFeedbackCommandState::new(&ClientStartupOptions::default());
        assert_eq!(
            fresh.poll_heartbeat_command(false, StreamPreset::Balanced, Duration::from_secs(0)),
            None
        );

        // Client-selected Audiophile (not host-synced) still refreshes on rebind.
        state.on_command_taken(StreamPreset::Audiophile.to_requested_mode());
        // Rebind on non-Balanced preset without override keeps bitrate (33) and lets preset refresh.
        tel.pending_media_command.store(0, Ordering::Relaxed);
        tel.pending_bitrate_command.store(0, Ordering::Relaxed);
        state.on_socket_rebound(&tel, StreamPreset::Audiophile);
        assert_eq!(tel.pending_media_command.load(Ordering::Relaxed), 0);
        assert_eq!(tel.pending_bitrate_command.load(Ordering::Relaxed), 33);
        assert_eq!(
            state.poll_heartbeat_command(false, StreamPreset::Audiophile, Duration::from_secs(0)),
            Some(StreamPreset::Audiophile.to_requested_mode())
        );
    }

    #[test]
    fn test_should_pause_clock_loop_pauses_on_ap_clump_but_allows_reordered_packet_and_drift() {
        // Normal steady-state updates without pausing.
        assert!(!should_pause_clock_loop(8.0, 8.0, 2.0, 4, false));
        assert!(!should_pause_clock_loop(8.0, 8.0, 6.0, 4, false));
        // Reordered/delayed single packet: fifo drained while net grew, total <= wm + pkt + 2.0 -> do NOT pause.
        assert!(!should_pause_clock_loop(10.6, 28.0, 12.0, 2, false));
        // Post-stall AP clump: fifo near wm AND net > pkt + 2.0 -> MUST pause & reset window.
        assert!(should_pause_clock_loop(8.0, 8.0, 6.5, 4, false));
        assert!(should_pause_clock_loop(28.0, 28.0, 10.0, 2, false));
        // Existing pause conditions remain active.
        assert!(should_pause_clock_loop(10.5, 8.0, 1.0, 4, false));
        assert!(should_pause_clock_loop(8.0, 8.0, 1.0, 4, true));
    }

    #[test]
    fn test_spike_cushion_with_hal_adds_headroom_only_above_18ms() {
        assert_eq!(spike_cushion_subframes_with_hal(8.0, 10_000.0, 8.0, 48.0), 8.0);
        assert_eq!(spike_cushion_subframes_with_hal(8.0, 17_999.0, 8.0, 48.0), 8.0);
        let bt_30ms = spike_cushion_subframes_with_hal(12.0, 30_000.0, 8.0, 48.0);
        assert!((bt_30ms - 21.0).abs() < 1e-4, "expected 21.0 sf, got {bt_30ms}");
        assert_eq!(spike_cushion_subframes_with_hal(12.0, 100_000.0, 8.0, 40.0), 40.0);
    }

    #[test]
    fn test_spike_hold_duration_extends_on_repeat_spikes_and_keeps_isolated_short() {
        let t0 = Instant::now();
        let mut last_spike: Option<Instant> = None;
        assert_eq!(
            spike_hold_duration(false, t0, &mut last_spike),
            Duration::from_millis(3_000)
        );
        let t1 = t0 + Duration::from_millis(2_500);
        assert_eq!(
            spike_hold_duration(false, t1, &mut last_spike),
            Duration::from_millis(6_000)
        );
        let t2 = t1 + Duration::from_secs(11);
        assert_eq!(
            spike_hold_duration(false, t2, &mut last_spike),
            Duration::from_millis(3_000)
        );
        assert_eq!(
            spike_hold_duration(true, t2 + Duration::from_secs(1), &mut last_spike),
            Duration::from_millis(3_000)
        );
        let t3 = t2 + Duration::from_secs(12);
        assert_eq!(
            spike_hold_duration(true, t3, &mut last_spike),
            Duration::from_millis(1_500)
        );
    }

    #[test]
    fn test_scan_shield_reported_active_during_decay_tail() {
        let now = Instant::now();
        let expired = now.checked_sub(Duration::from_secs(1));
        let active_until = Some(now + Duration::from_secs(5));
        assert!(is_scan_shield_reported_active(active_until, 0.0, now));
        assert!(is_scan_shield_reported_active(expired, 4.0, now));
        assert!(is_scan_shield_reported_active(None, 2.5, now));
        assert!(!is_scan_shield_reported_active(expired, 0.0, now));
        assert!(!is_scan_shield_reported_active(None, 0.0, now));
    }

    #[test]
    fn test_live_packet_trace_tracker_advances_send_ms_across_dtx_heartbeats() {
        let mut ring = PacketTraceRing::with_capacity(16);
        let mut tracker = LivePacketTraceTracker::default();

        tracker.record_packet(Some(&mut ring), 100, 4, CodecMode::OpusRld, 0.0);
        tracker.record_packet(Some(&mut ring), 104, 4, CodecMode::OpusRld, 10.0);
        tracker.record_packet(Some(&mut ring), 108, 0, CodecMode::SilenceHeartbeat, 210.0);
        tracker.reset_sequence_epoch();
        tracker.record_packet(Some(&mut ring), 108, 0, CodecMode::SilenceHeartbeat, 410.0);
        tracker.reset_sequence_epoch();
        tracker.record_packet(Some(&mut ring), 108, 0, CodecMode::SilenceHeartbeat, 610.0);
        tracker.reset_sequence_epoch();
        tracker.record_packet(Some(&mut ring), 108, 4, CodecMode::OpusRld, 700.0);
        tracker.record_packet(Some(&mut ring), 112, 4, CodecMode::OpusRld, 710.0);

        let entries: Vec<PacketTraceEntry> = ring.iter().copied().collect();
        assert_eq!(entries.len(), 7);
        assert!(
            entries[3].send_ms >= 400.0,
            "second heartbeat send_ms froze: {}",
            entries[3].send_ms
        );
        assert!(
            entries[4].send_ms > entries[3].send_ms,
            "third heartbeat send_ms did not advance: {} vs {}",
            entries[4].send_ms,
            entries[3].send_ms
        );
        assert!(
            entries[5].send_ms >= 690.0 && entries[6].send_ms > entries[5].send_ms,
            "resumed audio send_ms did not advance: {} -> {}",
            entries[5].send_ms,
            entries[6].send_ms
        );
    }

    #[test]
    fn test_bug01_heal_fec_slot_rejects_ring_slot_alias_beyond_window() {
        let mut sequencer = ZeroJitterSequencer::new();
        let next_play_seq: u16 = 10;
        let primary = [0.42f32; SUBFRAME_STEREO_SAMPLES];
        sequencer.push_primary(next_play_seq, &primary);

        let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
        let idx = (next_play_seq as usize) & (RING_SLOTS - 1);
        slot_codec_mode[idx] = Some((next_play_seq, CodecMode::StudioLosslessLpc));

        // Construct a valid 124-byte ADPCM FEC payload (all zeros decodes cleanly)
        // for an aliased sequence exactly RING_SLOTS ahead of next_play_seq.
        let aliased_seq = next_play_seq.wrapping_add(RING_SLOTS as u16);
        let fec_payload = [0u8; 124];
        heal_fec_slot(
            &sequencer,
            aliased_seq,
            next_play_seq,
            &fec_payload,
            Some(&mut slot_codec_mode),
        );

        assert!(
            sequencer.has_primary(next_play_seq),
            "heal_fec_slot must not clobber primary audio via RING_SLOTS aliasing"
        );
        assert_eq!(
            slot_codec_mode[idx],
            Some((next_play_seq, CodecMode::StudioLosslessLpc)),
            "heal_fec_slot must not overwrite slot_codec_mode via RING_SLOTS aliasing"
        );
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let status = sequencer.pop_next(next_play_seq, &mut out);
        assert_eq!(status, STATUS_PRIMARY_LOSSLESS);
        assert!((out[SUBFRAME_STEREO_SAMPLES - 1] - 0.42).abs() < 1e-4);
    }

    #[test]
    fn test_client01_should_accept_host_state_seq_rejects_replayed_seq_one() {
        // Initial connect (last_seq == 0) accepts seq=1 or any initial seq.
        assert!(should_accept_host_state_seq(0, 1));
        assert!(should_accept_host_state_seq(0, 5));

        // Normal monotonic progression is accepted.
        assert!(should_accept_host_state_seq(1, 2));
        assert!(should_accept_host_state_seq(2, 3));

        // Duplicate or older sequences—including replayed/delayed seq=1 during
        // active streaming when last_seq >= 2—must be rejected.
        assert!(!should_accept_host_state_seq(1, 1));
        assert!(!should_accept_host_state_seq(2, 1));
        assert!(!should_accept_host_state_seq(5, 1));
        assert!(!should_accept_host_state_seq(5, 4));
        assert!(!should_accept_host_state_seq(5, 5));

        // Wraparound across u32::MAX advances forward cleanly.
        assert!(should_accept_host_state_seq(u32::MAX, 1));
        assert!(!should_accept_host_state_seq(1, u32::MAX));

        // After a genuine reset to 0 (blackout / rebind / host-restart resync),
        // seq=1 from the restarted host is accepted again.
        assert!(should_accept_host_state_seq(0, 1));
    }

    #[test]
    fn test_client02_clear_superseded_host_sync_commands_prevents_ping_pong() {
        let tel = ClientTelemetry::default();

        // Simulate client connecting with Gaming preset + codec backend 21,
        // codec backend already popped, leaving stale pending_gaming_lock_command=43
        // and stale quality profile pending_media_command=3.
        tel.pending_gaming_lock_command.store(43, Ordering::Relaxed);
        tel.pending_media_command.store(3, Ordering::Relaxed);
        tel.pending_bitrate_command.store(33, Ordering::Relaxed);
        tel.pending_codec_backend_command.store(21, Ordering::Relaxed);

        let mut cmd_state = RxFeedbackCommandState::new(&ClientStartupOptions {
            latency_preset: StreamPreset::Gaming,
            initial_quality_cmd: 3,
            ..ClientStartupOptions::default()
        });

        // Authoritative ASULHST3 arrives with (Balanced, gaming_lock=false).
        tel.latency_preset
            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
        tel.gaming_mode_hard_lock.store(false, Ordering::Relaxed);
        clear_superseded_host_sync_commands(&tel);
        cmd_state.sync_from_host(StreamPreset::Balanced, false);

        assert_eq!(tel.pending_gaming_lock_command.load(Ordering::Relaxed), 0);
        assert_eq!(tel.pending_media_command.load(Ordering::Relaxed), 0);
        // Unrelated bitrate & codec backend slots are untouched.
        assert_eq!(tel.pending_bitrate_command.load(Ordering::Relaxed), 33);
        assert_eq!(
            tel.pending_codec_backend_command.load(Ordering::Relaxed),
            21
        );

        // Next heartbeat must NOT emit a ping-pong preset command.
        assert_eq!(
            cmd_state.poll_heartbeat_command(false, StreamPreset::Balanced, Duration::from_secs(0)),
            None
        );

        // Profile/preset commands in pending_media_command (1..=5 and 40..=44) are cleared.
        for cmd in (1u8..=5).chain(40u8..=44) {
            tel.pending_media_command.store(cmd, Ordering::Relaxed);
            clear_superseded_host_sync_commands(&tel);
            assert_eq!(
                tel.pending_media_command.load(Ordering::Relaxed),
                0,
                "expected profile/preset media cmd {cmd} to be cleared"
            );
        }

        // Non-profile commands in pending_media_command (transport 10..=12, codec 20/21)
        // must NOT be cleared by ASULHST3 sync.
        for cmd in [10u8, 11, 12, 20, 21] {
            tel.pending_media_command.store(cmd, Ordering::Relaxed);
            clear_superseded_host_sync_commands(&tel);
            assert_eq!(
                tel.pending_media_command.load(Ordering::Relaxed),
                cmd,
                "expected non-profile media cmd {cmd} to be preserved"
            );
        }
    }

    #[test]
    fn test_client03_should_hold_opus_red_slot_prevents_refill_poll_busy_spin() {
        // RED-only ring slot with calm OWD gradient (<= 20) must be held so
        // refill_poll mirrors the refill loop and sleeps in wait_udp_readable.
        assert!(should_hold_opus_red_slot(false, true, true, 0));
        assert!(should_hold_opus_red_slot(false, true, true, 20));

        // Rising OWD ramp (> 20) pops bit-exact Opus RED immediately.
        assert!(!should_hold_opus_red_slot(false, true, true, 21));

        // Primary Opus packet (from_red == false) or already-decoded opus_tail
        // must never be held.
        assert!(!should_hold_opus_red_slot(false, true, false, 0));
        assert!(!should_hold_opus_red_slot(true, true, true, 0));
        assert!(!should_hold_opus_red_slot(false, false, true, 0));

        // Verify the exact refill_poll decision: with FIFO above emergency PLC
        // watermark and missing_delta < in_flight_wait, holding RED makes
        // has_primary_now == false -> should_hold_missing_slot == true (sleep, no spin).
        let hold_red = should_hold_opus_red_slot(false, true, true, 10);
        let has_primary_now = false || (true && !hold_red);
        assert!(should_hold_missing_slot(
            !has_primary_now,
            2400, // fifo_avail above plc watermark
            960,  // plc watermark
            2,    // missing_delta < in_flight_wait
            6,    // in_flight_wait
        ));
    }

    #[test]
    fn test_client04_snap_trim_target_to_packet_boundary_aligns_native_opus() {
        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];

        // Native 10 ms (4-sf) Opus packets at 100, 104, 108, 112, 116, 120 (latest_rx_seq = 123).
        for base in [100u16, 104, 108, 112, 116, 120] {
            let idx = (base as usize) & (RING_SLOTS - 1);
            opus_ring[idx].seq = Some(base);
            opus_ring[idx].len = 40;
        }
        let latest_rx_seq = 123u16;

        // Mid-frame trim target 110 snaps forward to populated boundary 112.
        assert_eq!(
            snap_trim_target_to_packet_boundary(100, 110, latest_rx_seq, &sequencer, &opus_ring),
            112
        );
        // Already-aligned boundary 108 stays 108.
        assert_eq!(
            snap_trim_target_to_packet_boundary(100, 108, latest_rx_seq, &sequencer, &opus_ring),
            108
        );
        // Mid-frame target inside the final packet (121 in 120..=123) snaps back to 120
        // rather than skipping past latest_rx_seq or landing on an empty slot.
        assert_eq!(
            snap_trim_target_to_packet_boundary(100, 121, latest_rx_seq, &sequencer, &opus_ring),
            120
        );
        // Full live-edge trim (keep == 0 -> target == latest_rx_seq + 1 == 124) stays 124.
        assert_eq!(
            snap_trim_target_to_packet_boundary(100, 124, latest_rx_seq, &sequencer, &opus_ring),
            124
        );

        // Native 5 ms (2-sf) Opus across u16 wraparound: 65534, 0, 2 (latest_rx_seq = 3).
        let mut wrap_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
        for base in [65534u16, 0, 2] {
            let idx = (base as usize) & (RING_SLOTS - 1);
            wrap_ring[idx].seq = Some(base);
            wrap_ring[idx].len = 24;
        }
        assert_eq!(
            snap_trim_target_to_packet_boundary(65530, 65535, 3, &sequencer, &wrap_ring),
            0
        );

        // Lossless 1-sf sequencer slots are already populated at every seq, so target is unchanged.
        let pcm_seq = ZeroJitterSequencer::new();
        let frame = [0.1f32; SUBFRAME_STEREO_SAMPLES];
        for s in 100u16..=123 {
            pcm_seq.push_primary(s, &frame);
        }
        let empty_opus = vec![OpusPacketSlot::default(); RING_SLOTS];
        assert_eq!(
            snap_trim_target_to_packet_boundary(100, 110, 123, &pcm_seq, &empty_opus),
            110
        );
    }

    #[test]
    fn r2_client_01_native_opus_late_drop_counts_full_span_and_clears_missed_ring() {
        // Native 10 ms (4 sf) Opus packet at seq 100..=103 arriving when next_play_seq == 104.
        let mut window = LossWindow::default();
        let mut tracker = LateDropCushionTracker::new();
        for seq in 100u16..104 {
            tracker.record_played_concealed(seq);
        }
        let (dropped, max_late) =
            account_late_primary_entry(100, 104, 4, &mut window, &mut tracker);
        assert_eq!(dropped, 4);
        assert_eq!(max_late, 4);
        // Every covered slot in missed_ring must now be consumed (no leak).
        for seq in 100u16..104 {
            assert_eq!(tracker.consume_missed_late_arrival(seq, 104), None);
        }
        for _ in 0..96 {
            window.record_primary();
        }
        window.close();
        assert_eq!(window.last_late_drop_permille(), 40);

        // Partial overlap across u16 wraparound: native 4-sf packet at 65534..=1, playhead at 0.
        let mut wrap_window = LossWindow::default();
        let mut wrap_tracker = LateDropCushionTracker::new();
        wrap_tracker.record_played_concealed(65534);
        wrap_tracker.record_played_concealed(65535);
        let (wrap_dropped, wrap_max_late) =
            account_late_primary_entry(65534, 0, 4, &mut wrap_window, &mut wrap_tracker);
        assert_eq!(wrap_dropped, 2);
        assert_eq!(wrap_max_late, 2);
        assert_eq!(wrap_tracker.consume_missed_late_arrival(65534, 0), None);
        assert_eq!(wrap_tracker.consume_missed_late_arrival(65535, 0), None);

        // Native 5 ms (2 sf) Opus packet at seq 20..=21 when playhead is at 23.
        let mut w5 = LossWindow::default();
        let mut t5 = LateDropCushionTracker::new();
        t5.record_played_concealed(20);
        t5.record_played_concealed(21);
        let (d5, m5) = account_late_primary_entry(20, 23, 2, &mut w5, &mut t5);
        assert_eq!(d5, 2);
        assert_eq!(m5, 3);
        assert_eq!(t5.consume_missed_late_arrival(20, 23), None);
        assert_eq!(t5.consume_missed_late_arrival(21, 23), None);
    }

    #[test]
    fn r2_client_02_heartbeat_cas_does_not_clobber_concurrent_stream_preset() {
        let telemetry = ClientTelemetry::new();
        let mut cmd_state = RxFeedbackCommandState::new(&ClientStartupOptions::default());

        // Seed Balanced state on first connect.
        assert!(!try_queue_heartbeat_command(
            &mut cmd_state,
            &telemetry.pending_gaming_lock_command,
            false,
            StreamPreset::Balanced,
            Duration::from_secs(0),
        ));
        assert_eq!(telemetry.pending_gaming_lock_command.load(Ordering::Acquire), 0);

        // Simulate TOCTOU race: UI calls `set_stream_preset(StreamPreset::Gaming)` (cmd 42)
        // after RX saw 0 and polled heartbeat `40`, right before CAS install.
        telemetry.set_stream_preset(StreamPreset::Gaming);
        assert!(!try_install_heartbeat_command(
            &telemetry.pending_gaming_lock_command,
            40,
        ));
        // Concurrent user preset command 42 must survive intact.
        assert_eq!(
            telemetry.pending_gaming_lock_command.load(Ordering::Acquire),
            StreamPreset::Gaming.to_requested_mode()
        );

        // When slot is empty (0), 2 s heartbeat CAS succeeds and installs 40.
        telemetry.pending_gaming_lock_command.store(0, Ordering::Release);
        assert!(try_queue_heartbeat_command(
            &mut cmd_state,
            &telemetry.pending_gaming_lock_command,
            false,
            StreamPreset::Balanced,
            Duration::from_secs(2),
        ));
        assert_eq!(telemetry.pending_gaming_lock_command.load(Ordering::Acquire), 40);
    }

    #[test]
    fn r2_client_04_audio_snapshot_batch_flushes_at_16_and_on_explicit_flush() {
        let ring = Mutex::new(AudioSnapshotRing::new());
        let mut batch = AudioSnapshotBatch::new();
        let frame = [0.25f32; SUBFRAME_STEREO_SAMPLES];

        // Pushing 15 subframes stays buffered locally (0 mutex writes).
        for _ in 0..(AUDIO_SNAPSHOT_BATCH_SIZE - 1) {
            batch.push(&frame, &ring);
        }
        assert_eq!(ring.lock().unwrap().len_samples(), 0);

        // 16th subframe triggers automatic batch flush into the ring.
        batch.push(&frame, &ring);
        assert_eq!(
            ring.lock().unwrap().len_samples(),
            AUDIO_SNAPSHOT_BATCH_SIZE * SUBFRAME_STEREO_SAMPLES
        );

        // Partial batch flushes cleanly on explicit flush (DTX / feedback / exit).
        batch.push(&frame, &ring);
        batch.push(&frame, &ring);
        assert_eq!(
            ring.lock().unwrap().len_samples(),
            AUDIO_SNAPSHOT_BATCH_SIZE * SUBFRAME_STEREO_SAMPLES
        );
        batch.flush(&ring);
        assert_eq!(
            ring.lock().unwrap().len_samples(),
            (AUDIO_SNAPSHOT_BATCH_SIZE + 2) * SUBFRAME_STEREO_SAMPLES
        );

        // Under lock contention (simulated WAV export), batch never blocks and drops cleanly when full.
        let held = ring.lock().unwrap();
        for _ in 0..AUDIO_SNAPSHOT_BATCH_SIZE {
            batch.push(&frame, &ring);
        }
        drop(held);
        assert_eq!(
            ring.lock().unwrap().len_samples(),
            (AUDIO_SNAPSHOT_BATCH_SIZE + 2) * SUBFRAME_STEREO_SAMPLES
        );
    }

    #[test]
    fn r2_client_04_skip_udp_poll_when_outbound_commands_pending_and_drain_terminates() {
        let telemetry = ClientTelemetry::new();
        assert!(!has_pending_outbound_commands(&telemetry));
        assert!(should_poll_udp_socket(false, has_pending_outbound_commands(&telemetry)));

        // Queue 3 simultaneous outbound commands (startup / post-rebind burst).
        telemetry.pending_media_command.store(2, Ordering::Relaxed);
        telemetry.pending_bitrate_command.store(32, Ordering::Relaxed);
        telemetry.pending_gaming_lock_command.store(42, Ordering::Release);

        let mut drained = Vec::new();
        let mut passes = 0usize;
        while has_pending_outbound_commands(&telemetry) {
            assert!(!should_poll_udp_socket(
                false,
                has_pending_outbound_commands(&telemetry)
            ));
            let cmd = take_pending_command(
                &telemetry.pending_media_command,
                &telemetry.pending_bitrate_command,
                &telemetry.pending_codec_backend_command,
                &telemetry.pending_gaming_lock_command,
            );
            assert_ne!(cmd, 0);
            drained.push(cmd);
            passes += 1;
            assert!(passes <= 4, "pending command drain must terminate in <= 4 passes");
        }
        assert_eq!(drained, vec![2, 32, 42]);
        // Once drained, UDP poll resumes immediately (zero busy-spin).
        assert!(should_poll_udp_socket(false, has_pending_outbound_commands(&telemetry)));
    }

    #[test]
    fn test_p2_client_bug01_diagnostic_tones_play_during_dtx_standby_without_advancing_playhead() {
        use audioshare_protocol::sync_and_eq::{
            ChannelCheckGenerator, ChannelRole, PingChimeGenerator,
        };

        let telemetry = ClientTelemetry::new();
        telemetry.server_dtx_silent.store(true, Ordering::Relaxed);
        telemetry
            .channel_role
            .store(ChannelRole::Stereo as u8, Ordering::Relaxed);

        let mut ping_chime = PingChimeGenerator::new();
        let mut channel_check = ChannelCheckGenerator::new();
        let mut last_channel_check_seq = 0u32;
        let mut resampler = ClockDriftResampler::new();
        let mut resampled_out = vec![0.0f32; 4096];
        let burst_fifo = BurstDecouplerRing::new();
        let one_subframe_samples = resampler.subframes_to_samples(1);
        let fifo_watermark = resampler.subframes_to_samples(6);
        let mut last_pushed_sample = [0.0f32; 2];

        // 1. Trigger ping chime during Smart DTX silence.
        telemetry.ping_chime_trigger.store(true, Ordering::Release);
        let pushed_sf = refill_diagnostic_tones_during_standby(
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
        );
        assert!(pushed_sf >= 1, "ping chime must synthesize subframes during DTX silence");
        assert!(
            !telemetry.ping_chime_trigger.load(Ordering::Acquire),
            "ping_chime_trigger must be consumed during DTX silence so no stale chime fires later"
        );
        assert!(burst_fifo.available_samples() >= one_subframe_samples);

        // Drain the entire chime across simulated audio callbacks and verify non-zero energy + VU reset.
        let mut peak_abs = 0.0f32;
        let mut saw_nonzero_vu = false;
        let mut drain_buf = vec![0.0f32; one_subframe_samples];
        let mut dither_rng = 1u32;
        for _ in 0..200 {
            if telemetry.client_vu_peak_pct.load(Ordering::Relaxed) > 0 {
                saw_nonzero_vu = true;
            }
            while burst_fifo.available_samples() >= one_subframe_samples {
                let _ = burst_fifo.pop_exact_or_dither(&mut drain_buf, &mut dither_rng);
                for &s in &drain_buf {
                    peak_abs = peak_abs.max(s.abs());
                }
            }
            let _ = refill_diagnostic_tones_during_standby(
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
            );
            if !ping_chime.is_active() && burst_fifo.available_samples() < one_subframe_samples {
                break;
            }
        }
        assert!(peak_abs > 0.05, "expected audible ping chime energy, got peak={peak_abs}");
        assert!(saw_nonzero_vu, "VU meter must respond to diagnostic chime during DTX");
        assert!(!ping_chime.is_active(), "ping chime must complete cleanly");
        assert_eq!(
            telemetry.client_vu_peak_pct.load(Ordering::Relaxed),
            0,
            "VU meter must reset to 0 after diagnostic tone finishes in silence"
        );

        // 2. Trigger channel check during DTX silence and verify trigger consumption + output.
        telemetry
            .channel_check_trigger
            .fetch_add(1, Ordering::AcqRel);
        let check_sf = refill_diagnostic_tones_during_standby(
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
        );
        assert!(check_sf >= 1, "channel check must synthesize subframes during DTX silence");
        assert_eq!(
            last_channel_check_seq,
            telemetry.channel_check_trigger.load(Ordering::Acquire),
            "channel_check_trigger must be consumed during DTX silence"
        );
        assert!(channel_check.is_active());
    }

    #[test]
    fn test_p2_client_bug02_output_reopen_resets_resampler_filter_state() {
        // 1. Rate-change reopen (44.1 kHz -> 48 kHz)
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(44_100);
        let hot = [0.9f32; SUBFRAME_STEREO_SAMPLES];
        let mut out = vec![0.0f32; 4096];
        for _ in 0..4 {
            let _ = resampler.process(&hot, &mut out);
        }

        resampler.set_output_sample_rate(48_000);
        reset_resampler_on_output_reopen(&mut resampler);

        let zeros = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let written = resampler.process(&zeros, &mut out);
        assert!(written > 0);
        let max_leak = out[..written * 2]
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_leak < 1e-6,
            "stale pre-reopen audio leaked after rate-change reopen: {max_leak}"
        );

        // 2. Same-rate reopen (44.1 kHz -> 44.1 kHz, where set_output_sample_rate is a no-op)
        let mut resampler_same = ClockDriftResampler::new();
        resampler_same.set_output_sample_rate(44_100);
        for _ in 0..4 {
            let _ = resampler_same.process(&hot, &mut out);
        }
        resampler_same.set_output_sample_rate(44_100);
        reset_resampler_on_output_reopen(&mut resampler_same);

        let written_same = resampler_same.process(&zeros, &mut out);
        assert!(written_same > 0);
        let max_leak_same = out[..written_same * 2]
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_leak_same < 1e-6,
            "stale pre-reopen biquad/delay energy leaked after same-rate reopen: {max_leak_same}"
        );
    }

    #[test]
    fn test_p2_client_bug03_usb_handoff_applies_usb_floor_and_clamps_target() {
        let wifi_addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();
        let usb_addr: SocketAddr = "192.168.42.129:65530".parse().unwrap();

        // Case A: High Wi-Fi floor (14.0 sf) and elevated target (18.0 sf) must drop to USB floor (6.0) and cap target at 12.0.
        let mut config_addr = wifi_addr;
        let mut effective_addr = wifi_addr;
        let active_addr = Mutex::new(wifi_addr);
        let mut usb_link = false;
        let mut configured_floor = 14.0;
        let mut initial_wifi_floor = 14.0;
        let mut current_target = 18.0;
        let _ = execute_udp_rebind(
            None,
            Some(usb_addr),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            1,
            &mut initial_wifi_floor,
            &mut current_target,
            None,
            1,
            |_| Ok(1usize),
        )
        .unwrap();
        assert!(usb_link);
        assert_eq!(configured_floor, USB_ADAPTIVE_MIN_SUBFRAMES);
        assert_eq!(initial_wifi_floor, USB_ADAPTIVE_MIN_SUBFRAMES);
        assert_eq!(current_target, USB_ADAPTIVE_MAX_SUBFRAMES);

        // Case B: Low target (4.0 sf) clamps up to USB_ADAPTIVE_MIN_SUBFRAMES (6.0 sf).
        let mut config_addr_b = wifi_addr;
        let mut effective_addr_b = wifi_addr;
        let active_addr_b = Mutex::new(wifi_addr);
        let mut usb_link_b = false;
        let mut configured_floor_b = 10.0;
        let mut initial_wifi_floor_b = 10.0;
        let mut current_target_b = 4.0;
        let _ = execute_udp_rebind(
            None,
            Some(usb_addr),
            &mut config_addr_b,
            &mut effective_addr_b,
            &active_addr_b,
            &mut usb_link_b,
            &mut configured_floor_b,
            2,
            &mut initial_wifi_floor_b,
            &mut current_target_b,
            None,
            2,
            |_| Ok(2usize),
        )
        .unwrap();
        assert!(usb_link_b);
        assert_eq!(configured_floor_b, USB_ADAPTIVE_MIN_SUBFRAMES);
        assert_eq!(initial_wifi_floor_b, USB_ADAPTIVE_MIN_SUBFRAMES);
        assert_eq!(current_target_b, USB_ADAPTIVE_MIN_SUBFRAMES);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_p2_client_bug04_u16_and_f64_non_finite_samples_map_to_silence() {
        let mut rng = 1u32;
        assert_eq!(quantize_f32_to_u16_tpdf(f32::NAN, &mut rng), 32768);
        assert_eq!(quantize_f32_to_u16_tpdf(f32::INFINITY, &mut rng), 32768);
        assert_eq!(quantize_f32_to_u16_tpdf(f32::NEG_INFINITY, &mut rng), 32768);

        let mid = quantize_f32_to_u16_tpdf(0.0, &mut rng);
        assert!((32767..=32769).contains(&mid), "0.0 should quantize near 32768, got {mid}");

        assert_eq!(quantize_f32_to_f64_clamped(f32::NAN, &mut rng), 0.0);
        assert_eq!(quantize_f32_to_f64_clamped(f32::INFINITY, &mut rng), 0.0);
        assert_eq!(quantize_f32_to_f64_clamped(f32::NEG_INFINITY, &mut rng), 0.0);
        assert_eq!(quantize_f32_to_f64_clamped(0.5, &mut rng), 0.5);
        assert_eq!(quantize_f32_to_f64_clamped(2.0, &mut rng), 1.0);
        assert_eq!(quantize_f32_to_f64_clamped(-2.0, &mut rng), -1.0);
    }

    #[test]
    fn test_p3_owd_tracker_select_nth_matches_full_sort_across_sizes() {
        for sample_count in [1usize, 2, 3, 19, 20, 63, 64, 90] {
            let mut tracker = OwdTracker::new();
            let mut rx = 1_000_000u32;
            let mut tx = 500_000u32;
            assert_eq!(tracker.observe(rx, tx, true), None);

            let mut ring = [0u16; 64];
            let mut write = 0usize;
            let mut count = 0usize;
            for i in 0..sample_count {
                // Pseudo-random jitter pattern with duplicates and spikes.
                let jitter = ((i * 7919 + 104_729) % 12_000) as u32;
                rx = rx.wrapping_add(2_500 + jitter);
                tx = tx.wrapping_add(2_500);
                let delta = tracker.observe(rx, tx, true).expect("delta");
                assert_eq!(delta, jitter);
                ring[write] = delta.min(u16::MAX as u32) as u16;
                write = (write + 1) & 63;
                count = (count + 1).min(64);
            }
            tracker.close_window();

            let mut expected = ring[..count].to_vec();
            expected.sort_unstable();
            let idx = (((count * 95).saturating_sub(1)) / 100).min(count - 1);
            assert_eq!(
                tracker.last_jitter_p95_us(),
                expected[idx],
                "p95 mismatch for sample_count={sample_count}"
            );
        }
    }

    #[test]
    fn test_p3_tpdf_dither_and_quantize_bounds_and_edge_cases() {
        let mut rng_opt = 0x9E37_79B9u32;
        let mut rng_ref = 0x9E37_79B9u32;
        let mut sum = 0.0f64;
        for _ in 0..10_000 {
            let d = next_tpdf_lsb(&mut rng_opt);
            assert!(
                (-1.0..=1.0).contains(&d),
                "TPDF dither must stay in [-1.0, +1.0], got {d}"
            );
            sum += f64::from(d);

            // Reference two-step uniform sum
            let mut x = rng_ref;
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            rng_ref = x.max(1);
            assert_eq!(rng_opt, rng_ref);
            let r1 = ((x & 0xFFFF) as f32) * (1.0 / 65535.0) - 0.5;
            let r2 = (((x >> 16) & 0xFFFF) as f32) * (1.0 / 65535.0) - 0.5;
            assert!((d - (r1 + r2)).abs() <= 1e-6);
        }
        assert!((sum / 10_000.0).abs() < 0.02, "TPDF mean should be ~0");

        let mut rng = 0x243F_6A88u32;
        assert_eq!(quantize_f32_to_i16_tpdf(f32::NAN, &mut rng), 0);
        assert!(quantize_f32_to_i16_tpdf(f32::INFINITY, &mut rng) >= 32766);
        assert!(quantize_f32_to_i16_tpdf(f32::NEG_INFINITY, &mut rng) <= -32766);
        assert!(quantize_f32_to_i16_tpdf(2.5, &mut rng) >= 32766);
        assert!(quantize_f32_to_i16_tpdf(-2.5, &mut rng) <= -32766);
        assert!(quantize_f32_to_i16_tpdf(0.0, &mut rng).abs() <= 1);

        #[cfg(not(target_os = "android"))]
        {
            assert_eq!(quantize_f32_to_u16_tpdf(f32::NAN, &mut rng), 32768);
            assert_eq!(quantize_f32_to_u16_tpdf(f32::INFINITY, &mut rng), 32768);
            assert_eq!(quantize_f32_to_u16_tpdf(f32::NEG_INFINITY, &mut rng), 32768);
            assert!(quantize_f32_to_u16_tpdf(2.5, &mut rng) >= 65534);
            assert!(quantize_f32_to_u16_tpdf(-2.5, &mut rng) <= 2);
        }
    }

    #[test]
    fn test_p3_apply_host_volume_settled_and_ramping_bit_exact() {
        fn ref_apply_host_volume(samples: &mut [f32], smoothed: &mut f32, target: f32) {
            if (target - 1.0).abs() <= 0.005 && (*smoothed - 1.0).abs() <= 0.001 {
                *smoothed = 1.0;
                return;
            }
            for frame in samples.as_chunks_mut::<2>().0 {
                *smoothed += 0.01 * (target - *smoothed);
                if (*smoothed - target).abs() <= 1e-5 {
                    *smoothed = target;
                }
                frame[0] *= *smoothed;
                frame[1] *= *smoothed;
            }
        }

        let cases = [
            (0.5f32, 0.5f32, 240usize),
            (0.5 + 9e-6, 0.5, 240),
            (0.0, 0.0, 240),
            (1.0, 1.0, 240),
            (1.0, 0.25, 240),
            (0.25, 0.75, 241), // odd trailing sample untouched
            (0.75, 0.75, 241), // settled odd trailing sample untouched
        ];
        for (init_s, target, len) in cases {
            let mut a: Vec<f32> = (0..len).map(|i| ((i as f32) * 0.013).sin()).collect();
            let mut b = a.clone();
            let mut sa = init_s;
            let mut sb = init_s;
            apply_host_volume(&mut a, &mut sa, target);
            ref_apply_host_volume(&mut b, &mut sb, target);
            assert_eq!(sa.to_bits(), sb.to_bits(), "smoothed mismatch for ({init_s}, {target}, {len})");
            for (i, (&xa, &xb)) in a.iter().zip(b.iter()).enumerate() {
                assert_eq!(
                    xa.to_bits(),
                    xb.to_bits(),
                    "sample[{i}] mismatch for ({init_s}, {target}, {len})"
                );
            }
        }
    }

    #[test]
    fn test_p3_decode_raw_pcm16_rail_blowup_and_i16_mic_downmix() {
        // 1. decode_raw_pcm16_payload bit-exact across extremes
        let mut raw = [0u8; SUBFRAME_STEREO_SAMPLES * 2];
        let mut expected = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            let s: i16 = match i % 5 {
                0 => i16::MIN,
                1 => i16::MAX,
                2 => 0,
                3 => -16384,
                _ => 12345,
            };
            raw[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
            expected[i] = (s as f32) * (1.0 / 32768.0);
        }
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_raw_pcm16_payload(&raw, &mut out));
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            assert_eq!(out[i].to_bits(), expected[i].to_bits());
        }

        // 2. opus_post_plc_rail_blowup threshold checks (3+3 false, 4 on L or R true)
        let mut sf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..3 {
            sf[i * 2] = 0.999;
            sf[i * 2 + 1] = -0.999;
        }
        assert!(!opus_post_plc_rail_blowup(&sf));
        sf[6] = 1.0;
        assert!(opus_post_plc_rail_blowup(&sf));
        sf[6] = 0.0;
        sf[7] = -1.0;
        assert!(opus_post_plc_rail_blowup(&sf));

        // 3. convert_i16_to_mono_f32 (mono & stereo)
        let stereo_i16 = [32767i16, -32767, 16384, 16384, -32768, -32768];
        let mut mono_out = [0.0f32; 3];
        convert_i16_to_mono_f32(&stereo_i16, 2, &mut mono_out);
        assert_eq!(mono_out[0], 0.0);
        assert!((mono_out[1] - 0.5).abs() < 1e-6);
        assert!((mono_out[2] + 1.0).abs() < 1e-6);

        let mono_i16 = [0i16, 16384, -32768];
        convert_i16_to_mono_f32(&mono_i16, 1, &mut mono_out);
        assert_eq!(mono_out[0], 0.0);
        assert!((mono_out[1] - 0.5).abs() < 1e-6);
        assert!((mono_out[2] + 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_p3_packet_trace_ring_push_slice_equivalence() {
        let make_entry = |seq: u16| PacketTraceEntry {
            seq,
            send_ms: f64::from(seq) * 2.5,
            arrival_ms: f64::from(seq) * 2.5 + 1.0,
            lost: seq.is_multiple_of(7),
            subframes: 2,
            codec_mode: CodecMode::OpusRld,
        };

        for cap in [1usize, 4, 8, 32] {
            let mut ring_single = PacketTraceRing::with_capacity(cap);
            let mut ring_slice = PacketTraceRing::with_capacity(cap);
            let batches: &[&[u16]] = &[
                &[],
                &[1, 2],
                &[3, 4, 5],
                &[6, 7, 8, 9, 10, 11],
                &[12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35],
                &[36],
            ];
            for batch in batches {
                let entries: Vec<PacketTraceEntry> = batch.iter().map(|&s| make_entry(s)).collect();
                for &e in &entries {
                    ring_single.push(e);
                }
                ring_slice.push_slice(&entries);
                let a: Vec<PacketTraceEntry> = ring_single.iter().copied().collect();
                let b: Vec<PacketTraceEntry> = ring_slice.iter().copied().collect();
                assert_eq!(a, b, "push_slice diverged for cap={cap}, batch_len={}", batch.len());
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_p3_pull_stereo_to_channels_and_fill_i16_multichunk() {
        let frames = 1500usize; // > 1024 frames (2048 stereo scratch) to exercise multi-chunk loop
        let input: Vec<f32> = (0..frames * 2)
            .map(|i| (((i % 251) as f32) / 250.0) * 2.0 - 1.0)
            .collect();

        for ch in [0usize, 1, 2, 4, 6] {
            let ring = BurstDecouplerRing::new();
            assert_eq!(ring.push_samples(&input), input.len());
            let eff_ch = ch.max(1);
            let mut out = vec![99.0f32; frames * eff_ch];
            let mut scratch = [0.0f32; 2048];
            let mut rng = 1u32;
            let ok = ClientEngine::pull_stereo_to_channels(
                &ring,
                ch,
                frames,
                &mut scratch,
                &mut rng,
                |idx, s| out[idx] = s,
            );
            assert!(ok, "multichunk pull should not underrun for ch={ch}");
            for f in 0..frames {
                let l = input[f * 2];
                let r = input[f * 2 + 1];
                if eff_ch == 1 {
                    assert_eq!(out[f].to_bits(), ((l + r) * 0.5).to_bits());
                } else {
                    assert_eq!(out[f * eff_ch].to_bits(), l.to_bits());
                    assert_eq!(out[f * eff_ch + 1].to_bits(), r.to_bits());
                    for extra in 2..eff_ch {
                        assert_eq!(out[f * eff_ch + extra], 0.0);
                    }
                }
            }
        }

        // fill_i16_output across >2048 samples and odd trailing slot untouched
        let ring = BurstDecouplerRing::new();
        assert_eq!(ring.push_samples(&input), input.len());
        let mut i16_out = vec![777i16; frames * 2 + 1];
        let mut rng = 1u32;
        ClientEngine::fill_i16_output(&ring, &mut i16_out, &mut rng);
        for (i, &s) in input.iter().enumerate() {
            let expected = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            assert_eq!(i16_out[i], expected, "fill_i16_output mismatch at {i}");
        }
        assert_eq!(i16_out[frames * 2], 777, "odd trailing slot must stay untouched");
    }

    #[test]
    fn test_p5_client_clock_anchor_no_panic_when_base_exceeds_wm_and_gaming_mode() {
        // 1. base_setpoint > upper_bound must never panic in clamp(), and non-finite
        //    inputs must leave anchor state intact.
        let mut anchor = ClockSetpointAnchor::default();
        let mut resampler = ClockDriftResampler::new();
        let bad_nan = ClockAnchorSample {
            obs: f32::NAN,
            raw_setpoint: 3.5,
            base_setpoint: 40.0,
            wm_sf: 4.0,
            hal_burst_sf: 1.0,
            pkt_subframes: 1,
        };
        assert_eq!(anchor.update(bad_nan, &mut resampler), None);

        let extreme = ClockAnchorSample {
            obs: 4.0,
            raw_setpoint: 3.5,
            base_setpoint: 40.0,
            wm_sf: 4.0,
            hal_burst_sf: 1.0,
            pkt_subframes: 1,
        };
        let mut last = None;
        for _ in 0..230 {
            last = anchor.update(extreme, &mut resampler);
        }
        let anchored = last.expect("anchor must settle without panicking");
        assert!(anchored.is_finite());
        assert!(anchored >= 1.0);
        // Non-finite observation after anchoring returns existing anchor untouched.
        assert_eq!(anchor.update(bad_nan, &mut resampler), Some(anchored));

        // 2. Gaming lock + BT coex: anchor_floor must follow base_target (4.0 sf)
        //    rather than the 16.0 sf BT coex floor so the anchor settles accurately
        //    near the gaming setpoint.
        let gaming_floor = clock_anchor_floor_subframes(true, 4.0, 16.0, 1.0, 2.0, 4.0);
        assert!((gaming_floor - 4.0).abs() < 1e-6);
        let non_gaming_floor = clock_anchor_floor_subframes(false, 4.0, 16.0, 1.0, 2.0, 16.0);
        assert!((non_gaming_floor - 16.0).abs() < 1e-6);
        let capped_floor = clock_anchor_floor_subframes(false, 4.0, 16.0, 1.0, 2.0, 8.0);
        assert!((capped_floor - 8.0).abs() < 1e-6);

        let mut gaming_anchor = ClockSetpointAnchor::default();
        let mut gaming_resampler = ClockDriftResampler::new();
        let burst_sf = 1.0;
        let base_sp = (gaming_floor - 0.5 * burst_sf).max(1.0);
        let gaming_sample = ClockAnchorSample {
            obs: 3.5,
            raw_setpoint: 3.5,
            base_setpoint: base_sp,
            wm_sf: 4.0,
            hal_burst_sf: burst_sf,
            pkt_subframes: 1,
        };
        let mut settled = None;
        for _ in 0..230 {
            settled = gaming_anchor.update(gaming_sample, &mut gaming_resampler);
        }
        let settled = settled.expect("gaming anchor must settle");
        assert!(
            (settled - 3.5).abs() < 0.05,
            "gaming anchor must track 3.5 sf without BT coex bias, got {settled}"
        );
    }

    #[test]
    fn test_p5_client_stale_silence_heartbeat_rejected_before_telemetry_update() {
        // Stale heartbeat behind active stream must be rejected before telemetry/trace updates.
        assert!(is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            true,
            false,
            99,
            100
        ));
        // u16 wraparound: 65535 is 1 behind 0 -> stale.
        assert!(is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            true,
            false,
            65535,
            0
        ));
        assert!(is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            true,
            false,
            65530,
            2
        ));
        // u16 wraparound: 0 is 1 ahead of 65535 -> fresh, not stale.
        assert!(!is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            true,
            false,
            0,
            65535
        ));
        // Equal sequence -> not stale.
        assert!(!is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            true,
            false,
            100,
            100
        ));
        // Uninitialized stream, already in DTX silence, or audio packet -> never rejected here.
        assert!(!is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            false,
            false,
            99,
            100
        ));
        assert!(!is_stale_silence_heartbeat(
            CodecMode::SilenceHeartbeat,
            true,
            true,
            99,
            100
        ));
        assert!(!is_stale_silence_heartbeat(
            CodecMode::OpusRld,
            true,
            false,
            99,
            100
        ));
    }

    #[test]
    fn test_p5_client_output_reopen_resets_tracking_and_telemetry() {
        let telemetry = ClientTelemetry::default();
        telemetry.buffered_audio_us.store(17_500, Ordering::Relaxed);

        let mut late_drop_tracker = LateDropCushionTracker::new();
        late_drop_tracker.record_played_concealed(42);
        late_drop_tracker.credit_expand_from_late_packet(2, false);

        let packet_trace = Mutex::new(PacketTraceRing::default());
        let mut trace_batch = PacketTraceBatch::default();
        let mut trace_tracker = LivePacketTraceTracker::default();
        trace_tracker.record_packet_batched(
            &mut trace_batch,
            &packet_trace,
            100,
            1,
            CodecMode::OpusRld,
            250.0,
        );

        reset_tracking_on_output_reopen(
            &telemetry,
            true,
            &mut late_drop_tracker,
            &mut trace_batch,
            &packet_trace,
            &mut trace_tracker,
        );

        assert_eq!(telemetry.buffered_audio_us.load(Ordering::Relaxed), 0);
        assert!(
            !late_drop_tracker.take_expand_step(2.0, 12.0),
            "reopen must clear residual expand_credits"
        );
        assert_eq!(
            late_drop_tracker.consume_missed_late_arrival(42, 44),
            None,
            "reopen must clear missed_ring"
        );

        // Resume trace after a 30-subframe gap (<= 64): must NOT synthesize lost: true entries.
        trace_tracker.record_packet_batched(
            &mut trace_batch,
            &packet_trace,
            130,
            1,
            CodecMode::OpusRld,
            400.0,
        );
        trace_batch.flush(&packet_trace);

        let entries: Vec<PacketTraceEntry> = packet_trace.lock().unwrap().iter().copied().collect();
        assert_eq!(entries.len(), 2, "expected pre-reopen + resumed packet only");
        assert!(
            entries.iter().all(|e| !e.lost),
            "trace resume after output reopen must not emit synthetic lost: true gaps"
        );
        assert_eq!(entries[0].seq, 100);
        assert_eq!(entries[1].seq, 130);
    }

    #[test]
    fn test_p8_sec04_should_accept_host_state_seq_rejects_zero() {
        assert!(!should_accept_host_state_seq(0, 0), "seq=0 must be rejected on initial state");
        assert!(!should_accept_host_state_seq(1, 0), "seq=0 must be rejected after seq=1");
        assert!(
            !should_accept_host_state_seq(u32::MAX, 0),
            "seq=0 must be rejected even on u32::MAX wraparound"
        );
        assert!(should_accept_host_state_seq(0, 1));
        assert!(should_accept_host_state_seq(u32::MAX, 1));
    }

    #[test]
    fn test_p8_group01_group_sync_exit_consolidates_trims_without_live_edge_plc() {
        let t0 = Instant::now();
        let prev_target: usize = 76;
        let new_target: usize = 4;
        let target_buf: f32 = new_target as f32;
        let pkt_subframes: u8 = 2;
        let hal_burst_sf: f32 = 2.0;

        let mut clean_recovery_trim_until: Option<Instant> = None;
        let armed = arm_clean_recovery_trim_on_target_drop(
            prev_target,
            new_target,
            t0,
            &mut clean_recovery_trim_until,
        );
        assert!(armed, "76 sf -> 4 sf Group Sync exit must arm clean recovery trim");
        let expected_wait_ms = 300u64; // ((72 * 5) / 2 + 120).min(450)
        assert_eq!(
            clean_recovery_trim_until.unwrap().duration_since(t0),
            Duration::from_millis(expected_wait_ms),
        );

        // Existing longer deadline must be preserved via max().
        let longer_deadline = t0 + Duration::from_millis(440);
        let mut preserved = Some(longer_deadline);
        assert!(arm_clean_recovery_trim_on_target_drop(
            prev_target,
            new_target,
            t0,
            &mut preserved,
        ));
        assert_eq!(preserved, Some(longer_deadline));

        // Simulate 120 x 2.5 ms ticks (300 ms) of steady packet arrivals while
        // the 76 sf FIFO drains down to 4 sf and then plays at steady state.
        let mut fifo_sf: f32 = prev_target as f32;
        let mut next_play_seq: u16 = 100;
        let mut latest_rx_seq: u16 = 103; // 4 subframes queued in net
        let mut backlog_trims: u32 = 0;
        let mut live_edge_plc: u32 = 0;
        let mut retained_at_drain: Option<f32> = None;

        for tick in 0..120u64 {
            let now = t0 + Duration::from_micros(tick * 2500);
            // 1 subframe arrives per 2.5 ms tick on average.
            latest_rx_seq = latest_rx_seq.wrapping_add(1);
            // DAC consumes 1 subframe per 2.5 ms tick from the decoupler FIFO.
            fifo_sf = (fifo_sf - 1.0).max(0.0);

            let mut net_sf =
                (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16).max(0) as f32;

            // Mirror production trim logic (lib.rs:7166-7188).
            let trimmed_now = if let Some(deadline) = clean_recovery_trim_until {
                if fifo_sf <= target_buf + 1.0 || now >= deadline {
                    clean_recovery_trim_until = None;
                    let trimmed = trim_clean_recovery_backlog_with_hal(
                        latest_rx_seq,
                        &mut next_play_seq,
                        &mut net_sf,
                        fifo_sf,
                        target_buf,
                        pkt_subframes,
                    );
                    retained_at_drain = Some(net_sf);
                    trimmed
                } else {
                    false
                }
            } else {
                trim_post_stall_backlog_with_hal(
                    latest_rx_seq,
                    &mut next_play_seq,
                    &mut net_sf,
                    fifo_sf,
                    target_buf,
                    pkt_subframes,
                    hal_burst_sf,
                )
            };
            if trimmed_now {
                backlog_trims += 1;
            }

            // Refill FIFO from sequencer when below target.
            while fifo_sf < target_buf {
                let avail_net =
                    (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16).max(0);
                if avail_net > 0 {
                    next_play_seq = next_play_seq.wrapping_add(1);
                    fifo_sf += 1.0;
                } else {
                    live_edge_plc += 1;
                    break;
                }
            }
        }

        assert!(
            backlog_trims <= 2,
            "expected consolidated Group Sync exit trims (<= 2), got {backlog_trims}"
        );
        assert!(
            retained_at_drain.unwrap_or(0.0) >= 1.0,
            "must retain >= 1 subframe at drain completion, got {retained_at_drain:?}"
        );
        assert_eq!(
            live_edge_plc, 0,
            "Group Sync exit must complete with 0 live-edge PLC, got {live_edge_plc}"
        );
    }

    #[test]
    fn test_p10_usb_rebind_signs_bye_when_pin_encryption_active() {
        let old_wifi_host = UdpSocket::bind("127.0.0.1:0").unwrap();
        old_wifi_host
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let old_wifi_addr = old_wifi_host.local_addr().unwrap();
        let new_usb_addr: SocketAddr = "127.0.0.1:19991".parse().unwrap();

        let departing_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut config_addr = old_wifi_addr;
        let mut effective_addr = old_wifi_addr;
        let active_addr = Mutex::new(old_wifi_addr);
        let mut usb_link = false;
        let mut configured_floor = 4.0f32;
        let mut initial_wifi_floor = 4.0f32;
        let mut current_target = 6.0f32;
        let key = SessionKey::from_pin("4829");

        let bye_seq = 17u32;
        let _new_sock = execute_udp_rebind(
            Some(&departing_sock),
            Some(new_usb_addr),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            1,
            &mut initial_wifi_floor,
            &mut current_target,
            Some(&key),
            bye_seq,
            rebind_client_udp_socket,
        )
        .expect("encrypted USB rebind must succeed");

        let mut buf = [0u8; 64];
        let (n, _) = old_wifi_host
            .recv_from(&mut buf)
            .expect("host must receive authenticated BYE");
        assert_eq!(n, 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN);
        assert_eq!(&buf[..8], CONTROL_MAGIC_BYE);
        let rx_seq = u32::from_be_bytes(buf[8..12].try_into().unwrap());
        assert_eq!(rx_seq, bye_seq);
        let tag: [u8; audioshare_protocol::crypto::AEAD_TAG_LEN] = buf
            [12..12 + audioshare_protocol::crypto::AEAD_TAG_LEN]
            .try_into()
            .unwrap();
        assert!(
            key.verify_bye(rx_seq, &tag),
            "BYE HMAC tag must verify under PIN key and bye_seq"
        );
        assert!(
            !key.verify_bye(rx_seq.wrapping_add(1), &tag),
            "BYE HMAC tag must reject mismatched bye_seq"
        );
        let wrong_key = SessionKey::from_pin("9999");
        assert!(
            !wrong_key.verify_bye(rx_seq, &tag),
            "wrong PIN must reject BYE tag"
        );
    }

    #[test]
    fn test_stab1_build_post_rebind_feedback_clears_one_shot_media_commands() {
        for one_shot in [20u8, 21, 22] {
            let mut seq = 5u32;
            let fb = ClientFeedbackPacket {
                fec_rate_permille: 120,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 40,
                client_volume: 100,
                requested_mode: one_shot,
                feedback_seq: seq,
                true_loss_permille: 20,
                late_drop_permille: 10,
                jitter_p95_us: 9_000,
                owd_gradient_ms_x10: 15,
                echo_tx_timestamp_us: 42,
                auth_tag: [0u8; 16],
            };
            let encoded = build_post_rebind_feedback(
                fb, &mut seq, true, false, 2, 6.0, 2.0, 10, 0, None,
            );
            let decoded = ClientFeedbackPacket::decode_verified(&encoded, None)
                .expect("post-rebind feedback must decode");
            assert_eq!(
                decoded.requested_mode, 0,
                "one-shot media command {one_shot} must be cleared on post-rebind feedback"
            );
            assert_eq!(decoded.feedback_seq, 6);
        }

        // Non-one-shot mode (e.g. Gaming preset 43) must be preserved.
        let mut seq = 9u32;
        let fb_keep = ClientFeedbackPacket {
            fec_rate_permille: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 20,
            client_volume: 100,
            requested_mode: 43,
            feedback_seq: seq,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            echo_tx_timestamp_us: 0,
            auth_tag: [0u8; 16],
        };
        let encoded_keep = build_post_rebind_feedback(
            fb_keep, &mut seq, true, true, 1, 6.0, 2.0, 10, 0, None,
        );
        let decoded_keep = ClientFeedbackPacket::decode_verified(&encoded_keep, None).unwrap();
        assert_eq!(decoded_keep.requested_mode, 43);
    }

    #[test]
    fn test_stab1_execute_udp_rebind_back_to_wifi_clears_usb_link() {
        let usb_addr: SocketAddr = "192.168.42.129:65530".parse().unwrap();
        let wifi_addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();

        let mut config_addr = usb_addr;
        let mut effective_addr = usb_addr;
        let active_addr = Mutex::new(usb_addr);
        let mut usb_link = true;
        let mut configured_floor = USB_ADAPTIVE_MIN_SUBFRAMES;
        let mut initial_wifi_floor = USB_ADAPTIVE_MIN_SUBFRAMES;
        let mut current_target = USB_ADAPTIVE_MIN_SUBFRAMES;

        let res = execute_udp_rebind(
            None,
            Some(wifi_addr),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            2,
            &mut initial_wifi_floor,
            &mut current_target,
            None,
            12,
            |target| {
                assert_eq!(target, wifi_addr);
                Ok(42usize)
            },
        )
        .expect("rebind back to Wi-Fi must succeed");

        assert_eq!(res, 42);
        assert_eq!(config_addr, wifi_addr);
        assert_eq!(effective_addr, wifi_addr);
        assert_eq!(*active_addr.lock().unwrap(), wifi_addr);
        assert!(
            !usb_link,
            "rebinding back to a Wi-Fi IP must clear usb_link to false"
        );
        assert!(configured_floor >= 6.0);
        assert!(initial_wifi_floor >= 6.0);
        assert!(current_target >= initial_wifi_floor);
    }

    #[test]
    fn test_p8_group03_usb_rebind_emits_bye_and_rebuilds_usb_feedback() {
        let old_wifi_host = UdpSocket::bind("127.0.0.1:0").expect("bind old wifi host");
        old_wifi_host
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let old_wifi_addr = old_wifi_host.local_addr().unwrap();

        let new_usb_host = UdpSocket::bind("127.0.0.1:0").expect("bind new usb host");
        new_usb_host
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let new_usb_addr = new_usb_host.local_addr().unwrap();

        let departing_client_sock =
            UdpSocket::bind("127.0.0.1:0").expect("bind departing client socket");
        let departing_client_addr = departing_client_sock.local_addr().unwrap();

        let mut config_addr = old_wifi_addr;
        let mut effective_addr = old_wifi_addr;
        let active_addr = Mutex::new(old_wifi_addr);
        let mut usb_link = false;
        let mut configured_floor = 12.0;
        let last_pkt_subframe_count = 2;
        let mut initial_wifi_floor = 14.0;
        let mut adaptive_wifi_subframes: f32 = 20.0;
        let last_hal_burst_sf = 2.0;
        let raw_hw_delay_ms = 10u16;
        let bt_delay_ms = 0u16;

        // Pre-handoff Wi-Fi feedback carried elevated loss, jitter, and Wi-Fi delay.
        let pre_handoff_base_target = adaptive_wifi_subframes
            .max(last_hal_burst_sf + hal_burst_margin_for_mode(last_hal_burst_sf, false, false));
        let pre_handoff_hw_delay = effective_unaligned_delay_ms(
            fifo_target_subframes(pre_handoff_base_target),
            raw_hw_delay_ms,
        );
        let mut feedback_seq = 7u32;
        let pre_fb = ClientFeedbackPacket {
            fec_rate_permille: 180,
            bluetooth_delay_ms: bt_delay_ms,
            hardware_delay_ms: pre_handoff_hw_delay,
            client_volume: 100,
            requested_mode: 0,
            feedback_seq,
            true_loss_permille: 45,
            late_drop_permille: 30,
            jitter_p95_us: 14_500,
            owd_gradient_ms_x10: 25,
            echo_tx_timestamp_us: 123_456,
            auth_tag: [0u8; 16],
        };

        let new_socket = execute_udp_rebind(
            Some(&departing_client_sock),
            Some(new_usb_addr),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut usb_link,
            &mut configured_floor,
            last_pkt_subframe_count,
            &mut initial_wifi_floor,
            &mut adaptive_wifi_subframes,
            None,
            8,
            rebind_client_udp_socket,
        )
        .expect("UDP rebind to USB target must succeed");

        assert!(usb_link, "usb_link must be true after USB rebind");
        assert_eq!(config_addr, new_usb_addr);
        assert_eq!(effective_addr, new_usb_addr);

        // 1. Old Wi-Fi host must have received CONTROL_MAGIC_BYE from the departing socket.
        let mut bye_buf = [0u8; 32];
        let (bye_len, bye_src) = old_wifi_host
            .recv_from(&mut bye_buf)
            .expect("old Wi-Fi host should receive CONTROL_MAGIC_BYE");
        assert_eq!(bye_src, departing_client_addr);
        assert_eq!(&bye_buf[..bye_len], CONTROL_MAGIC_BYE);

        // 2. Post-rebind feedback rebuilt with usb_link=true and zeroed Wi-Fi loss/jitter.
        let post_fb_bytes = build_post_rebind_feedback(
            pre_fb,
            &mut feedback_seq,
            usb_link,
            false,
            last_pkt_subframe_count,
            adaptive_wifi_subframes,
            last_hal_burst_sf,
            raw_hw_delay_ms,
            bt_delay_ms,
            None,
        );
        new_socket
            .send_to(&post_fb_bytes, config_addr)
            .expect("send rebuilt feedback on new USB socket");

        let mut fb_rx = [0u8; CONTROL_FEEDBACK_LEN];
        let (fb_len, fb_src) = new_usb_host
            .recv_from(&mut fb_rx)
            .expect("new USB host should receive rebuilt feedback");
        assert_eq!(fb_len, CONTROL_FEEDBACK_LEN);
        assert_ne!(fb_src, departing_client_addr);

        let decoded = ClientFeedbackPacket::decode_verified(&fb_rx, None)
            .expect("valid post-rebind ClientFeedbackPacket");
        assert_eq!(decoded.feedback_seq, 8);
        assert_eq!(decoded.fec_rate_permille, 0);
        assert_eq!(decoded.true_loss_permille, 0);
        assert_eq!(decoded.late_drop_permille, 0);
        assert_eq!(decoded.jitter_p95_us, 0);
        assert_eq!(decoded.owd_gradient_ms_x10, 0);

        let expected_usb_base = adaptive_wifi_subframes
            .max(last_hal_burst_sf + hal_burst_margin_for_mode(last_hal_burst_sf, true, false));
        let expected_usb_hw_delay = effective_unaligned_delay_ms(
            fifo_target_subframes(expected_usb_base),
            raw_hw_delay_ms,
        );
        assert_eq!(decoded.hardware_delay_ms, expected_usb_hw_delay);
        assert!(
            decoded.hardware_delay_ms < pre_handoff_hw_delay,
            "post-rebind USB feedback must advertise lower USB delay ({}) than pre-handoff Wi-Fi ({})",
            decoded.hardware_delay_ms,
            pre_handoff_hw_delay
        );
    }
}

/// Direct Zero-Dependency Android NDK `libaaudio.so` Hardware MMAP Binding
#[cfg(target_os = "android")]
pub mod android_aaudio {
    use super::*;
    use core::ffi::c_void;

    #[repr(C)]
    pub struct AAudioStreamBuilder(c_void);
    #[repr(C)]
    pub struct AAudioStream(c_void);

    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_DIRECTION_INPUT: i32 = 1;
    const AAUDIO_FORMAT_PCM_I16: i32 = 1;
    const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
    const AAUDIO_UNSPECIFIED: i32 = 0;
    const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 0;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_NONE: i32 = 10;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_USAGE_MEDIA: i32 = 1;
    const AAUDIO_CONTENT_TYPE_MUSIC: i32 = 2;
    const AAUDIO_SPATIALIZATION_BEHAVIOR_AUTO: i32 = 1;
    const AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER: i32 = 2;
    const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;

    #[derive(Clone, Copy)]
    struct AAudioProfile {
        sharing_mode: i32,
        performance_mode: i32,
        usage: i32,
        content_type: i32,
        spatialization_behavior: i32,
    }

    /// Raw path: exclusive MMAP first with MEDIA/MUSIC attributes for full
    /// hardware media-volume loudness, and spatialization explicitly disabled.
    /// Using GAME/SONIFICATION routed onto OEM low-gain UI/notification curves
    /// (~6 dB quieter than music apps at 100% volume).
    const RAW_PROFILE: AAudioProfile = AAudioProfile {
        sharing_mode: AAUDIO_SHARING_MODE_EXCLUSIVE,
        performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
        usage: AAUDIO_USAGE_MEDIA,
        content_type: AAUDIO_CONTENT_TYPE_MUSIC,
        spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER,
    };

    const RAW_SHARED_PROFILE: AAudioProfile = AAudioProfile {
        sharing_mode: AAUDIO_SHARING_MODE_SHARED,
        performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
        usage: AAUDIO_USAGE_MEDIA,
        content_type: AAUDIO_CONTENT_TYPE_MUSIC,
        spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER,
    };

    /// Dolby/system-effects path: the shared mixer is mandatory because
    /// exclusive MMAP streams cannot be processed by AudioFlinger effects.
    /// `PERFORMANCE_MODE_NONE` selects the normal mixer where OEM Dolby,
    /// Dirac, and system equalizers live; the low-latency shared profile is
    /// only a fallback for devices that reject `NONE`.
    const DOLBY_PROFILE: AAudioProfile = AAudioProfile {
        sharing_mode: AAUDIO_SHARING_MODE_SHARED,
        performance_mode: AAUDIO_PERFORMANCE_MODE_NONE,
        usage: AAUDIO_USAGE_MEDIA,
        content_type: AAUDIO_CONTENT_TYPE_MUSIC,
        spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_AUTO,
    };

    const DOLBY_LOW_LATENCY_PROFILE: AAudioProfile = AAudioProfile {
        sharing_mode: AAUDIO_SHARING_MODE_SHARED,
        performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
        usage: AAUDIO_USAGE_MEDIA,
        content_type: AAUDIO_CONTENT_TYPE_MUSIC,
        spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_AUTO,
    };

    type SetI32Fn = unsafe extern "C" fn(*mut AAudioStreamBuilder, i32);
    type SetBoolFn = unsafe extern "C" fn(*mut AAudioStreamBuilder, bool);

    static AAUDIO_LIB_HANDLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

    /// Resolve an AAudio builder setter by name. Usage, content type, and
    /// spatialization were added after the API 26 AAudio base, so a missing
    /// symbol must degrade gracefully instead of blocking the stream open.
    #[inline]
    unsafe fn aaudio_builder_symbol(name: &[u8]) -> Option<*mut c_void> {
        let handle = *AAUDIO_LIB_HANDLE.get_or_init(|| {
            libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW) as usize
        });
        if handle == 0 {
            return None;
        }
        let sym = libc::dlsym(handle as *mut c_void, name.as_ptr() as *const libc::c_char);
        if sym.is_null() {
            None
        } else {
            Some(sym)
        }
    }

    #[inline]
    unsafe fn apply_aaudio_profile(builder: *mut AAudioStreamBuilder, profile: AAudioProfile) {
        if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setUsage\0") {
            let f: SetI32Fn = core::mem::transmute(sym);
            f(builder, profile.usage);
        }
        if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setContentType\0") {
            let f: SetI32Fn = core::mem::transmute(sym);
            f(builder, profile.content_type);
        }
        if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setSpatializationBehavior\0")
        {
            let f: SetI32Fn = core::mem::transmute(sym);
            f(builder, profile.spatialization_behavior);
        }
        if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setIsContentSpatialized\0") {
            let f: SetBoolFn = core::mem::transmute(sym);
            // The engine always supplies plain stereo PCM, never Ambisonic or
            // object audio. The behavior above decides whether the platform
            // spatializer is allowed to process it.
            f(builder, false);
        }
    }

    type AAudioDataCallback = extern "C" fn(
        stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32;

    type AAudioErrorCallback =
        extern "C" fn(stream: *mut AAudioStream, user_data: *mut c_void, error: i32);

    #[link(name = "aaudio")]
    extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> i32;
        fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, dir: i32);
        fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, rate: i32);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channels: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: i32);
        fn AAudioStreamBuilder_setBufferCapacityInFrames(
            builder: *mut AAudioStreamBuilder,
            num_frames: i32,
        );
        fn AAudioStreamBuilder_setDataCallback(
            builder: *mut AAudioStreamBuilder,
            callback: AAudioDataCallback,
            user_data: *mut c_void,
        );
        fn AAudioStreamBuilder_setErrorCallback(
            builder: *mut AAudioStreamBuilder,
            callback: AAudioErrorCallback,
            user_data: *mut c_void,
        );
        fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> i32;
        fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> i32;
        fn AAudioStream_getFramesPerBurst(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFormat(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getBufferCapacityInFrames(stream: *mut AAudioStream) -> i32;
        // API 26 base getters used by the diagnostics report. Unlike the API
        // 36 mmap probe below these are safe to link directly.
        fn AAudioStream_getSharingMode(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getPerformanceMode(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getBufferSizeInFrames(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getXRunCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_setBufferSizeInFrames(stream: *mut AAudioStream, num_frames: i32) -> i32;
        fn AAudioStream_getFramesWritten(stream: *mut AAudioStream) -> i64;
        fn AAudioStream_getTimestamp(
            stream: *mut AAudioStream,
            clockid: i32,
            frame_position: *mut i64,
            time_nanoseconds: *mut i64,
        ) -> i32;
        fn AAudioStream_requestStart(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_requestStop(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_close(stream: *mut AAudioStream) -> i32;
    }

    struct CallbackContext {
        fifo: Arc<BurstDecouplerRing>,
        // The AAudio data callback and the RX/error threads share this
        // context. A `&mut CallbackContext` in the callback would alias the
        // `&CallbackContext` used by `needs_reopen()`/the error callback, so
        // the RNG state is atomic and every access uses a shared reference.
        dither_rng: AtomicU32,
        disconnected: AtomicBool,
        /// Incremented whenever `pop_exact_or_dither` returns `false` (partial
        /// or empty ring read) so the RX loop can arm a fade-in and widen the
        /// jitter cushion instead of letting silent underruns click.
        ring_underruns: AtomicU32,
        /// Actual AAudio output format (`AAUDIO_FORMAT_PCM_FLOAT` or
        /// `AAUDIO_FORMAT_PCM_I16`) stored before `requestStart` so the RT
        /// callback safely matches the HAL buffer layout.
        actual_format: AtomicI32,
        /// Actual AAudio output channel count (1 or 2) stored before
        /// `requestStart`.
        actual_channels: AtomicI32,
        /// Chunked conversion scratch for PCM_I16 or mono HALs, moved off the
        /// RT callback stack. Accessed exclusively on the single AAudio output
        /// callback thread.
        scratch: core::cell::UnsafeCell<[f32; 512]>,
    }

    extern "C" fn aaudio_output_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32 {
        if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
            return AAUDIO_CALLBACK_RESULT_CONTINUE;
        }
        unsafe {
            let ctx = &*(user_data as *const CallbackContext);
            let format = ctx.actual_format.load(Ordering::Acquire);
            let channels = ctx.actual_channels.load(Ordering::Acquire);
            let frames = num_frames as usize;
            let mut rng = ctx.dither_rng.load(Ordering::Relaxed);
            if format == AAUDIO_FORMAT_PCM_FLOAT && channels == 2 {
                // Zero-copy fast path for standard stereo f32 AAudio streams.
                let total_samples = frames * 2;
                let out_slice =
                    core::slice::from_raw_parts_mut(audio_data as *mut f32, total_samples);
                if !ctx.fifo.pop_exact_or_dither(out_slice, &mut rng) {
                    ctx.ring_underruns.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                // Chunked zero-allocation conversion path for PCM_I16 or mono HALs.
                // Dispatch format/channels once outside the chunk loop and iterate
                // over disjoint slices so LLVM eliminates per-sample bounds checks.
                const CHUNK_FRAMES: usize = 256;
                let scratch = &mut *ctx.scratch.get();
                let mut had_underrun = false;
                match (format, channels) {
                    (AAUDIO_FORMAT_PCM_I16, 2) => {
                        let out_i16 =
                            core::slice::from_raw_parts_mut(audio_data as *mut i16, frames * 2);
                        for dst in out_i16.chunks_mut(CHUNK_FRAMES * 2) {
                            let src = &mut scratch[..dst.len()];
                            if !ctx.fifo.pop_exact_or_dither(src, &mut rng) {
                                had_underrun = true;
                            }
                            convert_f32_to_i16_tpdf_slice(src, dst, &mut rng);
                        }
                    }
                    (AAUDIO_FORMAT_PCM_I16, 1) => {
                        let out_i16 =
                            core::slice::from_raw_parts_mut(audio_data as *mut i16, frames);
                        for dst in out_i16.chunks_mut(CHUNK_FRAMES) {
                            let src = &mut scratch[..dst.len() * 2];
                            if !ctx.fifo.pop_exact_or_dither(src, &mut rng) {
                                had_underrun = true;
                            }
                            convert_stereo_f32_to_mono_i16_tpdf_slice(src, dst, &mut rng);
                        }
                    }
                    (AAUDIO_FORMAT_PCM_FLOAT, 1) => {
                        let out_f32 =
                            core::slice::from_raw_parts_mut(audio_data as *mut f32, frames);
                        for dst in out_f32.chunks_mut(CHUNK_FRAMES) {
                            let src = &mut scratch[..dst.len() * 2];
                            if !ctx.fifo.pop_exact_or_dither(src, &mut rng) {
                                had_underrun = true;
                            }
                            downmix_stereo_to_mono_f32(src, dst);
                        }
                    }
                    _ => {}
                }
                if had_underrun {
                    ctx.ring_underruns.fetch_add(1, Ordering::Relaxed);
                }
            }
            ctx.dither_rng.store(rng, Ordering::Relaxed);
        }
        AAUDIO_CALLBACK_RESULT_CONTINUE
    }

    extern "C" fn aaudio_error_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        _error: i32,
    ) {
        if !user_data.is_null() {
            unsafe {
                let ctx = &*(user_data as *const CallbackContext);
                ctx.disconnected.store(true, Ordering::Release);
            }
        }
    }

    pub struct AAudioOutputGuard {
        stream: *mut AAudioStream,
        ctx_ptr: *mut CallbackContext,
        actual_sample_rate: u32,
        frames_per_burst: u32,
        /// Last HAL XRun count observed by the tuner. Advanced on every poll so
        /// one counter jump cannot re-trigger growth on subsequent polls.
        last_xrun_count: u32,
        /// Timestamp of the last observed XRun (or stream open / last shrink)
        /// enforcing the 60 s XRun-free cooldown before stepping down.
        last_xrun_at: Instant,
        /// Initial buffer size AAudio granted at open; shrink-back never goes
        /// below this floor.
        initial_buf_frames: i32,
        /// Buffer size AAudio actually granted at open (and after each growth/shrink).
        current_buf_frames: i32,
        /// HAL burst used to size the initial buffer and to step the tuner.
        burst_frames: i32,
        /// Ceiling for automatic growth: 4x burst, capped by effective capacity.
        max_auto_buf_frames: i32,
        /// True when the HAL granted `PERFORMANCE_MODE_NONE` (normal mixer).
        /// The tuner deliberately leaves that path at its double-buffered size.
        normal_mixer: bool,
        /// Sharing mode actually granted by AAudio (`0` = EXCLUSIVE, `1` = SHARED).
        granted_sharing_mode: i32,
    }

    unsafe impl Send for AAudioOutputGuard {}

    impl AAudioOutputGuard {
        #[inline]
        pub fn is_exclusive(&self) -> bool {
            self.granted_sharing_mode == AAUDIO_SHARING_MODE_EXCLUSIVE
        }

        #[inline]
        pub fn needs_reopen(&self) -> bool {
            if self.ctx_ptr.is_null() {
                return true;
            }
            unsafe { (*self.ctx_ptr).disconnected.load(Ordering::Acquire) }
        }

        /// Number of `BurstDecouplerRing` partial/empty reads observed by the
        /// AAudio data callback since this stream opened.
        #[inline]
        pub fn ring_underrun_count(&self) -> u32 {
            if self.ctx_ptr.is_null() {
                return 0;
            }
            unsafe { (*self.ctx_ptr).ring_underruns.load(Ordering::Relaxed) }
        }

        /// The rate AAudio actually opened, which may be 44.1 kHz on an A2DP
        /// route even though the network stream is 48 kHz. The resampler must
        /// convert to this rate; assuming 48 kHz lets the DAC run dry.
        #[inline]
        pub fn sample_rate(&self) -> u32 {
            self.actual_sample_rate
        }

        #[inline]
        pub fn frames_per_burst(&self) -> u32 {
            self.frames_per_burst
        }

        /// HAL-reported underrun/overrun count since this stream started.
        #[inline]
        pub fn xrun_count(&self) -> u32 {
            if self.stream.is_null() {
                return 0;
            }
            unsafe { AAudioStream_getXRunCount(self.stream).max(0) as u32 }
        }

        /// XRun-driven low-latency buffer tuner.
        ///
        /// Low-latency streams open at 2x burst; the first HAL XRun grows the
        /// buffer by one burst, repeated up to 4x/effective capacity. The normal
        /// mixer path is left alone (its double-buffered size is already the
        /// safe floor for Dolby/A2DP). Returns `(prev, granted, xruns)` only
        /// when AAudio actually granted a larger buffer.
        pub fn tune_buffer_on_xrun(&mut self) -> Option<(i32, i32, u32)> {
            if self.stream.is_null() {
                return None;
            }
            let xruns = self.xrun_count();
            if xruns > self.last_xrun_count {
                self.last_xrun_at = Instant::now();
            }
            if let Some((prev, target)) = aaudio_latency_tuner_growth(
                xruns,
                &mut self.last_xrun_count,
                self.normal_mixer,
                self.burst_frames,
                self.current_buf_frames,
                self.max_auto_buf_frames,
            ) {
                let granted = unsafe { AAudioStream_setBufferSizeInFrames(self.stream, target) };
                if granted > prev {
                    self.current_buf_frames = granted;
                    audioshare_protocol::diagnostics::info(
                        "aaudio",
                        format!(
                            "LatencyTuner grew buffer {prev} -> {granted} frames (xruns={xruns})"
                        ),
                    );
                    return Some((prev, granted, xruns));
                }
                return None;
            }
            if let Some((prev, target)) = aaudio_shrink_target_frames(
                xruns,
                self.last_xrun_count,
                self.normal_mixer,
                self.burst_frames,
                self.current_buf_frames,
                self.initial_buf_frames,
                self.last_xrun_at.elapsed(),
            ) {
                self.last_xrun_at = Instant::now();
                let granted = unsafe { AAudioStream_setBufferSizeInFrames(self.stream, target) };
                if granted > 0 && granted < prev {
                    self.current_buf_frames = granted;
                    audioshare_protocol::diagnostics::info(
                        "aaudio",
                        format!(
                            "LatencyTuner shrank buffer {prev} -> {granted} frames (xruns={xruns})"
                        ),
                    );
                    return Some((prev, granted, xruns));
                }
            }
            None
        }

        /// Measure the downstream hardware/DAC pipeline latency from the
        /// difference between frames written and the frame position that
        /// AAudio reports as already presented to the hardware.
        pub fn measure_hardware_latency_ms(&self) -> Option<u16> {
            if self.stream.is_null() {
                return None;
            }
            unsafe {
                let mut frame_position: i64 = 0;
                let mut time_nanoseconds: i64 = 0;
                let result = AAudioStream_getTimestamp(
                    self.stream,
                    libc::CLOCK_MONOTONIC,
                    &mut frame_position,
                    &mut time_nanoseconds,
                );
                if result != 0 {
                    return None;
                }
                let mut now_ts = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now_ts) != 0 {
                    return None;
                }
                #[allow(clippy::unnecessary_cast)]
                let now_ns = (now_ts.tv_sec as i64) * 1_000_000_000 + (now_ts.tv_nsec as i64);
                let written = AAudioStream_getFramesWritten(self.stream);
                pending_hardware_delay_ms(
                    frame_position,
                    time_nanoseconds,
                    now_ns,
                    written,
                    self.actual_sample_rate,
                )
            }
        }

        /// Raw low-latency path, kept for callers that do not expose the
        /// Dolby toggle.
        pub fn open_low_latency(fifo: Arc<BurstDecouplerRing>) -> Option<Self> {
            Self::open_with_mode(fifo, false, false)
        }

        /// Open the output stream in one of two deliberately different modes:
        ///
        /// * `enable_dolby_effects = false`: exclusive MMAP first, game /
        ///   sonification attributes, spatialization never. This is the
        ///   lowest-latency path and bypasses AudioFlinger effects.
        /// * `enable_dolby_effects = true`: shared mixer with media / music
        ///   attributes and automatic spatialization so OEM Dolby Atmos,
        ///   Dirac, or the system equalizer can process the stream. The
        ///   normal mixer (`PERFORMANCE_MODE_NONE`) is tried first because
        ///   low-latency shared streams may still be excluded from effects.
        pub fn open_with_mode(
            fifo: Arc<BurstDecouplerRing>,
            enable_dolby_effects: bool,
            bt_active: bool,
        ) -> Option<Self> {
            if enable_dolby_effects {
                Self::open_internal(
                    Arc::clone(&fifo),
                    DOLBY_PROFILE,
                    AAUDIO_FORMAT_PCM_FLOAT,
                    bt_active,
                )
                .or_else(|| {
                    Self::open_internal(
                        Arc::clone(&fifo),
                        DOLBY_LOW_LATENCY_PROFILE,
                        AAUDIO_FORMAT_PCM_FLOAT,
                        bt_active,
                    )
                })
                .or_else(|| {
                    Self::open_internal(fifo, DOLBY_PROFILE, AAUDIO_FORMAT_PCM_I16, bt_active)
                })
            } else {
                Self::open_internal(
                    Arc::clone(&fifo),
                    RAW_PROFILE,
                    AAUDIO_FORMAT_PCM_FLOAT,
                    bt_active,
                )
                .or_else(|| {
                    Self::open_internal(
                        Arc::clone(&fifo),
                        RAW_PROFILE,
                        AAUDIO_FORMAT_PCM_I16,
                        bt_active,
                    )
                })
                .or_else(|| {
                    Self::open_internal(
                        Arc::clone(&fifo),
                        RAW_SHARED_PROFILE,
                        AAUDIO_FORMAT_PCM_FLOAT,
                        bt_active,
                    )
                })
                .or_else(|| {
                    Self::open_internal(fifo, RAW_SHARED_PROFILE, AAUDIO_FORMAT_PCM_I16, bt_active)
                })
            }
        }

        fn open_internal(
            fifo: Arc<BurstDecouplerRing>,
            profile: AAudioProfile,
            requested_format: i32,
            bt_active: bool,
        ) -> Option<Self> {
            unsafe {
                let mut builder: *mut AAudioStreamBuilder = core::ptr::null_mut();
                if AAudio_createStreamBuilder(&mut builder) != 0 || builder.is_null() {
                    return None;
                }

                let ctx = Box::new(CallbackContext {
                    fifo,
                    dither_rng: AtomicU32::new(0x1357_9BDF),
                    disconnected: AtomicBool::new(false),
                    ring_underruns: AtomicU32::new(0),
                    actual_format: AtomicI32::new(requested_format),
                    actual_channels: AtomicI32::new(2),
                    scratch: core::cell::UnsafeCell::new([0.0f32; 512]),
                });
                let ctx_ptr = Box::into_raw(ctx);

                AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_OUTPUT);
                AAudioStreamBuilder_setPerformanceMode(builder, profile.performance_mode);
                apply_aaudio_profile(builder, profile);
                AAudioStreamBuilder_setSharingMode(builder, profile.sharing_mode);
                // Do not force 48 kHz. AAudio chooses the route's native rate
                // when left unspecified, which is 44.1 kHz for many A2DP
                // codecs. Requesting 48 kHz there forces AudioFlinger to
                // resample through the normal mixer, where OEM effects live.
                AAudioStreamBuilder_setSampleRate(builder, AAUDIO_UNSPECIFIED);
                AAudioStreamBuilder_setChannelCount(builder, 2);
                AAudioStreamBuilder_setFormat(builder, requested_format);
                let normal_mixer_request = profile.performance_mode == AAUDIO_PERFORMANCE_MODE_NONE;
                let capacity_frames = aaudio_capacity_frames(normal_mixer_request);
                // On the normal-mixer/Dolby route AudioFlinger owns the ring;
                // forcing a capacity there is ignored at best and makes the
                // HAL reject the stream at worst. Let AAudio choose it and use
                // the granted capacity for the buffer-size decision instead.
                if !normal_mixer_request {
                    AAudioStreamBuilder_setBufferCapacityInFrames(builder, capacity_frames);
                }
                AAudioStreamBuilder_setDataCallback(
                    builder,
                    aaudio_output_callback,
                    ctx_ptr as *mut c_void,
                );
                AAudioStreamBuilder_setErrorCallback(
                    builder,
                    aaudio_error_callback,
                    ctx_ptr as *mut c_void,
                );

                let mut stream: *mut AAudioStream = core::ptr::null_mut();
                let res = AAudioStreamBuilder_openStream(builder, &mut stream);
                AAudioStreamBuilder_delete(builder);

                if res != 0 || stream.is_null() {
                    let _ = Box::from_raw(ctx_ptr);
                    return None;
                }

                // Accept both PCM_FLOAT and PCM_I16, and 1 or 2 channels;
                // reject only truly unsupported layouts so the callback never
                // reads/writes past the HAL buffer.
                let actual_format = AAudioStream_getFormat(stream);
                let actual_channels = AAudioStream_getChannelCount(stream);
                let format_ok = matches!(
                    actual_format,
                    AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I16
                );
                let channels_ok = actual_channels == 1 || actual_channels == 2;
                if !format_ok || !channels_ok {
                    eprintln!(
                        "AAudio output: unsupported format={} channels={}; closing stream",
                        actual_format, actual_channels
                    );
                    AAudioStream_close(stream);
                    let _ = Box::from_raw(ctx_ptr);
                    return None;
                }
                (*ctx_ptr)
                    .actual_format
                    .store(actual_format, Ordering::Release);
                (*ctx_ptr)
                    .actual_channels
                    .store(actual_channels, Ordering::Release);

                let actual_rate = AAudioStream_getSampleRate(stream);
                let actual_sample_rate = if actual_rate >= 8_000 {
                    actual_rate as u32
                } else {
                    SAMPLE_RATE
                };

                // A2DP bursts are already 10-20 ms. Use one burst there and
                // start small speaker/USB bursts at 2x (the XRun tuner grows
                // them if the HAL ever underruns), otherwise the old fixed 3x
                // policy stacked another 30-60 ms of AAudio buffer on Bluetooth.
                // Use the capacity the HAL actually granted, not just the
                // requested one: a device that grants less than `capacity_frames`
                // cannot honour the larger buffer size and rejects it.
                let raw_burst = AAudioStream_getFramesPerBurst(stream);
                let granted_cap = AAudioStream_getBufferCapacityInFrames(stream);
                let cap_for_burst = if granted_cap > 0 {
                    granted_cap
                } else {
                    capacity_frames
                };
                // Trust the profile we *requested* for Dolby/normal-mixer mode,
                // and also double-buffer (2x burst, e.g. 1764/2048 at 44.1 kHz
                // A2DP) whenever Bluetooth is active on a non-MMAP stream so
                // AudioFlinger gets scheduling headroom instead of running
                // single-buffered. Exclusive MMAP hardware paths remain untouched.
                let granted_sharing_mode = AAudioStream_getSharingMode(stream);
                let granted_performance_mode = AAudioStream_getPerformanceMode(stream);
                let effective_normal_mixer = aaudio_is_effective_normal_mixer(
                    normal_mixer_request,
                    granted_performance_mode,
                );
                // API 36: AAudioStream_isMMapUsed is not in the API 26 NDK
                // surface. Resolve it by dlsym ONLY so this library never
                // carries a direct link dependency on a symbol absent on older
                // devices. A missing symbol falls back to `!is_exclusive` for
                // Bluetooth double-buffering and reports "unknown" in logs.
                let mmap_used = if let Some(sym) =
                    aaudio_builder_symbol(b"AAudioStream_isMMapUsed\0")
                {
                    let f: unsafe extern "C" fn(*mut AAudioStream) -> bool =
                        core::mem::transmute(sym);
                    Some(f(stream))
                } else {
                    None
                };
                let double_buffer = aaudio_should_double_buffer(
                    effective_normal_mixer,
                    bt_active,
                    mmap_used,
                    granted_sharing_mode == AAUDIO_SHARING_MODE_EXCLUSIVE,
                );
                if let Some(target_frames) =
                    aaudio_buffer_frames_for_profile(raw_burst, cap_for_burst, double_buffer)
                {
                    AAudioStream_setBufferSizeInFrames(stream, target_frames);
                }

                // Snapshot the live values the XRun tuner steps from. Read the
                // size AAudio actually granted rather than trusting our request,
                // and cap automatic growth at 4x burst / effective capacity.
                let current_buf_frames = AAudioStream_getBufferSizeInFrames(stream);
                let max_auto_buf_frames = raw_burst.saturating_mul(4).min(cap_for_burst);
                let initial_xrun_count = AAudioStream_getXRunCount(stream).max(0) as u32;

                if AAudioStream_requestStart(stream) != 0 {
                    AAudioStream_close(stream);
                    let _ = Box::from_raw(ctx_ptr);
                    return None;
                }

                audioshare_protocol::diagnostics::info(
                    "aaudio",
                    format!(
                        "output started: rate={}Hz burst={} buf={}/{} sharing={} perf={} mmap={}",
                        actual_sample_rate,
                        raw_burst,
                        AAudioStream_getBufferSizeInFrames(stream),
                        cap_for_burst,
                        granted_sharing_mode,
                        granted_performance_mode,
                        match mmap_used {
                            Some(true) => "yes",
                            Some(false) => "no",
                            None => "unknown",
                        }
                    ),
                );

                Some(Self {
                    stream,
                    ctx_ptr,
                    actual_sample_rate,
                    frames_per_burst: raw_burst.max(0) as u32,
                    last_xrun_count: initial_xrun_count,
                    last_xrun_at: Instant::now(),
                    initial_buf_frames: current_buf_frames,
                    current_buf_frames,
                    burst_frames: raw_burst,
                    max_auto_buf_frames,
                    normal_mixer: effective_normal_mixer,
                    granted_sharing_mode,
                })
            }
        }
    }

    impl Drop for AAudioOutputGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.stream.is_null() {
                    AAudioStream_requestStop(self.stream);
                    AAudioStream_close(self.stream);
                }
                if !self.ctx_ptr.is_null() {
                    let _ = Box::from_raw(self.ctx_ptr);
                }
            }
        }
    }

    /// `AAUDIO_INPUT_PRESET_VOICE_PERFORMANCE` (Android API 29+): requests the
    /// HAL's lowest-latency real-time voice capture path (MMAP / fast track).
    const AAUDIO_INPUT_PRESET_VOICE_PERFORMANCE: i32 = 10;

    struct InputContext {
        fifo: Arc<BurstDecouplerRing>,
        wake_thread: Option<std::thread::Thread>,
        wake_threshold_samples: usize,
        disconnected: AtomicBool,
        /// Granted AAudio sample format (`AAUDIO_FORMAT_PCM_FLOAT` or
        /// `AAUDIO_FORMAT_PCM_I16`). Many Android capture HALs only grant I16.
        actual_format: i32,
        /// Granted channel count (`1` or `2`). Stereo captures are downmixed
        /// to mono in the callback before stereo expansion/resampling.
        actual_channels: usize,
        /// True when the granted mic rate differs from the 48 kHz network rate
        /// (e.g. a BT HFP headset mic opens at 16 kHz or 44.1 kHz).
        needs_resample: bool,
        /// Accessed exclusively on the single AAudio input callback thread.
        resampler: core::cell::UnsafeCell<ClockDriftResampler>,
        /// Mono conversion scratch for PCM_I16 / stereo-to-mono capture.
        mono_scratch: core::cell::UnsafeCell<[f32; 2048]>,
        /// Mono->stereo/resample scratch, moved off the callback stack. An
        /// RT audio callback must not reserve 16 KB of stack per invocation;
        /// keeping it in the heap-allocated context also makes the buffer
        /// lifetime explicit for AAudio's callback thread.
        scratch: core::cell::UnsafeCell<[f32; 4096]>,
    }

    extern "C" fn aaudio_input_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32 {
        if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
            return AAUDIO_CALLBACK_RESULT_CONTINUE;
        }
        unsafe {
            let ctx = &*(user_data as *const InputContext);
            let total_frames = num_frames as usize;
            let channels = ctx.actual_channels.clamp(1, 2);
            if ctx.actual_format == AAUDIO_FORMAT_PCM_FLOAT && channels == 1 {
                let mono = core::slice::from_raw_parts(audio_data as *const f32, total_frames);
                audioshare_protocol::dsp::push_mono_mic_chunk(
                    &ctx.fifo,
                    mono,
                    &mut *ctx.resampler.get(),
                    ctx.needs_resample,
                    &mut *ctx.scratch.get(),
                );
            } else {
                let mono_buf = &mut *ctx.mono_scratch.get();
                let mut offset = 0usize;
                while offset < total_frames {
                    let chunk = (total_frames - offset).min(mono_buf.len());
                    if ctx.actual_format == AAUDIO_FORMAT_PCM_FLOAT {
                        let src = core::slice::from_raw_parts(
                            audio_data as *const f32,
                            total_frames * channels,
                        );
                        downmix_stereo_to_mono_f32(
                            &src[offset * channels..(offset + chunk) * channels],
                            &mut mono_buf[..chunk],
                        );
                    } else {
                        let src = core::slice::from_raw_parts(
                            audio_data as *const i16,
                            total_frames * channels,
                        );
                        convert_i16_to_mono_f32(
                            &src[offset * channels..(offset + chunk) * channels],
                            channels,
                            &mut mono_buf[..chunk],
                        );
                    }
                    audioshare_protocol::dsp::push_mono_mic_chunk(
                        &ctx.fifo,
                        &mono_buf[..chunk],
                        &mut *ctx.resampler.get(),
                        ctx.needs_resample,
                        &mut *ctx.scratch.get(),
                    );
                    offset += chunk;
                }
            }
            if let Some(ref wake) = ctx.wake_thread {
                if ctx.fifo.available_samples() >= ctx.wake_threshold_samples {
                    wake.unpark();
                }
            }
        }
        AAUDIO_CALLBACK_RESULT_CONTINUE
    }

    extern "C" fn aaudio_input_error_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        _error: i32,
    ) {
        if !user_data.is_null() {
            unsafe {
                let ctx = &*(user_data as *const InputContext);
                ctx.disconnected.store(true, Ordering::Release);
            }
        }
    }

    pub struct AAudioInputGuard {
        stream: *mut AAudioStream,
        ctx_ptr: *mut InputContext,
    }

    unsafe impl Send for AAudioInputGuard {}

    impl AAudioInputGuard {
        #[inline]
        pub fn needs_reopen(&self) -> bool {
            if self.ctx_ptr.is_null() {
                return true;
            }
            unsafe { (*self.ctx_ptr).disconnected.load(Ordering::Acquire) }
        }

        /// Open a low-latency microphone stream and expand it to the stereo
        /// ring consumed by `PhoneMicTransmitter`. Falls back cleanly across
        /// exclusive/shared, float/i16, and low-latency/normal capture paths
        /// so Android HALs that only grant PCM_I16 or normal mode still stream.
        pub fn open_low_latency_mic(fifo: Arc<BurstDecouplerRing>) -> Option<Self> {
            Self::open_low_latency_mic_with_wake(fifo, None, 0)
        }

        /// Variant of `open_low_latency_mic` that unparks `wake_thread` when
        /// captured samples reach `wake_threshold_samples`.
        pub fn open_low_latency_mic_with_wake(
            fifo: Arc<BurstDecouplerRing>,
            wake_thread: Option<std::thread::Thread>,
            wake_threshold_samples: usize,
        ) -> Option<Self> {
            let attempts = [
                (
                    AAUDIO_SHARING_MODE_EXCLUSIVE,
                    AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                    AAUDIO_FORMAT_PCM_FLOAT,
                    SAMPLE_RATE as i32,
                ),
                // Many Android HALs only grant Exclusive MMAP capture on PCM_I16.
                (
                    AAUDIO_SHARING_MODE_EXCLUSIVE,
                    AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                    AAUDIO_FORMAT_PCM_I16,
                    SAMPLE_RATE as i32,
                ),
                (
                    AAUDIO_SHARING_MODE_SHARED,
                    AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                    AAUDIO_FORMAT_PCM_FLOAT,
                    SAMPLE_RATE as i32,
                ),
                (
                    AAUDIO_SHARING_MODE_SHARED,
                    AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                    AAUDIO_FORMAT_PCM_I16,
                    SAMPLE_RATE as i32,
                ),
                (
                    AAUDIO_SHARING_MODE_SHARED,
                    AAUDIO_PERFORMANCE_MODE_NONE,
                    AAUDIO_FORMAT_PCM_I16,
                    SAMPLE_RATE as i32,
                ),
                // Last resort for 16 kHz BT HFP / 44.1 kHz-only capture HALs that
                // reject explicit 48 kHz; `open_internal` resamples the granted rate.
                (
                    AAUDIO_SHARING_MODE_SHARED,
                    AAUDIO_PERFORMANCE_MODE_NONE,
                    AAUDIO_FORMAT_PCM_I16,
                    AAUDIO_UNSPECIFIED,
                ),
            ];
            for (sharing, perf, fmt, rate) in attempts {
                if let Some(guard) = Self::open_internal(
                    Arc::clone(&fifo),
                    wake_thread.clone(),
                    wake_threshold_samples,
                    sharing,
                    perf,
                    fmt,
                    rate,
                ) {
                    return Some(guard);
                }
            }
            audioshare_protocol::diagnostics::error(
                "aaudio-in",
                "Failed to open AAudio microphone input across all fallback profiles",
            );
            None
        }

        fn open_internal(
            fifo: Arc<BurstDecouplerRing>,
            wake_thread: Option<std::thread::Thread>,
            wake_threshold_samples: usize,
            sharing_mode: i32,
            perf_mode: i32,
            format: i32,
            requested_rate: i32,
        ) -> Option<Self> {
            unsafe {
                let mut builder: *mut AAudioStreamBuilder = core::ptr::null_mut();
                if AAudio_createStreamBuilder(&mut builder) != 0 || builder.is_null() {
                    return None;
                }

                let ctx = Box::new(InputContext {
                    fifo,
                    wake_thread,
                    wake_threshold_samples,
                    disconnected: AtomicBool::new(false),
                    actual_format: format,
                    actual_channels: 1,
                    needs_resample: false,
                    resampler: core::cell::UnsafeCell::new(ClockDriftResampler::new()),
                    mono_scratch: core::cell::UnsafeCell::new([0.0f32; 2048]),
                    scratch: core::cell::UnsafeCell::new([0.0f32; 4096]),
                });
                let ctx_ptr = Box::into_raw(ctx);

                AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_INPUT);
                AAudioStreamBuilder_setPerformanceMode(builder, perf_mode);
                AAudioStreamBuilder_setSharingMode(builder, sharing_mode);
                if perf_mode == AAUDIO_PERFORMANCE_MODE_LOW_LATENCY {
                    if let Some(sym) =
                        aaudio_builder_symbol(b"AAudioStreamBuilder_setInputPreset\0")
                    {
                        let set_preset: SetI32Fn = core::mem::transmute(sym);
                        set_preset(builder, AAUDIO_INPUT_PRESET_VOICE_PERFORMANCE);
                    }
                }
                AAudioStreamBuilder_setSampleRate(builder, requested_rate);
                AAudioStreamBuilder_setChannelCount(builder, 1);
                AAudioStreamBuilder_setFormat(builder, format);
                AAudioStreamBuilder_setDataCallback(
                    builder,
                    aaudio_input_callback,
                    ctx_ptr as *mut c_void,
                );
                AAudioStreamBuilder_setErrorCallback(
                    builder,
                    aaudio_input_error_callback,
                    ctx_ptr as *mut c_void,
                );

                let mut stream: *mut AAudioStream = core::ptr::null_mut();
                let res = AAudioStreamBuilder_openStream(builder, &mut stream);
                AAudioStreamBuilder_delete(builder);

                if res != 0 || stream.is_null() {
                    let _ = Box::from_raw(ctx_ptr);
                    return None;
                }

                let actual_format = AAudioStream_getFormat(stream);
                let actual_channels = AAudioStream_getChannelCount(stream);
                if (actual_format != AAUDIO_FORMAT_PCM_FLOAT
                    && actual_format != AAUDIO_FORMAT_PCM_I16)
                    || (actual_channels != 1 && actual_channels != 2)
                {
                    audioshare_protocol::diagnostics::warn(
                        "aaudio-in",
                        format!(
                            "Unsupported input format={actual_format} channels={actual_channels}; closing"
                        ),
                    );
                    AAudioStream_close(stream);
                    let _ = Box::from_raw(ctx_ptr);
                    return None;
                }
                (*ctx_ptr).actual_format = actual_format;
                (*ctx_ptr).actual_channels = actual_channels as usize;

                // A BT HFP headset mic may be granted 16 kHz (or 44.1 kHz)
                // even though the network stream is fixed at 48 kHz. Verify
                // the granted rate and resample on the callback path.
                let granted_rate = AAudioStream_getSampleRate(stream);
                if granted_rate >= 8_000 && granted_rate as u32 != SAMPLE_RATE {
                    (*ctx_ptr).needs_resample = true;
                    (*(*ctx_ptr).resampler.get())
                        .set_sample_rates(granted_rate as u32, SAMPLE_RATE);
                }

                let burst = AAudioStream_getFramesPerBurst(stream);
                if burst > 0 {
                    let granted_cap = AAudioStream_getBufferCapacityInFrames(stream);
                    let cap_for_burst = if granted_cap > 0 {
                        granted_cap
                    } else {
                        burst.saturating_mul(3).max(256)
                    };
                    if let Some(target_frames) =
                        aaudio_buffer_frames_for_burst(burst, cap_for_burst)
                    {
                        AAudioStream_setBufferSizeInFrames(stream, target_frames);
                    }
                }

                if AAudioStream_requestStart(stream) != 0 {
                    AAudioStream_close(stream);
                    let _ = Box::from_raw(ctx_ptr);
                    return None;
                }
                audioshare_protocol::diagnostics::info(
                    "aaudio-in",
                    format!(
                        "opened mic rate={granted_rate}Hz fmt={actual_format} ch={actual_channels} burst={burst} sharing={sharing_mode} perf={perf_mode}"
                    ),
                );
                Some(Self { stream, ctx_ptr })
            }
        }
    }

    impl Drop for AAudioInputGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.stream.is_null() {
                    AAudioStream_requestStop(self.stream);
                    AAudioStream_close(self.stream);
                }
                if !self.ctx_ptr.is_null() {
                    let _ = Box::from_raw(self.ctx_ptr);
                }
            }
        }
    }

}
