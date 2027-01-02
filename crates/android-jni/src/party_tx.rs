#![allow(unexpected_cfgs)]

use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI8, AtomicU16, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
use audioshare_client_engine::android_aaudio::AAudioInputGuard;
use audioshare_client_engine::QuantumWorkTracker;
use audioshare_host_engine::discovery_and_os::DiscoveryBeacon;
use audioshare_host_engine::virtual_mic::PHONE_MIC_PORT;
use audioshare_host_engine::{
    configure_realtime_udp_socket, list_valid_host_interfaces, promote_thread_realtime,
};
use audioshare_protocol::crypto::ZeroizingSessionKey;
use audioshare_protocol::dsp::BurstDecouplerRing;
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lossless_subframe, encode_vbr_subframe, ADPCM_FEC_BYTES,
    MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::net_qos::{apply_udp_dscp, DscpClass};
use audioshare_protocol::opus_codec::{OpusRedHistory, OpusStreamEncoder};
use audioshare_protocol::sync_and_eq::{
    MIC_GATE_THRESHOLD_DEFAULT_DB, MIC_GATE_THRESHOLD_MAX_DB, MIC_GATE_THRESHOLD_MIN_DB,
};
use audioshare_protocol::wire::{
    pack_datagram_with_key, ClientFeedbackPacket, CodecMode, FeedbackReplayWindow, MicConfigPacket,
    WireHeader, CONTROL_FEEDBACK_MAGIC, MIC_CONFIG_LEN, MIC_CONFIG_MAGIC,
};
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_STEREO_SAMPLES};

/// User-selected Party codec profile (persisted by Android UI):
/// 0 = Opus RLD (5 ms, default stable), 1 = Studio Lossless 16-bit,
/// 2 = Max Stability Opus (10 ms), 3 = Pure-Rust VBR (0 ms).
pub(crate) static PARTY_DESIRED_CODEC_PROFILE: AtomicU8 = AtomicU8::new(0);
/// User-selected Party compressed bitrate in kbps (64..=320, default 256).
pub(crate) static PARTY_DESIRED_BITRATE_KBPS: AtomicU16 = AtomicU16::new(256);

/// Phone -> PC Virtual Mic processing config synced over port 65532 (`ASULMIC1`).
pub(crate) static PHONE_MIC_CFG_PICKUP_MODE: AtomicU8 = AtomicU8::new(0);
pub(crate) static PHONE_MIC_CFG_GATE_DB: AtomicI8 = AtomicI8::new(MIC_GATE_THRESHOLD_DEFAULT_DB);
pub(crate) static PHONE_MIC_CFG_RNNOISE: AtomicBool = AtomicBool::new(false);
/// Incremented when Android UI changes mic processing config (triggers TX to PC).
pub(crate) static PHONE_MIC_CFG_TX_GEN: AtomicU64 = AtomicU64::new(0);
/// Incremented when PC host echoes an updated mic processing config (triggers Android UI sync).
pub(crate) static PHONE_MIC_CFG_HOST_GEN: AtomicU64 = AtomicU64::new(0);
/// Monotonic epoch for lock-free local-edit debounce across UDP and USB TCP echo readers.
static PHONE_MIC_CFG_EPOCH: OnceLock<Instant> = OnceLock::new();
/// Timestamp (ms since `PHONE_MIC_CFG_EPOCH`, +1 so 0 means none) of the last local Android edit.
pub(crate) static PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn mic_cfg_now_ms() -> u64 {
    let epoch = PHONE_MIC_CFG_EPOCH.get_or_init(Instant::now);
    (epoch.elapsed().as_millis() as u64).saturating_add(1)
}

/// Update desired Virtual Mic processing config from Android UI and wake the TX loop.
pub fn android_set_phone_mic_processing_config(
    pickup_mode: u8,
    gate_threshold_db: i8,
    rnnoise_enabled: bool,
) {
    let clamped_mode = pickup_mode.min(3);
    let clamped_db = gate_threshold_db.clamp(MIC_GATE_THRESHOLD_MIN_DB, MIC_GATE_THRESHOLD_MAX_DB);
    PHONE_MIC_CFG_PICKUP_MODE.store(clamped_mode, Ordering::Relaxed);
    PHONE_MIC_CFG_GATE_DB.store(clamped_db, Ordering::Relaxed);
    PHONE_MIC_CFG_RNNOISE.store(rnnoise_enabled, Ordering::Relaxed);
    PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS.store(mic_cfg_now_ms(), Ordering::Release);
    PHONE_MIC_CFG_TX_GEN.fetch_add(1, Ordering::Release);
    if let Ok(guard) = crate::GLOBAL_PHONE_MIC_TX.read() {
        if let Some(ref tx) = *guard {
            if let Some(ref h) = tx.handle {
                h.thread().unpark();
            }
        }
    }
}

/// Pack active Virtual Mic processing config + host sync generation into a single `i64`
/// for zero-allocation JNI polling:
/// bits 0..8 = pickup_mode (0..=3), bits 8..16 = gate_db (i8 as u8),
/// bit 16 = rnnoise_enabled, bits 24..56 = host_gen (low 32 bits).
pub fn android_get_phone_mic_processing_config() -> i64 {
    let host_gen = PHONE_MIC_CFG_HOST_GEN.load(Ordering::Acquire) & 0xFFFF_FFFF;
    let mode = (PHONE_MIC_CFG_PICKUP_MODE.load(Ordering::Relaxed) & 0x03) as u64;
    let gate_u8 = (PHONE_MIC_CFG_GATE_DB.load(Ordering::Relaxed) as u8) as u64;
    let rnn = if PHONE_MIC_CFG_RNNOISE.load(Ordering::Relaxed) { 1u64 } else { 0u64 };
    ((host_gen << 24) | (rnn << 16) | (gate_u8 << 8) | mode) as i64
}

/// Apply a verified PC -> Phone `ASULMIC1` state echo from either UDP or USB ADB TCP.
pub(crate) fn apply_hw_mic_host_config_bytes(
    buf: &[u8],
    session_key: Option<&audioshare_protocol::crypto::SessionKey>,
    last_host_seq: &mut u32,
    last_host_rx_at: &mut Instant,
) -> bool {
    if buf.len() != MIC_CONFIG_LEN || &buf[..8] != MIC_CONFIG_MAGIC {
        return false;
    }
    let Some(cfg) = MicConfigPacket::decode_verified(buf, session_key) else {
        return false;
    };
    if !cfg.from_host || cfg.config_seq == 0 {
        return false;
    }
    if last_host_rx_at.elapsed() >= Duration::from_secs(3) {
        *last_host_seq = 0;
    }
    let fresh = *last_host_seq == 0
        || (cfg.config_seq.wrapping_sub(*last_host_seq) as i32) > 0;
    if !fresh {
        return false;
    }
    *last_host_seq = cfg.config_seq;
    *last_host_rx_at = Instant::now();

    let next_mode = cfg.pickup_mode.min(3);
    let next_db = cfg
        .gate_threshold_db
        .clamp(MIC_GATE_THRESHOLD_MIN_DB, MIC_GATE_THRESHOLD_MAX_DB);
    let next_rnn = cfg.rnnoise_enabled;

    // Suppress stale in-flight PC echoes for 500 ms after a local Android tap/drag
    // unless the echo already matches our local target state (confirming ACK).
    let last_edit = PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS.load(Ordering::Acquire);
    if last_edit != 0 {
        let elapsed_ms = mic_cfg_now_ms().saturating_sub(last_edit);
        if elapsed_ms < 500 {
            let matches_local = PHONE_MIC_CFG_PICKUP_MODE.load(Ordering::Relaxed) == next_mode
                && PHONE_MIC_CFG_GATE_DB.load(Ordering::Relaxed) == next_db
                && PHONE_MIC_CFG_RNNOISE.load(Ordering::Relaxed) == next_rnn;
            if !matches_local {
                return false;
            }
            PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS.store(0, Ordering::Release);
        }
    }

    PHONE_MIC_CFG_PICKUP_MODE.store(next_mode, Ordering::Relaxed);
    PHONE_MIC_CFG_GATE_DB.store(next_db, Ordering::Relaxed);
    PHONE_MIC_CFG_RNNOISE.store(next_rnn, Ordering::Relaxed);
    PHONE_MIC_CFG_HOST_GEN.fetch_add(1, Ordering::Release);
    true
}

pub(crate) fn drain_hw_mic_host_config(
    socket: &UdpSocket,
    ctrl_buf: &mut [u8; 64],
    static_targets: &[SocketAddr],
    session_key: &Option<ZeroizingSessionKey>,
    last_host_seq: &mut u32,
    last_host_rx_at: &mut Instant,
) -> bool {
    let mut updated = false;
    let mut processed = 0usize;
    while processed < 16 {
        let Ok((len, src_addr)) = socket.recv_from(ctrl_buf) else {
            break;
        };
        processed += 1;
        if !static_targets.is_empty() && !static_targets.iter().any(|t| t.ip() == src_addr.ip()) {
            continue;
        }
        if apply_hw_mic_host_config_bytes(
            &ctrl_buf[..len],
            session_key.as_deref(),
            last_host_seq,
            last_host_rx_at,
        ) {
            updated = true;
        }
    }
    updated
}

/// Per-peer Party gain (dB) and delay trim (ms) keyed by peer IP so user trims
/// survive brief reconnects and can be updated from JNI without blocking the RT TX thread.
pub(crate) const MAX_PARTY_PEER_TRIMS: usize = 64;
pub(crate) static PARTY_PEER_TRIMS: OnceLock<Mutex<HashMap<IpAddr, PartyPeerTrim>>> = OnceLock::new();
pub(crate) static PARTY_PEER_TRIMS_GEN: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn party_peer_trims_store() -> &'static Mutex<HashMap<IpAddr, PartyPeerTrim>> {
    PARTY_PEER_TRIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartyCodecProfile {
    OpusRld = 0,
    StudioLossless = 1,
    MaxStabilityOpus10ms = 2,
    PureRustVbr = 3,
}

impl PartyCodecProfile {
    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::StudioLossless,
            2 => Self::MaxStabilityOpus10ms,
            3 => Self::PureRustVbr,
            _ => Self::OpusRld,
        }
    }
}

pub struct PartyHostTelemetry {
    pub listener_count: AtomicU8,
    pub active_codec_mode: AtomicU8,
    /// User-locked Party codec profile (`PartyCodecProfile as u8`).
    pub desired_codec_profile: AtomicU8,
    /// User-locked Party compressed bitrate in kbps.
    pub desired_bitrate_kbps: AtomicU16,
    /// Live capture peak (0..100) so the UI can warn about DRM/OEM silence.
    pub capture_vu_peak_pct: AtomicU8,
    /// Mute the cast stream at the capture source (service-owned Party mute).
    pub cast_muted: AtomicBool,
    pub max_group_delay_ms: AtomicU16,
    pub pending_remote_media_cmd: AtomicU8,
    pub bound_port: u16,
    pub rt_thread_tid: AtomicI32,
    /// Measured p95 active TX quantum work duration in microseconds (`0` when idle/DTX).
    pub work_duration_p95_us: AtomicU64,
    /// Snapshot of currently connected Party peers for UI trim controls.
    pub active_peers_snapshot: Mutex<Vec<PartyPeerSnapshot>>,
}

/// Maximum incoming Party control/feedback UDP packets drained per socket per tick.
pub(crate) const MAX_PARTY_CTRL_PACKETS_PER_TICK: usize = 64;

/// Peak amplitude threshold corresponding to `max_abs > 3` on 16-bit PCM
/// (`3.5 / 32768.0`), allowing DTX silence detection without running the
/// noise-shaped i16 quantizer on Opus or silent frames.
pub(crate) const PARTY_SILENCE_PEAK_THRESHOLD: f32 = 3.5 / 32768.0;

/// Lock-free-on-read snapshot cache of local host interface IPs.
/// Updated on a non-RT background thread so the `SCHED_FIFO` audio TX thread
/// never invokes `getifaddrs`/netlink syscalls or blocks on a lock.
pub(crate) struct LocalIpSnapshotCache {
    pub(crate) snapshot: RwLock<Arc<Vec<IpAddr>>>,
    pub(crate) generation: AtomicU64,
}

impl LocalIpSnapshotCache {
    pub(crate) fn new(initial: Vec<IpAddr>) -> Self {
        Self {
            snapshot: RwLock::new(Arc::new(initial)),
            generation: AtomicU64::new(1),
        }
    }

    pub(crate) fn current_snapshot(&self) -> (Arc<Vec<IpAddr>>, u64) {
        let gen = self.generation.load(Ordering::Acquire);
        let ips = Arc::clone(&*self.snapshot.read().unwrap_or_else(|e| e.into_inner()));
        (ips, gen)
    }

    pub(crate) fn publish(&self, next: Vec<IpAddr>) {
        if let Ok(mut guard) = self.snapshot.write() {
            *guard = Arc::new(next);
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Strictly non-blocking refresh for the RT audio TX loop.
    /// Returns `true` only when a newer snapshot was swapped in via `Arc::clone`.
    pub(crate) fn try_refresh_nonblocking(&self, local_ips: &mut Arc<Vec<IpAddr>>, seen_gen: &mut u64) -> bool {
        let latest_gen = self.generation.load(Ordering::Acquire);
        if latest_gen == *seen_gen {
            return false;
        }
        match self.snapshot.try_read() {
            Ok(guard) => {
                *local_ips = Arc::clone(&guard);
                *seen_gen = latest_gen;
                true
            }
            Err(_) => false,
        }
    }
}

pub struct PhoneMicTransmitter {
    pub(crate) running: Arc<AtomicBool>,
    pub mic_input_ring: Arc<BurstDecouplerRing>,
    pub party_telemetry: Arc<PartyHostTelemetry>,
    pub(crate) tx_wake_threshold_samples: Arc<AtomicUsize>,
    pub(crate) _party_beacon: Option<DiscoveryBeacon>,
    pub(crate) iface_refresh_handle: Option<std::thread::JoinHandle<()>>,
    pub(crate) handle: Option<std::thread::JoinHandle<()>>,
}

impl PhoneMicTransmitter {
    #[inline]
    pub fn unpark_tx_if_ready(&self) {
        if self.mic_input_ring.available_samples()
            >= self.tx_wake_threshold_samples.load(Ordering::Relaxed)
        {
            if let Some(ref h) = self.handle {
                h.thread().unpark();
            }
        }
    }
}

/// Anti-burst gaps for the phone-mic transmitter, mirroring the host capture
/// pacer. OS record callbacks often deliver 10-20 ms at once; transmitting that
/// backlog back-to-back overflows the phone's 2.4 GHz TX queue. Staying below
/// the 2.5 ms packet cadence keeps the record clock in control.
pub(crate) const PHONE_MIC_MIN_GAP_SINGLE_SUBFRAME_US: u64 = 800;
pub(crate) const PHONE_MIC_MIN_GAP_MULTI_SUBFRAME_US: u64 = 1_500;

#[inline]
pub(crate) fn phone_mic_min_gap_us(subframes_per_pkt: usize) -> u64 {
    if subframes_per_pkt >= 2 {
        PHONE_MIC_MIN_GAP_MULTI_SUBFRAME_US
    } else {
        PHONE_MIC_MIN_GAP_SINGLE_SUBFRAME_US
    }
}

/// Phone-mic backlog cap before old audio is discarded (50 ms).
pub(crate) const PHONE_MIC_MAX_BACKLOG_SUBFRAMES: usize = 20;
/// Headroom kept above one packet after an overflow trim.
pub(crate) const PHONE_MIC_TRIM_HEADROOM_SUBFRAMES: usize = 2;

/// Drop the oldest phone-mic audio when an OS scheduling stall has piled up
/// more than 50 ms. Without this the backlog becomes permanent mic latency.
pub(crate) fn trim_phone_mic_backlog(
    ring: &BurstDecouplerRing,
    subframes_per_pkt: usize,
    dither_rng: &mut u32,
) {
    let max_samples = SUBFRAME_STEREO_SAMPLES * PHONE_MIC_MAX_BACKLOG_SUBFRAMES;
    if ring.available_samples() <= max_samples {
        return;
    }
    let keep_samples =
        SUBFRAME_STEREO_SAMPLES * (subframes_per_pkt + PHONE_MIC_TRIM_HEADROOM_SUBFRAMES);
    let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    while ring.available_samples() > keep_samples {
        if !ring.pop_exact_or_dither(&mut discard, dither_rng) {
            break;
        }
    }
}

/// The legacy Android RNDIS host address. It is only meaningful while a USB
/// tethering interface actually exists; otherwise it is a dead unicast target
/// that would otherwise receive 400 packets per second on Wi-Fi.
pub(crate) const LEGACY_RNDIS_HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 42, 129);

pub(crate) const PARTY_PEER_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
pub(crate) const PARTY_VBR_BITRATE_KBPS: u16 = 256;
/// Holdoff before Party Mode DTX suspends Opus (1200 x 2.5 ms = 3.0 s) so
/// natural dialogue/music gaps never chop whispers or cold-start CELT.
pub(crate) const PARTY_DTX_SILENT_SUBFRAMES: u32 = 1200;
pub(crate) const PARTY_DTX_HEARTBEAT_INTERVAL: u16 = 80;
/// Periodic AEAD session salt rotation interval so >71-minute encrypted Party
/// casts never wrap the 32-bit `tx_timestamp_us` nonce on the same salt.
pub(crate) const PARTY_SALT_ROTATION_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Hard cap on distinct Party listener IPs. An unbounded unicast fan-out from a
/// phone host saturates its 2.4 GHz TX queue; 16 is the tested ceiling.
pub(crate) const MAX_PARTY_PEERS: usize = 16;
/// Minimum interval between Party Opus encoder recreation attempts after a
/// creation or encode failure (matches `host-engine`'s 2 s bounded backoff).
pub(crate) const PARTY_OPUS_RETRY_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct PartyOpusRetry {
    pub(crate) failed: bool,
    pub(crate) next_attempt_at: Instant,
}

impl PartyOpusRetry {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            failed: false,
            next_attempt_at: now,
        }
    }

    #[inline]
    pub(crate) fn is_failed(&self) -> bool {
        self.failed
    }

    #[inline]
    pub(crate) fn retry_due(&self, now: Instant) -> bool {
        self.failed && now >= self.next_attempt_at
    }

    pub(crate) fn take_retry(&mut self, now: Instant) {
        if self.retry_due(now) {
            self.failed = false;
            self.next_attempt_at = now + PARTY_OPUS_RETRY_INTERVAL;
        }
    }

    pub(crate) fn note_failure(&mut self, now: Instant) {
        self.failed = true;
        self.next_attempt_at = now + PARTY_OPUS_RETRY_INTERVAL;
    }

    pub(crate) fn clear(&mut self) {
        self.failed = false;
        self.next_attempt_at = Instant::now();
    }
}

/// Resolve the user-locked Party transmission parameters:
/// `(wire_codec, prefer_opus, subframes_per_packet, bitrate_kbps)`.
///
/// Party Mode NEVER switches codecs or framing automatically on network loss
/// or peer count changes — doing so caused continuous audible jitter/crackles.
/// The codec, framing, and bitrate change ONLY when the user explicitly changes
/// them in the UI.
#[inline]
pub(crate) fn resolve_party_tx_params(
    profile: PartyCodecProfile,
    user_bitrate_kbps: u16,
) -> (CodecMode, bool, usize, u16) {
    match profile {
        PartyCodecProfile::OpusRld => (
            CodecMode::CompressedLowDelay,
            true,
            2,
            user_bitrate_kbps.clamp(96, 320),
        ),
        PartyCodecProfile::StudioLossless => (CodecMode::StudioLosslessLpc, false, 2, 256),
        PartyCodecProfile::MaxStabilityOpus10ms => (
            CodecMode::CompressedLowDelay,
            true,
            4,
            user_bitrate_kbps.clamp(64, 160),
        ),
        PartyCodecProfile::PureRustVbr => (
            CodecMode::CompressedLowDelay,
            false,
            2,
            user_bitrate_kbps.clamp(96, 320),
        ),
    }
}

/// Build the two FEC fields for one outgoing packet from the sliding history.
///
/// `hist[0]` is N-1 (newest). Normal framing carries one frame per field.
/// Four-subframe 10 ms framing interleaves two frames per field:
/// `fec_n1 = [N-1, N-3]`, `fec_n2 = [N-2, N-4]`. Keeping N-1/N-2 as the first
/// frame of each field is the compatibility contract with
/// `client-engine::heal_packet_fec`: older clients decode only those 124 bytes,
/// while newer clients read the second frame as the older half. A contiguous
/// `[N-1,N-2] + [N-3,N-4]` layout would heal the wrong slot on old clients.
///
/// `audioshare_protocol` does not export a history packer (host-engine keeps
/// its copy private), so mirror it here instead of adding a cross-crate API.
pub(crate) fn pack_fec_history(
    pair_fec: bool,
    hist: &[[u8; ADPCM_FEC_BYTES]; 4],
    hist_len: usize,
    pair_1: &mut [u8; ADPCM_FEC_BYTES * 2],
    pair_2: &mut [u8; ADPCM_FEC_BYTES * 2],
) -> (usize, usize) {
    if pair_fec && hist_len >= 3 {
        pair_1[..ADPCM_FEC_BYTES].copy_from_slice(&hist[0]);
        pair_1[ADPCM_FEC_BYTES..].copy_from_slice(&hist[2]);
        pair_2[..ADPCM_FEC_BYTES].copy_from_slice(&hist[1]);
        if hist_len >= 4 {
            pair_2[ADPCM_FEC_BYTES..].copy_from_slice(&hist[3]);
            (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES * 2)
        } else {
            // Ramp-up: N-2 alone stays the legacy field for one packet.
            (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES)
        }
    } else if hist_len >= 2 {
        pair_1[..ADPCM_FEC_BYTES].copy_from_slice(&hist[0]);
        pair_2[..ADPCM_FEC_BYTES].copy_from_slice(&hist[1]);
        (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES)
    } else if hist_len == 1 {
        pair_1[..ADPCM_FEC_BYTES].copy_from_slice(&hist[0]);
        (ADPCM_FEC_BYTES, 0)
    } else {
        (0, 0)
    }
}

/// Shift the newest-first FEC history right and prepend `frame` as the new N-1.
#[inline]
pub(crate) fn push_fec_history(
    hist: &mut [[u8; ADPCM_FEC_BYTES]; 4],
    hist_len: &mut usize,
    frame: &[i16; SUBFRAME_STEREO_SAMPLES],
) {
    hist.copy_within(0..3, 1);
    encode_fec_subframe(frame, &mut hist[0]);
    *hist_len = (*hist_len + 1).min(hist.len());
}

/// Convert a dB value to the integer tenths stored in telemetry atomics.
/// A non-finite value from Java must never poison DSP state, and `.round()`
/// avoids the downward bias of a plain float-to-int cast.
#[inline]
pub(crate) fn db_to_tenths(db: f32, min: f32, max: f32) -> i32 {
    if !db.is_finite() {
        return 0;
    }
    (db.clamp(min, max) * 10.0).round() as i32
}

pub(crate) const PARTY_PEER_GAIN_MIN_DB: f32 = -24.0;
pub(crate) const PARTY_PEER_GAIN_MAX_DB: f32 = 0.0;
pub(crate) const PARTY_PEER_DELAY_TRIM_MIN_MS: i16 = -50;
pub(crate) const PARTY_PEER_DELAY_TRIM_MAX_MS: i16 = 50;
pub(crate) const PARTY_PEER_EFFECTIVE_DELAY_MAX_MS: u16 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PartyPeerTrim {
    pub(crate) gain_db: f32,
    pub(crate) delay_trim_ms: i16,
}

impl Default for PartyPeerTrim {
    fn default() -> Self {
        Self { gain_db: 0.0, delay_trim_ms: 0 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartyPeerSnapshot {
    pub ip: IpAddr,
    pub delay_ms: u16,
    pub gain_db: f32,
    pub delay_trim_ms: i16,
    pub fec_permille: u16,
}

#[inline]
pub(crate) fn sanitize_party_peer_gain_db(gain_db: f32) -> f32 {
    if !gain_db.is_finite() {
        0.0
    } else {
        gain_db.clamp(PARTY_PEER_GAIN_MIN_DB, PARTY_PEER_GAIN_MAX_DB)
    }
}

#[inline]
pub(crate) fn sanitize_party_peer_delay_trim_ms(delay_trim_ms: i32) -> i16 {
    delay_trim_ms.clamp(
        PARTY_PEER_DELAY_TRIM_MIN_MS as i32,
        PARTY_PEER_DELAY_TRIM_MAX_MS as i32,
    ) as i16
}

/// Compute a peer's effective sync delay using saturating arithmetic clamped to `0..=2000 ms`.
#[inline]
pub(crate) fn effective_peer_delay_ms(base_delay_ms: u16, delay_trim_ms: i16) -> u16 {
    let trim =
        delay_trim_ms.clamp(PARTY_PEER_DELAY_TRIM_MIN_MS, PARTY_PEER_DELAY_TRIM_MAX_MS) as i32;
    (base_delay_ms as i32 + trim).clamp(0, PARTY_PEER_EFFECTIVE_DELAY_MAX_MS as i32) as u16
}

pub(crate) fn parse_party_peer_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    None
}

#[derive(Clone, Copy)]
pub(crate) struct PartyPeerState {
    pub(crate) last_seen: Instant,
    pub(crate) delay_ms: u16,
    pub(crate) fec_permille: u16,
    /// User-configured per-peer attenuation trim in dB (`-24.0..=0.0`, default `0.0`).
    pub(crate) gain_db: f32,
    /// User-configured per-peer delay trim in ms (`-50..=50`, default `0`).
    pub(crate) delay_trim_ms: i16,
    /// Anti-replay sliding window for authenticated Party feedback (AEAD v2).
    /// Unencrypted LAN feedback has no sequence guarantee, so the gate is a
    /// no-op there; with a session key, out-of-order packets inside the window
    /// are accepted exactly once.
    pub(crate) feedback_replay: FeedbackReplayWindow,
}

pub(crate) fn parse_target_endpoints_for_mode(
    target_hosts: &str,
    use_hardware_mic: bool,
    local_ips: &[IpAddr],
    has_usb_iface: bool,
) -> Vec<SocketAddr> {
    let mut targets = Vec::new();
    for item in target_hosts.split([',', ';', ' ']) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        // Always deliver phone-mic audio to `PHONE_MIC_PORT` (65532). The UI
        // and discovery layer store `IP:65530` because 65530 is the control /
        // client-stream port; the PC's `PhoneMicReceiver` listens on 65532,
        // so preserving the user-visible port would send every hardware-mic
        // and party-cast stream to a port nobody reads. Parse a bare address
        // first so an IPv6 literal whose final hextet looks like a port is
        // never mistaken for an explicit port.
        let ip = if let Ok(ip) = item.parse::<IpAddr>() {
            ip
        } else if let Ok(explicit) = item.parse::<SocketAddr>() {
            explicit.ip()
        } else {
            continue;
        };

        // A unicast transmitter must never send to a broadcast, multicast, or
        // unspecified address. Loopback (`127.0.0.1` / `::1`) is only allowed
        // in hardware-mic mode, where it tunnels over `adb reverse tcp:65532`
        // to the PC's `PhoneMicReceiver` over USB.
        if ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        if ip.is_loopback() {
            if use_hardware_mic {
                let adb_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PHONE_MIC_PORT);
                if !targets.contains(&adb_addr) {
                    targets.push(adb_addr);
                }
            }
            continue;
        }
        let addr = SocketAddr::new(ip, PHONE_MIC_PORT);
        if let IpAddr::V4(ipv4) = addr.ip() {
            if ipv4.is_broadcast() {
                continue;
            }
            if ipv4 == LEGACY_RNDIS_HOST && !has_usb_iface {
                continue;
            }
        }
        // The Party host must never register its own beacon or send audio back
        // to its own capture path.
        if local_ips.contains(&addr.ip()) {
            continue;
        }
        if !targets.contains(&addr) {
            targets.push(addr);
        }
    }
    targets
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_target_endpoints_with_locals(
    target_hosts: &str,
    local_ips: &[IpAddr],
    has_usb_iface: bool,
) -> Vec<SocketAddr> {
    parse_target_endpoints_for_mode(target_hosts, false, local_ips, has_usb_iface)
}

pub fn parse_target_endpoints(target_hosts: &str) -> Vec<SocketAddr> {
    let ifaces = list_valid_host_interfaces();
    let local_ips: Vec<IpAddr> = ifaces.iter().map(|iface| iface.ip).collect();
    let has_usb_iface = ifaces.iter().any(|iface| iface.is_usb_tethering);
    parse_target_endpoints_for_mode(target_hosts, false, &local_ips, has_usb_iface)
}

pub(crate) fn initial_party_peers(
    static_targets: &[SocketAddr],
    now: Instant,
) -> HashMap<SocketAddr, PartyPeerState> {
    let fresh = PartyPeerState {
        last_seen: now,
        delay_ms: 0,
        fec_permille: 0,
        gain_db: 0.0,
        delay_trim_ms: 0,
        feedback_replay: FeedbackReplayWindow::default(),
    };
    let mut peers = HashMap::new();
    for &addr in static_targets {
        peers.insert(addr, fresh);
    }
    // Peer phones and PC clients register themselves on their real source
    // port through HELLO/feedback. Blindly adding `IP:65530` for every
    // configured PC receiver counted one listener twice, forced the phone
    // into lossy VBR (`peer_count >= 2`) even for a single-PC call, and sent
    // a second unicast copy to a port that often had nobody listening.
    peers
}

/// Count distinct destination IPs rather than raw socket entries. One listener
/// can appear as both a configured endpoint (for example `IP:65532`) and a
/// dynamic HELLO/feedback source (`IP:65530`); that is still one listener for
/// codec-policy purposes, not two.
pub(crate) fn unique_peer_ip_count(peers: &HashMap<SocketAddr, PartyPeerState>) -> usize {
    const STACK_CAP: usize = MAX_PARTY_PEERS * 2;
    let mut stack_ips: [Option<IpAddr>; STACK_CAP] = [None; STACK_CAP];
    let mut count = 0usize;
    let mut overflow: Option<Vec<IpAddr>> = None;
    for addr in peers.keys() {
        let ip = addr.ip();
        if let Some(ref mut vec) = overflow {
            if !vec.contains(&ip) {
                vec.push(ip);
            }
        } else if !stack_ips[..count].contains(&Some(ip)) {
            if count < STACK_CAP {
                stack_ips[count] = Some(ip);
                count += 1;
            } else {
                let mut vec = Vec::with_capacity(peers.len());
                vec.extend(stack_ips.iter().flatten().copied());
                vec.push(ip);
                overflow = Some(vec);
            }
        }
    }
    overflow.map_or(count, |v| v.len())
}

/// True when this IP is already registered on any port. At the peer cap an
/// existing IP may still reconnect on a new port or receive an update.
#[inline]
pub(crate) fn peer_ip_known(peers: &HashMap<SocketAddr, PartyPeerState>, ip: IpAddr) -> bool {
    peers.keys().any(|addr| addr.ip() == ip)
}

/// Replace any old dynamic port for this IP, but keep the configured PC
/// receiver endpoints. A peer that reconnects on a new ephemeral port must not
/// leave the old port receiving packets forever.
pub(crate) fn retain_static_and_current(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    static_targets: &[SocketAddr],
) {
    peers.retain(|addr, _| addr.ip() != src.ip() || *addr == src || static_targets.contains(addr));
}

pub(crate) fn existing_peer_trim(
    peers: &HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
) -> PartyPeerTrim {
    if let Some(p) = peers.get(&src) {
        return PartyPeerTrim {
            gain_db: sanitize_party_peer_gain_db(p.gain_db),
            delay_trim_ms: sanitize_party_peer_delay_trim_ms(p.delay_trim_ms as i32),
        };
    }
    peers
        .iter()
        .find(|(addr, _)| addr.ip() == src.ip())
        .map(|(_, p)| PartyPeerTrim {
            gain_db: sanitize_party_peer_gain_db(p.gain_db),
            delay_trim_ms: sanitize_party_peer_delay_trim_ms(p.delay_trim_ms as i32),
        })
        .unwrap_or_default()
}

pub(crate) fn apply_party_peer_trims(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    trims: &HashMap<IpAddr, PartyPeerTrim>,
) {
    for (addr, state) in peers.iter_mut() {
        if let Some(trim) = trims.get(&addr.ip()) {
            state.gain_db = sanitize_party_peer_gain_db(trim.gain_db);
            state.delay_trim_ms = sanitize_party_peer_delay_trim_ms(trim.delay_trim_ms as i32);
        } else {
            state.gain_db = 0.0;
            state.delay_trim_ms = 0;
        }
    }
}

/// Populate `out` in-place with deduplicated Party peer snapshots without
/// allocating a `HashMap` or replacing the destination `Vec` on the RT TX thread.
pub(crate) fn fill_party_peers_snapshot(
    peers: &HashMap<SocketAddr, PartyPeerState>,
    out: &mut Vec<PartyPeerSnapshot>,
) {
    out.clear();
    let mut seen_last: [Option<Instant>; MAX_PARTY_PEERS] = [None; MAX_PARTY_PEERS];
    let mut overflow_seen: Vec<Instant> = Vec::new();
    for (addr, state) in peers {
        let ip = addr.ip();
        let gain_db = sanitize_party_peer_gain_db(state.gain_db);
        let delay_trim_ms = sanitize_party_peer_delay_trim_ms(state.delay_trim_ms as i32);
        if let Some(idx) = out.iter().position(|snap| snap.ip == ip) {
            let existing = &mut out[idx];
            let prev_seen = if idx < MAX_PARTY_PEERS {
                seen_last[idx]
            } else {
                overflow_seen.get(idx - MAX_PARTY_PEERS).copied()
            };
            if state.delay_ms > existing.delay_ms
                || (state.delay_ms == existing.delay_ms
                    && prev_seen.is_none_or(|t| state.last_seen > t))
            {
                existing.delay_ms = state.delay_ms;
                existing.fec_permille = state.fec_permille;
                existing.gain_db = gain_db;
                existing.delay_trim_ms = delay_trim_ms;
                if idx < MAX_PARTY_PEERS {
                    seen_last[idx] = Some(state.last_seen);
                } else if let Some(slot) = overflow_seen.get_mut(idx - MAX_PARTY_PEERS) {
                    *slot = state.last_seen;
                }
            }
        } else {
            let idx = out.len();
            if idx < MAX_PARTY_PEERS {
                seen_last[idx] = Some(state.last_seen);
            } else {
                overflow_seen.push(state.last_seen);
            }
            out.push(PartyPeerSnapshot {
                ip,
                delay_ms: state.delay_ms,
                gain_db,
                delay_trim_ms,
                fec_permille: state.fec_permille,
            });
        }
    }
    out.sort_unstable_by_key(|a| a.ip);
}

pub(crate) fn build_party_peers_snapshot(
    peers: &HashMap<SocketAddr, PartyPeerState>,
) -> Vec<PartyPeerSnapshot> {
    let mut out = Vec::with_capacity(peers.len());
    fill_party_peers_snapshot(peers, &mut out);
    out
}

/// Format active Party peers as escaping-safe pipe-delimited rows:
/// `ip|delay_ms|gain_db|delay_trim_ms|fec_permille` (one peer per line).
pub(crate) fn format_party_peers_snapshot(peers: &[PartyPeerSnapshot]) -> String {
    if peers.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(peers.len() * 48);
    for peer in peers {
        use std::fmt::Write;
        let _ = writeln!(
            out,
            "{}|{}|{:.1}|{}|{}",
            peer.ip,
            peer.delay_ms,
            sanitize_party_peer_gain_db(peer.gain_db),
            sanitize_party_peer_delay_trim_ms(peer.delay_trim_ms as i32),
            peer.fec_permille,
        );
    }
    out
}

pub(crate) fn upsert_party_peer(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    mut state: PartyPeerState,
    static_targets: &[SocketAddr],
) -> bool {
    if !peers.contains_key(&src)
        && !peer_ip_known(peers, src.ip())
        && unique_peer_ip_count(peers) >= MAX_PARTY_PEERS
    {
        return false;
    }
    state.gain_db = sanitize_party_peer_gain_db(state.gain_db);
    state.delay_trim_ms = sanitize_party_peer_delay_trim_ms(state.delay_trim_ms as i32);
    retain_static_and_current(peers, src, static_targets);
    peers.insert(src, state);
    true
}

pub(crate) fn register_party_peer(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    static_targets: &[SocketAddr],
    now: Instant,
) {
    let (delay_ms, fec_permille, feedback_replay) = peers
        .get(&src)
        .map(|p| (p.delay_ms, p.fec_permille, p.feedback_replay))
        .unwrap_or_default();
    let trim = existing_peer_trim(peers, src);
    upsert_party_peer(
        peers,
        src,
        PartyPeerState {
            last_seen: now,
            delay_ms,
            fec_permille,
            gain_db: trim.gain_db,
            delay_trim_ms: trim.delay_trim_ms,
            feedback_replay,
        },
        static_targets,
    );
}

/// Apply one authenticated feedback update. Returns `false` when the packet is
/// a replay (or a new IP arrives at the peer cap), leaving state unchanged.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_party_peer_feedback(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    delay_ms: u16,
    fec_permille: u16,
    feedback_seq: u32,
    authenticated: bool,
    static_targets: &[SocketAddr],
    now: Instant,
) -> bool {
    // When an authenticated peer migrates to a new ephemeral port on the same
    // IP with a continuing sequence (`feedback_seq > 8`), inherit its existing
    // replay window so a replayed old feedback packet on a spoofed port cannot
    // evict the active peer. Reject `feedback_seq <= 8` against an active
    // contacted same-IP entry (`!is_empty()` and `< PARTY_PEER_TIMEOUT`) so a
    // spoofed/stale reconnect cannot hijack an active session, while fresh
    // uncontacted static targets or post-expiry reconnects still start clean.
    let mut feedback_replay = if let Some(existing) = peers.get(&src) {
        existing.feedback_replay
    } else if authenticated {
        // Deterministically check EVERY existing entry on `src.ip()` (both
        // static targets and any active dynamic port): if any active contacted
        // entry rejects `feedback_seq` as a replay, reject immediately;
        // otherwise seed the new window from the entry that had the highest
        // replay watermark.
        let mut best_window = FeedbackReplayWindow::default();
        for (addr, peer) in peers.iter() {
            if addr.ip() == src.ip() {
                if peer.feedback_replay.is_empty()
                    || now.saturating_duration_since(peer.last_seen) >= PARTY_PEER_TIMEOUT
                {
                    continue;
                }
                if feedback_seq <= 8 {
                    return false;
                }
                let mut probe = peer.feedback_replay;
                if !probe.check_and_accept(true, feedback_seq) {
                    return false;
                }
                best_window.merge_watermark(peer.feedback_replay);
            }
        }
        best_window
    } else {
        FeedbackReplayWindow::default()
    };
    if !feedback_replay.check_and_accept(authenticated, feedback_seq) {
        return false;
    }
    let trim = existing_peer_trim(peers, src);
    upsert_party_peer(
        peers,
        src,
        PartyPeerState {
            last_seen: now,
            delay_ms,
            fec_permille,
            gain_db: trim.gain_db,
            delay_trim_ms: trim.delay_trim_ms,
            feedback_replay,
        },
        static_targets,
    )
}

pub(crate) fn expire_party_peers(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    static_targets: &[SocketAddr],
    now: Instant,
) {
    for (addr, state) in peers.iter_mut() {
        if static_targets.contains(addr)
            && now.saturating_duration_since(state.last_seen) >= PARTY_PEER_TIMEOUT
        {
            state.delay_ms = 0;
            state.fec_permille = 0;
            state.feedback_replay = FeedbackReplayWindow::default();
        }
    }
    peers.retain(|addr, state| {
        static_targets.contains(addr)
            || now.saturating_duration_since(state.last_seen) < PARTY_PEER_TIMEOUT
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn drain_party_ctrl_socket(
    socket: &UdpSocket,
    ctrl_buf: &mut [u8; 64],
    local_ips: &[IpAddr],
    session_key: &Option<ZeroizingSessionKey>,
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    static_targets: &[SocketAddr],
    party_telem: &PartyHostTelemetry,
) -> bool {
    let mut peers_changed = false;
    let mut processed = 0usize;
    while processed < MAX_PARTY_CTRL_PACKETS_PER_TICK {
        let Ok((len, src_addr)) = socket.recv_from(ctrl_buf) else {
            break;
        };
        processed += 1;
        // A phone that receives its own beacon/feedback must never register
        // itself as a listener.
        if local_ips.contains(&src_addr.ip()) || src_addr.ip().is_loopback() {
            continue;
        }
        if len >= 8 && &ctrl_buf[..8] == b"ASULTRA1" {
            // A bare HELLO carries no PIN/MAC. With a PIN active, only
            // authenticated feedback may add a peer; configured static targets
            // still work.
            if session_key.is_some() {
                continue;
            }
            let was_new = !peers.contains_key(&src_addr);
            register_party_peer(peers, src_addr, static_targets, Instant::now());
            if was_new && peers.contains_key(&src_addr) {
                peers_changed = true;
            }
        } else if len >= 8 && &ctrl_buf[..8] == CONTROL_FEEDBACK_MAGIC {
            if let Some(fb) =
                ClientFeedbackPacket::decode_verified(&ctrl_buf[..len], session_key.as_deref())
            {
                let was_new = !peers.contains_key(&src_addr);
                // Align the fixed downstream delay (A2DP or measured DAC),
                // never the adaptive network jitter buffer.
                let accepted = update_party_peer_feedback(
                    peers,
                    src_addr,
                    fb.bluetooth_delay_ms.max(fb.hardware_delay_ms),
                    fb.fec_rate_permille,
                    fb.feedback_seq,
                    session_key.is_some(),
                    static_targets,
                    Instant::now(),
                );
                if accepted {
                    if was_new {
                        peers_changed = true;
                    }
                    if (10..=12).contains(&fb.requested_mode) {
                        party_telem
                            .pending_remote_media_cmd
                            .store(fb.requested_mode, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    peers_changed
}

pub(crate) fn party_dtx_active(packet_is_silent: bool, silent_subframes: u32) -> bool {
    packet_is_silent && silent_subframes > PARTY_DTX_SILENT_SUBFRAMES
}

pub(crate) fn party_dtx_heartbeat_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last)
        >= Duration::from_micros(PARTY_DTX_HEARTBEAT_INTERVAL as u64 * 2_500)
}

/// Holdoff before Phone Mic DTX suspends audio packets (600 x 2.5 ms = 1.5 s).
pub(crate) const HW_MIC_DTX_SILENT_SUBFRAMES: u32 = 600;
/// Keepalive interval while Phone Mic is in DTX (200 ms = 5 pps).
pub(crate) const HW_MIC_DTX_HEARTBEAT_INTERVAL_MS: u64 = 200;

/// Select WMM DSCP traffic class for the transmitter's UDP socket:
/// - Hardware mic (`use_hardware_mic == true`): `DscpClass::VoiceEf` (`0xB8`, `AC_VO`).
/// - Party Cast (`use_hardware_mic == false`): `DscpClass::MediaCs5` (`0xA0`, `AC_VI`).
#[inline]
pub(crate) const fn phone_mic_dscp_class(use_hardware_mic: bool) -> DscpClass {
    if use_hardware_mic {
        DscpClass::VoiceEf
    } else {
        DscpClass::MediaCs5
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HwMicDtxDecision {
    /// True when audio encoding/sending should be suppressed for this tick.
    pub(crate) dtx_active: bool,
    /// True when this tick should transmit a `CodecMode::SilenceHeartbeat`.
    pub(crate) send_heartbeat: bool,
}

/// Pure, allocation-free discontinuous transmission (DTX) state machine for
/// hardware Phone Mic streaming (`use_hardware_mic == true`).
///
/// `PhoneMicReceiver` handles `CodecMode::SilenceHeartbeat` cleanly on both
/// Wi-Fi UDP and USB ADB TCP: entry resets the denoiser without disturbing PTT
/// state, keepalives advance sequence and refresh `last_packet_arrival`, and
/// the first non-silent audio packet rebases immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HwMicDtxState {
    pub(crate) silent_subframes: u32,
    pub(crate) in_dtx: bool,
    pub(crate) last_heartbeat_ms: u64,
}

impl HwMicDtxState {
    pub(crate) const fn new() -> Self {
        Self {
            silent_subframes: 0,
            in_dtx: false,
            last_heartbeat_ms: 0,
        }
    }

    #[inline]
    pub(crate) fn reset(&mut self) {
        self.silent_subframes = 0;
        self.in_dtx = false;
        self.last_heartbeat_ms = 0;
    }

    /// Advance the Phone Mic DTX state by one packet of `subframes` (1 or 2).
    ///
    /// - `muted == true`: enter DTX immediately (no 1.5 s hangover) and emit
    ///   an immediate entry heartbeat followed by 5 pps keepalives.
    /// - `!muted && !packet_is_silent`: exit DTX immediately and reset
    ///   `silent_subframes` to `0` so zero speech onsets are clipped.
    /// - `!muted && packet_is_silent`: accumulate bounded silent subframes and
    ///   enter DTX once `silent_subframes > HW_MIC_DTX_SILENT_SUBFRAMES` (1.5 s).
    #[inline]
    pub(crate) fn step(
        &mut self,
        muted: bool,
        packet_is_silent: bool,
        subframes: u32,
        now_ms: u64,
    ) -> HwMicDtxDecision {
        let was_in_dtx = self.in_dtx;
        let max_count = HW_MIC_DTX_SILENT_SUBFRAMES + 1;
        if muted {
            self.silent_subframes = max_count;
            self.in_dtx = true;
        } else if !packet_is_silent {
            self.silent_subframes = 0;
            self.in_dtx = false;
            return HwMicDtxDecision {
                dtx_active: false,
                send_heartbeat: false,
            };
        } else {
            self.silent_subframes = self
                .silent_subframes
                .saturating_add(subframes)
                .min(max_count);
            self.in_dtx = self.silent_subframes > HW_MIC_DTX_SILENT_SUBFRAMES;
        }

        if !self.in_dtx {
            return HwMicDtxDecision {
                dtx_active: false,
                send_heartbeat: false,
            };
        }

        let due = !was_in_dtx
            || now_ms.saturating_sub(self.last_heartbeat_ms) >= HW_MIC_DTX_HEARTBEAT_INTERVAL_MS;
        if due {
            self.last_heartbeat_ms = now_ms;
        }
        HwMicDtxDecision {
            dtx_active: true,
            send_heartbeat: due,
        }
    }
}

pub(crate) fn party_beacon_port(use_hardware_mic: bool, bound_port: u16) -> Option<u16> {
    (!use_hardware_mic).then_some(bound_port)
}

/// Bind the transmitter socket.
///
/// Hardware-mic mode streams to the PC on `PHONE_MIC_PORT` (65532), so it has
/// no reason to own port 65530. That port belongs to `ClientEngine`, which
/// receives PC speaker audio there. Sharing it (especially with
/// `SO_REUSEPORT`) lets this transmitter drain or steal speaker packets and
/// forces the client onto a fallback port.
///
/// Party Broadcast mode is a host: peers send HELLO/feedback to the
/// well-known port 65530, so keep that binding when it is available.
pub(crate) fn bind_phone_mic_socket(use_hardware_mic: bool) -> std::io::Result<UdpSocket> {
    if use_hardware_mic {
        UdpSocket::bind("0.0.0.0:0")
    } else {
        UdpSocket::bind(("0.0.0.0", 65530)).or_else(|_| UdpSocket::bind("0.0.0.0:0"))
    }
}

/// Bounded lock-free SPSC ring offloading USB ADB TCP connect/write from the
/// real-time phone-mic TX thread onto a non-RT helper thread.
pub(crate) const ADB_MIC_TX_SLOTS: usize = 16;

pub(crate) struct AdbMicFrameSlot {
    pub(crate) len: AtomicU16,
    pub(crate) buf: UnsafeCell<[u8; 2 + MAX_SAFE_UDP_PAYLOAD]>,
}

pub(crate) struct AdbMicTxQueue {
    pub(crate) write_idx: AtomicUsize,
    pub(crate) read_idx: AtomicUsize,
    pub(crate) clear_requested: AtomicBool,
    pub(crate) slots: Box<[AdbMicFrameSlot]>,
}

unsafe impl Sync for AdbMicTxQueue {}

impl AdbMicTxQueue {
    pub(crate) fn new() -> Self {
        let slots = (0..ADB_MIC_TX_SLOTS)
            .map(|_| AdbMicFrameSlot {
                len: AtomicU16::new(0),
                buf: UnsafeCell::new([0u8; 2 + MAX_SAFE_UDP_PAYLOAD]),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            write_idx: AtomicUsize::new(0),
            read_idx: AtomicUsize::new(0),
            clear_requested: AtomicBool::new(false),
            slots,
        }
    }

    /// Enqueue one length-prefixed datagram without blocking or allocating.
    /// Drops the packet when the 16-slot (~40 ms) ring is full.
    pub(crate) fn try_push(&self, datagram: &[u8]) -> bool {
        if datagram.is_empty() || datagram.len() > MAX_SAFE_UDP_PAYLOAD {
            return false;
        }
        let w = self.write_idx.load(Ordering::Relaxed);
        let r = self.read_idx.load(Ordering::Acquire);
        if w.wrapping_sub(r) >= ADB_MIC_TX_SLOTS {
            return false;
        }
        let slot = &self.slots[w & (ADB_MIC_TX_SLOTS - 1)];
        let framed_len = 2 + datagram.len();
        unsafe {
            let dst = &mut *slot.buf.get();
            dst[0..2].copy_from_slice(&(datagram.len() as u16).to_be_bytes());
            dst[2..framed_len].copy_from_slice(datagram);
        }
        slot.len.store(framed_len as u16, Ordering::Release);
        self.write_idx.store(w.wrapping_add(1), Ordering::Release);
        true
    }

    pub(crate) fn pop_into(&self, out: &mut [u8; 2 + MAX_SAFE_UDP_PAYLOAD]) -> Option<usize> {
        if self.clear_requested.swap(false, Ordering::AcqRel) {
            let w = self.write_idx.load(Ordering::Acquire);
            self.read_idx.store(w, Ordering::Release);
            return None;
        }
        let r = self.read_idx.load(Ordering::Relaxed);
        let w = self.write_idx.load(Ordering::Acquire);
        if r == w {
            return None;
        }
        let slot = &self.slots[r & (ADB_MIC_TX_SLOTS - 1)];
        let len = slot.len.load(Ordering::Acquire) as usize;
        unsafe {
            let src = &*slot.buf.get();
            out[..len].copy_from_slice(&src[..len]);
        }
        self.read_idx.store(r.wrapping_add(1), Ordering::Release);
        Some(len)
    }

    /// Request the consumer thread to discard stale frames queued while the ADB
    /// TCP tunnel was disconnected. Consumer-applied so calling from any thread
    /// cannot race with an in-progress `pop_into`.
    pub(crate) fn clear_stale(&self) {
        self.clear_requested.store(true, Ordering::Release);
    }
}

pub(crate) fn connect_adb_mic_tcp_filtered(
    target: SocketAddr,
    timeout: Duration,
) -> std::io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&target, timeout)?;
    if let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) {
        if local == peer {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "rejected loopback TCP self-connect",
            ));
        }
    }
    Ok(stream)
}

pub(crate) struct AdbMicTcpSender {
    pub(crate) queue: Arc<AdbMicTxQueue>,
    pub(crate) running: Arc<AtomicBool>,
    pub(crate) handle: Option<std::thread::JoinHandle<()>>,
}

fn try_read_tcp_short(mut stream: &TcpStream, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;
    stream.read(buf)
}

impl AdbMicTcpSender {
    pub(crate) fn spawn(
        target: SocketAddr,
        session_key: Option<audioshare_protocol::crypto::SessionKey>,
    ) -> Option<Self> {
        let queue = Arc::new(AdbMicTxQueue::new());
        let running = Arc::new(AtomicBool::new(true));
        let q = Arc::clone(&queue);
        let r = Arc::clone(&running);
        let key_opt = session_key;
        let handle = std::thread::Builder::new()
            .name("as-ultra-adb-mic-tx".into())
            .spawn(move || {
                let mut stream: Option<TcpStream> = None;
                let mut last_attempt: Option<Instant> = None;
                let mut frame_buf = [0u8; 2 + MAX_SAFE_UDP_PAYLOAD];
                let mut rx_buf = [0u8; 2 + MAX_SAFE_UDP_PAYLOAD];
                let mut rx_len: usize = 0;
                let mut last_host_seq: u32 = 0;
                let mut last_host_rx_at = Instant::now() - Duration::from_secs(5);
                let mut last_rx_poll = Instant::now() - Duration::from_millis(25);
                while r.load(Ordering::Relaxed) {
                    if stream.is_none()
                        && last_attempt
                            .map(|t| t.elapsed() >= Duration::from_millis(400))
                            .unwrap_or(true)
                    {
                        last_attempt = Some(Instant::now());
                        if let Ok(s) = connect_adb_mic_tcp_filtered(target, Duration::from_millis(250)) {
                            let _ = s.set_nodelay(true);
                            let _ = s.set_write_timeout(Some(Duration::from_millis(250)));
                            let _ = s.set_read_timeout(Some(Duration::from_millis(1)));
                            #[cfg(target_os = "android")]
                            {
                                use std::os::unix::io::AsRawFd;
                                let sndbuf: libc::c_int = 32_768;
                                let _ = unsafe {
                                    libc::setsockopt(
                                        s.as_raw_fd(),
                                        libc::SOL_SOCKET,
                                        libc::SO_SNDBUF,
                                        (&sndbuf as *const libc::c_int).cast(),
                                        std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                                    )
                                };
                            }
                            q.clear_stale();
                            rx_len = 0;
                            last_host_seq = 0;
                            stream = Some(s);
                        }
                    }
                    // Drain any PC -> Phone length-prefixed frames (e.g. ASULMIC1 echoes)
                    // so the TCP receive buffer never fills and USB stays in two-way sync.
                    if let Some(ref s) = stream {
                        let mut drop_stream = false;
                        if last_rx_poll.elapsed() >= Duration::from_millis(20) {
                            last_rx_poll = Instant::now();
                        for _ in 0..8 {
                            if rx_len >= rx_buf.len() {
                                drop_stream = true;
                                break;
                            }
                            match try_read_tcp_short(s, &mut rx_buf[rx_len..]) {
                                Ok(0) => {
                                    drop_stream = true;
                                    break;
                                }
                                Ok(n) => {
                                    rx_len += n;
                                    while rx_len >= 2 {
                                        let payload_len =
                                            u16::from_be_bytes([rx_buf[0], rx_buf[1]]) as usize;
                                        if payload_len == 0 || payload_len > MAX_SAFE_UDP_PAYLOAD {
                                            drop_stream = true;
                                            break;
                                        }
                                        let total = 2 + payload_len;
                                        if rx_len < total {
                                            break;
                                        }
                                        apply_hw_mic_host_config_bytes(
                                            &rx_buf[2..total],
                                            key_opt.as_ref(),
                                            &mut last_host_seq,
                                            &mut last_host_rx_at,
                                        );
                                        rx_buf.copy_within(total..rx_len, 0);
                                        rx_len -= total;
                                    }
                                    if drop_stream {
                                        break;
                                    }
                                }
                                Err(e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut
                                        || e.kind() == std::io::ErrorKind::Interrupted =>
                                {
                                    break;
                                }
                                Err(_) => {
                                    drop_stream = true;
                                    break;
                                }
                            }
                        }
                        }
                        if drop_stream {
                            stream = None;
                            rx_len = 0;
                        }
                    }
                    if let Some(len) = q.pop_into(&mut frame_buf) {
                        if let Some(ref mut s) = stream {
                            if s.write_all(&frame_buf[..len]).is_err() {
                                stream = None;
                                rx_len = 0;
                            }
                        }
                    } else {
                        std::thread::park_timeout(Duration::from_millis(10));
                    }
                }
            })
            .ok()?;
        Some(Self {
            queue,
            running,
            handle: Some(handle),
        })
    }

    #[inline]
    pub(crate) fn enqueue(&self, datagram: &[u8]) {
        if self.queue.try_push(datagram) {
            if let Some(ref h) = self.handle {
                h.thread().unpark();
            }
        }
    }
}

impl Drop for AdbMicTcpSender {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.handle.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

pub(crate) fn derive_phone_mic_session_key(pin: Option<&str>) -> Option<ZeroizingSessionKey> {
    pin.map(str::trim)
        .filter(|p| !p.is_empty())
        .map(ZeroizingSessionKey::from_pin)
}

pub(crate) fn bind_ipv6_udp_socket_for_mode(use_hardware_mic: bool) -> Option<UdpSocket> {
    UdpSocket::bind("[::]:0").ok().inspect(|s| {
        let _ = s.set_nonblocking(true);
        let _ = configure_realtime_udp_socket(s);
        let _ = apply_udp_dscp(s, phone_mic_dscp_class(use_hardware_mic));
    })
}

#[inline]
pub(crate) fn store_capture_vu_peak(party_telem: &PartyHostTelemetry, peak: f32) {
    party_telem
        .capture_vu_peak_pct
        .store((peak.clamp(0.0, 1.0).sqrt() * 100.0).min(100.0) as u8, Ordering::Relaxed);
}

#[inline]
pub(crate) fn compute_max_peer_delay_ms(
    listener_ips: usize,
    peers: &HashMap<SocketAddr, PartyPeerState>,
) -> u16 {
    if listener_ips >= 2 {
        peers
            .values()
            .map(|p| effective_peer_delay_ms(p.delay_ms, p.delay_trim_ms.saturating_neg()))
            .max()
            .unwrap_or(0)
    } else if listener_ips == 1 {
        // When a single peer has a positive delay trim (e.g. a Bluetooth
        // receiver with delay_ms=145ms and delay_trim_ms=+30ms), anchor
        // base_group_delay_ms to that peer's own reported delay (capped to
        // 0..=510 ms) so party_peer_stream_id emits (delay_ms + trim) / 2
        // instead of trim / 2.
        peers
            .values()
            .filter(|p| p.delay_trim_ms > 0)
            .map(|p| p.delay_ms.min(510))
            .max()
            .unwrap_or(0)
    } else {
        0
    }
}

#[inline]
pub(crate) fn build_party_header(
    mode: CodecMode,
    subframe_count: u8,
    encrypted: bool,
    sequence: u16,
    start: Instant,
    max_peer_delay_ms: u16,
) -> WireHeader {
    WireHeader {
        mode,
        subframe_count,
        encrypted,
        sequence,
        tx_timestamp_us: start.elapsed().as_micros() as u32,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: (max_peer_delay_ms / 2).min(255) as u8,
        header_crc16: 0,
    }
}

#[inline]
pub(crate) fn prime_opus_encoder(
    enc_opus: &mut OpusStreamEncoder,
    prev_f32_subframe: &[f32; SUBFRAME_STEREO_SAMPLES],
    target_kbps: u16,
) {
    let mut discard = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let _ = enc_opus.encode_subframe_f32(prev_f32_subframe, target_kbps, &mut discard);
}

#[inline]
pub(crate) fn append_framed_subframe(bundle: &mut [u8], cursor: &mut usize, encoded: &[u8]) -> (usize, usize) {
    let len_be = (encoded.len() as u16).to_be_bytes();
    bundle[*cursor] = len_be[0];
    bundle[*cursor + 1] = len_be[1];
    *cursor += 2;
    let start = *cursor;
    bundle[start..start + encoded.len()].copy_from_slice(encoded);
    *cursor += encoded.len();
    (start, encoded.len())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn reset_tx_inactive_state(
    opus_encoder: &Option<OpusStreamEncoder>,
    opus_needs_reset: &mut bool,
    tx_work_tracker: &mut QuantumWorkTracker,
    party_telem: &PartyHostTelemetry,
    fec_hist_len: &mut usize,
    has_prev_subframe: &mut bool,
    prev_f32_subframe: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    opus_red: &mut OpusRedHistory,
) {
    if opus_encoder.is_some() {
        *opus_needs_reset = true;
    }
    tx_work_tracker.reset();
    party_telem.work_duration_p95_us.store(0, Ordering::Relaxed);
    *fec_hist_len = 0;
    *has_prev_subframe = false;
    prev_f32_subframe.fill(0.0);
    opus_red.clear();
}

pub(crate) const PARTY_PEER_GAIN_UNITY_EPSILON: f32 = 0.05;

#[inline]
pub(crate) fn gain_db_to_host_volume(gain_db: f32) -> u8 {
    let clean = sanitize_party_peer_gain_db(gain_db);
    if clean.abs() < PARTY_PEER_GAIN_UNITY_EPSILON {
        return 100;
    }
    let linear = 10.0_f32.powf(clean / 20.0);
    (linear * 100.0).round().clamp(0.0, 100.0) as u8
}

#[inline]
pub(crate) fn party_peer_stream_id(base_group_delay_ms: u16, peer_delay_trim_ms: i16) -> u8 {
    let trim = peer_delay_trim_ms.clamp(PARTY_PEER_DELAY_TRIM_MIN_MS, PARTY_PEER_DELAY_TRIM_MAX_MS);
    if base_group_delay_ms > 0 || trim > 0 {
        (((base_group_delay_ms as i32 + trim as i32).clamp(0, 510)) / 2) as u8
    } else {
        0
    }
}

#[inline]
pub(crate) fn party_peers_all_unity(peers: &HashMap<SocketAddr, PartyPeerState>) -> bool {
    peers
        .values()
        .all(|p| p.gain_db.abs() < PARTY_PEER_GAIN_UNITY_EPSILON && p.delay_trim_ms == 0)
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn pack_party_peer_datagram(
    base_hdr: WireHeader,
    peer_gain_db: f32,
    peer_delay_trim_ms: i16,
    base_group_delay_ms: u16,
    primary: &[u8],
    f1: &[u8],
    f2: &[u8],
    session_key: Option<&audioshare_protocol::crypto::SessionKey>,
    out: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
) -> Result<usize, audioshare_protocol::wire::WireError> {
    let mut peer_hdr = base_hdr;
    let peer_vol = gain_db_to_host_volume(peer_gain_db);
    let peer_stream_id = party_peer_stream_id(base_group_delay_ms, peer_delay_trim_ms);
    peer_hdr.host_volume = peer_vol;
    peer_hdr.stream_id = peer_stream_id;
    // Prevent ChaCha20-Poly1305 (key, nonce) reuse across differing host_volume
    // AADs when encrypted Party packets are re-packed per peer. A bijection of
    // (peer_vol + 1) <= 100 us guarantees distinct nonces for every distinct
    // attenuated host_volume vs the unity packet with <0.1 ms timing impact.
    // (`stream_id` is already part of the AEAD nonce in `crypto.rs`.)
    if session_key.is_some() && peer_vol != base_hdr.host_volume {
        let nonce_offset = u32::from(peer_vol).wrapping_add(1);
        peer_hdr.tx_timestamp_us = peer_hdr.tx_timestamp_us.wrapping_add(nonce_offset);
    }
    pack_datagram_with_key(peer_hdr, primary, f1, f2, session_key, out).or_else(|_| {
        pack_datagram_with_key(peer_hdr, primary, &[], &[], session_key, out)
    })
}

#[inline]
pub(crate) fn select_party_opus_red_slices(
    opus_red: &OpusRedHistory,
    primary_len: usize,
    encrypted: bool,
) -> (&[u8], &[u8]) {
    opus_red.fec_slices_for_mtu(primary_len, encrypted)
}

#[inline]
pub(crate) fn pack_party_tx_datagram(
    hdr: WireHeader,
    primary: &[u8],
    f1: &[u8],
    f2: &[u8],
    session_key: Option<&audioshare_protocol::crypto::SessionKey>,
    out: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
) -> Result<usize, audioshare_protocol::wire::WireError> {
    pack_datagram_with_key(hdr, primary, f1, f2, session_key, out).or_else(|_| {
        // An oversized lossless burst + FEC would otherwise drop the whole
        // datagram. Retry without any FEC backups (ADPCM or Opus RED) so loud
        // audio still reaches listeners.
        pack_datagram_with_key(hdr, primary, &[], &[], session_key, out)
    })
}

#[inline]
pub(crate) fn send_single_datagram(
    packet: &[u8],
    target: SocketAddr,
    socket: &UdpSocket,
    socket_v6: &mut Option<UdpSocket>,
    use_hardware_mic: bool,
    adb_mic_sender: &mut Option<AdbMicTcpSender>,
    session_key: Option<&audioshare_protocol::crypto::SessionKey>,
) {
    if use_hardware_mic && target.ip().is_loopback() {
        if adb_mic_sender.is_none() {
            *adb_mic_sender = AdbMicTcpSender::spawn(target, session_key.cloned());
        }
        if let Some(ref sender) = *adb_mic_sender {
            sender.enqueue(packet);
        }
    } else if target.is_ipv6() {
        if socket_v6.is_none() {
            *socket_v6 = bind_ipv6_udp_socket_for_mode(use_hardware_mic);
        }
        if let Some(ref s6) = *socket_v6 {
            let _ = s6.send_to(packet, target);
        }
    } else {
        let _ = socket.send_to(packet, target);
    }
}

/// Last Phone Mic `stream_epoch` emitted by this process so consecutive stream
/// restarts never collide on the same non-zero byte (eliminating the 1/255 chance).
pub(crate) static LAST_MIC_STREAM_EPOCH: AtomicU8 = AtomicU8::new(0);

/// Pure, zero-allocation mapping from `(prev_epoch, random_byte)` to a non-zero
/// `stream_epoch` in `1..=255`. When `prev_epoch != 0`, maps `random_byte % 254`
/// bijectively onto `{1..=255} \ {prev_epoch}` so consecutive restarts never collide.
#[inline]
pub(crate) const fn next_unique_stream_epoch(prev_epoch: u8, random_byte: u8) -> u8 {
    if prev_epoch == 0 {
        (random_byte % 255) + 1
    } else {
        let base = (random_byte % 254) + 1;
        if base >= prev_epoch {
            base + 1
        } else {
            base
        }
    }
}

/// Generates a non-zero per-session random `stream_epoch` (`1..=255`) from the
/// protocol's OS CSPRNG-backed `SessionHandshakeSalt`. Avoiding `0` preserves
/// backwards compatibility with legacy senders/receivers where `stream_id == 0`
/// falls back to the 1.5 s idle-standby timeout, and tracking
/// `LAST_MIC_STREAM_EPOCH` guarantees consecutive restarts never collide.
#[inline]
pub(crate) fn generate_hw_mic_stream_epoch() -> u8 {
    let salt = audioshare_protocol::crypto::SessionHandshakeSalt::generate();
    let bytes = salt.as_bytes();
    let folded = bytes.iter().fold(0u8, |acc, &b| acc ^ b);
    let mut selected = 1u8;
    let _ = LAST_MIC_STREAM_EPOCH.try_update(Ordering::Relaxed, Ordering::Relaxed, |prev| {
        let next = next_unique_stream_epoch(prev, folded);
        selected = next;
        Some(next)
    });
    selected
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn send_datagram_to_peers(
    shared_packet: &[u8],
    base_hdr: WireHeader,
    base_group_delay_ms: u16,
    primary: &[u8],
    f1: &[u8],
    f2: &[u8],
    session_key: Option<&audioshare_protocol::crypto::SessionKey>,
    peer_dgram: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
    peers: &HashMap<SocketAddr, PartyPeerState>,
    socket: &UdpSocket,
    socket_v6: &mut Option<UdpSocket>,
    use_hardware_mic: bool,
    adb_mic_sender: &mut Option<AdbMicTcpSender>,
) {
    // Fast path: in hardware-mic mode (where `base_hdr.stream_id` carries the
    // per-start random `stream_epoch`) or when all Party peers are at unity gain
    // and zero delay trim, send the single shared datagram without re-packing.
    if use_hardware_mic || party_peers_all_unity(peers) {
        for &target in peers.keys() {
            send_single_datagram(shared_packet, target, socket, socket_v6, use_hardware_mic, adb_mic_sender, session_key);
        }
        return;
    }

    // Per-peer trim path: reuse the already-encoded payload and only re-pack
    // the wire header/HMAC for peers whose effective host_volume or stream_id differs.
    for (&target, state) in peers {
        let peer_vol = gain_db_to_host_volume(state.gain_db);
        let peer_stream_id = party_peer_stream_id(base_group_delay_ms, state.delay_trim_ms);
        if peer_vol == base_hdr.host_volume && peer_stream_id == base_hdr.stream_id {
            send_single_datagram(shared_packet, target, socket, socket_v6, use_hardware_mic, adb_mic_sender, session_key);
        } else if let Ok(peer_len) = pack_party_peer_datagram(
            base_hdr,
            state.gain_db,
            state.delay_trim_ms,
            base_group_delay_ms,
            primary,
            f1,
            f2,
            session_key,
            peer_dgram,
        ) {
            send_single_datagram(&peer_dgram[..peer_len], target, socket, socket_v6, use_hardware_mic, adb_mic_sender, session_key);
        }
    }
}

impl PhoneMicTransmitter {
    pub fn start(target_hosts: &str, use_hardware_mic: bool) -> Result<Self, String> {
        Self::start_with_pin(target_hosts, use_hardware_mic, None)
    }

    pub fn start_with_pin(
        target_hosts: &str,
        use_hardware_mic: bool,
        pin: Option<&str>,
    ) -> Result<Self, String> {
        let ifaces = list_valid_host_interfaces();
        let local_ips: Vec<IpAddr> = ifaces.iter().map(|iface| iface.ip).collect();
        let has_usb_iface = ifaces.iter().any(|iface| iface.is_usb_tethering);
        let static_targets =
            parse_target_endpoints_for_mode(target_hosts, use_hardware_mic, &local_ips, has_usb_iface);
        // Hardware-mic mode streams to explicitly configured PC receivers. A
        // Party host is allowed to start with only its beacon: peer phones
        // register themselves by HELLO/feedback and never rely on broadcast.
        if use_hardware_mic && static_targets.is_empty() {
            return Err("No valid target endpoints found for transmitter".into());
        }

        let socket = bind_phone_mic_socket(use_hardware_mic).map_err(|e| e.to_string())?;
        let bound_port = socket
            .local_addr()
            .map_err(|e| format!("Failed to read party socket port: {}", e))?
            .port();
        let _ = socket.set_broadcast(true);
        let _ = socket.set_nonblocking(true);
        configure_realtime_udp_socket(&socket).map_err(|e| e.to_string())?;
        let _ = apply_udp_dscp(&socket, phone_mic_dscp_class(use_hardware_mic));

        let running = Arc::new(AtomicBool::new(true));
        let mic_input_ring = Arc::new(BurstDecouplerRing::new());
        let mut initial_peers = initial_party_peers(&static_targets, Instant::now());
        let initial_trim_gen = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
        if let Ok(trims) = party_peer_trims_store().lock() {
            apply_party_peer_trims(&mut initial_peers, &trims);
        }
        let initial_peer_snapshot = build_party_peers_snapshot(&initial_peers);
        let initial_profile = PARTY_DESIRED_CODEC_PROFILE.load(Ordering::Relaxed);
        let initial_bitrate = PARTY_DESIRED_BITRATE_KBPS.load(Ordering::Relaxed);
        let initial_mode = if use_hardware_mic {
            CodecMode::StudioLosslessLpc
        } else {
            let (codec, prefer_opus, _, _) =
                resolve_party_tx_params(PartyCodecProfile::from_u8(initial_profile), initial_bitrate);
            if prefer_opus {
                CodecMode::OpusRld
            } else {
                codec
            }
        };
        let party_telemetry = Arc::new(PartyHostTelemetry {
            listener_count: AtomicU8::new(unique_peer_ip_count(&initial_peers) as u8),
            active_codec_mode: AtomicU8::new(initial_mode as u8),
            desired_codec_profile: AtomicU8::new(initial_profile),
            desired_bitrate_kbps: AtomicU16::new(initial_bitrate),
            capture_vu_peak_pct: AtomicU8::new(0),
            cast_muted: AtomicBool::new(false),
            max_group_delay_ms: AtomicU16::new(0),
            pending_remote_media_cmd: AtomicU8::new(0),
            bound_port,
            rt_thread_tid: AtomicI32::new(0),
            work_duration_p95_us: AtomicU64::new(0),
            active_peers_snapshot: Mutex::new(initial_peer_snapshot),
        });
        let mut session_key = derive_phone_mic_session_key(pin);
        // The PIN is applied at transmitter start on Android, so seed the
        // shared flag from the session key before launching the Party beacon.
        // There is no live PIN-apply path in this crate: a PIN change requires
        // restarting the transmitter (and therefore the beacon), so the shared
        // atomic is seeded once here and never flipped afterwards.
        let beacon_encrypted = Arc::new(AtomicBool::new(session_key.is_some()));

        // Party peers discover this phone through the beacon on the port the
        // transmitter actually bound. Advertising a hardcoded 65530 after a
        // fallback bind leaves every listener sending HELLO to a port nobody
        // reads.
        let _party_beacon = party_beacon_port(use_hardware_mic, bound_port).map(|bound_port| {
            DiscoveryBeacon::start_with_encryption_flag(
                bound_port,
                "Party: Android".into(),
                Arc::clone(&beacon_encrypted),
            )
        });

        let tx_wake_threshold_samples = Arc::new(AtomicUsize::new(SUBFRAME_STEREO_SAMPLES));
        let run_clone = Arc::clone(&running);
        let ring_clone = Arc::clone(&mic_input_ring);
        let party_telem_clone = Arc::clone(&party_telemetry);
        let wake_threshold_clone = Arc::clone(&tx_wake_threshold_samples);
        let local_ip_cache = Arc::new(LocalIpSnapshotCache::new(local_ips));
        let iface_refresh_handle = if !use_hardware_mic {
            let iface_run = Arc::clone(&running);
            let iface_cache = Arc::clone(&local_ip_cache);
            std::thread::Builder::new()
                .name("as-ultra-iface-refresh".into())
                .spawn(move || {
                    while iface_run.load(Ordering::Relaxed) {
                        std::thread::park_timeout(Duration::from_secs(10));
                        if !iface_run.load(Ordering::Relaxed) {
                            break;
                        }
                        let ips: Vec<IpAddr> = list_valid_host_interfaces()
                            .into_iter()
                            .map(|iface| iface.ip)
                            .collect();
                        iface_cache.publish(ips);
                    }
                })
                .ok()
        } else {
            None
        };
        let tx_ip_cache = Arc::clone(&local_ip_cache);

        let handle = std::thread::Builder::new()
            .name("as-ultra-phone-mic-tx".into())
            .spawn(move || {
                promote_thread_realtime();
                #[cfg(target_os = "android")]
                unsafe {
                    party_telem_clone.rt_thread_tid.store(libc::gettid(), Ordering::Relaxed);
                }
                // Keep 2.5 ms (400 pps) single-subframe mic pacing only on USB;
                // bundle 5.0 ms (200 pps) over Wi-Fi to avoid 802.11 TX saturation.
                // A Wi-Fi target at 400 pps burns airtime and starves the
                // client's receive path, so default to 200 pps unless every
                // configured endpoint is a known USB/RNDIS/ADB-loopback subnet.
                let all_targets_usb = !static_targets.is_empty()
                    && static_targets
                        .iter()
                        .all(|addr| audioshare_host_engine::is_usb_subnet_ip(addr.ip()));
                // USB hardware mic keeps the 2.5 ms (1 subframe) cadence;
                // Wi-Fi hardware mic and Party mode start at 5 ms (2 subframes)
                // and Party may grow to 10 ms dynamically below.
                let hw_mic_subframes: usize = if use_hardware_mic && all_targets_usb {
                    1
                } else {
                    2
                };
                #[cfg(target_os = "android")]
                let mut mic_input_stream = if use_hardware_mic {
                    AAudioInputGuard::open_low_latency_mic_with_wake(
                        Arc::clone(&ring_clone),
                        Some(std::thread::current()),
                        SUBFRAME_STEREO_SAMPLES * hw_mic_subframes,
                    )
                } else {
                    None
                };
                #[cfg(target_os = "android")]
                let mut last_mic_open_attempt = Instant::now();
                let start = Instant::now();
                let mut seq: u16 = 0;
                let hw_mic_stream_epoch: u8 = if use_hardware_mic {
                    generate_hw_mic_stream_epoch()
                } else {
                    0
                };
                // Newest-first ADPCM FEC history: hist[0] = N-1 ... hist[3] = N-4.
                let mut fec_hist = [[0u8; ADPCM_FEC_BYTES]; 4];
                let mut fec_hist_len = 0usize;
                // Exact Opus RED ring ([P-1] / [P-2]) for `OpusRld` packets.
                // Self-describing blobs from `OpusRedHistory` ride in
                // `WireHeader::fec_n1` / `fec_n2`, so two consecutive dropped
                // 10 ms Opus packets heal with zero CELT PLC frames.
                let mut opus_red = OpusRedHistory::new();
                let mut dither_rng = 1u32;
                let mut noise_shaper =
                    audioshare_protocol::sync_and_eq::NoiseShapedQuantizer::new();
                // Party mode upgrades its compressed fallback to Opus RLD when
                // the encoder is available. Hardware-mic mode never compresses,
                // so skip the encoder allocation there. Transient failures retry
                // at most once per `PARTY_OPUS_RETRY_INTERVAL` instead of latching
                // off for the rest of the cast.
                let mut opus_retry = PartyOpusRetry::new(start);
                let mut opus_encoder = if use_hardware_mic {
                    None
                } else {
                    let encoder = OpusStreamEncoder::new(
                        party_telem_clone
                            .desired_bitrate_kbps
                            .load(Ordering::Relaxed)
                            .clamp(64, 320),
                    );
                    if encoder.is_none() {
                        opus_retry.note_failure(start);
                    }
                    encoder
                };
                // Keep the allocated `OpusStreamEncoder` alive across zero-peer
                // transitions, 3 s DTX pauses, and codec switches; mark it for
                // zero-allocation in-place `reset_state()` on resume instead of
                // dropping and reallocating on the RT thread.
                let mut opus_needs_reset = false;
                let mut tx_work_tracker = QuantumWorkTracker::new();
                // Retain the previous live subframe so a manual user switch
                // into Opus RLD mid-stream primes the 2.5 ms lookahead cleanly.
                let mut prev_f32_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut has_prev_subframe = false;
                let mut ctrl_buf = [0u8; 64];
                // Hoist large per-packet scratch buffers out of the RT TX loop
                // so each tick avoids re-zeroing ~12 KiB on the stack.
                let mut primary_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 4 + 8];
                let mut f32_frames = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
                let mut pcm_frames = [[0i16; SUBFRAME_STEREO_SAMPLES]; 4];
                let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                let mut peer_dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                let mut fec_pair_1 = [0u8; ADPCM_FEC_BYTES * 2];
                let mut fec_pair_2 = [0u8; ADPCM_FEC_BYTES * 2];
                let mut sidetone_proc = crate::sidetone::SidetoneProcessor::new();
                let mut sidetone_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let sidetone_queue =
                    Arc::new(crate::sidetone::SharedSidetoneQueue::new());
                #[cfg(target_os = "android")]
                let sidetone_ctl: Option<crate::sidetone::SidetoneOutputController> =
                    use_hardware_mic.then(|| {
                        crate::sidetone::SidetoneOutputController::spawn(Arc::clone(
                            &sidetone_queue,
                        ))
                    });
                let mut peers = initial_peers;
                let mut listener_ips = unique_peer_ip_count(&peers);
                // Per-peer authenticated feedback history lives in
                // `PartyPeerState::feedback_replay` so a feedback update
                // cannot reset the anti-replay watermark.
                let (mut local_ips, mut local_ips_gen) = tx_ip_cache.current_snapshot();
                let mut last_sweep = Instant::now();
                let mut last_trim_gen = initial_trim_gen;
                let mut last_snapshot_publish = Instant::now();
                let mut last_salt_rotation = Instant::now();
                let mut silent_subframes: u32 = 0;
                let mut last_tx: Option<Instant> = None;
                let mut last_vu_update = Instant::now();
                let mut last_party_dtx_heartbeat = Instant::now();
                let mut hw_mic_dtx = HwMicDtxState::new();
                let mut last_mic_cfg_tx_gen = PHONE_MIC_CFG_TX_GEN.load(Ordering::Acquire);
                let mut mic_cfg_seq: u32 = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| (d.as_millis() as u32).max(1))
                    .unwrap_or(1);
                let mut last_host_mic_cfg_seq: u32 = 0;
                let mut last_host_mic_cfg_rx_at = Instant::now() - Duration::from_secs(5);
                let mut pending_mic_cfg_retry_at: Option<Instant> = None;
                let mut pending_mic_cfg_host_gen: u64 = 0;
                // Separate IPv6 socket when any target is IPv6 (the primary
                // socket binds `0.0.0.0`, which cannot send to IPv6 peers).
                let mut socket_v6: Option<UdpSocket> = static_targets
                    .iter()
                    .any(|t| t.is_ipv6())
                    .then(|| bind_ipv6_udp_socket_for_mode(use_hardware_mic))
                    .flatten();
                // Offloaded TCP_NODELAY helper thread for USB ADB reverse
                // (`127.0.0.1:65532`) hardware-mic mode so blocking connects and
                // writes never stall the real-time audio TX thread.
                let mut adb_mic_sender: Option<AdbMicTcpSender> = if use_hardware_mic {
                    static_targets
                        .iter()
                        .find(|t| t.ip().is_loopback())
                        .and_then(|&t| AdbMicTcpSender::spawn(t, session_key.as_deref().cloned()))
                } else {
                    None
                };

                while run_clone.load(Ordering::Relaxed) {
                    #[cfg(target_os = "android")]
                    if use_hardware_mic {
                        let disconnected = mic_input_stream
                            .as_ref()
                            .map(|s| s.needs_reopen())
                            .unwrap_or(false);
                        let retry_due = mic_input_stream.is_none()
                            && last_mic_open_attempt.elapsed() >= Duration::from_millis(500);
                        if disconnected || retry_due {
                            last_mic_open_attempt = Instant::now();
                            drop(mic_input_stream.take());
                            mic_input_stream = AAudioInputGuard::open_low_latency_mic_with_wake(
                                Arc::clone(&ring_clone),
                                Some(std::thread::current()),
                                SUBFRAME_STEREO_SAMPLES * hw_mic_subframes,
                            );
                        }
                    }

                    if use_hardware_mic {
                        // Drain PC -> Phone Virtual Mic config state echoes (ASULMIC1).
                        let mut host_updated = drain_hw_mic_host_config(
                            &socket,
                            &mut ctrl_buf,
                            &static_targets,
                            &session_key,
                            &mut last_host_mic_cfg_seq,
                            &mut last_host_mic_cfg_rx_at,
                        );
                        if let Some(ref s6) = socket_v6 {
                            host_updated |= drain_hw_mic_host_config(
                                s6,
                                &mut ctrl_buf,
                                &static_targets,
                                &session_key,
                                &mut last_host_mic_cfg_seq,
                                &mut last_host_mic_cfg_rx_at,
                            );
                        }
                        if host_updated {
                            pending_mic_cfg_retry_at = None;
                        }

                        // Send Phone -> PC Virtual Mic config command when user taps Pickup/Gate/RNNoise.
                        let cur_tx_gen = PHONE_MIC_CFG_TX_GEN.load(Ordering::Acquire);
                        let retry_due = pending_mic_cfg_retry_at
                            .map(|at| {
                                Instant::now() >= at
                                    && PHONE_MIC_CFG_HOST_GEN.load(Ordering::Acquire)
                                        == pending_mic_cfg_host_gen
                            })
                            .unwrap_or(false);
                        if cur_tx_gen != last_mic_cfg_tx_gen || retry_due {
                            let is_new = cur_tx_gen != last_mic_cfg_tx_gen;
                            if is_new {
                                last_mic_cfg_tx_gen = cur_tx_gen;
                                mic_cfg_seq = mic_cfg_seq.wrapping_add(1).max(1);
                                pending_mic_cfg_host_gen =
                                    PHONE_MIC_CFG_HOST_GEN.load(Ordering::Acquire);
                                pending_mic_cfg_retry_at =
                                    Some(Instant::now() + Duration::from_millis(80));
                            } else {
                                pending_mic_cfg_retry_at = None;
                            }
                            let pkt = MicConfigPacket {
                                pickup_mode: PHONE_MIC_CFG_PICKUP_MODE.load(Ordering::Relaxed),
                                gate_threshold_db: PHONE_MIC_CFG_GATE_DB.load(Ordering::Relaxed),
                                rnnoise_enabled: PHONE_MIC_CFG_RNNOISE.load(Ordering::Relaxed),
                                from_host: false,
                                config_seq: mic_cfg_seq,
                                auth_tag: [0u8; 16],
                            };
                            let mut out = [0u8; MIC_CONFIG_LEN];
                            pkt.encode_signed(session_key.as_deref(), &mut out);
                            for &target in &static_targets {
                                send_single_datagram(&out, target, &socket, &mut socket_v6, true, &mut adb_mic_sender, session_key.as_deref());
                            }
                        }
                    }

                    if !use_hardware_mic {
                        // Party Mode only: accept incoming HELLO and
                        // ClientFeedbackPacket from both IPv4 and IPv6 peer
                        // phones for Multi-Phone Group Sync. In hardware-mic
                        // mode this socket is ephemeral and port 65530 belongs
                        // to ClientEngine, so there is nothing to listen for.
                        let mut peers_changed = drain_party_ctrl_socket(
                            &socket,
                            &mut ctrl_buf,
                            &local_ips,
                            &session_key,
                            &mut peers,
                            &static_targets,
                            &party_telem_clone,
                        );
                        if let Some(ref s6) = socket_v6 {
                            peers_changed |= drain_party_ctrl_socket(
                                s6,
                                &mut ctrl_buf,
                                &local_ips,
                                &session_key,
                                &mut peers,
                                &static_targets,
                                &party_telem_clone,
                            );
                        }
                        // Peers send feedback every 500 ms. A peer that stopped
                        // sending is removed after 10 s so its old port and
                        // Bluetooth delay cannot pin the group-sync alignment
                        // forever. Configured PC endpoints stay.
                        if last_sweep.elapsed() >= Duration::from_secs(1) {
                            last_sweep = Instant::now();
                            let before_len = peers.len();
                            expire_party_peers(&mut peers, &static_targets, last_sweep);
                            if peers.len() != before_len {
                                peers_changed = true;
                            }
                        }
                        let mut snapshot_dirty = peers_changed;
                        let trim_gen = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
                        if peers_changed || trim_gen != last_trim_gen {
                            if let Ok(trims) = party_peer_trims_store().try_lock() {
                                apply_party_peer_trims(&mut peers, &trims);
                                last_trim_gen = trim_gen;
                                snapshot_dirty = true;
                            }
                        }
                        if peers_changed {
                            listener_ips = unique_peer_ip_count(&peers);
                        }
                        if snapshot_dirty
                            || last_snapshot_publish.elapsed() >= Duration::from_millis(500)
                        {
                            if let Ok(mut snap_guard) =
                                party_telem_clone.active_peers_snapshot.try_lock()
                            {
                                fill_party_peers_snapshot(&peers, &mut snap_guard);
                                last_snapshot_publish = Instant::now();
                            }
                        }
                        // Non-blocking snapshot swap from the background
                        // interface-refresher thread: zero syscalls and zero
                        // heap allocations on the RT audio TX loop.
                        tx_ip_cache.try_refresh_nonblocking(&mut local_ips, &mut local_ips_gen);
                    }
                    // Rotate the AEAD session salt every 30 minutes in BOTH
                    // Party Mode and hardware Phone Mic mode so `tx_timestamp_us`
                    // (which wraps at 71.58 minutes) never causes ChaCha20-Poly1305
                    // nonce reuse on long encrypted calls.
                    if last_salt_rotation.elapsed() >= PARTY_SALT_ROTATION_INTERVAL {
                        last_salt_rotation = Instant::now();
                        if let Some(ref mut key) = session_key {
                            key.rotate_session_salt();
                        }
                    }

                    // A single listener may be registered on two ports (a
                    // configured PC endpoint plus its dynamic HELLO source),
                    // so peer telemetry counts distinct listener IPs (cached).
                    party_telem_clone
                        .listener_count
                        .store(listener_ips.min(255) as u8, Ordering::Relaxed);
                    // User-locked Party codec/framing/bitrate: never auto-flip
                    // mid-stream on loss or peer fluctuations.
                    let desired_profile = PartyCodecProfile::from_u8(
                        party_telem_clone
                            .desired_codec_profile
                            .load(Ordering::Relaxed),
                    );
                    let desired_kbps = party_telem_clone
                        .desired_bitrate_kbps
                        .load(Ordering::Relaxed);
                    let (party_packet_codec, party_prefer_opus, party_subframes, party_kbps) =
                        resolve_party_tx_params(desired_profile, desired_kbps);
                    let subframes_per_pkt = if use_hardware_mic {
                        hw_mic_subframes
                    } else {
                        party_subframes
                    };
                    let min_tx_gap = Duration::from_micros(phone_mic_min_gap_us(subframes_per_pkt));

                    trim_phone_mic_backlog(&ring_clone, subframes_per_pkt, &mut dither_rng);

                    // Zero-peer fast path: keep the capture ring drained and
                    // publish a live VU meter for the DRM/OEM silence warning,
                    // but skip noise shaping, LPC/Opus, FEC and AEAD packing
                    // while nobody is listening.
                    if peers.is_empty() {
                        if use_hardware_mic {
                            sidetone_proc.reset();
                            sidetone_queue.request_clear();
                            #[cfg(target_os = "android")]
                            if let Some(ref ctl) = sidetone_ctl {
                                ctl.set_active(false);
                            }
                        }
                        // The last listener may have just disconnected: clear
                        // the stale group-sync badge and reset DTX history so
                        // the next peer starts from a clean silence count.
                        party_telem_clone
                            .max_group_delay_ms
                            .store(0, Ordering::Relaxed);
                        let idle_mode = if use_hardware_mic {
                            CodecMode::StudioLosslessLpc
                        } else if party_prefer_opus {
                            CodecMode::OpusRld
                        } else {
                            party_packet_codec
                        };
                        party_telem_clone
                            .active_codec_mode
                            .store(idle_mode as u8, Ordering::Relaxed);
                        tx_work_tracker.reset();
                        party_telem_clone
                            .work_duration_p95_us
                            .store(0, Ordering::Relaxed);
                        silent_subframes = 0;
                        hw_mic_dtx.reset();
                        has_prev_subframe = false;
                        prev_f32_subframe.fill(0.0);
                        wake_threshold_clone.store(SUBFRAME_STEREO_SAMPLES, Ordering::Relaxed);
                        if ring_clone.available_samples() >= SUBFRAME_STEREO_SAMPLES {
                            ring_clone.pop_exact_or_dither(&mut f32_frames[0], &mut dither_rng);
                            let peak = if party_telem_clone.cast_muted.load(Ordering::Relaxed) {
                                0.0
                            } else {
                                f32_frames[0].iter().fold(0.0f32, |m, s| m.max(s.abs()))
                            };
                            store_capture_vu_peak(&party_telem_clone, peak);
                            last_vu_update = Instant::now();
                            if opus_encoder.is_some() {
                                opus_needs_reset = true;
                            }
                            fec_hist_len = 0;
                            // No listener means no Opus chain to continue.
                            opus_red.clear();
                        } else {
                            if last_vu_update.elapsed() >= Duration::from_millis(250) {
                                party_telem_clone
                                    .capture_vu_peak_pct
                                    .store(0, Ordering::Relaxed);
                            }
                            std::thread::park_timeout(Duration::from_millis(20));
                        }
                        continue;
                    }

                    let needed_samples = SUBFRAME_STEREO_SAMPLES * subframes_per_pkt;
                    wake_threshold_clone.store(needed_samples, Ordering::Relaxed);
                    if ring_clone.available_samples() >= needed_samples
                    {
                        // Space catch-up packets. A 10-20 ms record burst
                        // otherwise leaves in one 2.4 GHz TXOP and overflows
                        // the phone's Wi-Fi queue.
                        if let Some(last) = last_tx {
                            let since_tx = last.elapsed();
                            if since_tx < min_tx_gap {
                                std::thread::sleep(min_tx_gap - since_tx);
                            }
                        }

                        let tx_work_start = Instant::now();
                        let base_seq = seq;
                        let mut cursor = 0usize;
                        let mut packet_is_silent = true;
                        // Collect the whole packet before choosing a codec. If
                        // Opus fails on the second subframe, rebuilding the
                        // first one as VBR keeps every datagram single-codec;
                        // the receiver never has to guess per subframe.
                        // Keep native f32 for Opus; quantize only when actually
                        // encoding non-Opus (!dtx && !opus_primary). `cast_muted`
                        // zeroes the capture at the source so peers hear silence.
                        let muted = party_telem_clone.cast_muted.load(Ordering::Relaxed);
                        let mut pkt_peak = 0.0f32;
                        for frame in f32_frames.iter_mut().take(subframes_per_pkt) {
                            ring_clone.pop_exact_or_dither(frame, &mut dither_rng);
                            if muted {
                                frame.fill(0.0);
                            }
                            if use_hardware_mic {
                                let want_sidetone =
                                    !muted && crate::sidetone::GLOBAL_SIDETONE_CONFIG.is_active();
                                if want_sidetone {
                                    let n = sidetone_proc.process_frame_into(
                                        frame,
                                        &mut sidetone_buf,
                                        &crate::sidetone::GLOBAL_SIDETONE_CONFIG,
                                        false,
                                    );
                                    sidetone_queue.push_stereo(&sidetone_buf[..n]);
                                } else {
                                    sidetone_proc.reset();
                                    sidetone_queue.request_clear();
                                }
                                #[cfg(target_os = "android")]
                                if let Some(ref ctl) = sidetone_ctl {
                                    ctl.set_active(want_sidetone);
                                }
                            }
                            let mut sf_peak = 0.0f32;
                            for &s in frame.iter() {
                                sf_peak = sf_peak.max(s.abs());
                            }
                            pkt_peak = pkt_peak.max(sf_peak);
                            if sf_peak > PARTY_SILENCE_PEAK_THRESHOLD {
                                packet_is_silent = false;
                                silent_subframes = 0;
                            } else {
                                silent_subframes = silent_subframes.saturating_add(1);
                            }
                        }
                        store_capture_vu_peak(&party_telem_clone, pkt_peak);
                        last_vu_update = Instant::now();

                        seq = seq.wrapping_add(subframes_per_pkt as u16);

                        // - Phone Mic (`use_hardware_mic == true`): immediate
                        //   DTX on mute, 1.5 s (600 subframe) hangover on
                        //   silence, 200 ms (5 pps) SilenceHeartbeat keepalive,
                        //   and instant wake on speech onset.
                        // - Party Mode (`use_hardware_mic == false`): existing
                        //   3.0 s (1200 subframe) silence holdoff + 200 ms
                        //   keepalive.
                        let dtx = if use_hardware_mic {
                            let now_ms = start.elapsed().as_millis() as u64;
                            let decision = hw_mic_dtx.step(
                                muted,
                                packet_is_silent,
                                subframes_per_pkt as u32,
                                now_ms,
                            );
                            if decision.dtx_active {
                                reset_tx_inactive_state(
                                    &opus_encoder,
                                    &mut opus_needs_reset,
                                    &mut tx_work_tracker,
                                    &party_telem_clone,
                                    &mut fec_hist_len,
                                    &mut has_prev_subframe,
                                    &mut prev_f32_subframe,
                                    &mut opus_red,
                                );
                                if !decision.send_heartbeat {
                                    // Nothing goes out: leave last_tx at the last
                                    // real transmission so anti-burst pacing tracks
                                    // actual sends, not silent skips.
                                    continue;
                                }
                            }
                            decision.dtx_active
                        } else {
                            let party_dtx = party_dtx_active(packet_is_silent, silent_subframes);
                            if party_dtx {
                                reset_tx_inactive_state(
                                    &opus_encoder,
                                    &mut opus_needs_reset,
                                    &mut tx_work_tracker,
                                    &party_telem_clone,
                                    &mut fec_hist_len,
                                    &mut has_prev_subframe,
                                    &mut prev_f32_subframe,
                                    &mut opus_red,
                                );
                                let now = Instant::now();
                                if !party_dtx_heartbeat_due(last_party_dtx_heartbeat, now) {
                                    // Nothing goes out: leave last_tx at the last
                                    // real transmission so anti-burst pacing tracks
                                    // actual sends, not silent skips.
                                    continue;
                                }
                                last_party_dtx_heartbeat = now;
                            }
                            party_dtx
                        };

                        // Strictly honor the user-locked Party codec/bitrate so
                        // Party Mode never flips codecs mid-stream unless the
                        // user explicitly selects another codec. Hardware-mic
                        // mode always stays lossless for PC Virtual Mic.
                        let packet_codec = if use_hardware_mic {
                            CodecMode::StudioLosslessLpc
                        } else {
                            party_packet_codec
                        };
                        let target_kbps = party_kbps;
                        let use_compressed =
                            !use_hardware_mic && packet_codec == CodecMode::CompressedLowDelay;
                        let want_opus = use_compressed && party_prefer_opus;

                        // Opus is stateful and the receiver drops its decoder
                        // on every non-Opus frame. Mirror that here: drop the
                        // encoder when leaving Opus so a later user switch
                        // starts cleanly, and prime its 2.5 ms lookahead with
                        // `prev_f32_subframe` so manual switches don't click.
                        if !dtx {
                            if !want_opus {
                                if opus_encoder.is_some() {
                                    opus_needs_reset = true;
                                }
                                opus_retry.clear();
                                // Leaving Opus invalidates the exact-Opus RED
                                // history; ADPCM FEC takes over again.
                                opus_red.clear();
                            } else if opus_encoder.is_none() {
                                let retry_now = Instant::now();
                                if !opus_retry.is_failed() || opus_retry.retry_due(retry_now) {
                                    opus_retry.take_retry(retry_now);
                                    opus_encoder = OpusStreamEncoder::new(target_kbps);
                                    opus_needs_reset = false;
                                    if opus_encoder.is_none() {
                                        opus_retry.note_failure(retry_now);
                                    } else if let Some(enc_opus) = opus_encoder.as_mut() {
                                        if has_prev_subframe {
                                            prime_opus_encoder(enc_opus, &prev_f32_subframe, target_kbps);
                                        }
                                    }
                                }
                            } else if opus_needs_reset {
                                opus_needs_reset = false;
                                let reset_ok = opus_encoder.as_mut().is_some_and(|enc_opus| {
                                    enc_opus.set_bitrate_kbps(target_kbps);
                                    let ok = enc_opus.reset_state();
                                    if ok && has_prev_subframe {
                                        prime_opus_encoder(enc_opus, &prev_f32_subframe, target_kbps);
                                    }
                                    ok
                                });
                                if !reset_ok {
                                    opus_encoder = None;
                                    opus_retry.note_failure(Instant::now());
                                }
                            }
                        }

                        let mut codec_mode = packet_codec;
                        // Byte ranges of this packet's tagged Opus subframes
                        // inside `primary_bundle`, captured for the RED ring.
                        let mut opus_sf_ranges: [(usize, usize); 4] = [(0, 0); 4];
                        let mut opus_sf_count = 0usize;
                        if !dtx {
                            let mut opus_primary = want_opus && opus_encoder.is_some();
                            if opus_primary {
                                for f32_frame in f32_frames.iter().take(subframes_per_pkt) {
                                    let encoded = opus_encoder.as_mut().and_then(|enc_opus| {
                                        enc_opus.encode_subframe_f32(
                                            f32_frame,
                                            target_kbps,
                                            &mut enc,
                                        )
                                    });
                                    let Some(enc_len) = encoded else {
                                        // Opus failed: back off for 2 s and rebuild this
                                        // packet as VBR until the bounded retry succeeds.
                                        opus_encoder = None;
                                        opus_retry.note_failure(Instant::now());
                                        opus_primary = false;
                                        opus_sf_count = 0;
                                        opus_red.clear();
                                        break;
                                    };
                                    opus_sf_ranges[opus_sf_count] = append_framed_subframe(
                                        &mut primary_bundle,
                                        &mut cursor,
                                        &enc[..enc_len],
                                    );
                                    opus_sf_count += 1;
                                }
                            }
                            if !opus_primary {
                                cursor = 0;
                                for idx in 0..subframes_per_pkt {
                                    // Quantize with high-pass TPDF dither and 0.85
                                    // error feedback only on non-Opus, non-DTX frames.
                                    noise_shaper.quantize_stereo_subframe(
                                        &f32_frames[idx],
                                        &mut pcm_frames[idx],
                                    );
                                    let frame = &pcm_frames[idx];
                                    let enc_len = if use_compressed {
                                        encode_vbr_subframe(frame, target_kbps, &mut enc)
                                    } else {
                                        encode_lossless_subframe(frame, &mut enc)
                                    };
                                    append_framed_subframe(
                                        &mut primary_bundle,
                                        &mut cursor,
                                        &enc[..enc_len],
                                    );
                                }
                            }
                            prev_f32_subframe = f32_frames[subframes_per_pkt - 1];
                            has_prev_subframe = true;
                            codec_mode = if opus_primary {
                                CodecMode::OpusRld
                            } else {
                                packet_codec
                            };
                        }
                        // All `primary_bundle` writes are complete: borrow the
                        // tagged Opus subframes for the RED packer.
                        let mut opus_slices: [&[u8]; 4] = [&[]; 4];
                        for i in 0..opus_sf_count {
                            let (start, len) = opus_sf_ranges[i];
                            opus_slices[i] = &primary_bundle[start..start + len];
                        }
                        // Group-sync alignment only makes sense with at least
                        // two distinct listeners; a single listener's two
                        // ports must not enable it.
                        let max_peer_delay_ms = compute_max_peer_delay_ms(listener_ips, &peers);
                        party_telem_clone
                            .max_group_delay_ms
                            .store(max_peer_delay_ms, Ordering::Relaxed);
                        let wire_mode = if dtx { CodecMode::SilenceHeartbeat } else { codec_mode };
                        party_telem_clone
                            .active_codec_mode
                            .store(wire_mode as u8, Ordering::Relaxed);
                        let mut hdr = build_party_header(
                            wire_mode,
                            if dtx { 0 } else { subframes_per_pkt as u8 },
                            session_key.is_some(),
                            base_seq,
                            start,
                            max_peer_delay_ms,
                        );
                        if use_hardware_mic {
                            hdr.stream_id = hw_mic_stream_epoch;
                        }

                        let primary = if dtx {
                            &[][..]
                        } else {
                            &primary_bundle[..cursor]
                        };
                        // 10 ms / 4-subframe VBR framing carries the previous
                        // four subframes interleaved across the two fields:
                        // [N-1,N-3] / [N-2,N-4]. The first frame of each field
                        // keeps its legacy meaning for old clients.
                        let (n1_len, n2_len) = if dtx || codec_mode == CodecMode::OpusRld {
                            (0, 0)
                        } else {
                            let pair_fec = subframes_per_pkt == 4;
                            pack_fec_history(
                                pair_fec,
                                &fec_hist,
                                fec_hist_len,
                                &mut fec_pair_1,
                                &mut fec_pair_2,
                            )
                        };
                        if !dtx {
                            if codec_mode == CodecMode::OpusRld {
                                // A zero-lookahead ADPCM backup would jump the
                                // waveform by one subframe, so suppress it.
                                // The FEC slots instead carry the exact prior
                                // Opus packets (see `f1` / `f2` below).
                                fec_hist_len = 0;
                            } else {
                                for frame in pcm_frames.iter().take(subframes_per_pkt) {
                                    push_fec_history(&mut fec_hist, &mut fec_hist_len, frame);
                                }
                            }
                        }
                        // Opus RLD piggybacks the exact prior packets in the
                        // FEC slots; a zero-lookahead ADPCM backup would jump
                        // the waveform by one subframe. Non-Opus mode keeps
                        // the existing 4-slot ADPCM FEC history layout.
                        let (f1, f2): (&[u8], &[u8]) = if dtx {
                            (&[], &[])
                        } else if codec_mode == CodecMode::OpusRld {
                            select_party_opus_red_slices(
                                &opus_red,
                                primary.len(),
                                session_key.is_some(),
                            )
                        } else {
                            (&fec_pair_1[..n1_len], &fec_pair_2[..n2_len])
                        };
                        let packed = pack_party_tx_datagram(
                            hdr,
                            primary,
                            f1,
                            f2,
                            session_key.as_deref(),
                            &mut dgram,
                        );
                        if let Ok(pkt_len) = packed {
                            send_datagram_to_peers(
                                &dgram[..pkt_len],
                                hdr,
                                max_peer_delay_ms,
                                primary,
                                f1,
                                f2,
                                session_key.as_deref(),
                                &mut peer_dgram,
                                &peers,
                                &socket,
                                &mut socket_v6,
                                use_hardware_mic,
                                &mut adb_mic_sender,
                            );
                            last_tx = Some(Instant::now());

                            // P becomes [P-1] for the next Opus packet and the
                            // old [P-1] becomes [P-2]. A bitrate spike that
                            // cannot fit in 255 B leaves [P-1] empty for one
                            // packet instead of dropping the whole datagram.
                            if !dtx && codec_mode == CodecMode::OpusRld {
                                opus_red.push_packet(base_seq, &opus_slices[..opus_sf_count]);
                            }
                        }
                        if !dtx {
                            let tx_us = tx_work_start
                                .elapsed()
                                .as_micros()
                                .clamp(1, u32::MAX as u128) as u32;
                            if let Some(p95_us) = tx_work_tracker.record(tx_us) {
                                party_telem_clone
                                    .work_duration_p95_us
                                    .store(p95_us, Ordering::Relaxed);
                            }
                        }
                    } else {
                        // If capture stalls (AAudio disconnect or MediaProjection
                        // silence/revoke), zero the VU meter after 250 ms so the UI
                        // never stays frozen on the last peak and Party Mode's
                        // silence warning can trigger.
                        let dry_for = last_vu_update.elapsed();
                        if dry_for >= Duration::from_millis(250) {
                            party_telem_clone
                                .capture_vu_peak_pct
                                .store(0, Ordering::Relaxed);
                            if use_hardware_mic {
                                sidetone_proc.reset();
                                sidetone_queue.request_clear();
                                #[cfg(target_os = "android")]
                                if let Some(ref ctl) = sidetone_ctl {
                                    ctl.set_active(false);
                                }
                            }
                        }
                        // When Party Mode's capture ring stays dry for >= 3 s
                        // (e.g. paused music), emit periodic 200 ms DTX
                        // SilenceHeartbeat packets so Android peer phones don't
                        // hit their 5-minute silence watchdog.
                        if !use_hardware_mic
                            && !peers.is_empty()
                            && dry_for >= Duration::from_secs(3)
                        {
                            let now = Instant::now();
                            if party_dtx_heartbeat_due(last_party_dtx_heartbeat, now) {
                                last_party_dtx_heartbeat = now;
                                reset_tx_inactive_state(
                                    &opus_encoder,
                                    &mut opus_needs_reset,
                                    &mut tx_work_tracker,
                                    &party_telem_clone,
                                    &mut fec_hist_len,
                                    &mut has_prev_subframe,
                                    &mut prev_f32_subframe,
                                    &mut opus_red,
                                );
                                let base_seq = seq;
                                seq = seq.wrapping_add(subframes_per_pkt as u16);
                                let max_peer_delay_ms = compute_max_peer_delay_ms(listener_ips, &peers);
                                party_telem_clone
                                    .max_group_delay_ms
                                    .store(max_peer_delay_ms, Ordering::Relaxed);
                                party_telem_clone
                                    .active_codec_mode
                                    .store(CodecMode::SilenceHeartbeat as u8, Ordering::Relaxed);
                                let hdr = build_party_header(
                                    CodecMode::SilenceHeartbeat,
                                    0,
                                    session_key.is_some(),
                                    base_seq,
                                    start,
                                    max_peer_delay_ms,
                                );
                                if let Ok(pkt_len) = pack_datagram_with_key(
                                    hdr,
                                    &[],
                                    &[],
                                    &[],
                                    session_key.as_deref(),
                                    &mut dgram,
                                ) {
                                    send_datagram_to_peers(
                                        &dgram[..pkt_len],
                                        hdr,
                                        max_peer_delay_ms,
                                        &[],
                                        &[],
                                        &[],
                                        session_key.as_deref(),
                                        &mut peer_dgram,
                                        &peers,
                                        &socket,
                                        &mut socket_v6,
                                        false,
                                        &mut adb_mic_sender,
                                    );
                                }
                            }
                        }
                        let park_timeout = if dry_for >= Duration::from_millis(250) {
                            Duration::from_millis(20)
                        } else {
                            Duration::from_millis(5)
                        };
                        std::thread::park_timeout(park_timeout);
                    }
                }
                party_telem_clone
                    .work_duration_p95_us
                    .store(0, Ordering::Relaxed);
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            running,
            mic_input_ring,
            party_telemetry,
            tx_wake_threshold_samples,
            _party_beacon,
            iface_refresh_handle,
            handle: Some(handle),
        })
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(ref h) = self.handle {
            h.thread().unpark();
        }
        if let Some(ref h) = self.iface_refresh_handle {
            h.thread().unpark();
        }
        drop(self._party_beacon.take());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.iface_refresh_handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for PhoneMicTransmitter {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod party_peer_bug_hunter_tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn register_party_peer_preserves_delay_and_fec_for_existing_peer() {
        let mut peers = HashMap::new();
        let src = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 45000);
        let now = Instant::now();
        assert!(update_party_peer_feedback(&mut peers, src, 140, 25, 1, false, &[], now));
        register_party_peer(&mut peers, src, &[], now + Duration::from_millis(50));
        let st = peers.get(&src).expect("peer present");
        assert_eq!(st.delay_ms, 140);
        assert_eq!(st.fec_permille, 25);
    }

    #[test]
    fn authenticated_spoofed_port_replay_cannot_evict_active_peer() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51));
        let active = SocketAddr::new(ip, 45001);
        let spoofed = SocketAddr::new(ip, 45999);
        let now = Instant::now();
        assert!(update_party_peer_feedback(&mut peers, active, 120, 10, 10, true, &[], now));
        assert!(update_party_peer_feedback(&mut peers, active, 120, 10, 20, true, &[], now));
        // Replaying old seq=10 from a different port must be rejected and keep `active`.
        assert!(!update_party_peer_feedback(&mut peers, spoofed, 0, 0, 10, true, &[], now));
        assert!(peers.contains_key(&active));
        assert!(!peers.contains_key(&spoofed));
        // Legitimate port migration with newer seq=21 succeeds.
        assert!(update_party_peer_feedback(&mut peers, spoofed, 125, 12, 21, true, &[], now));
        assert!(peers.contains_key(&spoofed));
    }

    #[test]
    fn port_migration_preserves_replay_window_when_static_target_shares_ip() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
        let static_target = SocketAddr::new(ip, 65530);
        let dynamic_old = SocketAddr::new(ip, 45010);
        let dynamic_new = SocketAddr::new(ip, 45020);
        let now = Instant::now();
        // Seed a static target entry on the same IP with an empty default replay window.
        peers.insert(
            static_target,
            PartyPeerState {
                last_seen: now,
                delay_ms: 0,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: 0,
                feedback_replay: FeedbackReplayWindow::default(),
            },
        );
        // Active dynamic peer advances replay watermark through seq 10..20.
        assert!(update_party_peer_feedback(
            &mut peers,
            dynamic_old,
            100,
            0,
            10,
            true,
            &[static_target],
            now,
        ));
        assert!(update_party_peer_feedback(
            &mut peers,
            dynamic_old,
            100,
            0,
            15,
            true,
            &[static_target],
            now,
        ));
        assert!(update_party_peer_feedback(
            &mut peers,
            dynamic_old,
            100,
            0,
            20,
            true,
            &[static_target],
            now,
        ));
        // Peer migrates to `dynamic_new` with seq=21; must inherit the active window (not static's empty window).
        assert!(update_party_peer_feedback(
            &mut peers,
            dynamic_new,
            100,
            0,
            21,
            true,
            &[static_target],
            now,
        ));
        // Replaying previously seen seq=15 on `dynamic_new` must be rejected.
        assert!(!update_party_peer_feedback(
            &mut peers,
            dynamic_new,
            100,
            0,
            15,
            true,
            &[static_target],
            now,
        ));
    }

    #[test]
    fn port_migration_merges_replay_bitmaps_on_equal_max_seq_tie() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 88));
        let static_target = SocketAddr::new(ip, 65530);
        let dynamic_old = SocketAddr::new(ip, 45011);
        let dynamic_new = SocketAddr::new(ip, 45022);
        let now = Instant::now();

        let mut static_win = FeedbackReplayWindow::default();
        assert!(static_win.check_and_accept(true, 20));
        peers.insert(
            static_target,
            PartyPeerState {
                last_seen: now,
                delay_ms: 0,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: 0,
                feedback_replay: static_win,
            },
        );

        let mut dyn_win = FeedbackReplayWindow::default();
        assert!(dyn_win.check_and_accept(true, 15));
        assert!(dyn_win.check_and_accept(true, 20));
        peers.insert(
            dynamic_old,
            PartyPeerState {
                last_seen: now,
                delay_ms: 100,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: 0,
                feedback_replay: dyn_win,
            },
        );

        // Migrate to dynamic_new with seq=21; bitmap from dynamic_old (seq=15) must survive the max_seq=20 tie.
        assert!(update_party_peer_feedback(
            &mut peers,
            dynamic_new,
            100,
            0,
            21,
            true,
            &[static_target],
            now,
        ));
        assert!(!update_party_peer_feedback(
            &mut peers,
            dynamic_new,
            100,
            0,
            15,
            true,
            &[static_target],
            now,
        ));
    }

    #[test]
    fn authenticated_low_seq_replay_cannot_evict_active_peer_until_expired() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99));
        let active = SocketAddr::new(ip, 45001);
        let spoofed = SocketAddr::new(ip, 45999);
        let now = Instant::now();

        assert!(update_party_peer_feedback(&mut peers, active, 120, 10, 10, true, &[], now));
        assert!(update_party_peer_feedback(&mut peers, active, 120, 10, 20, true, &[], now));

        // Replaying an authenticated low seq (<= 8) from a spoofed port while the
        // existing peer is still active must be rejected and must not evict or
        // reset the replay watermark.
        assert!(!update_party_peer_feedback(
            &mut peers,
            spoofed,
            0,
            0,
            1,
            true,
            &[],
            now + Duration::from_secs(1),
        ));
        assert!(peers.contains_key(&active));
        assert!(!peers.contains_key(&spoofed));
        let mut active_probe = peers.get(&active).unwrap().feedback_replay;
        assert!(!active_probe.check_and_accept(true, 20));
        assert!(active_probe.check_and_accept(true, 21));

        // Once the old peer has expired (>= PARTY_PEER_TIMEOUT), a fresh
        // authenticated reconnect with seq=1 on a new port is allowed.
        let after_expiry = now + PARTY_PEER_TIMEOUT;
        assert!(update_party_peer_feedback(
            &mut peers,
            spoofed,
            115,
            5,
            1,
            true,
            &[],
            after_expiry,
        ));
        assert!(peers.contains_key(&spoofed));
        let mut spoofed_probe = peers.get(&spoofed).unwrap().feedback_replay;
        assert!(!spoofed_probe.check_and_accept(true, 1));
        assert!(spoofed_probe.check_and_accept(true, 2));
    }

    #[test]
    fn expired_static_target_reconnect_new_port_with_dropped_low_seq_is_accepted() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 101));
        let static_target = SocketAddr::new(ip, 65530);
        let new_port = SocketAddr::new(ip, 45123);
        let now = Instant::now();

        assert!(update_party_peer_feedback(
            &mut peers,
            static_target,
            120,
            10,
            100,
            true,
            &[static_target],
            now,
        ));

        // After PARTY_PEER_TIMEOUT (even before expire_party_peers runs),
        // reconnecting on a new port with feedback_seq=9 (packets 1..=8 dropped)
        // must not be blocked by the expired entry's stale watermark (100).
        let after_expiry = now + PARTY_PEER_TIMEOUT;
        assert!(update_party_peer_feedback(
            &mut peers,
            new_port,
            135,
            15,
            9,
            true,
            &[static_target],
            after_expiry,
        ));
        let st = peers.get(&new_port).expect("reconnected peer present");
        assert_eq!(st.delay_ms, 135);
        assert_eq!(st.fec_permille, 15);
    }

    #[test]
    fn expired_static_target_reconnect_same_port_after_expire_accepts_seq_9() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 102));
        let static_target = SocketAddr::new(ip, 65530);
        let now = Instant::now();

        assert!(update_party_peer_feedback(
            &mut peers,
            static_target,
            120,
            10,
            100,
            true,
            &[static_target],
            now,
        ));

        let after_expiry = now + PARTY_PEER_TIMEOUT;
        expire_party_peers(&mut peers, &[static_target], after_expiry);
        let expired = peers
            .get(&static_target)
            .expect("static target retained after expiry");
        assert_eq!(expired.delay_ms, 0);
        assert_eq!(expired.fec_permille, 0);

        // Reconnecting on the same static port with feedback_seq=9 after expiry
        // must be accepted because expire_party_peers reset feedback_replay.
        assert!(update_party_peer_feedback(
            &mut peers,
            static_target,
            140,
            20,
            9,
            true,
            &[static_target],
            after_expiry + Duration::from_secs(1),
        ));
        let st = peers.get(&static_target).expect("static target updated");
        assert_eq!(st.delay_ms, 140);
        assert_eq!(st.fec_permille, 20);
    }

    #[test]
    fn non_expired_same_ip_peer_still_rejects_low_and_replayed_high_seq_on_new_port() {
        let mut peers = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 103));
        let active = SocketAddr::new(ip, 45001);
        let spoofed = SocketAddr::new(ip, 45999);
        let now = Instant::now();

        assert!(update_party_peer_feedback(&mut peers, active, 120, 10, 50, true, &[], now));
        assert!(update_party_peer_feedback(&mut peers, active, 120, 10, 100, true, &[], now));

        let still_active = now + Duration::from_secs(1);
        assert!(!update_party_peer_feedback(
            &mut peers,
            spoofed,
            0,
            0,
            5,
            true,
            &[],
            still_active,
        ));
        assert!(!update_party_peer_feedback(
            &mut peers,
            spoofed,
            0,
            0,
            9,
            true,
            &[],
            still_active,
        ));
        assert!(!update_party_peer_feedback(
            &mut peers,
            spoofed,
            0,
            0,
            100,
            true,
            &[],
            still_active,
        ));
        assert!(peers.contains_key(&active));
        assert!(!peers.contains_key(&spoofed));

        // Strictly newer seq on the new port still succeeds.
        assert!(update_party_peer_feedback(
            &mut peers,
            spoofed,
            125,
            12,
            101,
            true,
            &[],
            still_active,
        ));
        assert!(peers.contains_key(&spoofed));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn kani_hw_mic_dtx_invariants() {
        let initial_silent: u32 = kani::any();
        kani::assume(initial_silent <= HW_MIC_DTX_SILENT_SUBFRAMES + 1);
        let initial_in_dtx: bool = kani::any();
        let last_hb: u64 = kani::any();

        let mut st = HwMicDtxState {
            silent_subframes: initial_silent,
            in_dtx: initial_in_dtx,
            last_heartbeat_ms: last_hb,
        };

        let muted: bool = kani::any();
        let packet_is_silent: bool = kani::any();
        let subframes: u32 = kani::any();
        let now_ms: u64 = kani::any();
        kani::assume(subframes == 1 || subframes == 2);

        let dec = st.step(muted, packet_is_silent, subframes, now_ms);

        // 1. Bounded counter invariant (never overflows or exceeds max).
        assert!(st.silent_subframes <= HW_MIC_DTX_SILENT_SUBFRAMES + 1);

        // 2. State consistency: decision.dtx_active matches st.in_dtx.
        assert!(dec.dtx_active == st.in_dtx);

        // 3. Mute invariant: muted always enters DTX immediately.
        if muted {
            assert!(dec.dtx_active);
            assert!(st.silent_subframes == HW_MIC_DTX_SILENT_SUBFRAMES + 1);
        }

        // 4. Instant wake invariant: unmuted non-silent audio always exits DTX immediately.
        if !muted && !packet_is_silent {
            assert!(!dec.dtx_active);
            assert!(!dec.send_heartbeat);
            assert!(st.silent_subframes == 0);
        }

        // 5. Heartbeat only emitted when DTX is active.
        if dec.send_heartbeat {
            assert!(dec.dtx_active);
            assert!(st.last_heartbeat_ms == now_ms);
        }

        // Anti-vacuity witnesses.
        kani::cover!(muted && dec.dtx_active && dec.send_heartbeat, "mute immediate entry");
        kani::cover!(
            !muted && packet_is_silent && !initial_in_dtx && dec.dtx_active && dec.send_heartbeat,
            "silence hangover entry"
        );
        kani::cover!(
            !muted && packet_is_silent && initial_in_dtx && dec.dtx_active && !dec.send_heartbeat,
            "dtx packet suppressed"
        );
        kani::cover!(
            !muted && !packet_is_silent && initial_in_dtx && !dec.dtx_active,
            "instant speech wake from dtx"
        );
    }

    #[kani::proof]
    fn kani_next_unique_stream_epoch() {
        let prev_epoch: u8 = kani::any();
        let random_byte: u8 = kani::any();

        let out = next_unique_stream_epoch(prev_epoch, random_byte);

        // 1. Always non-zero in 1..=255.
        assert!(out >= 1);
        // 2. When prev_epoch != 0, never collides with the immediately preceding epoch.
        if prev_epoch != 0 {
            assert!(out != prev_epoch);
        }

        // Anti-vacuity witnesses for key branches and wrap-around boundaries.
        kani::cover!(prev_epoch == 0 && out == 1, "initial epoch maps to 1");
        kani::cover!(prev_epoch == 0 && out == 255, "initial epoch maps to 255");
        kani::cover!(prev_epoch == 1 && out == 2, "skip prev=1 lower bound");
        kani::cover!(prev_epoch == 1 && out == 255, "skip prev=1 upper bound");
        kani::cover!(prev_epoch == 255 && out == 1, "skip prev=255 lower bound");
        kani::cover!(prev_epoch == 255 && out == 254, "skip prev=255 upper bound");
    }
}


