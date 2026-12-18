use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
use audioshare_client_engine::android_aaudio::AAudioInputGuard;
use audioshare_client_engine::{
    ClientConfig, ClientEngine, ClientStartupOptions, ClientTelemetry, QuantumWorkTracker,
    StreamPreset,
};
use audioshare_host_engine::discovery_and_os::{DiscoveryBeacon, DiscoveryScanner};
use audioshare_host_engine::virtual_mic::PHONE_MIC_PORT;
use audioshare_host_engine::{
    configure_realtime_udp_socket, list_valid_host_interfaces, promote_thread_realtime,
    DEFAULT_PORT,
};
use audioshare_protocol::crypto::ZeroizingSessionKey;
use audioshare_protocol::diagnostics;
use audioshare_protocol::dsp::{unpack_vu_lr, BurstDecouplerRing};
use audioshare_protocol::latency::codec_mode_name;
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lossless_subframe, encode_vbr_subframe, ADPCM_FEC_BYTES,
    MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::opus_codec::{OpusRedHistory, OpusStreamEncoder};
use audioshare_protocol::wire::{
    pack_datagram_with_key, ClientFeedbackPacket, CodecMode, FeedbackReplayWindow, WireHeader,
    CONTROL_FEEDBACK_MAGIC,
};
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_STEREO_SAMPLES};

static GLOBAL_ANDROID_CLIENT: RwLock<Option<ClientEngine>> = RwLock::new(None);
static GLOBAL_PHONE_MIC_TX: RwLock<Option<PhoneMicTransmitter>> = RwLock::new(None);
static GLOBAL_SCANNER: OnceLock<DiscoveryScanner> = OnceLock::new();
static CRASH_HOOK_INSTALLED: OnceLock<()> = OnceLock::new();
/// User-selected Party codec profile (persisted by Android UI):
/// 0 = Opus RLD (5 ms, default stable), 1 = Studio Lossless 16-bit,
/// 2 = Max Stability Opus (10 ms), 3 = Pure-Rust VBR (0 ms).
static PARTY_DESIRED_CODEC_PROFILE: AtomicU8 = AtomicU8::new(0);
/// User-selected Party compressed bitrate in kbps (64..=320, default 256).
static PARTY_DESIRED_BITRATE_KBPS: AtomicU16 = AtomicU16::new(256);
/// Last Bluetooth downstream delay reported by Android AudioManager. Stored
/// globally so a route report that runs before `android_start_stream` still
/// seeds the new `ClientEngine` immediately.
static LAST_REPORTED_BT_DELAY_MS: AtomicU16 = AtomicU16::new(0);
/// Persisted startup `StreamPreset` (`0` = Balanced, `1` = Gaming, `2` = Audiophile)
/// seeded before `nativeStartClientConfigured` so connect/reconnect never desync.
static STARTUP_STREAM_PRESET: AtomicU8 = AtomicU8::new(0);
/// Persisted initial host quality command (`1..=5`, `0` = no change).
static STARTUP_INITIAL_QUALITY_CMD: AtomicU8 = AtomicU8::new(0);
/// Persisted initial host compressed bitrate command (`30..=34`, `0` = no change).
static STARTUP_INITIAL_BITRATE_CMD: AtomicU8 = AtomicU8::new(0);
/// Per-peer Party gain (dB) and delay trim (ms) keyed by peer IP so user trims
/// survive brief reconnects and can be updated from JNI without blocking the RT TX thread.
static PARTY_PEER_TRIMS: OnceLock<Mutex<HashMap<IpAddr, PartyPeerTrim>>> = OnceLock::new();
static PARTY_PEER_TRIMS_GEN: AtomicU64 = AtomicU64::new(0);

#[inline]
fn party_peer_trims_store() -> &'static Mutex<HashMap<IpAddr, PartyPeerTrim>> {
    PARTY_PEER_TRIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[inline]
fn with_client<R>(f: impl FnOnce(&ClientEngine) -> R) -> Option<R> {
    GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
}

#[inline]
fn with_mic_tx<R>(f: impl FnOnce(&PhoneMicTransmitter) -> R) -> Option<R> {
    GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
}

pub fn get_or_start_scanner() -> &'static DiscoveryScanner {
    GLOBAL_SCANNER.get_or_init(DiscoveryScanner::start)
}

fn set_scanner_paused_in(slot: &OnceLock<DiscoveryScanner>, paused: bool) {
    if paused {
        if let Some(scanner) = slot.get() {
            scanner.set_paused(true);
        }
    } else {
        slot.get_or_init(DiscoveryScanner::start).set_paused(false);
    }
}

pub fn android_set_scanner_paused(paused: bool) {
    set_scanner_paused_in(&GLOBAL_SCANNER, paused);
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
const MAX_PARTY_CTRL_PACKETS_PER_TICK: usize = 64;

/// Peak amplitude threshold corresponding to `max_abs > 3` on 16-bit PCM
/// (`3.5 / 32768.0`), allowing DTX silence detection without running the
/// noise-shaped i16 quantizer on Opus or silent frames.
const PARTY_SILENCE_PEAK_THRESHOLD: f32 = 3.5 / 32768.0;

/// Lock-free-on-read snapshot cache of local host interface IPs.
/// Updated on a non-RT background thread so the `SCHED_FIFO` audio TX thread
/// never invokes `getifaddrs`/netlink syscalls or blocks on a lock.
struct LocalIpSnapshotCache {
    snapshot: RwLock<Arc<Vec<IpAddr>>>,
    generation: AtomicU64,
}

impl LocalIpSnapshotCache {
    fn new(initial: Vec<IpAddr>) -> Self {
        Self {
            snapshot: RwLock::new(Arc::new(initial)),
            generation: AtomicU64::new(1),
        }
    }

    fn current_snapshot(&self) -> (Arc<Vec<IpAddr>>, u64) {
        let gen = self.generation.load(Ordering::Acquire);
        let ips = Arc::clone(&*self.snapshot.read().unwrap_or_else(|e| e.into_inner()));
        (ips, gen)
    }

    fn publish(&self, next: Vec<IpAddr>) {
        if let Ok(mut guard) = self.snapshot.write() {
            *guard = Arc::new(next);
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Strictly non-blocking refresh for the RT audio TX loop.
    /// Returns `true` only when a newer snapshot was swapped in via `Arc::clone`.
    fn try_refresh_nonblocking(&self, local_ips: &mut Arc<Vec<IpAddr>>, seen_gen: &mut u64) -> bool {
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
    running: Arc<AtomicBool>,
    pub mic_input_ring: Arc<BurstDecouplerRing>,
    pub party_telemetry: Arc<PartyHostTelemetry>,
    tx_wake_threshold_samples: Arc<AtomicUsize>,
    _party_beacon: Option<DiscoveryBeacon>,
    iface_refresh_handle: Option<std::thread::JoinHandle<()>>,
    handle: Option<std::thread::JoinHandle<()>>,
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
const PHONE_MIC_MIN_GAP_SINGLE_SUBFRAME_US: u64 = 800;
const PHONE_MIC_MIN_GAP_MULTI_SUBFRAME_US: u64 = 1_500;

#[inline]
fn phone_mic_min_gap_us(subframes_per_pkt: usize) -> u64 {
    if subframes_per_pkt >= 2 {
        PHONE_MIC_MIN_GAP_MULTI_SUBFRAME_US
    } else {
        PHONE_MIC_MIN_GAP_SINGLE_SUBFRAME_US
    }
}

/// Phone-mic backlog cap before old audio is discarded (50 ms).
const PHONE_MIC_MAX_BACKLOG_SUBFRAMES: usize = 20;
/// Headroom kept above one packet after an overflow trim.
const PHONE_MIC_TRIM_HEADROOM_SUBFRAMES: usize = 2;

/// Drop the oldest phone-mic audio when an OS scheduling stall has piled up
/// more than 50 ms. Without this the backlog becomes permanent mic latency.
fn trim_phone_mic_backlog(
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
const LEGACY_RNDIS_HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 42, 129);

const PARTY_PEER_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const PARTY_VBR_BITRATE_KBPS: u16 = 256;
/// Holdoff before Party Mode DTX suspends Opus (1200 x 2.5 ms = 3.0 s) so
/// natural dialogue/music gaps never chop whispers or cold-start CELT.
const PARTY_DTX_SILENT_SUBFRAMES: u32 = 1200;
const PARTY_DTX_HEARTBEAT_INTERVAL: u16 = 80;
/// Periodic AEAD session salt rotation interval so >71-minute encrypted Party
/// casts never wrap the 32-bit `tx_timestamp_us` nonce on the same salt.
const PARTY_SALT_ROTATION_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Hard cap on distinct Party listener IPs. An unbounded unicast fan-out from a
/// phone host saturates its 2.4 GHz TX queue; 16 is the tested ceiling.
const MAX_PARTY_PEERS: usize = 16;
/// Minimum interval between Party Opus encoder recreation attempts after a
/// creation or encode failure (matches `host-engine`'s 2 s bounded backoff).
const PARTY_OPUS_RETRY_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug)]
struct PartyOpusRetry {
    failed: bool,
    next_attempt_at: Instant,
}

impl PartyOpusRetry {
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

    #[inline]
    fn retry_due(&self, now: Instant) -> bool {
        self.failed && now >= self.next_attempt_at
    }

    fn take_retry(&mut self, now: Instant) {
        if self.retry_due(now) {
            self.failed = false;
            self.next_attempt_at = now + PARTY_OPUS_RETRY_INTERVAL;
        }
    }

    fn note_failure(&mut self, now: Instant) {
        self.failed = true;
        self.next_attempt_at = now + PARTY_OPUS_RETRY_INTERVAL;
    }

    fn clear(&mut self) {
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
fn resolve_party_tx_params(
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
fn pack_fec_history(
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
fn push_fec_history(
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
fn db_to_tenths(db: f32, min: f32, max: f32) -> i32 {
    if !db.is_finite() {
        return 0;
    }
    (db.clamp(min, max) * 10.0).round() as i32
}

const PARTY_PEER_GAIN_MIN_DB: f32 = -24.0;
const PARTY_PEER_GAIN_MAX_DB: f32 = 0.0;
const PARTY_PEER_DELAY_TRIM_MIN_MS: i16 = -50;
const PARTY_PEER_DELAY_TRIM_MAX_MS: i16 = 50;
const PARTY_PEER_EFFECTIVE_DELAY_MAX_MS: u16 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq)]
struct PartyPeerTrim {
    gain_db: f32,
    delay_trim_ms: i16,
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
fn sanitize_party_peer_gain_db(gain_db: f32) -> f32 {
    if !gain_db.is_finite() {
        0.0
    } else {
        gain_db.clamp(PARTY_PEER_GAIN_MIN_DB, PARTY_PEER_GAIN_MAX_DB)
    }
}

#[inline]
fn sanitize_party_peer_delay_trim_ms(delay_trim_ms: i32) -> i16 {
    delay_trim_ms.clamp(
        PARTY_PEER_DELAY_TRIM_MIN_MS as i32,
        PARTY_PEER_DELAY_TRIM_MAX_MS as i32,
    ) as i16
}

/// Compute a peer's effective sync delay using saturating arithmetic clamped to `0..=2000 ms`.
#[inline]
fn effective_peer_delay_ms(base_delay_ms: u16, delay_trim_ms: i16) -> u16 {
    let trim =
        delay_trim_ms.clamp(PARTY_PEER_DELAY_TRIM_MIN_MS, PARTY_PEER_DELAY_TRIM_MAX_MS) as i32;
    (base_delay_ms as i32 + trim).clamp(0, PARTY_PEER_EFFECTIVE_DELAY_MAX_MS as i32) as u16
}

fn parse_party_peer_ip(raw: &str) -> Option<IpAddr> {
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
struct PartyPeerState {
    last_seen: Instant,
    delay_ms: u16,
    fec_permille: u16,
    /// User-configured per-peer attenuation trim in dB (`-24.0..=0.0`, default `0.0`).
    gain_db: f32,
    /// User-configured per-peer delay trim in ms (`-50..=50`, default `0`).
    delay_trim_ms: i16,
    /// Anti-replay sliding window for authenticated Party feedback (AEAD v2).
    /// Unencrypted LAN feedback has no sequence guarantee, so the gate is a
    /// no-op there; with a session key, out-of-order packets inside the window
    /// are accepted exactly once.
    feedback_replay: FeedbackReplayWindow,
}

fn parse_target_endpoints_for_mode(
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
fn parse_target_endpoints_with_locals(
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

fn initial_party_peers(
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
fn unique_peer_ip_count(peers: &HashMap<SocketAddr, PartyPeerState>) -> usize {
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
fn peer_ip_known(peers: &HashMap<SocketAddr, PartyPeerState>, ip: IpAddr) -> bool {
    peers.keys().any(|addr| addr.ip() == ip)
}

/// Replace any old dynamic port for this IP, but keep the configured PC
/// receiver endpoints. A peer that reconnects on a new ephemeral port must not
/// leave the old port receiving packets forever.
fn retain_static_and_current(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    static_targets: &[SocketAddr],
) {
    peers.retain(|addr, _| addr.ip() != src.ip() || *addr == src || static_targets.contains(addr));
}

fn existing_peer_trim(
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

fn apply_party_peer_trims(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    trims: &HashMap<IpAddr, PartyPeerTrim>,
) {
    for (addr, state) in peers.iter_mut() {
        if let Some(trim) = trims.get(&addr.ip()) {
            state.gain_db = sanitize_party_peer_gain_db(trim.gain_db);
            state.delay_trim_ms = sanitize_party_peer_delay_trim_ms(trim.delay_trim_ms as i32);
        }
    }
}

fn build_party_peers_snapshot(
    peers: &HashMap<SocketAddr, PartyPeerState>,
) -> Vec<PartyPeerSnapshot> {
    let mut by_ip: HashMap<IpAddr, PartyPeerState> = HashMap::new();
    for (addr, state) in peers {
        by_ip
            .entry(addr.ip())
            .and_modify(|existing| {
                if state.delay_ms > existing.delay_ms
                    || (state.delay_ms == existing.delay_ms && state.last_seen > existing.last_seen)
                {
                    existing.delay_ms = state.delay_ms;
                    existing.fec_permille = state.fec_permille;
                    existing.last_seen = state.last_seen;
                }
                existing.gain_db = sanitize_party_peer_gain_db(state.gain_db);
                existing.delay_trim_ms =
                    sanitize_party_peer_delay_trim_ms(state.delay_trim_ms as i32);
            })
            .or_insert(*state);
    }
    let mut out: Vec<PartyPeerSnapshot> = by_ip
        .into_iter()
        .map(|(ip, state)| PartyPeerSnapshot {
            ip,
            delay_ms: state.delay_ms,
            gain_db: sanitize_party_peer_gain_db(state.gain_db),
            delay_trim_ms: sanitize_party_peer_delay_trim_ms(state.delay_trim_ms as i32),
            fec_permille: state.fec_permille,
        })
        .collect();
    out.sort_by_key(|a| a.ip);
    out
}

/// Format active Party peers as escaping-safe pipe-delimited rows:
/// `ip|delay_ms|gain_db|delay_trim_ms|fec_permille` (one peer per line).
fn format_party_peers_snapshot(peers: &[PartyPeerSnapshot]) -> String {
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

fn upsert_party_peer(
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

fn register_party_peer(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    static_targets: &[SocketAddr],
    now: Instant,
) {
    let feedback_replay = peers.get(&src).map(|p| p.feedback_replay).unwrap_or_default();
    let trim = existing_peer_trim(peers, src);
    upsert_party_peer(
        peers,
        src,
        PartyPeerState {
            last_seen: now,
            delay_ms: 0,
            fec_permille: 0,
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
fn update_party_peer_feedback(
    peers: &mut HashMap<SocketAddr, PartyPeerState>,
    src: SocketAddr,
    delay_ms: u16,
    fec_permille: u16,
    feedback_seq: u32,
    authenticated: bool,
    static_targets: &[SocketAddr],
    now: Instant,
) -> bool {
    let mut feedback_replay = peers.get(&src).map(|p| p.feedback_replay).unwrap_or_default();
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

fn expire_party_peers(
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
        }
    }
    peers.retain(|addr, state| {
        static_targets.contains(addr)
            || now.saturating_duration_since(state.last_seen) < PARTY_PEER_TIMEOUT
    });
}

#[allow(clippy::too_many_arguments)]
fn drain_party_ctrl_socket(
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

fn party_dtx_active(packet_is_silent: bool, silent_subframes: u32) -> bool {
    packet_is_silent && silent_subframes > PARTY_DTX_SILENT_SUBFRAMES
}

fn party_dtx_heartbeat_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last)
        >= Duration::from_micros(PARTY_DTX_HEARTBEAT_INTERVAL as u64 * 2_500)
}

fn party_beacon_port(use_hardware_mic: bool, bound_port: u16) -> Option<u16> {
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
fn bind_phone_mic_socket(use_hardware_mic: bool) -> std::io::Result<UdpSocket> {
    if use_hardware_mic {
        UdpSocket::bind("0.0.0.0:0")
    } else {
        UdpSocket::bind(("0.0.0.0", 65530)).or_else(|_| UdpSocket::bind("0.0.0.0:0"))
    }
}

/// Bounded lock-free SPSC ring offloading USB ADB TCP connect/write from the
/// real-time phone-mic TX thread onto a non-RT helper thread.
const ADB_MIC_TX_SLOTS: usize = 16;

struct AdbMicFrameSlot {
    len: AtomicU16,
    buf: UnsafeCell<[u8; 2 + MAX_SAFE_UDP_PAYLOAD]>,
}

struct AdbMicTxQueue {
    write_idx: AtomicUsize,
    read_idx: AtomicUsize,
    slots: Box<[AdbMicFrameSlot]>,
}

unsafe impl Sync for AdbMicTxQueue {}

impl AdbMicTxQueue {
    fn new() -> Self {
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
            slots,
        }
    }

    /// Enqueue one length-prefixed datagram without blocking or allocating.
    /// Drops the packet when the 16-slot (~40 ms) ring is full.
    fn try_push(&self, datagram: &[u8]) -> bool {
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

    fn pop_into(&self, out: &mut [u8; 2 + MAX_SAFE_UDP_PAYLOAD]) -> Option<usize> {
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

    /// Discard stale frames queued while the ADB TCP tunnel was disconnected.
    fn clear_stale(&self) {
        let w = self.write_idx.load(Ordering::Acquire);
        self.read_idx.store(w, Ordering::Release);
    }
}

struct AdbMicTcpSender {
    queue: Arc<AdbMicTxQueue>,
    running: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl AdbMicTcpSender {
    fn spawn(target: SocketAddr) -> Option<Self> {
        let queue = Arc::new(AdbMicTxQueue::new());
        let running = Arc::new(AtomicBool::new(true));
        let q = Arc::clone(&queue);
        let r = Arc::clone(&running);
        let handle = std::thread::Builder::new()
            .name("as-ultra-adb-mic-tx".into())
            .spawn(move || {
                let mut stream: Option<TcpStream> = None;
                let mut last_attempt: Option<Instant> = None;
                let mut frame_buf = [0u8; 2 + MAX_SAFE_UDP_PAYLOAD];
                while r.load(Ordering::Relaxed) {
                    if stream.is_none()
                        && last_attempt
                            .map(|t| t.elapsed() >= Duration::from_millis(400))
                            .unwrap_or(true)
                    {
                        last_attempt = Some(Instant::now());
                        if let Ok(s) = TcpStream::connect_timeout(&target, Duration::from_millis(250)) {
                            let _ = s.set_nodelay(true);
                            let _ = s.set_write_timeout(Some(Duration::from_millis(250)));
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
                            stream = Some(s);
                        }
                    }
                    if let Some(len) = q.pop_into(&mut frame_buf) {
                        if let Some(ref mut s) = stream {
                            if s.write_all(&frame_buf[..len]).is_err() {
                                stream = None;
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
    fn enqueue(&self, datagram: &[u8]) {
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

fn derive_phone_mic_session_key(pin: Option<&str>) -> Option<ZeroizingSessionKey> {
    pin.map(str::trim)
        .filter(|p| !p.is_empty())
        .map(ZeroizingSessionKey::from_pin)
}

fn bind_ipv6_udp_socket() -> Option<UdpSocket> {
    UdpSocket::bind("[::]:0").ok().inspect(|s| {
        let _ = s.set_nonblocking(true);
        let _ = configure_realtime_udp_socket(s);
    })
}

#[inline]
fn store_capture_vu_peak(party_telem: &PartyHostTelemetry, peak: f32) {
    party_telem
        .capture_vu_peak_pct
        .store((peak.clamp(0.0, 1.0).sqrt() * 100.0).min(100.0) as u8, Ordering::Relaxed);
}

#[inline]
fn compute_max_peer_delay_ms(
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
fn build_party_header(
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
fn prime_opus_encoder(
    enc_opus: &mut OpusStreamEncoder,
    prev_f32_subframe: &[f32; SUBFRAME_STEREO_SAMPLES],
    target_kbps: u16,
) {
    let mut discard = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let _ = enc_opus.encode_subframe_f32(prev_f32_subframe, target_kbps, &mut discard);
}

#[inline]
fn append_framed_subframe(bundle: &mut [u8], cursor: &mut usize, encoded: &[u8]) -> (usize, usize) {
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
fn reset_tx_inactive_state(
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

const PARTY_PEER_GAIN_UNITY_EPSILON: f32 = 0.05;

#[inline]
fn gain_db_to_host_volume(gain_db: f32) -> u8 {
    let clean = sanitize_party_peer_gain_db(gain_db);
    if clean.abs() < PARTY_PEER_GAIN_UNITY_EPSILON {
        return 100;
    }
    let linear = 10.0_f32.powf(clean / 20.0);
    (linear * 100.0).round().clamp(0.0, 100.0) as u8
}

#[inline]
fn party_peer_stream_id(base_group_delay_ms: u16, peer_delay_trim_ms: i16) -> u8 {
    let trim = peer_delay_trim_ms.clamp(PARTY_PEER_DELAY_TRIM_MIN_MS, PARTY_PEER_DELAY_TRIM_MAX_MS);
    if base_group_delay_ms > 0 || trim > 0 {
        (((base_group_delay_ms as i32 + trim as i32).clamp(0, 510)) / 2) as u8
    } else {
        0
    }
}

#[inline]
fn party_peers_all_unity(peers: &HashMap<SocketAddr, PartyPeerState>) -> bool {
    peers
        .values()
        .all(|p| p.gain_db.abs() < PARTY_PEER_GAIN_UNITY_EPSILON && p.delay_trim_ms == 0)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn pack_party_peer_datagram(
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
fn select_party_opus_red_slices(
    opus_red: &OpusRedHistory,
    primary_len: usize,
    encrypted: bool,
) -> (&[u8], &[u8]) {
    opus_red.fec_slices_for_mtu(primary_len, encrypted)
}

#[inline]
fn pack_party_tx_datagram(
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
fn send_single_datagram(
    packet: &[u8],
    target: SocketAddr,
    socket: &UdpSocket,
    socket_v6: &mut Option<UdpSocket>,
    use_hardware_mic: bool,
    adb_mic_sender: &mut Option<AdbMicTcpSender>,
) {
    if use_hardware_mic && target.ip().is_loopback() {
        if adb_mic_sender.is_none() {
            *adb_mic_sender = AdbMicTcpSender::spawn(target);
        }
        if let Some(ref sender) = *adb_mic_sender {
            sender.enqueue(packet);
        }
    } else if target.is_ipv6() {
        if socket_v6.is_none() {
            *socket_v6 = bind_ipv6_udp_socket();
        }
        if let Some(ref s6) = *socket_v6 {
            let _ = s6.send_to(packet, target);
        }
    } else {
        let _ = socket.send_to(packet, target);
    }
}

#[allow(clippy::too_many_arguments)]
fn send_datagram_to_peers(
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
    // Fast path: when all peers are at unity gain and zero delay trim,
    // broadcast the single shared datagram with zero extra packing or HMAC work.
    if party_peers_all_unity(peers) {
        for &target in peers.keys() {
            send_single_datagram(
                shared_packet,
                target,
                socket,
                socket_v6,
                use_hardware_mic,
                adb_mic_sender,
            );
        }
        return;
    }

    // Per-peer trim path: reuse the already-encoded payload and only re-pack
    // the wire header/HMAC for peers whose effective host_volume or stream_id differs.
    for (&target, state) in peers {
        let peer_vol = gain_db_to_host_volume(state.gain_db);
        let peer_stream_id = party_peer_stream_id(base_group_delay_ms, state.delay_trim_ms);
        if peer_vol == base_hdr.host_volume && peer_stream_id == base_hdr.stream_id {
            send_single_datagram(
                shared_packet,
                target,
                socket,
                socket_v6,
                use_hardware_mic,
                adb_mic_sender,
            );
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
            send_single_datagram(
                &peer_dgram[..peer_len],
                target,
                socket,
                socket_v6,
                use_hardware_mic,
                adb_mic_sender,
            );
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

        let running = Arc::new(AtomicBool::new(true));
        let mic_input_ring = Arc::new(BurstDecouplerRing::new());
        let mut initial_peers = initial_party_peers(&static_targets, Instant::now());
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
                let mut peers = initial_peers;
                let mut listener_ips = unique_peer_ip_count(&peers);
                // Per-peer authenticated feedback history lives in
                // `PartyPeerState::feedback_replay` so a feedback update
                // cannot reset the anti-replay watermark.
                let (mut local_ips, mut local_ips_gen) = tx_ip_cache.current_snapshot();
                let mut last_sweep = Instant::now();
                let mut last_trim_gen = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
                let mut last_snapshot_publish = Instant::now();
                let mut last_salt_rotation = Instant::now();
                let mut silent_subframes: u32 = 0;
                let mut last_tx: Option<Instant> = None;
                let mut last_vu_update = Instant::now();
                let mut last_party_dtx_heartbeat = Instant::now();
                // Separate IPv6 socket when any target is IPv6 (the primary
                // socket binds `0.0.0.0`, which cannot send to IPv6 peers).
                let mut socket_v6: Option<UdpSocket> = static_targets
                    .iter()
                    .any(|t| t.is_ipv6())
                    .then(bind_ipv6_udp_socket)
                    .flatten();
                // Offloaded TCP_NODELAY helper thread for USB ADB reverse
                // (`127.0.0.1:65532`) hardware-mic mode so blocking connects and
                // writes never stall the real-time audio TX thread.
                let mut adb_mic_sender: Option<AdbMicTcpSender> = if use_hardware_mic {
                    static_targets
                        .iter()
                        .find(|t| t.ip().is_loopback())
                        .and_then(|&t| AdbMicTcpSender::spawn(t))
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
                                *snap_guard = build_party_peers_snapshot(&peers);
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

                        // After 3.0 s of silence, keep only a 200 ms
                        // heartbeat. Evaluate DTX before touching the encoder
                        // or encoding any payload, so silence cycles never
                        // allocate an Opus encoder or run LPC/VBR + ADPCM FEC.
                        // Every heartbeat advances the sequence and wakes the
                        // receiver's jitter buffer; audio resumes on the next
                        // non-silent packet.
                        let dtx = !use_hardware_mic
                            && party_dtx_active(packet_is_silent, silent_subframes);
                        if dtx {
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
                        let hdr = build_party_header(
                            wire_mode,
                            if dtx { 0 } else { subframes_per_pkt as u8 },
                            session_key.is_some(),
                            base_seq,
                            start,
                            max_peer_delay_ms,
                        );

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

/// Install the diagnostics crash hook once per Android process so a release
/// `panic = "abort"` writes the panic location and last 128 diagnostic events
/// to `crash_log_path` before termination.
pub fn android_install_crash_hook(crash_log_path: &str) {
    let trimmed = crash_log_path.trim();
    if trimmed.is_empty() {
        return;
    }
    CRASH_HOOK_INSTALLED.get_or_init(|| {
        diagnostics::install_crash_hook(std::path::PathBuf::from(trimmed));
    });
}

#[inline]
pub fn sanitize_initial_quality_cmd(cmd: u8) -> u8 {
    if (1..=5).contains(&cmd) {
        cmd
    } else {
        0
    }
}

#[inline]
pub fn sanitize_initial_bitrate_cmd(cmd: u8) -> u8 {
    if (30..=34).contains(&cmd) {
        cmd
    } else {
        0
    }
}

/// Seed startup `StreamPreset`, initial quality profile command (`1..=5`, `0` = none),
/// and initial bitrate command (`30..=34`, `0` = none) before calling
/// `nativeStartClientConfigured` so connect/reconnect/QuickConnectTile never desync.
pub fn android_set_startup_preferences(preset: u8, quality_cmd: u8, bitrate_cmd: u8) {
    STARTUP_STREAM_PRESET.store(StreamPreset::from_u8(preset).as_u8(), Ordering::Relaxed);
    STARTUP_INITIAL_QUALITY_CMD.store(sanitize_initial_quality_cmd(quality_cmd), Ordering::Relaxed);
    STARTUP_INITIAL_BITRATE_CMD.store(sanitize_initial_bitrate_cmd(bitrate_cmd), Ordering::Relaxed);
}

#[allow(clippy::too_many_arguments)]
pub fn build_client_startup_options(
    bass_db: f32,
    pres_db: f32,
    treb_db: f32,
    role: i32,
    crossfeed: bool,
    night_mode: bool,
    gaming_lock: bool,
) -> ClientStartupOptions {
    ClientStartupOptions {
        eq_bass_db_tenths: db_to_tenths(bass_db, -12.0, 12.0),
        eq_presence_db_tenths: db_to_tenths(pres_db, -12.0, 12.0),
        eq_treble_db_tenths: db_to_tenths(treb_db, -12.0, 12.0),
        channel_role: if (0..=4).contains(&role) { role as u8 } else { 0 },
        enable_binaural_crossfeed: crossfeed,
        enable_night_mode: night_mode,
        gaming_mode_hard_lock: gaming_lock,
        default_codec_backend_command: 21,
        latency_preset: StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
        initial_quality_cmd: sanitize_initial_quality_cmd(
            STARTUP_INITIAL_QUALITY_CMD.load(Ordering::Relaxed),
        ),
        initial_bitrate_cmd: sanitize_initial_bitrate_cmd(
            STARTUP_INITIAL_BITRATE_CMD.load(Ordering::Relaxed),
        ),
    }
}

/// Apply a high-level `StreamPreset` (`0` = Balanced, `1` = Gaming, `2` = Audiophile)
/// to both future startup options and any live `ClientEngine`.
pub fn android_set_stream_preset(preset: u8) {
    let parsed = StreamPreset::from_u8(preset);
    STARTUP_STREAM_PRESET.store(parsed.as_u8(), Ordering::Relaxed);
    with_client(|c| c.set_stream_preset(parsed));
}

/// Immediately request a UDP socket rebind on the active `ClientEngine` (e.g. on
/// Android Wi-Fi roam or Doze wake) so streaming recovers in `<50 ms` instead of
/// waiting for the 3 s silence watchdog.
pub fn android_trigger_socket_rebind() {
    with_client(ClientEngine::request_socket_rebind);
}

pub fn android_start_stream(
    host_ip_port: &str,
    is_usb: bool,
    gain_db: f32,
    pin: Option<&str>,
    dolby_effects: bool,
) -> Result<(), String> {
    let options = build_client_startup_options(0.0, 0.0, 0.0, 0, false, false, false);
    android_start_stream_with_options(
        host_ip_port,
        is_usb,
        gain_db,
        pin,
        dolby_effects,
        options,
    )
}

pub fn android_start_stream_with_options(
    host_ip_port: &str,
    is_usb: bool,
    gain_db: f32,
    pin: Option<&str>,
    dolby_effects: bool,
    options: ClientStartupOptions,
) -> Result<(), String> {
    let trimmed = host_ip_port.trim();
    let addr: SocketAddr = trimmed
        .parse::<SocketAddr>()
        .or_else(|_| {
            trimmed
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        })
        .map_err(|e| {
            diagnostics::warn("session-start", format!("invalid host address: {e}"));
            format!("Invalid SocketAddr {}: {}", host_ip_port, e)
        })?;

    let existing = GLOBAL_ANDROID_CLIENT.write().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut existing) = existing {
        existing.stop();
    }

    // Kotlin can only report USB when the discovery row or caller knows it.
    // Android 11+ randomizes the RNDIS subnet, so also ask the host-engine
    // helper, which compares the address against local USB interfaces.
    let detected_usb = is_usb || audioshare_host_engine::is_usb_subnet_ip(addr.ip());
    let sanitized_gain_db = if gain_db.is_finite() {
        gain_db.clamp(-96.0, 24.0)
    } else {
        0.0
    };
    let cfg = ClientConfig {
        server_addr: addr,
        target_buffer_subframes: if detected_usb { 2.0 } else { 3.5 },
        preamp_gain_db: sanitized_gain_db,
        dolby_effects,
    };

    let initial_bt_delay = LAST_REPORTED_BT_DELAY_MS.load(Ordering::Relaxed);
    let client =
        ClientEngine::connect_with_options(cfg, pin, initial_bt_delay, options).map_err(|e| {
            diagnostics::error(
                "session-start",
                format!("connect failed to {}:{} ({})", addr.ip(), addr.port(), e),
            );
            e
        })?;
    // Log the parsed host/port, never the raw input or PIN: the PIN is a
    // separate argument and must not end up in a pasteable diagnostics bundle.
    diagnostics::info(
        "session-start",
        format!(
            "host={} port={} codec={} usb={}",
            addr.ip(),
            addr.port(),
            codec_mode_name(client.telemetry.codec_mode.load(Ordering::Relaxed)),
            detected_usb,
        ),
    );
    let prev = GLOBAL_ANDROID_CLIENT
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .replace(client);
    if let Some(mut prev) = prev {
        prev.stop();
    }
    Ok(())
}

pub fn android_stop_client_only() {
    let client = GLOBAL_ANDROID_CLIENT.write().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut client) = client {
        client.stop();
        // `stop()` consumes the running session but leaves `telemetry` intact.
        // Flatten the multi-line summary so the final counters survive in a
        // single event-log entry after the client has disconnected.
        diagnostics::info(
            "session-end",
            client
                .telemetry
                .diagnostics_summary(0.0)
                .replace('\n', " | "),
        );
    }
}

pub fn android_stop_stream() {
    android_stop_client_only();
    android_stop_phone_mic();
}

fn clear_party_peer_trims() {
    let mut guard = party_peer_trims_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !guard.is_empty() {
        guard.clear();
        PARTY_PEER_TRIMS_GEN.fetch_add(1, Ordering::Release);
    }
}

pub fn android_stop_phone_mic() {
    let mic = GLOBAL_PHONE_MIC_TX.write().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut mic) = mic {
        mic.stop();
    }
    clear_party_peer_trims();
}

/// Mute/unmute the Party cast at the capture source. The service owns this so
/// a notification toggle keeps working after the app goes to the background.
pub fn android_set_party_cast_muted(muted: bool) {
    with_mic_tx(|tx| tx.party_telemetry.cast_muted.store(muted, Ordering::Relaxed));
}

/// Set the user-locked Party codec profile and target bitrate. Updates both
/// global defaults (for future Party sessions) and any live Party transmitter.
pub fn android_set_party_codec_config(profile: u8, bitrate_kbps: u16) {
    let clamped_profile = PartyCodecProfile::from_u8(profile) as u8;
    let clamped_kbps = bitrate_kbps.clamp(64, 320);
    PARTY_DESIRED_CODEC_PROFILE.store(clamped_profile, Ordering::Relaxed);
    PARTY_DESIRED_BITRATE_KBPS.store(clamped_kbps, Ordering::Relaxed);
    with_mic_tx(|tx| {
        tx.party_telemetry.desired_codec_profile.store(clamped_profile, Ordering::Relaxed);
        tx.party_telemetry.desired_bitrate_kbps.store(clamped_kbps, Ordering::Relaxed);
    });
}

/// Set per-peer attenuation gain (`-24.0..=0.0 dB`) and delay trim (`-50..=50 ms`) for a
/// Party listener IP. Stored in the thread-safe trim registry so settings survive
/// brief reconnects and take effect immediately on active Party sessions.
pub fn android_set_party_peer_trim(peer_ip: &str, gain_db: f32, delay_trim_ms: i32) -> bool {
    let Some(ip) = parse_party_peer_ip(peer_ip) else {
        return false;
    };
    let clean_gain = sanitize_party_peer_gain_db(gain_db);
    let clean_delay = sanitize_party_peer_delay_trim_ms(delay_trim_ms);
    {
        let mut guard = party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(ip, PartyPeerTrim { gain_db: clean_gain, delay_trim_ms: clean_delay });
    }
    PARTY_PEER_TRIMS_GEN.fetch_add(1, Ordering::Release);
    with_mic_tx(|tx| {
        let mut snap = tx
            .party_telemetry
            .active_peers_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for peer in snap.iter_mut() {
            if peer.ip == ip {
                peer.gain_db = clean_gain;
                peer.delay_trim_ms = clean_delay;
            }
        }
    });
    true
}

/// Return a pipe-delimited snapshot of active Party peers (`ip|delay_ms|gain_db|delay_trim_ms|fec_permille`).
pub fn android_get_party_peers_snapshot() -> String {
    with_mic_tx(|tx| {
        let snap = tx
            .party_telemetry
            .active_peers_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        format_party_peers_snapshot(&snap)
    })
    .unwrap_or_default()
}

pub fn android_set_gain_db(gain_db: f32) {
    // Allow down to -96 dB so AudioEngineService mute reaches <= -60 dB silence.
    let tenths = db_to_tenths(gain_db, -96.0, 24.0);
    with_client(|c| c.telemetry.preamp_gain_db_tenths.store(tenths, Ordering::Relaxed));
}

/// Ask the client RX loop to drop a shared AAudio stream and reopen it in
/// Exclusive MMAP mode (one-shot, cleared by the loop once serviced).
pub fn android_request_exclusive_mmap_reclaim() {
    with_client(|c| c.telemetry.reclaim_exclusive_mmap.store(true, Ordering::Release));
}

pub fn android_report_bt_delay_ms(delay_ms: u16) {
    LAST_REPORTED_BT_DELAY_MS.store(delay_ms, Ordering::Relaxed);
    with_client(|c| c.telemetry.downstream_bt_delay_ms.store(delay_ms, Ordering::Relaxed));
}

fn apply_media_command(telemetry: &ClientTelemetry, cmd_code: u8) {
    // Quality/media, compressed bitrate, codec-backend, and gaming-lock
    // commands each have their own slot so a startup restore or mode toggle
    // cannot overwrite a command that has not reached the host yet.
    if cmd_code == 20 || cmd_code == 21 {
        telemetry
            .pending_codec_backend_command
            .store(cmd_code, Ordering::Relaxed);
    } else if (30..=34).contains(&cmd_code) {
        telemetry
            .pending_bitrate_command
            .store(cmd_code, Ordering::Relaxed);
    } else if cmd_code == 40 || cmd_code == 41 {
        telemetry
            .gaming_mode_hard_lock
            .store(cmd_code == 41, Ordering::Relaxed);
        telemetry
            .pending_gaming_lock_command
            .store(cmd_code, Ordering::Relaxed);
    } else {
        telemetry
            .pending_media_command
            .store(cmd_code, Ordering::Relaxed);
    }
}

pub fn android_send_media_command(cmd_code: u8) {
    with_client(|c| apply_media_command(&c.telemetry, cmd_code));
}

#[allow(clippy::too_many_arguments)]
pub fn android_configure_dsp(
    bass_db: f32,
    pres_db: f32,
    treb_db: f32,
    role: u8,
    crossfeed: bool,
    night_mode: bool,
    gaming_lock: bool,
    dolby_effects: bool,
) {
    with_client(|c| {
        let t = &c.telemetry;
        t.eq_bass_db_tenths.store(db_to_tenths(bass_db, -12.0, 12.0), Ordering::Relaxed);
        t.eq_presence_db_tenths.store(db_to_tenths(pres_db, -12.0, 12.0), Ordering::Relaxed);
        t.eq_treble_db_tenths.store(db_to_tenths(treb_db, -12.0, 12.0), Ordering::Relaxed);
        t.channel_role.store(if role <= 4 { role } else { 0 }, Ordering::Relaxed);
        t.enable_binaural_crossfeed.store(crossfeed, Ordering::Relaxed);
        t.enable_night_mode.store(night_mode, Ordering::Relaxed);
        t.gaming_mode_hard_lock.store(gaming_lock, Ordering::Relaxed);
        t.enable_dolby_effects.store(dolby_effects, Ordering::Relaxed);
    });
}

const DISCOVERY_LOCAL_IP_TTL: Duration = Duration::from_secs(10);

struct DiscoveryLocalIpCache {
    cache: LocalIpSnapshotCache,
    last_refresh: std::sync::Mutex<Option<Instant>>,
}

impl DiscoveryLocalIpCache {
    fn new() -> Self {
        Self {
            cache: LocalIpSnapshotCache::new(Vec::new()),
            last_refresh: std::sync::Mutex::new(None),
        }
    }

    fn snapshot_with_ttl(&self, ttl: Duration) -> Arc<Vec<IpAddr>> {
        let now = Instant::now();
        let needs_refresh = {
            let guard = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .map(|prev| now.duration_since(prev) >= ttl)
                .unwrap_or(true)
        };
        if needs_refresh {
            let ips: Vec<IpAddr> = list_valid_host_interfaces()
                .into_iter()
                .map(|iface| iface.ip)
                .collect();
            self.cache.publish(ips);
            let mut guard = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(now);
        }
        self.cache.current_snapshot().0
    }
}

static DISCOVERY_LOCAL_IP_CACHE: OnceLock<DiscoveryLocalIpCache> = OnceLock::new();

fn format_discovered_hosts_csv(
    hosts: &[audioshare_host_engine::discovery_and_os::DiscoveredHost],
    local_ips: &[IpAddr],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(hosts.len().saturating_mul(48));
    for h in hosts {
        // Party hosts beacon their own label. Showing it in the listener list
        // would let the phone connect to itself and feed its own speaker
        // output back into the capture path.
        if local_ips.contains(&h.addr.ip()) {
            continue;
        }
        let safe_hostname = sanitize_pipe_field(&h.hostname);
        let mode = if h.is_usb { "USB" } else { "WiFi" };
        let enc = u8::from(h.encrypted);
        let _ = writeln!(&mut out, "{}|{}|{}|{}", safe_hostname, h.addr, mode, enc);
    }
    out
}

/// Returns newline-delimited list of auto-discovered hosts: "Hostname|IP:Port|USB_or_WiFi"
pub fn android_get_discovered_hosts_csv() -> String {
    let Some(scanner) = GLOBAL_SCANNER.get() else {
        return String::new();
    };
    let hosts = scanner.discovered_hosts();
    if hosts.is_empty() {
        return String::new();
    }
    let local_ips = DISCOVERY_LOCAL_IP_CACHE
        .get_or_init(DiscoveryLocalIpCache::new)
        .snapshot_with_ttl(DISCOVERY_LOCAL_IP_TTL);
    format_discovered_hosts_csv(&hosts, &local_ips)
}

fn sanitize_pipe_field(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '|')
        .collect::<String>()
        .trim()
        .to_string()
}

fn format_discovered_host_metadata(
    mac: Option<&str>,
    now_playing: Option<&audioshare_host_engine::media_metadata::NowPlayingMetadata>,
) -> String {
    let clean_mac = mac.map(sanitize_pipe_field).unwrap_or_default();
    if clean_mac.is_empty() && now_playing.is_none() {
        return String::new();
    }
    let (state, title, artist) = match now_playing {
        Some(np) => (
            if np.is_playing { "1" } else { "0" },
            sanitize_pipe_field(&np.title),
            sanitize_pipe_field(&np.artist),
        ),
        None => ("", String::new(), String::new()),
    };
    format!("{}|{}|{}|{}", clean_mac, state, title, artist)
}

/// Returns pipe-delimited metadata (`mac|state|title|artist`) for a recently
/// discovered host address, or an empty string when unavailable.
pub fn android_get_discovered_host_metadata(host_addr: &str) -> String {
    let trimmed = host_addr.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some(scanner) = GLOBAL_SCANNER.get() else {
        return String::new();
    };
    let resolved_addr = if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        sock
    } else {
        let bare = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        let Ok(ip) = bare.parse::<IpAddr>() else {
            return String::new();
        };
        scanner
            .discovered_hosts()
            .into_iter()
            .find(|h| h.addr.ip() == ip)
            .map(|h| h.addr)
            .unwrap_or_else(|| SocketAddr::new(ip, 65530))
    };
    let mac = scanner.discovered_host_mac(resolved_addr);
    let now_playing = scanner.discovered_host_now_playing(resolved_addr);
    format_discovered_host_metadata(mac.as_deref(), now_playing.as_ref())
}

/// Return the measured p95 audio quantum work duration in microseconds across
/// active native real-time threads (max of client RX/DSP p95 and phone-mic/Party
/// TX p95), or `0` when idle/DTX. Consumed by Android ADPF `reportActualWorkDuration`.
pub fn android_get_work_duration_us() -> i64 {
    let rx_us = with_client(|c| c.telemetry.work_duration_p95_us()).unwrap_or(0);
    let tx_us = with_mic_tx(|tx| tx.party_telemetry.work_duration_p95_us.load(Ordering::Relaxed))
        .unwrap_or(0);
    rx_us.max(tx_us).min(i64::MAX as u64) as i64
}

/// Total slot count of the Android JNI telemetry `LongArray`:
/// - `0..10`: legacy counters (rx, lossless, fec, plc, drift, auth, silence, dtx, host vol, group delay)
/// - `10..22`: live latency breakdown & codec mode
/// - `22..24`: Party Host telemetry
/// - `24`: legacy mono client output VU peak (`0..=100`)
/// - `25`: v1.1 stereo client output VU left peak (`0..=100`)
/// - `26`: v1.1 stereo client output VU right peak (`0..=100`)
/// - `27`: v1.1 wire protocol v2/v3 mismatch flag (`0` = ok, `1` = mismatch)
/// - `28`: v1.1 host-synced Stream Feel / Quality Profile state (`ASULHST3`)
pub const ANDROID_TELEMETRY_LEN: usize = 29;
pub const TELEMETRY_IDX_STEREO_VU_LEFT: usize = 25;
pub const TELEMETRY_IDX_STEREO_VU_RIGHT: usize = 26;
pub const TELEMETRY_IDX_PROTOCOL_MISMATCH: usize = 27;
pub const TELEMETRY_IDX_HOST_SYNCED_STATE: usize = 28;

#[inline]
fn write_v11_telemetry_slots(
    stats: &mut [i64; ANDROID_TELEMETRY_LEN],
    vu_lr_packed: u16,
    protocol_mismatch: bool,
) {
    let (vu_l, vu_r) = unpack_vu_lr(vu_lr_packed);
    stats[TELEMETRY_IDX_STEREO_VU_LEFT] = vu_l as i64;
    stats[TELEMETRY_IDX_STEREO_VU_RIGHT] = vu_r as i64;
    stats[TELEMETRY_IDX_PROTOCOL_MISMATCH] = i64::from(protocol_mismatch);
}

/// Snapshot live client + Party Host telemetry into the 28-slot JNI array.
/// Indices `0..25` remain 100% backward-compatible with v1.0 callers.
/// Fill a caller-owned slice with the 29-slot Android JNI telemetry snapshot.
/// Returns `false` when `out.len() < ANDROID_TELEMETRY_LEN` without mutating `out`.
pub fn android_fill_telemetry_into(out: &mut [i64]) -> bool {
    if out.len() < ANDROID_TELEMETRY_LEN {
        return false;
    }
    let stats = android_collect_telemetry();
    out[..ANDROID_TELEMETRY_LEN].copy_from_slice(&stats);
    true
}

pub fn android_collect_telemetry() -> [i64; ANDROID_TELEMETRY_LEN] {
    let mut stats = [0i64; ANDROID_TELEMETRY_LEN];
    if let Some(ref c) = *GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner()) {
        let latency = c.telemetry.latency_snapshot(0.0);
        stats[0] = c.telemetry.packets_received.load(Ordering::Relaxed) as i64;
        stats[1] = c.telemetry.primary_frames_played.load(Ordering::Relaxed) as i64;
        stats[2] = c.telemetry.fec_healed_frames.load(Ordering::Relaxed) as i64;
        stats[3] = c.telemetry.plc_extrapolated_frames.load(Ordering::Relaxed) as i64;
        stats[4] = c.telemetry.clock_drift_ppm.load(Ordering::Relaxed) as i64;
        stats[5] = c.telemetry.auth_failures.load(Ordering::Relaxed) as i64;
        stats[6] = c
            .telemetry
            .seconds_since_last_packet
            .load(Ordering::Relaxed) as i64;
        stats[7] = i64::from(c.telemetry.server_dtx_silent.load(Ordering::Relaxed));
        stats[8] = c.telemetry.host_volume.load(Ordering::Relaxed) as i64;
        stats[9] = c.telemetry.max_group_delay_ms.load(Ordering::Relaxed) as i64;
        stats[10] = c.telemetry.downstream_hw_delay_ms.load(Ordering::Relaxed) as i64;
        stats[11] = c.telemetry.packet_interval_us.load(Ordering::Relaxed) as i64;
        stats[12] = c.telemetry.network_jitter_us.load(Ordering::Relaxed) as i64;
        stats[13] = c.telemetry.adaptive_buffer_us.load(Ordering::Relaxed) as i64;
        stats[14] = c.telemetry.target_buffer_us.load(Ordering::Relaxed) as i64;
        stats[15] = c.telemetry.buffered_audio_us.load(Ordering::Relaxed) as i64;
        stats[16] = c.telemetry.group_sync_extra_us.load(Ordering::Relaxed) as i64;
        stats[17] = c.telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) as i64;
        stats[18] = i64::from(c.telemetry.prebuffer_ready.load(Ordering::Relaxed));
        stats[19] = c.telemetry.codec_mode.load(Ordering::Relaxed) as i64;
        stats[20] = (latency.estimated_one_way_ms() * 10.0).round() as i64;
        stats[21] = (latency.codec_lookahead_ms * 10.0).round() as i64;
        stats[24] = c.telemetry.client_vu_peak_pct.load(Ordering::Relaxed) as i64;
        write_v11_telemetry_slots(
            &mut stats,
            c.telemetry.client_vu_peak_lr_packed.load(Ordering::Relaxed),
            c.telemetry.protocol_mismatch.load(Ordering::Relaxed),
        );
        stats[TELEMETRY_IDX_HOST_SYNCED_STATE] =
            c.telemetry.host_synced_state_packed.load(Ordering::Acquire) as i64;
    }
    if let Some(ref tx) = *GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner()) {
        // Pack Party Host telemetry into slots 22 and 23:
        // stats[22]: (capture_vu << 40) | (remote_cmd << 32) | (bound_port << 16)
        //            | (active_codec_mode << 8) | listener_count
        // stats[23]: party max_group_delay_ms
        let listeners = tx.party_telemetry.listener_count.load(Ordering::Relaxed) as i64;
        let mode = tx.party_telemetry.active_codec_mode.load(Ordering::Relaxed) as i64;
        let port = tx.party_telemetry.bound_port as i64;
        // Telemetry polling must be read-only: the UI calls this every
        // 60-250 ms for the VU meter, so consuming the pending command here
        // would steal peer media keys from partyMediaPollRunnable. The
        // dedicated nativeTakePartyMediaCommand() owns consumption.
        let remote_cmd = tx
            .party_telemetry
            .pending_remote_media_cmd
            .load(Ordering::Relaxed) as i64;
        let party_vu = tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed) as i64;
        stats[22] =
            (party_vu << 40) | (remote_cmd << 32) | (port << 16) | (mode << 8) | listeners;
        stats[23] = tx
            .party_telemetry
            .max_group_delay_ms
            .load(Ordering::Relaxed) as i64;
    }
    stats
}

/// Trigger the 180 ms 1 kHz acoustic role-identification ping chime on the
/// active client engine. Returns `true` if an active engine was triggered.
pub fn android_trigger_ping_chime() -> bool {
    with_client(ClientEngine::trigger_ping_chime).is_some()
}

/// Export the rolling 30-second stereo PCM16 audio snapshot from the active
/// client engine as RIFF/WAVE bytes (empty if no client engine is active).
pub fn android_export_snapshot_wav() -> Vec<u8> {
    with_client(ClientEngine::export_snapshot_wav).unwrap_or_default()
}

#[cfg(target_os = "android")]
pub mod android_native {
    use super::*;
    use jni::objects::{JClass, JString};
    use jni::sys::{jboolean, jbyteArray, jfloat, jint, jintArray, jlong, jlongArray, jstring};
    use jni::JNIEnv;

    fn jstring_or_null(env: &JNIEnv, value: String) -> jstring {
        match env.new_string(value) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                let _ = env.exception_clear();
                std::ptr::null_mut()
            }
        }
    }

    fn jstring_to_string(env: &mut JNIEnv, s: &JString) -> Option<String> {
        match env.get_string(s) {
            Ok(v) => Some(v.into()),
            Err(_) => {
                let _ = env.exception_clear();
                None
            }
        }
    }

    fn jstring_to_trimmed_opt(env: &mut JNIEnv, s: &JString) -> Option<String> {
        jstring_to_string(env, s).and_then(|v| {
            let t = v.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetDiscoveredHostsNullable(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        jstring_or_null(&env, android_get_discovered_hosts_csv())
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetDiscoveredHostMetadata(
        mut env: JNIEnv,
        _class: JClass,
        host_addr: JString,
    ) -> jstring {
        let metadata = jstring_to_trimmed_opt(&mut env, &host_addr)
            .map(|addr| android_get_discovered_host_metadata(&addr))
            .unwrap_or_default();
        jstring_or_null(&env, metadata)
    }

    /// Pause or resume UDP discovery scanning (e.g. while switching networks).
    /// Mirrors `nativeSetScannerPaused(paused: Boolean)` on the Kotlin side.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetScannerPaused(
        _env: JNIEnv,
        _class: JClass,
        paused: jboolean,
    ) {
        android_set_scanner_paused(paused != 0);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStartClient(
        env: JNIEnv,
        class: JClass,
        host_addr: JString,
        is_usb: jboolean,
        gain_db: jfloat,
        pin: JString,
        dolby_effects: jboolean,
    ) -> jboolean {
        Java_com_audioshare_ultra_service_AudioEngineService_nativeStartClientConfigured(
            env,
            class,
            host_addr,
            is_usb,
            gain_db,
            pin,
            dolby_effects,
            0.0,
            0.0,
            0.0,
            0,
            0,
            0,
            0,
        )
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStartClientConfigured(
        mut env: JNIEnv,
        _class: JClass,
        host_addr: JString,
        is_usb: jboolean,
        gain_db: jfloat,
        pin: JString,
        dolby_effects: jboolean,
        bass_db: jfloat,
        pres_db: jfloat,
        treb_db: jfloat,
        role: jint,
        crossfeed: jboolean,
        night_mode: jboolean,
        gaming_lock: jboolean,
    ) -> jboolean {
        let Some(addr_rust) = jstring_to_string(&mut env, &host_addr) else {
            return 0;
        };
        let pin_opt = jstring_to_trimmed_opt(&mut env, &pin);
        let options = build_client_startup_options(
            bass_db,
            pres_db,
            treb_db,
            role,
            crossfeed != 0,
            night_mode != 0,
            gaming_lock != 0,
        );
        jboolean::from(
            android_start_stream_with_options(
                &addr_rust,
                is_usb != 0,
                gain_db,
                pin_opt.as_deref(),
                dolby_effects != 0,
                options,
            )
            .is_ok(),
        )
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStopClient(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_stop_client_only();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetGainDb(
        _env: JNIEnv,
        _class: JClass,
        gain_db: jfloat,
    ) {
        android_set_gain_db(gain_db);
    }

    /// Service-owned "Mute Cast" action for the Party Host notification.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPartyCastMuted(
        _env: JNIEnv,
        _class: JClass,
        muted: jboolean,
    ) {
        android_set_party_cast_muted(muted != 0);
    }

    /// User-locked Party codec profile and bitrate configuration.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPartyCodecConfig(
        _env: JNIEnv,
        _class: JClass,
        codec_profile: jint,
        bitrate_kbps: jint,
    ) {
        android_set_party_codec_config(
            codec_profile.clamp(0, 3) as u8,
            bitrate_kbps.clamp(64, 320) as u16,
        );
    }

    /// Per-peer Party attenuation gain (`-24..0 dB`) and delay trim (`-50..+50 ms`).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPartyPeerTrim(
        mut env: JNIEnv,
        _class: JClass,
        peer_ip: JString,
        gain_db: jfloat,
        delay_trim_ms: jint,
    ) -> jboolean {
        let Some(ip_str) = jstring_to_trimmed_opt(&mut env, &peer_ip) else {
            return 0;
        };
        if android_set_party_peer_trim(&ip_str, gain_db, delay_trim_ms) { 1 } else { 0 }
    }

    /// Active Party peers snapshot (`ip|delay_ms|gain_db|delay_trim_ms|fec_permille`).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetPartyPeersSnapshot(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        jstring_or_null(&env, android_get_party_peers_snapshot())
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeReportBluetoothDelayMs(
        _env: JNIEnv,
        _class: JClass,
        delay_ms: jint,
    ) {
        android_report_bt_delay_ms(delay_ms.clamp(0, u16::MAX as jint) as u16);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetStartupPreferences(
        _env: JNIEnv,
        _class: JClass,
        preset: jint,
        quality_cmd: jint,
        bitrate_cmd: jint,
    ) {
        android_set_startup_preferences(
            preset.clamp(0, u8::MAX as jint) as u8,
            quality_cmd.clamp(0, u8::MAX as jint) as u8,
            bitrate_cmd.clamp(0, u8::MAX as jint) as u8,
        );
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetStreamPreset(
        _env: JNIEnv,
        _class: JClass,
        preset: jint,
    ) {
        android_set_stream_preset(preset.clamp(0, u8::MAX as jint) as u8);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTriggerSocketRebind(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_trigger_socket_rebind();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSendMediaCommand(
        _env: JNIEnv,
        _class: JClass,
        cmd_code: jint,
    ) {
        if let Ok(code) = u8::try_from(cmd_code) {
            android_send_media_command(code);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeConfigureDsp(
        _env: JNIEnv,
        _class: JClass,
        bass_db: jfloat,
        pres_db: jfloat,
        treb_db: jfloat,
        role: jint,
        crossfeed: jboolean,
        night_mode: jboolean,
        gaming_lock: jboolean,
        dolby_effects: jboolean,
    ) {
        android_configure_dsp(
            bass_db,
            pres_db,
            treb_db,
            if (0..=4).contains(&role) { role as u8 } else { 0 },
            crossfeed != 0,
            night_mode != 0,
            gaming_lock != 0,
            dolby_effects != 0,
        );
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativePushCapturedAudio(
        env: JNIEnv,
        _class: JClass,
        pcm_float: jni::objects::JFloatArray,
    ) {
        // A null Java array makes get_float_array_region fail and leaves a
        // pending exception. Bail out before the copy and clear it so the next
        // JNI call on this thread starts with a clean exception state.
        if pcm_float.is_null() {
            return;
        }
        let total_len = match env.get_array_length(&pcm_float) {
            Ok(n) if n > 0 => n as usize,
            _ => {
                let _ = env.exception_clear();
                return;
            }
        };
        let guard = GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner());
        let Some(ref tx) = *guard else { return };
        let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut offset = 0usize;
        while offset < total_len {
            let chunk = (total_len - offset).min(SUBFRAME_STEREO_SAMPLES);
            if env
                .get_float_array_region(&pcm_float, offset as i32, &mut buf[..chunk])
                .is_err()
            {
                let _ = env.exception_clear();
                return;
            }
            tx.mic_input_ring.push_samples(&buf[..chunk]);
            offset += chunk;
        }
        tx.unpark_tx_if_ready();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStartPhoneMic(
        mut env: JNIEnv,
        _class: JClass,
        host_ip: JString,
        use_hardware_mic: jboolean,
        pin: JString,
    ) -> jboolean {
        let Some(ip_rust) = jstring_to_string(&mut env, &host_ip) else {
            return 0;
        };
        let pin_opt = jstring_to_trimmed_opt(&mut env, &pin);
        android_stop_phone_mic();
        if let Ok(tx) =
            PhoneMicTransmitter::start_with_pin(&ip_rust, use_hardware_mic != 0, pin_opt.as_deref())
        {
            let prev = GLOBAL_PHONE_MIC_TX
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .replace(tx);
            if let Some(mut prev) = prev {
                prev.stop();
            }
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStopPhoneMic(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_stop_phone_mic();
    }

    /// Return the kernel TIDs of the native real-time threads that are
    /// currently running (client RX/DSP first, then the phone-mic/Party
    /// transmitter). ADPF hint sessions must cover those threads, not the
    /// Android main thread that happens to call the JNI function.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetRealtimeTids(
        env: JNIEnv,
        _class: JClass,
    ) -> jintArray {
        let mut tids: Vec<jint> = Vec::with_capacity(2);
        for tid in [
            with_client(|c| c.telemetry.rt_thread_tid.load(Ordering::Relaxed)).unwrap_or(0),
            with_mic_tx(|tx| tx.party_telemetry.rt_thread_tid.load(Ordering::Relaxed)).unwrap_or(0),
        ] {
            if tid > 0 && !tids.contains(&tid) {
                tids.push(tid);
            }
        }
        let Ok(arr) = env.new_int_array(tids.len() as i32) else {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        };
        if !tids.is_empty() && env.set_int_array_region(&arr, 0, &tids).is_err() {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        }
        arr.into_raw()
    }

    /// Return the measured p95 active audio quantum work duration in
    /// microseconds (`0` when idle, positive µs when streaming/transmitting)
    /// for Android ADPF `PerformanceHintManager.Session.reportActualWorkDuration`.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetWorkDurationUs(
        _env: JNIEnv,
        _class: JClass,
    ) -> jlong {
        android_get_work_duration_us() as jlong
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetTelemetry(
        env: JNIEnv,
        _class: JClass,
    ) -> jlongArray {
        let stats = android_collect_telemetry();
        let Ok(arr) = env.new_long_array(stats.len() as i32) else {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        };
        if env.set_long_array_region(&arr, 0, &stats).is_err() {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        }
        arr.into_raw()
    }

    /// Zero-allocation telemetry poll: writes all 29 telemetry slots into a
    /// caller-reused Java `LongArray` via `set_long_array_region`.
    /// Returns `1` (JNI_TRUE) on success, `0` if `out` is null, shorter than
    /// `ANDROID_TELEMETRY_LEN`, or JNI region write fails.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeFillTelemetry(
        env: JNIEnv,
        _class: JClass,
        out: jni::objects::JLongArray,
    ) -> jboolean {
        if out.is_null() {
            return 0;
        }
        let Ok(len) = env.get_array_length(&out) else {
            let _ = env.exception_clear();
            return 0;
        };
        if usize::try_from(len).map_or(true, |n| n < ANDROID_TELEMETRY_LEN) {
            return 0;
        }
        let stats = android_collect_telemetry();
        if env.set_long_array_region(&out, 0, &stats).is_err() {
            let _ = env.exception_clear();
            return 0;
        }
        1
    }

    /// Atomically consume the next pending remote media command (10..=12) for
    /// `AudioEngineService.partyMediaPollRunnable` without racing UI polling.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTakePartyMediaCommand(
        _env: JNIEnv,
        _class: JClass,
    ) -> jint {
        with_mic_tx(|tx| tx.party_telemetry.pending_remote_media_cmd.swap(0, Ordering::Relaxed) as jint)
            .unwrap_or(0)
    }

    /// Return a pasteable diagnostics bundle (platform info + live telemetry +
    /// event log) from the Rust side.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetDiagnostics(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        let mut summary = String::from("Platform: Android JNI");
        if let Some(ref client) = *GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner()) {
            summary.push('\n');
            summary.push_str(&client.telemetry.diagnostics_summary(0.0));
        }
        if let Some(ref tx) = *GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner()) {
            let party = &tx.party_telemetry;
            summary.push('\n');
            summary.push_str(&format!(
                "Party Host: peers={} codec={} port={} sync={}ms muted={}",
                party.listener_count.load(Ordering::Relaxed),
                codec_mode_name(party.active_codec_mode.load(Ordering::Relaxed)),
                party.bound_port,
                party.max_group_delay_ms.load(Ordering::Relaxed),
                party.cast_muted.load(Ordering::Relaxed),
            ));
        }
        let report = diagnostics::export_report(&summary);
        jstring_or_null(&env, report)
    }

    /// Export the rolling 30-second packet-arrival trace as a `sim_probe --trace-in`
    /// compatible CSV (`seq,send_ms,arrival_ms,lost,subframes,codec_mode`).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeExportTraceCsv(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        let csv = with_client(ClientEngine::export_trace_csv)
            .unwrap_or_else(|| String::from("seq,send_ms,arrival_ms,lost,subframes,codec_mode\n"));
        jstring_or_null(&env, csv)
    }

    /// Return the current client authentication failure count so Android UI
    /// can prompt for a corrected host PIN on mismatch.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetAuthFailures(
        _env: JNIEnv,
        _class: JClass,
    ) -> jlong {
        with_client(|c| c.telemetry.auth_failures.load(Ordering::Relaxed) as jlong).unwrap_or(0)
    }

    /// Bridge Kotlin-side state transitions into the shared ring-buffered
    /// diagnostics log. Mirrors
    /// `AudioEngineService.nativeLogEvent(level, component, message)`:
    /// level 0 = info, 1 = warn, anything else = error.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeLogEvent(
        mut env: JNIEnv,
        _class: JClass,
        level: jint,
        component: JString,
        message: JString,
    ) {
        let component = jstring_to_string(&mut env, &component).unwrap_or_else(|| "kotlin".into());
        let message = jstring_to_string(&mut env, &message).unwrap_or_default();
        match level {
            0 => diagnostics::info(&component, &message),
            1 => diagnostics::warn(&component, &message),
            _ => diagnostics::error(&component, &message),
        }
    }

    /// Ask the client to drop its shared AAudio stream and reopen it in
    /// Exclusive MMAP mode (one-shot, consumed by the RX loop on focus regain).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeRequestExclusiveMmapReclaim(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_request_exclusive_mmap_reclaim();
    }

    /// Install the native panic hook once per process. Mirrors
    /// `AudioEngineService.nativeInstallCrashHook(crashLogPath)`.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeInstallCrashHook(
        mut env: JNIEnv,
        _class: JClass,
        crash_log_path: JString,
    ) {
        let Some(path) = jstring_to_string(&mut env, &crash_log_path) else {
            return;
        };
        android_install_crash_hook(&path);
    }

    /// Trigger the 180 ms 1 kHz role-identification ping chime on the active
    /// client engine. Returns JNI true (`1`) if triggered, false (`0`) if idle.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTriggerPingChime(
        _env: JNIEnv,
        _class: JClass,
    ) -> jboolean {
        jboolean::from(android_trigger_ping_chime())
    }

    /// Export the rolling 30-second stereo PCM16 audio snapshot as a RIFF/WAVE
    /// byte array (empty array if no active client engine; never panics).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeExportSnapshotWav(
        env: JNIEnv,
        _class: JClass,
    ) -> jbyteArray {
        let wav = android_export_snapshot_wav();
        match env.byte_array_from_slice(&wav) {
            Ok(arr) => arr.into_raw(),
            Err(_) => {
                let _ = env.exception_clear();
                std::ptr::null_mut()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audioshare_protocol::wire::pack_datagram;

    #[test]
    fn test_party_opus_retry_backoff_is_bounded() {
        let base = Instant::now();
        let mut retry = PartyOpusRetry::new(base);
        assert!(!retry.is_failed());
        retry.note_failure(base);
        assert!(retry.is_failed());
        assert!(!retry.retry_due(base + Duration::from_millis(1_999)));
        assert!(retry.retry_due(base + Duration::from_secs(2)));
        retry.take_retry(base + Duration::from_secs(2));
        assert!(!retry.is_failed());
        retry.note_failure(base + Duration::from_secs(2));
        retry.clear();
        assert!(!retry.is_failed());
    }

    #[test]
    fn test_db_to_tenths_preserves_service_mute_and_duck_range() {
        assert_eq!(db_to_tenths(-96.0, -96.0, 24.0), -960);
        assert_eq!(db_to_tenths(-18.0, -96.0, 24.0), -180);
        assert_eq!(db_to_tenths(-120.0, -96.0, 24.0), -960);
        assert_eq!(db_to_tenths(30.0, -96.0, 24.0), 240);
    }

    #[test]
    fn test_parse_target_endpoints_party_mode() {
        let input = "192.168.1.100, 192.168.1.101:65532; 10.0.0.5  192.168.1.100";
        let addrs = parse_target_endpoints_with_locals(input, &[], false);
        assert_eq!(addrs.len(), 3);
        assert_eq!(addrs[0], "192.168.1.100:65532".parse().unwrap());
        assert_eq!(addrs[1], "192.168.1.101:65532".parse().unwrap());
        assert_eq!(addrs[2], "10.0.0.5:65532".parse().unwrap());
    }

    #[test]
    fn test_party_targets_filter_self_broadcast_and_legacy_rndis() {
        let local = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
        let input = "192.168.1.50, 192.168.1.60, 127.0.0.1, 127.0.0.1:65530, [::1]:65530, \
                     255.255.255.255, 255.255.255.255:65530, 239.255.77.77, 0.0.0.0, \
                     0.0.0.0:65530, [ff02::1]:65530, 192.168.42.129:65530";
        let targets = parse_target_endpoints_with_locals(input, &[local], false);
        assert_eq!(
            targets,
            vec!["192.168.1.60:65532".parse().unwrap()],
            "self, loopback, broadcast, multicast, unspecified and dead RNDIS hosts must be dropped"
        );

        // A real USB tethering interface makes the legacy RNDIS target reachable.
        let targets = parse_target_endpoints_with_locals("192.168.42.129", &[local], true);
        assert_eq!(targets, vec!["192.168.42.129:65532".parse().unwrap()]);

        // Local IP filtering applies to explicit IPv6 endpoints as well.
        let local_v6: IpAddr = "fe80::1".parse().unwrap();
        assert!(
            parse_target_endpoints_with_locals("[fe80::1]:65530", &[local_v6], false).is_empty()
        );

        // Hardware-mic mode allows ADB USB loopback (`127.0.0.1:65530` ->
        // `127.0.0.1:65532`), while Party mode keeps rejecting loopback.
        let usb_mic_targets =
            parse_target_endpoints_for_mode("127.0.0.1:65530", true, &[local], false);
        assert_eq!(
            usb_mic_targets,
            vec!["127.0.0.1:65532".parse().unwrap()],
            "hardware mic mode must tunnel loopback targets over ADB port 65532"
        );
        assert!(
            parse_target_endpoints_for_mode("127.0.0.1:65530", false, &[local], false).is_empty(),
            "Party mode must continue rejecting loopback targets"
        );
    }

    #[test]
    fn test_parse_target_endpoints_normalizes_explicit_ports() {
        // The UI/discovery layer stores `IP:65530` (the control/client
        // stream port). Phone-mic audio must still go to the PC receiver on
        // 65532, so explicit ports are intentionally normalized rather than
        // preserved. IPv4 and bracketed IPv6 endpoints both work, and
        // duplicates are removed after normalization.
        let input = "192.168.1.50:65533, 192.168.1.51:65530, \
                     [fe80::1]:65530, 192.168.1.50:65533";
        let addrs = parse_target_endpoints_with_locals(input, &[], false);
        assert_eq!(
            addrs,
            vec![
                "192.168.1.50:65532".parse().unwrap(),
                "192.168.1.51:65532".parse().unwrap(),
                "[fe80::1]:65532".parse().unwrap(),
            ],
            "explicit ports must map to PHONE_MIC_PORT and dedupe"
        );
    }

    #[test]
    fn test_ui_default_control_port_maps_to_phone_mic_port() {
        // MainScreen's default host string and discovered endpoints always
        // carry the control port 65530. With a real USB interface the RNDIS
        // host is reachable, but the audio destination must still be 65532.
        let targets = parse_target_endpoints_with_locals("192.168.42.129:65530", &[], true);
        assert_eq!(targets, vec!["192.168.42.129:65532".parse().unwrap()]);
    }

    #[test]
    fn test_parse_target_endpoints_defaults_bare_ips_to_phone_mic_port() {
        let input = "192.168.1.50, fe80::1, 2001:db8::2";
        let addrs = parse_target_endpoints_with_locals(input, &[], false);
        assert_eq!(
            addrs,
            vec![
                "192.168.1.50:65532".parse().unwrap(),
                "[fe80::1]:65532".parse().unwrap(),
                "[2001:db8::2]:65532".parse().unwrap(),
            ],
            "bare IPv4 and IPv6 endpoints must default to PHONE_MIC_PORT"
        );
    }

    #[test]
    fn test_party_broadcast_default_target_is_rejected() {
        // `AudioEngineService` falls back to this Kotlin default when no
        // TARGET_HOSTS extra is present. It must never become a unicast
        // destination: 802.11 sends broadcast frames at the basic rate and
        // they would consume the whole channel's airtime.
        for has_usb_iface in [false, true] {
            assert!(
                parse_target_endpoints_with_locals("255.255.255.255:65530", &[], has_usb_iface)
                    .is_empty(),
                "the broadcast default must not produce a static target"
            );
        }
    }

    #[test]
    fn test_party_peer_lifecycle_dedupes_and_expires() {
        let now = Instant::now();
        let pc: SocketAddr = "192.168.1.60:65532".parse().unwrap();
        let static_targets = vec![pc];
        let mut peers = initial_party_peers(&static_targets, now);
        assert!(peers.contains_key(&pc));
        assert_eq!(
            peers.len(),
            1,
            "one configured PC receiver must count as one peer, not two ports"
        );

        // A PC client on the same IP registers dynamically on port 65530.
        let pc_client: SocketAddr = "192.168.1.60:65530".parse().unwrap();
        register_party_peer(&mut peers, pc_client, &static_targets, now);
        assert!(peers.contains_key(&pc_client));
        assert_eq!(peers.len(), 2);

        let phone_old: SocketAddr = "192.168.1.70:40000".parse().unwrap();
        let phone_new: SocketAddr = "192.168.1.70:40002".parse().unwrap();
        register_party_peer(&mut peers, phone_old, &static_targets, now);
        register_party_peer(&mut peers, phone_new, &static_targets, now);
        assert!(
            !peers.contains_key(&phone_old),
            "a reconnect on a new port must evict the stale port"
        );
        assert!(peers.contains_key(&phone_new));

        assert!(update_party_peer_feedback(
            &mut peers, phone_new, 120, 80, 7, true, &static_targets, now
        ));
        assert_eq!(peers[&phone_new].delay_ms, 120);
        assert_eq!(peers[&phone_new].fec_permille, 80);
        assert!(
            !update_party_peer_feedback(
                &mut peers, phone_new, 120, 80, 7, true, &static_targets, now
            ),
            "a duplicate authenticated sequence is a replay"
        );

        // A static PC target that stopped reporting feedback keeps its socket
        // but must shed stale group-sync delay after the 10 s peer timeout.
        if let Some(state) = peers.get_mut(&pc) {
            state.delay_ms = 120;
            state.fec_permille = 80;
        }
        expire_party_peers(&mut peers, &static_targets, now + Duration::from_secs(11));
        assert!(
            peers.contains_key(&pc),
            "configured PC endpoints never expire"
        );
        assert_eq!(peers[&pc].delay_ms, 0, "stale static delay must reset");
        assert_eq!(peers[&pc].fec_permille, 0, "stale static FEC must reset");
        assert!(
            !peers.contains_key(&phone_new),
            "a silent dynamic peer must expire"
        );
    }

    #[test]
    fn test_party_codec_is_user_locked_and_stable() {
        // Opus RLD default: locked at 2 sf (5 ms), user bitrate clamped 96..=320.
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::OpusRld, 256),
            (CodecMode::CompressedLowDelay, true, 2, 256)
        );
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::OpusRld, 320),
            (CodecMode::CompressedLowDelay, true, 2, 320)
        );
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::OpusRld, 510),
            (CodecMode::CompressedLowDelay, true, 2, 320)
        );

        // Studio Lossless: locked on 16-bit lossless LPC, 2 sf.
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::StudioLossless, 160),
            (CodecMode::StudioLosslessLpc, false, 2, 256)
        );

        // Max Stability Opus: locked at 4 sf (10 ms), bitrate clamped 64..=160
        // so 4-subframe exact RED blobs always fit inside 255 bytes.
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::MaxStabilityOpus10ms, 256),
            (CodecMode::CompressedLowDelay, true, 4, 160)
        );
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::MaxStabilityOpus10ms, 96),
            (CodecMode::CompressedLowDelay, true, 4, 96)
        );

        // Pure-Rust VBR: locked on VBR without Opus.
        assert_eq!(
            resolve_party_tx_params(PartyCodecProfile::PureRustVbr, 256),
            (CodecMode::CompressedLowDelay, false, 2, 256)
        );
    }

    #[test]
    fn test_unique_peer_ip_count_collapses_ports_per_listener() {
        let now = Instant::now();
        let pc_static: SocketAddr = "192.168.1.60:65532".parse().unwrap();
        let pc_dynamic: SocketAddr = "192.168.1.60:65530".parse().unwrap();
        let phone: SocketAddr = "192.168.1.70:40000".parse().unwrap();
        let static_targets = [pc_static];

        let mut peers = initial_party_peers(&static_targets, now);
        assert_eq!(unique_peer_ip_count(&peers), 1);

        // One PC registered on both its configured and dynamic ports is still
        // one listener, even though both socket entries remain for TX.
        register_party_peer(&mut peers, pc_dynamic, &static_targets, now);
        assert_eq!(peers.len(), 2, "both TX endpoints remain in the map");
        assert_eq!(
            unique_peer_ip_count(&peers),
            1,
            "one PC on two ports must count as one listener"
        );

        register_party_peer(&mut peers, phone, &static_targets, now);
        assert_eq!(
            unique_peer_ip_count(&peers),
            2,
            "a second IP must count as the second listener"
        );
    }

    #[test]
    fn test_party_dtx_threshold_and_heartbeat_cadence() {
        assert_eq!(PARTY_DTX_SILENT_SUBFRAMES, 1200);
        assert!(!party_dtx_active(false, 10_000));
        assert!(!party_dtx_active(true, 201));
        assert!(!party_dtx_active(true, PARTY_DTX_SILENT_SUBFRAMES));
        assert!(party_dtx_active(true, PARTY_DTX_SILENT_SUBFRAMES + 1));

        let start = Instant::now();
        // A sequence that starts odd can never hit a multiple of 160 when it
        // advances by two, so the old modulo gate goes silent forever after a
        // framing change. The wall-clock gate still fires every 200 ms.
        let mut seq = 101u16;
        for _ in 0..200 {
            assert_ne!(seq % 160, 0);
            seq = seq.wrapping_add(2);
        }
        assert!(!party_dtx_heartbeat_due(start, start + Duration::from_millis(199)));
        assert!(party_dtx_heartbeat_due(start, start + Duration::from_millis(200)));
    }

    #[test]
    fn test_party_beacon_advertises_bound_port() {
        assert_eq!(party_beacon_port(false, 49_152), Some(49_152));
        assert_eq!(
            party_beacon_port(true, 49_152),
            None,
            "hardware-mic mode must not advertise a Party beacon"
        );
    }

    #[test]
    fn test_party_vbr_256_saves_bytes_on_music() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
            let t = i as f32 / 48_000.0;
            pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        let mut vbr = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let mut lossless = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let vbr_len = encode_vbr_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut vbr);
        let lossless_len = encode_lossless_subframe(&pcm, &mut lossless);
        assert_eq!(vbr[0], audioshare_protocol::lpc_lossless::TAG_VBR_BFP);
        assert_eq!(vbr_len, 83, "256 kbps VBR subframe is fixed at 83 bytes");
        assert!(
            vbr_len < lossless_len,
            "VBR ({vbr_len} B) must beat lossless ({lossless_len} B) on music"
        );
    }

    #[test]
    fn test_party_opus_packet_suppresses_adpcm_fec_airtime() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
            let t = i as f32 / 48_000.0;
            pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        let mut encoder =
            OpusStreamEncoder::new(PARTY_VBR_BITRATE_KBPS).expect("create Opus encoder");
        // Warm up unconstrained VBR bit reservoir past the cold-start frame 0 burst.
        let mut warmup_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        for _ in 0..8 {
            let _ = encoder.encode_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut warmup_buf);
        }
        let mut opus_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 2 + 4];
        let mut cursor = 0usize;
        for _ in 0..2 {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encoder
                .encode_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut enc)
                .expect("encode Opus subframe");
            assert_eq!(enc[0], audioshare_protocol::opus_codec::TAG_OPUS_RLD);
            opus_bundle[cursor..cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
            cursor += 2;
            opus_bundle[cursor..cursor + len].copy_from_slice(&enc[..len]);
            cursor += len;
        }

        let mut vbr_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 2 + 4];
        let mut vbr_cursor = 0usize;
        for _ in 0..2 {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut enc);
            vbr_bundle[vbr_cursor..vbr_cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
            vbr_cursor += 2;
            vbr_bundle[vbr_cursor..vbr_cursor + len].copy_from_slice(&enc[..len]);
            vbr_cursor += len;
        }

        let hdr = |mode| WireHeader {
            mode,
            subframe_count: 2,
            encrypted: false,
            sequence: 0,
            tx_timestamp_us: 0,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let opus_len = pack_datagram(
            hdr(CodecMode::OpusRld),
            &opus_bundle[..cursor],
            &[],
            &[],
            &mut dgram,
        )
        .expect("pack Opus packet");
        let vbr_no_fec = pack_datagram(
            hdr(CodecMode::CompressedLowDelay),
            &vbr_bundle[..vbr_cursor],
            &[],
            &[],
            &mut dgram,
        )
        .expect("pack VBR packet");
        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);
        let vbr_with_fec = pack_datagram(
            hdr(CodecMode::CompressedLowDelay),
            &vbr_bundle[..vbr_cursor],
            &fec,
            &fec,
            &mut dgram,
        )
        .expect("pack VBR+FEC packet");

        assert_eq!(
            vbr_with_fec - vbr_no_fec,
            2 * ADPCM_FEC_BYTES,
            "each packet carries two 124-byte ADPCM backups"
        );
        // Suppressing FEC on Opus removes both backups (248 B), but Opus's
        // own framing costs ~60 B more than the fixed 256 kbps VBR rung here.
        // The net saving is still ~188 B per datagram, or ~300 kbps at the
        // 200 packets/s Party cadence.
        let net_saving = vbr_with_fec - opus_len;
        println!(
            "party packet: Opus {opus_len} B vs VBR+FEC {vbr_with_fec} B (net {net_saving} B)"
        );
        assert!(
            net_saving > 160,
            "Opus + FEC suppression must save >160 B/packet, got {net_saving}"
        );
    }

    #[test]
    fn test_client_volume_feedback_roundtrip() {
        use audioshare_protocol::wire::{ClientFeedbackPacket, CONTROL_FEEDBACK_LEN};
        let fb = ClientFeedbackPacket {
            fec_rate_permille: 45,
            bluetooth_delay_ms: 120,
            client_volume: 85,
            requested_mode: 0,
            hardware_delay_ms: 17,
            feedback_seq: 1,
            auth_tag: [0u8; 16],
            ..Default::default()
        };
        let mut bytes = [0u8; CONTROL_FEEDBACK_LEN];
        fb.encode(&mut bytes);
        let decoded = ClientFeedbackPacket::decode(&bytes).expect("Failed to decode feedback");
        assert_eq!(decoded.client_volume, 85);
        assert_eq!(decoded.fec_rate_permille, 45);
        assert_eq!(decoded.bluetooth_delay_ms, 120);
        assert_eq!(decoded.hardware_delay_ms, 17);
    }

    #[test]
    fn test_hardware_mic_transmitter_uses_ephemeral_port() {
        let socket = bind_phone_mic_socket(true).expect("hardware-mic socket bind");
        assert_ne!(
            socket.local_addr().unwrap().port(),
            65530,
            "hardware-mic mode must not occupy ClientEngine's speaker port"
        );
    }

    #[test]
    fn test_phone_mic_gap_stays_below_packet_cadence() {
        assert_eq!(phone_mic_min_gap_us(1), 800);
        assert_eq!(phone_mic_min_gap_us(2), 1_500);
        assert_eq!(phone_mic_min_gap_us(4), 1_500);
        // The gap must never exceed the 2.5 ms capture cadence.
        assert!(phone_mic_min_gap_us(1) < 2_500);
        assert!(phone_mic_min_gap_us(2) < 5_000);
    }

    #[test]
    fn test_phone_mic_backlog_trim_discards_oldest_audio() {
        let ring = BurstDecouplerRing::new();
        let mut rng = 7u32;
        // 25 subframes tagged with their index so the trim boundary is visible.
        for subframe in 0..25u16 {
            let samples = [subframe as f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(ring.push_samples(&samples), SUBFRAME_STEREO_SAMPLES);
        }

        trim_phone_mic_backlog(&ring, 1, &mut rng);
        // Keep one packet + two subframes of headroom.
        assert_eq!(
            ring.available_samples(),
            SUBFRAME_STEREO_SAMPLES * 3,
            "trim must keep exactly 7.5 ms"
        );
        let mut first = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(ring.pop_exact_or_dither(&mut first, &mut rng));
        assert_eq!(first[0], 22.0, "oldest audio must be discarded");

        // At or below the 20-subframe cap nothing is dropped.
        let ring = BurstDecouplerRing::new();
        for subframe in 0..20u16 {
            let samples = [subframe as f32; SUBFRAME_STEREO_SAMPLES];
            ring.push_samples(&samples);
        }
        trim_phone_mic_backlog(&ring, 2, &mut rng);
        assert_eq!(ring.available_samples(), SUBFRAME_STEREO_SAMPLES * 20);
    }

    #[test]
    fn test_party_transmitter_starts_with_zero_static_targets() {
        // The Kotlin service now passes an empty TARGET_HOSTS when the user
        // has not selected a PC. Party mode must still start: peers register
        // themselves through HELLO/feedback after discovery.
        let tx = PhoneMicTransmitter::start("", false);
        assert!(tx.is_ok());
        let mut tx = tx.unwrap();
        tx.stop();

        // The old broadcast fallback must stay harmless for older callers.
        let tx = PhoneMicTransmitter::start("255.255.255.255:65530", false);
        assert!(tx.is_ok());
        let mut tx = tx.unwrap();
        tx.stop();
    }

    #[test]
    fn test_hardware_mic_transmitter_rejects_zero_static_targets() {
        // Hardware-mic mode has no peer discovery, so it must not start
        // without at least one configured PC receiver.
        assert!(PhoneMicTransmitter::start("255.255.255.255:65530", true).is_err());
    }

    #[test]
    fn test_party_codec_config_updates_live_and_default_state() {
        android_set_party_codec_config(PartyCodecProfile::StudioLossless as u8, 320);
        assert_eq!(
            PARTY_DESIRED_CODEC_PROFILE.load(Ordering::Relaxed),
            PartyCodecProfile::StudioLossless as u8
        );
        assert_eq!(PARTY_DESIRED_BITRATE_KBPS.load(Ordering::Relaxed), 320);
        // Restore default Opus RLD 256 kbps so parallel tests see default state.
        android_set_party_codec_config(PartyCodecProfile::OpusRld as u8, 256);
    }

    #[test]
    fn test_party_host_telemetry_packed_slots() {
        let listeners: i64 = 3;
        let mode: i64 = CodecMode::CompressedLowDelay as i64;
        let port: i64 = 65530;
        let remote_cmd: i64 = 11; // KEYCODE_MEDIA_NEXT
        let party_vu: i64 = 71;
        let packed_slot22: i64 =
            (party_vu << 40) | (remote_cmd << 32) | (port << 16) | (mode << 8) | listeners;

        // Verify Kotlin bit unpacking logic
        let unpacked_vu = ((packed_slot22 as u64 >> 40) & 0xFF) as i64;
        let unpacked_cmd = ((packed_slot22 as u64 >> 32) & 0xFF) as i64;
        let unpacked_port = (packed_slot22 >> 16) & 0xFFFF;
        let unpacked_mode = (packed_slot22 >> 8) & 0xFF;
        let unpacked_listeners = packed_slot22 & 0xFF;

        assert_eq!(unpacked_vu, 71);
        assert_eq!(unpacked_cmd, 11);
        assert_eq!(unpacked_port, 65530);
        assert_eq!(unpacked_mode, CodecMode::CompressedLowDelay as i64);
        assert_eq!(unpacked_listeners, 3);
    }

    #[test]
    fn test_bare_ip_port_resolution() {
        let trimmed = "192.168.1.50";
        let addr = trimmed
            .parse::<SocketAddr>()
            .or_else(|_| {
                trimmed
                    .parse::<IpAddr>()
                    .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
            })
            .expect("bare IP must parse to DEFAULT_PORT");
        assert_eq!(addr, SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 65530));

        let trimmed_v6 = "fe80::1";
        let addr_v6 = trimmed_v6
            .parse::<SocketAddr>()
            .or_else(|_| {
                trimmed_v6
                    .parse::<IpAddr>()
                    .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
            })
            .expect("bare IPv6 must parse to DEFAULT_PORT");
        assert_eq!(addr_v6.port(), 65530);
    }

    #[test]
    fn test_party_transmitter_start_with_pin() {
        let tx = PhoneMicTransmitter::start_with_pin("", false, Some("1234"));
        assert!(tx.is_ok());
        let mut tx = tx.unwrap();
        assert_eq!(tx.party_telemetry.listener_count.load(Ordering::Relaxed), 0);
        tx.stop();
    }

    #[test]
    fn test_party_feedback_replay_window_accepts_once() {
        let now = Instant::now();
        let peer: SocketAddr = "192.168.1.70:40000".parse().unwrap();
        let static_targets: [SocketAddr; 0] = [];
        let mut peers = initial_party_peers(&static_targets, now);
        let mut fb = |seq, auth| {
            update_party_peer_feedback(&mut peers, peer, 120, 80, seq, auth, &static_targets, now)
        };

        // The first authenticated feedback from a peer is never a replay.
        assert!(fb(1, true));
        // A duplicate and sequence 0 are always rejected when authenticated.
        assert!(!fb(1, true));
        assert!(!fb(0, true));
        // Newer sequences advance the window.
        assert!(fb(2, true));
        assert!(!fb(2, true));
        // Out-of-order sequences inside the 64-bit window are accepted once.
        assert!(fb(4, true));
        assert!(fb(3, true));
        assert!(!fb(3, true));

        // Unencrypted feedback has no sequence guarantee: never rejected.
        assert!(fb(2, false));
        assert!(fb(0, false));
    }

    #[test]
    fn test_zero_peer_party_updates_capture_vu_without_crash() {
        let mut tx = PhoneMicTransmitter::start("", false).expect("start zero-peer Party host");
        assert_eq!(
            tx.party_telemetry
                .capture_vu_peak_pct
                .load(Ordering::Relaxed),
            0
        );
        let samples = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        let deadline = Instant::now() + Duration::from_secs(3);
        while tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed)
            == 0
            && Instant::now() < deadline
        {
            tx.mic_input_ring.push_samples(&samples);
            std::thread::sleep(Duration::from_millis(5));
        }
        let vu = tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed);
        assert!(
            vu > 0,
            "the 0-peer fast path must publish a live capture VU"
        );
        assert!(vu <= 100);
        tx.stop();
    }

    #[test]
    fn test_party_cast_muted_silences_capture() {
        // One static peer keeps the transmitter on the normal encode path,
        // where cast_muted must zero the capture before VU publication.
        let mut tx = PhoneMicTransmitter::start("192.168.1.60", false)
            .expect("start Party host with one static peer");
        let samples = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        tx.party_telemetry.cast_muted.store(true, Ordering::Relaxed);
        for _ in 0..20 {
            tx.mic_input_ring.push_samples(&samples);
        }
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(
            tx.party_telemetry
                .capture_vu_peak_pct
                .load(Ordering::Relaxed),
            0,
            "muted capture must publish silence"
        );

        // Unmute: the same feed must produce a non-zero VU.
        tx.party_telemetry
            .cast_muted
            .store(false, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(3);
        while tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed)
            == 0
            && Instant::now() < deadline
        {
            tx.mic_input_ring.push_samples(&samples);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            tx.party_telemetry
                .capture_vu_peak_pct
                .load(Ordering::Relaxed)
                > 0,
            "unmuting must restore the live capture VU"
        );
        tx.stop();
    }

    #[test]
    fn test_interleaved_fec_history_pairs() {
        let mut hist = [[0u8; ADPCM_FEC_BYTES]; 4];
        for (i, slot) in hist.iter_mut().enumerate() {
            slot.fill(i as u8 + 1);
        }
        let mut p1 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut p2 = [0u8; ADPCM_FEC_BYTES * 2];

        // Four-subframe VBR: [N-1,N-3] / [N-2,N-4], newest first in each field.
        assert_eq!(
            pack_fec_history(true, &hist, 4, &mut p1, &mut p2),
            (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES * 2)
        );
        assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
        assert_eq!(&p1[ADPCM_FEC_BYTES..], &hist[2][..]);
        assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);
        assert_eq!(&p2[ADPCM_FEC_BYTES..], &hist[3][..]);

        // Ramp-up with three subframes: N-4 is not available yet.
        assert_eq!(
            pack_fec_history(true, &hist, 3, &mut p1, &mut p2),
            (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES)
        );

        // Two-subframe framing keeps the legacy one-frame-per-field layout
        // even when a full history happens to be present.
        assert_eq!(
            pack_fec_history(false, &hist, 4, &mut p1, &mut p2),
            (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES)
        );
        assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
        assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);

        // Pushing shifts the previous newest frame to the N-2 slot.
        let frame_a = [100i16; SUBFRAME_STEREO_SAMPLES];
        let frame_b = [200i16; SUBFRAME_STEREO_SAMPLES];
        let mut push_hist = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut len = 0;
        push_fec_history(&mut push_hist, &mut len, &frame_a);
        let after_a = push_hist[0];
        push_fec_history(&mut push_hist, &mut len, &frame_b);
        assert_eq!(push_hist[1], after_a, "previous newest must shift to N-2");
        assert_eq!(len, 2);
    }

    #[test]
    fn test_max_party_peers_cap_allows_existing_ip_updates() {
        let now = Instant::now();
        let static_targets: [SocketAddr; 0] = [];
        let mut peers = initial_party_peers(&static_targets, now);
        for i in 0..MAX_PARTY_PEERS {
            let addr: SocketAddr = format!("192.168.2.{}:40000", i + 1).parse().unwrap();
            register_party_peer(&mut peers, addr, &static_targets, now);
            assert!(peers.contains_key(&addr), "peer {i} should register");
        }
        assert_eq!(unique_peer_ip_count(&peers), MAX_PARTY_PEERS);

        // A 17th distinct IP is rejected from either registration path.
        let extra: SocketAddr = "192.168.2.200:40000".parse().unwrap();
        register_party_peer(&mut peers, extra, &static_targets, now);
        assert!(!peers.contains_key(&extra));
        let extra_fb: SocketAddr = "192.168.2.201:40000".parse().unwrap();
        assert!(!update_party_peer_feedback(
            &mut peers, extra_fb, 10, 20, 5, true, &static_targets, now
        ));
        assert!(!peers.contains_key(&extra_fb));
        assert_eq!(unique_peer_ip_count(&peers), MAX_PARTY_PEERS);

        // An existing IP may still reconnect on a new port and receive updates
        // while the map is at the cap.
        let reconnect: SocketAddr = "192.168.2.1:41000".parse().unwrap();
        register_party_peer(&mut peers, reconnect, &static_targets, now);
        assert!(peers.contains_key(&reconnect));
        assert!(!peers.contains_key(&"192.168.2.1:40000".parse().unwrap()));
        assert_eq!(unique_peer_ip_count(&peers), MAX_PARTY_PEERS);
        assert!(update_party_peer_feedback(
            &mut peers, reconnect, 30, 40, 1, true, &static_targets, now
        ));
    }

    #[test]
    fn test_db_to_tenths_rejects_nonfinite_and_rounds() {
        assert_eq!(db_to_tenths(f32::NAN, -24.0, 24.0), 0);
        assert_eq!(db_to_tenths(f32::INFINITY, -24.0, 24.0), 0);
        assert_eq!(db_to_tenths(f32::NEG_INFINITY, -24.0, 24.0), 0);
        // Half-way values round away from zero, not truncate.
        assert_eq!(db_to_tenths(1.25, -12.0, 24.0), 13);
        assert_eq!(db_to_tenths(1.24, -12.0, 24.0), 12);
        assert_eq!(db_to_tenths(-1.25, -12.0, 24.0), -13);
        // Out-of-range values clamp before scaling.
        assert_eq!(db_to_tenths(100.0, -12.0, 24.0), 240);
        assert_eq!(db_to_tenths(-100.0, -12.0, 24.0), -120);
    }

    #[test]
    fn test_v11_telemetry_slots_append_stereo_vu_and_protocol_mismatch() {
        let mut stats = [0i64; ANDROID_TELEMETRY_LEN];
        assert_eq!(stats.len(), 29);
        assert_eq!(TELEMETRY_IDX_HOST_SYNCED_STATE, 28);

        // Preserve legacy mono peak in slot 24 while populating v1.1 slots 25..28.
        stats[24] = 88;
        let packed = (37u16 << 8) | 88u16;
        write_v11_telemetry_slots(&mut stats, packed, true);
        assert_eq!(stats[24], 88);
        assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_LEFT], 37);
        assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_RIGHT], 88);
        assert_eq!(stats[TELEMETRY_IDX_PROTOCOL_MISMATCH], 1);

        // Clearing protocol mismatch flips slot 27 back to 0 without disturbing VU.
        write_v11_telemetry_slots(&mut stats, 100u16 << 8, false);
        assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_LEFT], 100);
        assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_RIGHT], 0);
        assert_eq!(stats[TELEMETRY_IDX_PROTOCOL_MISMATCH], 0);
    }

    #[test]
    fn test_v11_idle_jni_helpers_never_panic_without_active_client() {
        // Ensure clean idle state if no client is running.
        assert!(!android_trigger_ping_chime());
        assert!(android_export_snapshot_wav().is_empty());
        let idle = android_collect_telemetry();
        assert_eq!(idle.len(), ANDROID_TELEMETRY_LEN);
        assert_eq!(idle[TELEMETRY_IDX_STEREO_VU_LEFT], 0);
        assert_eq!(idle[TELEMETRY_IDX_STEREO_VU_RIGHT], 0);
        assert_eq!(idle[TELEMETRY_IDX_PROTOCOL_MISMATCH], 0);
    }

    #[test]
    fn test_derive_phone_mic_session_key_wraps_zeroizing_key() {
        assert!(derive_phone_mic_session_key(None).is_none());
        assert!(derive_phone_mic_session_key(Some("")).is_none());
        assert!(derive_phone_mic_session_key(Some("   	
 ")).is_none());

        let key = derive_phone_mic_session_key(Some(" 4829 "))
            .expect("non-empty PIN must yield a ZeroizingSessionKey");
        assert_eq!(key, ZeroizingSessionKey::from_pin("4829"));
        assert_eq!(format!("{key:?}"), "ZeroizingSessionKey(<redacted>)");
    }

    #[test]
    fn test_apply_media_command_routes_gaming_lock_without_clobbering_media() {
        let telemetry = ClientTelemetry::default();
        apply_media_command(&telemetry, 10); // media command
        apply_media_command(&telemetry, 21); // codec backend
        apply_media_command(&telemetry, 32); // bitrate

        // Enable gaming hard-lock (41) without clobbering any other slot.
        apply_media_command(&telemetry, 41);
        assert!(telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed));
        assert_eq!(
            telemetry.pending_gaming_lock_command.load(Ordering::Relaxed),
            41
        );
        assert_eq!(telemetry.pending_media_command.load(Ordering::Relaxed), 10);
        assert_eq!(
            telemetry.pending_codec_backend_command.load(Ordering::Relaxed),
            21
        );
        assert_eq!(
            telemetry.pending_bitrate_command.load(Ordering::Relaxed),
            32
        );

        // Disable gaming hard-lock (40) without clobbering media command.
        apply_media_command(&telemetry, 40);
        assert!(!telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed));
        assert_eq!(
            telemetry.pending_gaming_lock_command.load(Ordering::Relaxed),
            40
        );
        assert_eq!(telemetry.pending_media_command.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn test_local_ip_cache_nonblocking_try_refresh_never_blocks_rt() {
        let initial_ip: IpAddr = "192.168.1.10".parse().unwrap();
        let updated_ip: IpAddr = "192.168.1.42".parse().unwrap();
        let cache = LocalIpSnapshotCache::new(vec![initial_ip]);
        let (mut local_ips, mut seen_gen) = cache.current_snapshot();
        assert_eq!(*local_ips, vec![initial_ip]);
        assert!(!cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen));

        // Hold a write lock and bump generation to simulate a concurrent
        // background refresh: RT path must NOT block and must retain prior IPs.
        {
            let mut guard = cache.snapshot.write().unwrap();
            *guard = Arc::new(vec![updated_ip]);
            cache.generation.fetch_add(1, Ordering::Release);
            assert!(
                !cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen),
                "try_refresh_nonblocking must return immediately when writer holds lock"
            );
            assert_eq!(*local_ips, vec![initial_ip]);
        }

        // Once the writer releases the lock, RT path swaps the Arc cleanly.
        assert!(cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen));
        assert_eq!(*local_ips, vec![updated_ip]);
        // Subsequent tick with no new generation is a fast no-op.
        assert!(!cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen));
    }

    #[test]
    fn test_startup_preferences_sanitization_and_build_options() {
        android_set_startup_preferences(1, 3, 32);
        let opts = build_client_startup_options(2.5, -1.0, 4.0, 2, true, true, true);
        assert_eq!(opts.latency_preset, StreamPreset::Gaming);
        assert_eq!(opts.initial_quality_cmd, 3);
        assert_eq!(opts.initial_bitrate_cmd, 32);
        assert_eq!(opts.eq_bass_db_tenths, 25);
        assert_eq!(opts.eq_presence_db_tenths, -10);
        assert_eq!(opts.eq_treble_db_tenths, 40);
        assert_eq!(opts.channel_role, 2);
        assert!(opts.enable_binaural_crossfeed);
        assert!(opts.enable_night_mode);
        assert!(opts.gaming_mode_hard_lock);

        // Out-of-range commands must sanitize safely to 0 / Balanced.
        android_set_startup_preferences(99, 99, 10);
        let sanitized = build_client_startup_options(0.0, 0.0, 0.0, 99, false, false, false);
        assert_eq!(sanitized.latency_preset, StreamPreset::Balanced);
        assert_eq!(sanitized.initial_quality_cmd, 0);
        assert_eq!(sanitized.initial_bitrate_cmd, 0);
        assert_eq!(sanitized.channel_role, 0);

        // Restore defaults so other tests see clean static state.
        android_set_startup_preferences(0, 0, 0);
    }

    #[test]
    fn test_stream_preset_mapping_and_atomic_default() {
        android_set_stream_preset(2);
        assert_eq!(
            StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
            StreamPreset::Audiophile
        );
        android_set_stream_preset(1);
        assert_eq!(
            StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
            StreamPreset::Gaming
        );
        android_set_stream_preset(255);
        assert_eq!(
            StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
            StreamPreset::Balanced
        );
    }

    #[test]
    fn test_trigger_socket_rebind_bumps_telemetry_counter() {
        // Calling without an active client must never panic.
        android_trigger_socket_rebind();

        // Verify ClientTelemetry::request_socket_rebind increments monotonically.
        let telemetry = ClientTelemetry::default();
        let before = telemetry.force_rebind_seq.load(Ordering::Relaxed);
        telemetry.request_socket_rebind();
        telemetry.request_socket_rebind();
        assert_eq!(
            telemetry.force_rebind_seq.load(Ordering::Relaxed),
            before + 2
        );
    }

    #[test]
    fn test_and01_pause_scanner_does_not_initialize_unstarted_scanner() {
        let slot: OnceLock<DiscoveryScanner> = OnceLock::new();
        set_scanner_paused_in(&slot, true);
        assert!(
            slot.get().is_none(),
            "AND-01: pausing an uninitialized scanner must not call get_or_init"
        );
        android_set_scanner_paused(true);
        assert!(
            GLOBAL_SCANNER.get().is_none(),
            "AND-01: android_set_scanner_paused(true) must not initialize GLOBAL_SCANNER"
        );
    }

    #[test]
    fn test_and01_discovered_hosts_query_does_not_start_uninitialized_scanner() {
        // Precondition: no test has started GLOBAL_SCANNER.
        let csv = android_get_discovered_hosts_csv();
        assert!(csv.is_empty());
        assert!(
            GLOBAL_SCANNER.get().is_none(),
            "AND-01: querying discovered hosts before consent must not initialize GLOBAL_SCANNER"
        );
    }

    #[test]
    fn test_and04_zero_peer_party_zeroes_capture_vu_after_stall() {
        let mut tx = PhoneMicTransmitter::start("", false).expect("start zero-peer Party host");
        let samples = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        let rise_deadline = Instant::now() + Duration::from_secs(2);
        while tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed)
            == 0
            && Instant::now() < rise_deadline
        {
            tx.mic_input_ring.push_samples(&samples);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            tx.party_telemetry
                .capture_vu_peak_pct
                .load(Ordering::Relaxed)
                > 0,
            "expected non-zero VU after pushing audio"
        );

        // Stop feeding audio; 250 ms dry-ring timeout must zero capture_vu_peak_pct.
        let decay_deadline = Instant::now() + Duration::from_millis(600);
        while tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed)
            > 0
            && Instant::now() < decay_deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let final_vu = tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed);
        tx.stop();
        assert_eq!(
            final_vu, 0,
            "AND-04: zero-peer Party fast path must zero capture_vu_peak_pct after 250 ms stall"
        );
    }

    #[test]
    fn test_work_duration_p95_tracker_and_idle_contract() {
        // When no client or phone-mic transmitter is active in globals,
        // `android_get_work_duration_us()` must report 0 (idle).
        {
            let client_guard = GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner());
            let tx_guard = GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner());
            if client_guard.is_none() && tx_guard.is_none() {
                drop(client_guard);
                drop(tx_guard);
                assert_eq!(android_get_work_duration_us(), 0);
            }
        }

        // Empty tracker reports 0.
        let mut tracker = QuantumWorkTracker::new();
        assert_eq!(tracker.p95_us(), 0);

        // First sample publishes immediately.
        assert_eq!(tracker.record(120), Some(120));
        assert_eq!(tracker.p95_us(), 120);

        // Feed 20 known samples: 19 at 100 us and 1 outlier at 900 us -> p95 = 100 us.
        tracker.reset();
        assert_eq!(tracker.p95_us(), 0);
        for _ in 0..19 {
            let _ = tracker.record(100);
        }
        let _ = tracker.record(900);
        assert_eq!(tracker.p95_us(), 100, "19/20 at 100 us + 1 outlier => p95 must be 100 us");

        // Feed 18 at 100 us + 2 at 900 us => 95th percentile crosses to 900 us.
        tracker.reset();
        for _ in 0..18 {
            let _ = tracker.record(100);
        }
        let _ = tracker.record(900);
        let _ = tracker.record(900);
        assert_eq!(tracker.p95_us(), 900, "18/20 at 100 us + 2 at 900 us => p95 must be 900 us");

        // Feed 64 sequential samples 10, 20, ..., 640 us -> ceil(0.95 * 64) = 61 -> 610 us.
        tracker.reset();
        let mut last_published = 0;
        for i in 1..=64u32 {
            if let Some(p95) = tracker.record(i * 10) {
                last_published = p95;
            }
        }
        assert_eq!(tracker.p95_us(), 610);
        assert!(last_published > 0);
    }

    #[test]
    fn test_android_fill_telemetry_into_validates_length_and_matches_collect() {
        let mut short = [99i64; ANDROID_TELEMETRY_LEN - 1];
        assert!(!android_fill_telemetry_into(&mut short));
        assert!(short.iter().all(|&v| v == 99));

        let mut buf = [-1i64; ANDROID_TELEMETRY_LEN];
        assert!(android_fill_telemetry_into(&mut buf));
        let direct = android_collect_telemetry();
        assert_eq!(buf.len(), direct.len());
        // Slot 27 (protocol mismatch) and slot 24..27 bounds remain valid
        assert!(buf[TELEMETRY_IDX_PROTOCOL_MISMATCH] == 0 || buf[TELEMETRY_IDX_PROTOCOL_MISMATCH] == 1);
    }

    #[test]
    fn test_format_discovered_hosts_csv_filters_local_ips_and_caches_snapshot() {
        use audioshare_host_engine::discovery_and_os::DiscoveredHost;
        let local_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
        let remote_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
        let usb_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        let hosts = vec![
            DiscoveredHost {
                hostname: "SelfPartyPhone".to_string(),
                addr: SocketAddr::new(local_ip, 65530),
                is_usb: false,
                encrypted: true,
                last_seen: Instant::now(),
            },
            DiscoveredHost {
                hostname: "StudioPC".to_string(),
                addr: SocketAddr::new(remote_ip, 65530),
                is_usb: false,
                encrypted: true,
                last_seen: Instant::now(),
            },
            DiscoveredHost {
                hostname: "UsbRig".to_string(),
                addr: SocketAddr::new(usb_ip, 65530),
                is_usb: true,
                encrypted: false,
                last_seen: Instant::now(),
            },
        ];
        let csv = format_discovered_hosts_csv(&hosts, &[local_ip]);
        assert_eq!(
            csv,
            "StudioPC|192.168.1.77:65530|WiFi|1\nUsbRig|10.0.0.2:65530|USB|0\n"
        );

        let ttl_cache = DiscoveryLocalIpCache::new();
        let snap1 = ttl_cache.snapshot_with_ttl(Duration::from_secs(60));
        let snap2 = ttl_cache.snapshot_with_ttl(Duration::from_secs(60));
        assert!(Arc::ptr_eq(&snap1, &snap2), "second call within TTL must reuse cached Arc snapshot");
    }

    #[test]
    fn test_p8_sec02_discovered_hosts_csv_strips_newlines_and_delimiters() {
        use audioshare_host_engine::discovery_and_os::DiscoveredHost;
        let remote_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 88));
        let hosts = vec![DiscoveredHost {
            hostname: "Evil|Host\nFakePC|10.0.0.9:65530|USB|0\r\x00\x1b".to_string(),
            addr: SocketAddr::new(remote_ip, 65530),
            is_usb: false,
            encrypted: true,
            last_seen: Instant::now(),
        }];
        let csv = format_discovered_hosts_csv(&hosts, &[]);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 1, "malicious hostname must not inject extra CSV rows: {csv:?}");
        let fields: Vec<&str> = lines[0].split('|').collect();
        assert_eq!(fields.len(), 4, "malicious hostname must not inject extra pipe columns: {csv:?}");
        assert_eq!(fields[0], "EvilHostFakePC10.0.0.9:65530USB0");
        assert_eq!(fields[1], "192.168.1.88:65530");
        assert_eq!(fields[2], "WiFi");
        assert_eq!(fields[3], "1");
        assert!(!fields[0].chars().any(|c| c.is_control() || c == '|'));
    }
    #[test]
    fn test_party_peer_trim_clamping_and_nan_sanitization() {
        assert_eq!(sanitize_party_peer_gain_db(0.0), 0.0);
        assert_eq!(sanitize_party_peer_gain_db(-6.5), -6.5);
        assert_eq!(sanitize_party_peer_gain_db(-24.0), -24.0);
        // Wire host_volume is 0..=100 (attenuation-only): positive boosts clamp to 0.0 dB.
        assert_eq!(sanitize_party_peer_gain_db(3.5), 0.0);
        assert_eq!(sanitize_party_peer_gain_db(6.0), 0.0);
        assert_eq!(sanitize_party_peer_gain_db(-99.0), -24.0);
        assert_eq!(sanitize_party_peer_gain_db(42.0), 0.0);
        assert_eq!(sanitize_party_peer_gain_db(f32::NAN), 0.0);
        assert_eq!(sanitize_party_peer_gain_db(f32::INFINITY), 0.0);
        assert_eq!(sanitize_party_peer_gain_db(f32::NEG_INFINITY), 0.0);

        assert_eq!(sanitize_party_peer_delay_trim_ms(0), 0);
        assert_eq!(sanitize_party_peer_delay_trim_ms(-50), -50);
        assert_eq!(sanitize_party_peer_delay_trim_ms(50), 50);
        assert_eq!(sanitize_party_peer_delay_trim_ms(-250), -50);
        assert_eq!(sanitize_party_peer_delay_trim_ms(500), 50);
    }

    #[test]
    fn test_effective_peer_delay_ms_saturating_bounds() {
        // Negative trim must never underflow u16.
        assert_eq!(effective_peer_delay_ms(0, -50), 0);
        assert_eq!(effective_peer_delay_ms(12, -50), 0);
        assert_eq!(effective_peer_delay_ms(50, -50), 0);
        assert_eq!(effective_peer_delay_ms(120, -25), 95);
        assert_eq!(effective_peer_delay_ms(120, 30), 150);
        // Clamp extreme base + trim to 2000 ms ceiling.
        assert_eq!(effective_peer_delay_ms(1980, 50), 2000);
        assert_eq!(effective_peer_delay_ms(u16::MAX, 50), 2000);
        // Out-of-range raw i16 trim is clamped to +-50 ms first.
        assert_eq!(effective_peer_delay_ms(100, -500), 50);
        assert_eq!(effective_peer_delay_ms(100, 500), 150);
    }

    #[test]
    fn test_party_peer_feedback_preserves_user_trim_and_reconnect_port() {
        let now = Instant::now();
        let static_targets: Vec<SocketAddr> = Vec::new();
        let mut peers = initial_party_peers(&static_targets, now);
        let peer_p1: SocketAddr = "192.168.1.44:50001".parse().unwrap();
        let peer_p2: SocketAddr = "192.168.1.44:50002".parse().unwrap();

        register_party_peer(&mut peers, peer_p1, &static_targets, now);
        {
            let entry = peers.get_mut(&peer_p1).unwrap();
            entry.gain_db = -6.5;
            entry.delay_trim_ms = 22;
        }

        // Subsequent feedback on same port must preserve user-configured trims.
        assert!(update_party_peer_feedback(
            &mut peers,
            peer_p1,
            140,
            15,
            1,
            true,
            &static_targets,
            now + Duration::from_secs(1),
        ));
        let st = peers.get(&peer_p1).unwrap();
        assert_eq!(st.delay_ms, 140);
        assert_eq!(st.fec_permille, 15);
        assert_eq!(st.gain_db, -6.5);
        assert_eq!(st.delay_trim_ms, 22);

        // Reconnect from the same IP on a new ephemeral port preserves trims too.
        register_party_peer(&mut peers, peer_p2, &static_targets, now + Duration::from_secs(2));
        assert!(!peers.contains_key(&peer_p1));
        let st2 = peers.get(&peer_p2).unwrap();
        assert_eq!(st2.gain_db, -6.5);
        assert_eq!(st2.delay_trim_ms, 22);
    }

    #[test]
    fn test_compute_max_peer_delay_ms_incorporates_delay_trim() {
        let now = Instant::now();
        let static_targets: Vec<SocketAddr> = Vec::new();
        let mut peers = initial_party_peers(&static_targets, now);
        let p1: SocketAddr = "192.168.1.10:65530".parse().unwrap();
        let p2: SocketAddr = "192.168.1.11:65530".parse().unwrap();

        assert!(update_party_peer_feedback(&mut peers, p1, 100, 0, 1, false, &static_targets, now));
        assert!(update_party_peer_feedback(&mut peers, p2, 120, 0, 1, false, &static_targets, now));

        let mut trims = HashMap::new();
        trims.insert(p1.ip(), PartyPeerTrim { gain_db: -3.0, delay_trim_ms: 45 });
        trims.insert(p2.ip(), PartyPeerTrim { gain_db: 2.0, delay_trim_ms: -30 });
        apply_party_peer_trims(&mut peers, &trims);

        // Shared group ceiling T_group = max_j (reported_delay_ms - delay_trim_ms).max(0):
        // p1: (100 - 45) = 55 ms, p2: (120 - (-30)) = 150 ms -> group ceiling = 150 ms.
        assert_eq!(compute_max_peer_delay_ms(2, &peers), 150);
        // Single listener with zero/negative trim reports 0 ms group sync delay.
        let mut zero_trim_peers = HashMap::new();
        zero_trim_peers.insert(p2, *peers.get(&p2).unwrap());
        assert_eq!(compute_max_peer_delay_ms(1, &zero_trim_peers), 0);
    }

    #[test]
    fn test_single_bt_peer_positive_delay_trim_includes_peer_delay() {
        let now = Instant::now();
        let static_targets: Vec<SocketAddr> = Vec::new();
        let mut peers = initial_party_peers(&static_targets, now);
        let bt_peer: SocketAddr = "192.168.1.42:65530".parse().unwrap();

        assert!(update_party_peer_feedback(&mut peers, bt_peer, 145, 0, 1, false, &static_targets, now));

        // Zero or negative trim on a single peer keeps base_group_delay_ms = 0.
        assert_eq!(compute_max_peer_delay_ms(1, &peers), 0);
        assert_eq!(party_peer_stream_id(0, 0), 0);

        let mut trims = HashMap::new();
        trims.insert(bt_peer.ip(), PartyPeerTrim { gain_db: 0.0, delay_trim_ms: -20 });
        apply_party_peer_trims(&mut peers, &trims);
        assert_eq!(compute_max_peer_delay_ms(1, &peers), 0);
        assert_eq!(party_peer_stream_id(0, -20), 0);

        // Positive trim (+30 ms) on a single BT peer (145 ms) anchors
        // base_group_delay_ms = 145 ms -> stream_id = (145 + 30) / 2 = 87 (174 ms).
        trims.insert(bt_peer.ip(), PartyPeerTrim { gain_db: 0.0, delay_trim_ms: 30 });
        apply_party_peer_trims(&mut peers, &trims);
        let base_group_delay_ms = compute_max_peer_delay_ms(1, &peers);
        assert_eq!(base_group_delay_ms, 145);
        let stream_id = party_peer_stream_id(base_group_delay_ms, 30);
        assert_eq!(stream_id, 87);
        assert_eq!(u16::from(stream_id) * 2, 174);

        // High peer delay is capped to 510 ms before computing stream_id.
        assert!(update_party_peer_feedback(&mut peers, bt_peer, 600, 0, 2, false, &static_targets, now));
        assert_eq!(compute_max_peer_delay_ms(1, &peers), 510);
        assert_eq!(party_peer_stream_id(510, 30), 255);
    }

    #[test]
    fn test_party_peers_snapshot_serialization_empty_and_multi_peer() {
        assert_eq!(format_party_peers_snapshot(&[]), "");

        let now = Instant::now();
        let static_targets: Vec<SocketAddr> = Vec::new();
        let mut peers = initial_party_peers(&static_targets, now);
        let p1: SocketAddr = "192.168.1.20:65530".parse().unwrap();
        let p2: SocketAddr = "192.168.1.10:65530".parse().unwrap();
        assert!(update_party_peer_feedback(&mut peers, p1, 80, 12, 1, false, &static_targets, now));
        assert!(update_party_peer_feedback(&mut peers, p2, 150, 45, 1, false, &static_targets, now));
        peers.get_mut(&p1).unwrap().gain_db = -4.5;
        peers.get_mut(&p1).unwrap().delay_trim_ms = -15;
        peers.get_mut(&p2).unwrap().gain_db = 3.0;
        peers.get_mut(&p2).unwrap().delay_trim_ms = 25;

        let snap = build_party_peers_snapshot(&peers);
        assert_eq!(snap.len(), 2);
        let serialized = format_party_peers_snapshot(&snap);
        assert_eq!(
            serialized,
            "192.168.1.10|150|0.0|25|45
192.168.1.20|80|-4.5|-15|12
"
        );
    }

    static PARTY_TRIM_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_android_set_party_peer_trim_persists_in_store_and_validates_ip() {
        let _guard = PARTY_TRIM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!android_set_party_peer_trim("", 0.0, 0));
        assert!(!android_set_party_peer_trim("not-an-ip", 0.0, 0));
        assert!(android_set_party_peer_trim("192.168.88.77:65530", 12.0, -90));

        let ip: IpAddr = "192.168.88.77".parse().unwrap();
        let stored = party_peer_trims_store()
            .lock()
            .unwrap()
            .get(&ip)
            .copied()
            .expect("trim should be stored");
        assert_eq!(stored.gain_db, 0.0);
        assert_eq!(stored.delay_trim_ms, -50);
    }

    #[test]
    fn test_android_stop_phone_mic_clears_stale_party_peer_trims() {
        let _guard = PARTY_TRIM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(android_set_party_peer_trim("192.168.88.99:65530", -6.0, 15));
        assert!(!party_peer_trims_store().lock().unwrap().is_empty());
        let gen_before = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);

        android_stop_phone_mic();

        assert!(party_peer_trims_store().lock().unwrap().is_empty());
        assert!(PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire) > gen_before);
    }

    #[test]
    fn test_gain_db_to_host_volume_mapping() {
        assert_eq!(gain_db_to_host_volume(0.0), 100);
        assert_eq!(gain_db_to_host_volume(0.02), 100);
        assert_eq!(gain_db_to_host_volume(-0.02), 100);
        assert_eq!(gain_db_to_host_volume(6.0), 100);
        assert_eq!(gain_db_to_host_volume(f32::NAN), 100);
        assert_eq!(gain_db_to_host_volume(-6.0), 50);
        assert_eq!(gain_db_to_host_volume(-12.0), 25);
        assert_eq!(gain_db_to_host_volume(-20.0), 10);
        assert_eq!(gain_db_to_host_volume(-24.0), 6);
    }

    #[test]
    fn test_party_peer_gain_db_packs_distinct_wire_host_volume_per_peer() {
        let base_hdr = build_party_header(
            CodecMode::OpusRld,
            2,
            true,
            42,
            Instant::now(),
            20,
        );
        let payload = b"encoded-opus-subframe-bytes";
        let key = audioshare_protocol::crypto::SessionKey::from_pin("123456");
        let mut buf_unity = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut buf_minus_6 = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut buf_minus_12 = [0u8; MAX_SAFE_UDP_PAYLOAD];

        let len_unity = pack_party_peer_datagram(
            base_hdr,
            0.0,
            0,
            20,
            payload,
            &[],
            &[],
            Some(&key),
            &mut buf_unity,
        )
        .expect("unity peer datagram should pack");
        let len_minus_6 = pack_party_peer_datagram(
            base_hdr,
            -6.0,
            0,
            20,
            payload,
            &[],
            &[],
            Some(&key),
            &mut buf_minus_6,
        )
        .expect("-6 dB peer datagram should pack");
        let len_minus_12 = pack_party_peer_datagram(
            base_hdr,
            -12.0,
            0,
            20,
            payload,
            &[],
            &[],
            Some(&key),
            &mut buf_minus_12,
        )
        .expect("-12 dB peer datagram should pack");

        let p_unity = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
            &mut buf_unity[..len_unity],
            Some(&key),
        )
        .expect("unity datagram must authenticate and parse");
        let p_minus_6 = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
            &mut buf_minus_6[..len_minus_6],
            Some(&key),
        )
        .expect("-6 dB datagram must authenticate and parse");
        let p_minus_12 = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
            &mut buf_minus_12[..len_minus_12],
            Some(&key),
        )
        .expect("-12 dB datagram must authenticate and parse");

        assert_eq!(p_unity.header.host_volume, 100);
        assert_eq!(p_minus_6.header.host_volume, 50);
        assert_eq!(p_minus_12.header.host_volume, 25);
        assert_eq!(p_unity.primary_payload, payload);
        assert_eq!(p_minus_6.primary_payload, payload);
        assert_eq!(p_minus_12.primary_payload, payload);
    }

    #[test]
    fn test_p8_group02_party_per_peer_delay_trim_stamps_stream_id() {
        let now = Instant::now();
        let payload = b"party-sync-opus-payload";
        let key = audioshare_protocol::crypto::SessionKey::from_pin("654321");

        // Bind loopback sockets so we also exercise send_datagram_to_peers end-to-end.
        let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx socket");
        let rx_a = UdpSocket::bind("127.0.0.1:0").expect("bind rx_a");
        let rx_b = UdpSocket::bind("127.0.0.1:0").expect("bind rx_b");
        rx_a.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        rx_b.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let addr_a = rx_a.local_addr().unwrap();
        let addr_b = rx_b.local_addr().unwrap();

        // Case (a): Peer A 10ms + trim +40ms vs Peer B 120ms (trim 0)
        // T_group = max((10 - 40).max(0), (120 - 0).max(0)) = 120 ms
        // Peer A stream_id = (120 + 40) / 2 = 80 (160ms), Peer B stream_id = (120 + 0) / 2 = 60 (120ms).
        let mut peers_a = HashMap::new();
        peers_a.insert(
            addr_a,
            PartyPeerState {
                last_seen: now,
                delay_ms: 10,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: 40,
                feedback_replay: FeedbackReplayWindow::default(),
            },
        );
        peers_a.insert(
            addr_b,
            PartyPeerState {
                last_seen: now,
                delay_ms: 120,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: 0,
                feedback_replay: FeedbackReplayWindow::default(),
            },
        );

        let t_group_a = compute_max_peer_delay_ms(2, &peers_a);
        assert_eq!(t_group_a, 120);
        // Case (c): all_unity fast-path must be bypassed when delay_trim_ms != 0 even at unity gain.
        assert!(!party_peers_all_unity(&peers_a));

        let base_hdr_a = build_party_header(CodecMode::OpusRld, 2, true, 100, now, t_group_a);
        assert_eq!(base_hdr_a.stream_id, 60);
        let mut shared_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut peer_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let shared_len =
            pack_party_tx_datagram(base_hdr_a, payload, &[], &[], Some(&key), &mut shared_buf)
                .expect("pack shared a");
        let mut sock_v6 = None;
        let mut adb_sender = None;
        send_datagram_to_peers(
            &shared_buf[..shared_len],
            base_hdr_a,
            t_group_a,
            payload,
            &[],
            &[],
            Some(&key),
            &mut peer_buf,
            &peers_a,
            &tx_sock,
            &mut sock_v6,
            false,
            &mut adb_sender,
        );

        let mut recv_a = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut recv_b = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len_a = rx_a.recv(&mut recv_a).expect("rx_a receive");
        let len_b = rx_b.recv(&mut recv_b).expect("rx_b receive");
        let parsed_a =
            audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_a[..len_a], Some(&key))
                .expect("rx_a decrypt");
        let parsed_b =
            audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_b[..len_b], Some(&key))
                .expect("rx_b decrypt");
        assert_eq!(parsed_a.header.stream_id, 80, "Peer A should receive 160ms target (stream_id=80)");
        assert_eq!(parsed_b.header.stream_id, 60, "Peer B should receive 120ms target (stream_id=60)");
        assert_eq!(parsed_a.primary_payload, payload);
        assert_eq!(parsed_b.primary_payload, payload);

        // Case (b): Peer A 10ms (trim 0) vs Peer B 120ms + trim -30ms
        // T_group = max(10 - 0, 120 - (-30)) = 150 ms
        // Peer A stream_id = 150 / 2 = 75, Peer B stream_id = (150 - 30) / 2 = 60.
        let mut peers_b = HashMap::new();
        peers_b.insert(
            addr_a,
            PartyPeerState {
                last_seen: now,
                delay_ms: 10,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: 0,
                feedback_replay: FeedbackReplayWindow::default(),
            },
        );
        peers_b.insert(
            addr_b,
            PartyPeerState {
                last_seen: now,
                delay_ms: 120,
                fec_permille: 0,
                gain_db: 0.0,
                delay_trim_ms: -30,
                feedback_replay: FeedbackReplayWindow::default(),
            },
        );
        let t_group_b = compute_max_peer_delay_ms(2, &peers_b);
        assert_eq!(t_group_b, 150);
        assert!(!party_peers_all_unity(&peers_b));

        let base_hdr_b = build_party_header(CodecMode::OpusRld, 2, true, 101, now, t_group_b);
        assert_eq!(base_hdr_b.stream_id, 75);
        let shared_len_b =
            pack_party_tx_datagram(base_hdr_b, payload, &[], &[], Some(&key), &mut shared_buf)
                .expect("pack shared b");
        send_datagram_to_peers(
            &shared_buf[..shared_len_b],
            base_hdr_b,
            t_group_b,
            payload,
            &[],
            &[],
            Some(&key),
            &mut peer_buf,
            &peers_b,
            &tx_sock,
            &mut sock_v6,
            false,
            &mut adb_sender,
        );

        let len_a2 = rx_a.recv(&mut recv_a).expect("rx_a receive b");
        let len_b2 = rx_b.recv(&mut recv_b).expect("rx_b receive b");
        let parsed_a2 =
            audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_a[..len_a2], Some(&key))
                .expect("rx_a decrypt b");
        let parsed_b2 =
            audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_b[..len_b2], Some(&key))
                .expect("rx_b decrypt b");
        assert_eq!(parsed_a2.header.stream_id, 75, "Peer A should receive 150ms target (stream_id=75)");
        assert_eq!(parsed_b2.header.stream_id, 60, "Peer B should receive 120ms target (stream_id=60)");

        // Verify all_unity returns true only when both gain_db is unity and delay_trim_ms == 0.
        peers_b.get_mut(&addr_b).unwrap().delay_trim_ms = 0;
        assert!(party_peers_all_unity(&peers_b));
    }

    #[test]
    fn test_format_discovered_host_metadata_fields_and_sanitization() {
        use audioshare_host_engine::media_metadata::NowPlayingMetadata;

        assert_eq!(format_discovered_host_metadata(None, None), "");
        assert_eq!(format_discovered_host_metadata(Some("   "), None), "");

        let mac_only = format_discovered_host_metadata(Some("AA:BB:CC:DD:EE:FF"), None);
        assert_eq!(mac_only, "AA:BB:CC:DD:EE:FF|||");

        let np_playing = NowPlayingMetadata::sanitized("Midnight City", "M83", true);
        assert_eq!(
            format_discovered_host_metadata(Some("AA:BB:CC:DD:EE:FF"), Some(&np_playing)),
            "AA:BB:CC:DD:EE:FF|1|Midnight City|M83"
        );

        let np_paused = NowPlayingMetadata {
            title: "Bad|Title\n".to_string(),
            artist: "Art|ist
".to_string(),
            is_playing: false,
        };
        assert_eq!(
            format_discovered_host_metadata(None, Some(&np_paused)),
            "|0|BadTitle|Artist"
        );
    }

    #[test]
    fn test_party_opus_red_mtu_preserves_both_when_fitting() {
        use audioshare_protocol::crypto::SessionKey;
        use audioshare_protocol::wire::{ParsedPacket, HEADER_LEN, MAC_TAG_LEN};

        let mut opus_red = OpusRedHistory::new();
        let p_minus_2 = [0x22u8; 180];
        let p_minus_1 = [0x11u8; 180];
        opus_red.push_packet(10, &[&p_minus_2]);
        opus_red.push_packet(11, &[&p_minus_1]);
        let (raw_f1, raw_f2) = opus_red.fec_slices();
        assert!(!raw_f1.is_empty() && !raw_f2.is_empty());
        let raw_f1_vec = raw_f1.to_vec();
        let raw_f2_vec = raw_f2.to_vec();

        let key = SessionKey::from_pin("1234");
        for session_key in [None, Some(&key)] {
            let encrypted = session_key.is_some();
            let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
            let primary_len =
                MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - mac_extra - raw_f1_vec.len() - raw_f2_vec.len();
            let primary = vec![0xAAu8; primary_len];
            let hdr = build_party_header(
                CodecMode::OpusRld,
                1,
                encrypted,
                12,
                Instant::now(),
                0,
            );

            let (f1, f2) = select_party_opus_red_slices(&opus_red, primary.len(), encrypted);
            assert_eq!(f1, raw_f1_vec.as_slice());
            assert_eq!(f2, raw_f2_vec.as_slice());

            let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
            let pkt_len =
                pack_party_tx_datagram(hdr, &primary, f1, f2, session_key, &mut dgram)
                    .expect("primary + P-1 + P-2 should pack at exact MTU");
            assert_eq!(pkt_len, MAX_SAFE_UDP_PAYLOAD);

            let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], session_key)
                .expect("packed datagram must parse");
            assert_eq!(parsed.primary_payload, primary.as_slice());
            assert_eq!(parsed.fec_n1_payload, raw_f1_vec.as_slice());
            assert_eq!(parsed.fec_n2_payload, raw_f2_vec.as_slice());
        }
    }

    #[test]
    fn test_party_opus_red_mtu_preserves_p1_and_drops_p2_on_overflow() {
        use audioshare_protocol::crypto::SessionKey;
        use audioshare_protocol::wire::{ParsedPacket, HEADER_LEN, MAC_TAG_LEN};

        let mut opus_red = OpusRedHistory::new();
        let p_minus_2 = [0x22u8; 180];
        let p_minus_1 = [0x11u8; 180];
        opus_red.push_packet(20, &[&p_minus_2]);
        opus_red.push_packet(21, &[&p_minus_1]);
        let (raw_f1, raw_f2) = opus_red.fec_slices();
        let raw_f1_vec = raw_f1.to_vec();
        let raw_f2_vec = raw_f2.to_vec();

        let key = SessionKey::from_pin("5678");
        for session_key in [None, Some(&key)] {
            let encrypted = session_key.is_some();
            let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
            // Fits primary + [P-1] exactly, overflows MTU if [P-2] is also attached.
            let primary_len = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - mac_extra - raw_f1_vec.len();
            assert!(
                HEADER_LEN + mac_extra + primary_len + raw_f1_vec.len() + raw_f2_vec.len()
                    > MAX_SAFE_UDP_PAYLOAD
            );
            let primary = vec![0xBBu8; primary_len];
            let hdr = build_party_header(
                CodecMode::OpusRld,
                1,
                encrypted,
                22,
                Instant::now(),
                0,
            );

            let (f1, f2) = select_party_opus_red_slices(&opus_red, primary.len(), encrypted);
            assert_eq!(
                f1,
                raw_f1_vec.as_slice(),
                "P-1 must be preserved when primary + P-1 fits MTU (encrypted={encrypted})"
            );
            assert!(
                f2.is_empty(),
                "P-2 must be dropped when primary + P-1 + P-2 exceeds MTU (encrypted={encrypted})"
            );

            let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
            let pkt_len =
                pack_party_tx_datagram(hdr, &primary, f1, f2, session_key, &mut dgram)
                    .expect("primary + P-1 should pack cleanly");
            assert_eq!(pkt_len, MAX_SAFE_UDP_PAYLOAD);

            let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], session_key)
                .expect("packed datagram must parse");
            assert_eq!(parsed.primary_payload, primary.as_slice());
            assert_eq!(parsed.fec_n1_payload, raw_f1_vec.as_slice());
            assert!(parsed.fec_n2_payload.is_empty());
        }

        // MAC-tag boundary: primary + P-1 + P-2 fits unencrypted, but encrypted
        // (+ MAC_TAG_LEN) drops P-2 while still preserving P-1.
        let boundary_primary_len =
            MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - raw_f1_vec.len() - raw_f2_vec.len();
        let (unenc_f1, unenc_f2) =
            select_party_opus_red_slices(&opus_red, boundary_primary_len, false);
        assert_eq!(unenc_f1, raw_f1_vec.as_slice());
        assert_eq!(unenc_f2, raw_f2_vec.as_slice());

        let (enc_f1, enc_f2) =
            select_party_opus_red_slices(&opus_red, boundary_primary_len, true);
        assert_eq!(enc_f1, raw_f1_vec.as_slice());
        assert!(enc_f2.is_empty());
    }

    #[test]
    fn test_party_opus_red_mtu_drops_both_when_even_p1_overflows() {
        use audioshare_protocol::crypto::SessionKey;
        use audioshare_protocol::wire::{ParsedPacket, HEADER_LEN, MAC_TAG_LEN};

        let mut opus_red = OpusRedHistory::new();
        let p_minus_2 = [0x22u8; 180];
        let p_minus_1 = [0x11u8; 180];
        opus_red.push_packet(30, &[&p_minus_2]);
        opus_red.push_packet(31, &[&p_minus_1]);
        let (raw_f1, _) = opus_red.fec_slices();
        let raw_f1_len = raw_f1.len();

        let key = SessionKey::from_pin("9012");
        for session_key in [None, Some(&key)] {
            let encrypted = session_key.is_some();
            let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
            // Exceeds MTU by 1 byte if [P-1] were attached, so both RED blobs drop.
            let primary_len = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - mac_extra - raw_f1_len + 1;
            let primary = vec![0xCCu8; primary_len];
            let hdr = build_party_header(
                CodecMode::OpusRld,
                1,
                encrypted,
                32,
                Instant::now(),
                0,
            );

            let (f1, f2) = select_party_opus_red_slices(&opus_red, primary.len(), encrypted);
            assert!(f1.is_empty());
            assert!(f2.is_empty());

            let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
            let pkt_len =
                pack_party_tx_datagram(hdr, &primary, f1, f2, session_key, &mut dgram)
                    .expect("primary alone must still pack cleanly");
            assert_eq!(pkt_len, HEADER_LEN + mac_extra + primary_len);

            let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], session_key)
                .expect("primary-only datagram must parse");
            assert_eq!(parsed.primary_payload, primary.as_slice());
            assert!(parsed.fec_n1_payload.is_empty());
            assert!(parsed.fec_n2_payload.is_empty());
        }
    }
}

