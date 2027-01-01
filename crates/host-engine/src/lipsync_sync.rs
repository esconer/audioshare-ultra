//! Localhost lip-sync telemetry endpoint, lock-free atomic publisher, and
//! hysteretic cinema-sync controller for external media players (`mpv`, VLC).
//!
//! Zero external crate dependencies: pure `std::net` + `std::sync::atomic`.

#![allow(unexpected_cfgs)]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default loopback TCP port for the AudioShare live lip-sync endpoint.
pub const DEFAULT_LIPSYNC_SYNC_PORT: u16 = 19847;

/// Hard upper clamp on published lip-sync latency (milliseconds).
pub const MAX_LIPSYNC_LATENCY_MS: u16 = 1000;

/// Default hysteresis deadband before a latency change is considered significant.
pub const DEFAULT_LIPSYNC_DEADBAND_MS: u16 = 12;

/// Default continuous hold duration before publishing a new steady-state latency.
pub const DEFAULT_LIPSYNC_HOLD_MS: u64 = 1500;

/// Time-to-live for an external media player heartbeat before cinema sync expires.
pub const CINEMA_HEARTBEAT_TTL_MS: u64 = 5000;

/// Minimum jitter/buffer floor (ms) while an external player is actively compensating.
pub const CINEMA_BUFFER_FLOOR_MS: u16 = 65;

/// Hard upper cap (ms) on the jitter-adaptive cinema buffer floor when `base_floor_ms <= 250`.
/// Higher caller-provided `base_floor_ms` values are preserved unchanged.
pub const MAX_CINEMA_ADAPTIVE_FLOOR_MS: u16 = 250;

const LATENCY_MASK_12: u64 = 0x0FFF;
const SHIFT_TOTAL: u32 = 0;
const SHIFT_RTT_HALF: u32 = 12;
const SHIFT_JITTER: u32 = 24;
const SHIFT_HW_OUTPUT: u32 = 36;
const SHIFT_ACTIVE_PEERS: u32 = 48;
const BIT_BT_ACTIVE: u64 = 1 << 56;
const BIT_SCAN_SHIELD: u64 = 1 << 57;
const BIT_STREAMING: u64 = 1 << 58;

/// Immutable snapshot of AudioShare end-to-end latency and transport state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LipsyncSnapshot {
    pub total_latency_ms: u16,
    pub rtt_half_ms: u16,
    pub jitter_ms: u16,
    pub hw_output_ms: u16,
    pub bt_active: bool,
    pub scan_shield_active: bool,
    pub active_peers: u8,
    pub streaming: bool,
}

impl LipsyncSnapshot {
    /// Recommended media-player audio delay in milliseconds.
    ///
    /// Negative values pull audio earlier to compensate for wireless/processing latency.
    /// Always returns `0` when not streaming.
    #[inline]
    pub const fn recommended_audio_delay_ms(self) -> i32 {
        if self.streaming {
            let clamped = if self.total_latency_ms > MAX_LIPSYNC_LATENCY_MS {
                MAX_LIPSYNC_LATENCY_MS
            } else {
                self.total_latency_ms
            };
            -(clamped as i32)
        } else {
            0
        }
    }

    #[inline]
    pub const fn pack(self) -> u64 {
        let total = if self.total_latency_ms > MAX_LIPSYNC_LATENCY_MS {
            MAX_LIPSYNC_LATENCY_MS as u64
        } else {
            self.total_latency_ms as u64
        };
        let rtt_half = if (self.rtt_half_ms as u64) > LATENCY_MASK_12 {
            LATENCY_MASK_12
        } else {
            self.rtt_half_ms as u64
        };
        let jitter = if (self.jitter_ms as u64) > LATENCY_MASK_12 {
            LATENCY_MASK_12
        } else {
            self.jitter_ms as u64
        };
        let hw = if (self.hw_output_ms as u64) > LATENCY_MASK_12 {
            LATENCY_MASK_12
        } else {
            self.hw_output_ms as u64
        };

        let mut bits = (total << SHIFT_TOTAL)
            | (rtt_half << SHIFT_RTT_HALF)
            | (jitter << SHIFT_JITTER)
            | (hw << SHIFT_HW_OUTPUT)
            | ((self.active_peers as u64) << SHIFT_ACTIVE_PEERS);
        if self.bt_active {
            bits |= BIT_BT_ACTIVE;
        }
        if self.scan_shield_active {
            bits |= BIT_SCAN_SHIELD;
        }
        if self.streaming {
            bits |= BIT_STREAMING;
        }
        bits
    }

    #[inline]
    pub const fn unpack(bits: u64) -> Self {
        let total_raw = ((bits >> SHIFT_TOTAL) & LATENCY_MASK_12) as u16;
        let total_latency_ms = if total_raw > MAX_LIPSYNC_LATENCY_MS {
            MAX_LIPSYNC_LATENCY_MS
        } else {
            total_raw
        };
        Self {
            total_latency_ms,
            rtt_half_ms: ((bits >> SHIFT_RTT_HALF) & LATENCY_MASK_12) as u16,
            jitter_ms: ((bits >> SHIFT_JITTER) & LATENCY_MASK_12) as u16,
            hw_output_ms: ((bits >> SHIFT_HW_OUTPUT) & LATENCY_MASK_12) as u16,
            active_peers: ((bits >> SHIFT_ACTIVE_PEERS) & 0xFF) as u8,
            bt_active: (bits & BIT_BT_ACTIVE) != 0,
            scan_shield_active: (bits & BIT_SCAN_SHIELD) != 0,
            streaming: (bits & BIT_STREAMING) != 0,
        }
    }
}

/// Lock-free, wait-free atomic publisher shared between the real-time audio TX thread
/// and the localhost HTTP server thread.
pub struct AtomicLipsyncState {
    origin: Instant,
    packed: AtomicU64,
    /// Stored as `elapsed_ms.saturating_add(1)` so `0` unambiguously means "no heartbeat yet".
    last_heartbeat_plus1: AtomicU64,
}

impl Default for AtomicLipsyncState {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicLipsyncState {
    #[inline]
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
            packed: AtomicU64::new(0),
            last_heartbeat_plus1: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn elapsed_ms(&self) -> u64 {
        let ms = self.origin.elapsed().as_millis();
        if ms > u64::MAX as u128 {
            u64::MAX
        } else {
            ms as u64
        }
    }

    /// Publish the latest snapshot without blocking or allocating.
    #[inline]
    pub fn publish(&self, snapshot: LipsyncSnapshot) {
        self.packed.store(snapshot.pack(), Ordering::Release);
    }

    /// Load the latest atomically packed snapshot with no cross-field tearing.
    #[inline]
    pub fn load(&self) -> LipsyncSnapshot {
        LipsyncSnapshot::unpack(self.packed.load(Ordering::Acquire))
    }

    /// Record a media-player heartbeat at an explicit monotonic timestamp (ms).
    #[inline]
    pub fn record_heartbeat_at(&self, now_ms: u64) {
        self.last_heartbeat_plus1
            .store(now_ms.saturating_add(1), Ordering::Release);
    }

    /// Record a media-player heartbeat using this state's monotonic clock.
    #[inline]
    pub fn record_heartbeat(&self) {
        self.record_heartbeat_at(self.elapsed_ms());
    }

    /// Returns `true` if a media player polled within `ttl_ms` of `now_ms`.
    #[inline]
    pub fn cinema_sync_active_at(&self, now_ms: u64, ttl_ms: u64) -> bool {
        let raw = self.last_heartbeat_plus1.load(Ordering::Acquire);
        if raw == 0 {
            return false;
        }
        let last = raw - 1;
        now_ms >= last && now_ms.saturating_sub(last) <= ttl_ms
    }

    /// Returns `true` if a media player polled within [`CINEMA_HEARTBEAT_TTL_MS`].
    #[inline]
    pub fn cinema_sync_active(&self) -> bool {
        self.cinema_sync_active_at(self.elapsed_ms(), CINEMA_HEARTBEAT_TTL_MS)
    }
}

/// Pure, Miri-safe, Kani-verifiable hysteretic state machine that prevents
/// rapid audio-delay hunting in external media players.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LipsyncSyncController {
    deadband_ms: u16,
    hold_ms: u64,
    published_latency_ms: u16,
    target_latency_ms: u16,
    pending_since_ms: Option<u64>,
    pending_direction_up: bool,
    last_bt_active: bool,
    last_scan_shield_active: bool,
    last_streaming: bool,
    initialized: bool,
}

impl Default for LipsyncSyncController {
    fn default() -> Self {
        Self::new(DEFAULT_LIPSYNC_DEADBAND_MS, DEFAULT_LIPSYNC_HOLD_MS)
    }
}

impl LipsyncSyncController {
    #[inline]
    pub const fn new(deadband_ms: u16, hold_ms: u64) -> Self {
        Self {
            deadband_ms,
            hold_ms,
            published_latency_ms: 0,
            target_latency_ms: 0,
            pending_since_ms: None,
            pending_direction_up: false,
            last_bt_active: false,
            last_scan_shield_active: false,
            last_streaming: false,
            initialized: false,
        }
    }

    #[inline]
    pub const fn published_latency_ms(&self) -> u16 {
        self.published_latency_ms
    }

    #[inline]
    pub const fn target_latency_ms(&self) -> u16 {
        self.target_latency_ms
    }

    /// Advance the controller with a new latency snapshot at monotonic time `now_ms`.
    ///
    /// Rules:
    /// - When `!snapshot.streaming`, immediately snaps to `0`.
    /// - Immediately updates on stream start, `bt_active` flip, or `scan_shield_active` arm.
    /// - Otherwise only updates when `|candidate - published| >= deadband_ms` continuously
    ///   for at least `hold_ms` in the same direction.
    /// - Output is always clamped to `0..=MAX_LIPSYNC_LATENCY_MS`.
    #[inline]
    pub fn update(&mut self, snapshot: LipsyncSnapshot, now_ms: u64) -> u16 {
        if !snapshot.streaming {
            self.published_latency_ms = 0;
            self.target_latency_ms = 0;
            self.pending_since_ms = None;
            self.pending_direction_up = false;
            self.last_bt_active = snapshot.bt_active;
            self.last_scan_shield_active = snapshot.scan_shield_active;
            self.last_streaming = false;
            self.initialized = true;
            return 0;
        }

        let candidate = if snapshot.total_latency_ms > MAX_LIPSYNC_LATENCY_MS {
            MAX_LIPSYNC_LATENCY_MS
        } else {
            snapshot.total_latency_ms
        };

        let starting = !self.initialized || !self.last_streaming;
        let bt_flipped = snapshot.bt_active != self.last_bt_active;
        let shield_armed = snapshot.scan_shield_active && !self.last_scan_shield_active;

        self.last_bt_active = snapshot.bt_active;
        self.last_scan_shield_active = snapshot.scan_shield_active;
        self.last_streaming = true;
        self.initialized = true;

        if starting || bt_flipped || shield_armed {
            self.published_latency_ms = candidate;
            self.target_latency_ms = candidate;
            self.pending_since_ms = None;
            self.pending_direction_up = false;
            return self.published_latency_ms;
        }

        let diff = candidate.abs_diff(self.published_latency_ms);
        if diff < self.deadband_ms {
            self.pending_since_ms = None;
            self.target_latency_ms = self.published_latency_ms;
            return self.published_latency_ms;
        }

        let direction_up = candidate > self.published_latency_ms;
        match self.pending_since_ms {
            Some(since) if direction_up == self.pending_direction_up => {
                if now_ms >= since && now_ms.saturating_sub(since) >= self.hold_ms {
                    self.published_latency_ms = candidate;
                    self.pending_since_ms = None;
                }
            }
            _ => {
                if self.hold_ms == 0 {
                    self.published_latency_ms = candidate;
                    self.pending_since_ms = None;
                } else {
                    self.pending_since_ms = Some(now_ms);
                    self.pending_direction_up = direction_up;
                }
            }
        }

        self.target_latency_ms = self.published_latency_ms;
        self.published_latency_ms
    }

    /// Advance the controller with rate-limited monotonic slewing toward the hysteretic target.
    ///
    /// Preserves [`Self::update`] semantics for stop/start snapping and hysteresis evaluation,
    /// while stepping `published_latency_ms` by at most `max_step_ms` per call toward the
    /// snapped/updated target during active streaming so media players never experience jarring
    /// multi-hundred-millisecond jumps. When `scan_shield_active` clears (`true -> false`)
    /// during active streaming and the candidate latency is below the current target, the target
    /// immediately drops to the candidate so the slew reverses instead of continuing upward.
    #[inline]
    pub fn update_smooth(
        &mut self,
        snapshot: LipsyncSnapshot,
        now_ms: u64,
        max_step_ms: u16,
    ) -> u16 {
        let was_streaming = self.initialized && self.last_streaming;
        let shield_cleared = !snapshot.scan_shield_active && self.last_scan_shield_active;
        let prev_published = self.published_latency_ms;
        let candidate = if snapshot.total_latency_ms > MAX_LIPSYNC_LATENCY_MS {
            MAX_LIPSYNC_LATENCY_MS
        } else {
            snapshot.total_latency_ms
        };

        // Evaluate hysteresis against the un-slewed target so multi-step slews
        // converge steadily without re-triggering deadband/hold on every tick.
        self.published_latency_ms = self.target_latency_ms;
        let mut target = self.update(snapshot, now_ms);

        if !snapshot.streaming || !was_streaming {
            self.published_latency_ms = target;
            return target;
        }

        if shield_cleared && candidate < target {
            target = candidate;
            self.target_latency_ms = candidate;
            self.pending_since_ms = None;
            self.pending_direction_up = false;
        } else if candidate < target
            && prev_published < target
            && target.saturating_sub(candidate) > self.deadband_ms
        {
            // Only cap an active upward slew when raw latency drops outside the
            // deadband (e.g., a transient BT flip disappearing), never on small
            // single-frame jitter dips within `deadband_ms`.
            let capped = if candidate > prev_published {
                candidate
            } else {
                prev_published
            };
            target = capped;
            self.target_latency_ms = capped;
            if capped.saturating_sub(candidate) <= self.deadband_ms {
                self.pending_since_ms = None;
                self.pending_direction_up = false;
            }
        }

        let slewed = slew_lipsync_target_ms(prev_published, target, max_step_ms);
        self.published_latency_ms = slewed;
        slewed
    }
}

/// Pure, overflow-free monotonic slew step toward `target_ms` by at most `max_step_ms`.
///
/// Guarantees no overshoot, strict monotonicity toward the target, and exact convergence
/// once `|target_ms - published_ms| <= max_step_ms`.
#[inline]
pub const fn slew_lipsync_target_ms(published_ms: u16, target_ms: u16, max_step_ms: u16) -> u16 {
    if target_ms > published_ms {
        let step = target_ms - published_ms;
        if step <= max_step_ms {
            target_ms
        } else {
            published_ms.saturating_add(max_step_ms)
        }
    } else if target_ms < published_ms {
        let step = published_ms - target_ms;
        if step <= max_step_ms {
            target_ms
        } else {
            published_ms.saturating_sub(max_step_ms)
        }
    } else {
        published_ms
    }
}

/// Pure helper computing the jitter-buffer floor while cinema sync is active.
///
/// Widens the floor to at least [`CINEMA_BUFFER_FLOOR_MS`] when a synced player
/// is actively compensating; returns exact `base_floor_ms` otherwise.
#[inline]
pub const fn recommended_buffer_floor_ms(base_floor_ms: u16, cinema_active: bool) -> u16 {
    if cinema_active && base_floor_ms < CINEMA_BUFFER_FLOOR_MS {
        CINEMA_BUFFER_FLOOR_MS
    } else {
        base_floor_ms
    }
}

/// Pure helper computing a jitter-adaptive buffer floor for Cinema Mode.
///
/// - When `cinema_active` is `false`, returns `base_floor_ms` unchanged (0 ms extra latency
///   for interactive/gaming traffic).
/// - When `cinema_active` is `true`, widens the floor to
///   `max(base_floor_ms, CINEMA_BUFFER_FLOOR_MS, base_floor_ms + jitter_p95_ms)`
///   capped at `max(base_floor_ms, MAX_CINEMA_ADAPTIVE_FLOOR_MS)` so values above `250 ms`
///   are never shrunk.
#[inline]
pub const fn recommended_buffer_floor_ms_adaptive(
    base_floor_ms: u16,
    jitter_p95_ms: u16,
    cinema_active: bool,
) -> u16 {
    if !cinema_active {
        return base_floor_ms;
    }
    let with_jitter = base_floor_ms.saturating_add(jitter_p95_ms);
    let widened = if with_jitter < CINEMA_BUFFER_FLOOR_MS {
        CINEMA_BUFFER_FLOOR_MS
    } else {
        with_jitter
    };
    let cap = if base_floor_ms > MAX_CINEMA_ADAPTIVE_FLOOR_MS {
        base_floor_ms
    } else {
        MAX_CINEMA_ADAPTIVE_FLOOR_MS
    };
    if widened > cap {
        cap
    } else {
        widened
    }
}

/// Tracks whether an external media player has recently polled the lip-sync endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CinemaSyncState {
    ttl_ms: u64,
    last_heartbeat_ms: Option<u64>,
}

impl Default for CinemaSyncState {
    fn default() -> Self {
        Self::new(CINEMA_HEARTBEAT_TTL_MS)
    }
}

impl CinemaSyncState {
    #[inline]
    pub const fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms,
            last_heartbeat_ms: None,
        }
    }

    #[inline]
    pub fn record_heartbeat(&mut self, now_ms: u64) {
        self.last_heartbeat_ms = Some(now_ms);
    }

    #[inline]
    pub const fn is_active(&self, now_ms: u64) -> bool {
        match self.last_heartbeat_ms {
            Some(last) => now_ms >= last && now_ms.saturating_sub(last) <= self.ttl_ms,
            None => false,
        }
    }

    #[inline]
    pub const fn recommended_buffer_floor_ms(base_floor_ms: u16, cinema_active: bool) -> u16 {
        recommended_buffer_floor_ms(base_floor_ms, cinema_active)
    }
}

/// Hand-format the compact JSON response for `GET /v1/lipsync`.
pub fn format_lipsync_json(snapshot: LipsyncSnapshot, cinema_sync_active: bool) -> String {
    let total_latency_ms = snapshot.total_latency_ms.min(MAX_LIPSYNC_LATENCY_MS);
    let recommended_audio_delay_ms = if snapshot.streaming {
        -(total_latency_ms as i32)
    } else {
        0
    };
    format!(
        "{{\"streaming\":{},\"total_latency_ms\":{},\"recommended_audio_delay_ms\":{},\"rtt_half_ms\":{},\"jitter_ms\":{},\"hw_output_ms\":{},\"bt_active\":{},\"scan_shield_active\":{},\"active_peers\":{},\"cinema_sync_active\":{}}}",
        snapshot.streaming,
        total_latency_ms,
        recommended_audio_delay_ms,
        snapshot.rtt_half_ms,
        snapshot.jitter_ms,
        snapshot.hw_output_ms,
        snapshot.bt_active,
        snapshot.scan_shield_active,
        snapshot.active_peers,
        cinema_sync_active,
    )
}

fn is_valid_loopback_host_port(host_port: &str) -> bool {
    if host_port.is_empty()
        || host_port
            .chars()
            .any(|c| c.is_ascii_whitespace() || matches!(c, '@' | '/' | '?' | '#'))
    {
        return false;
    }
    let (host, port_opt) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((ipv6, rest)) = after_bracket.split_once(']') else {
            return false;
        };
        if rest.is_empty() {
            (ipv6, None)
        } else if let Some(p) = rest.strip_prefix(':') {
            (ipv6, Some(p))
        } else {
            return false;
        }
    } else if let Some((h, p)) = host_port.split_once(':') {
        if p.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (host_port, None)
    };
    let host_ok = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1";
    let port_ok = match port_opt {
        None => true,
        Some(p) => !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0),
    };
    host_ok && port_ok
}

fn is_loopback_origin(origin: &str) -> bool {
    let rest = if origin
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &origin[7..]
    } else if origin
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &origin[8..]
    } else {
        return false;
    };
    is_valid_loopback_host_port(rest)
}

fn is_cross_origin_browser_request(request_head: &str) -> bool {
    for line in request_head.lines().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            let trimmed = val.trim();
            if name.eq_ignore_ascii_case("origin") && !is_loopback_origin(trimmed) {
                return true;
            }
            if name.eq_ignore_ascii_case("host") && !is_valid_loopback_host_port(trimmed) {
                return true;
            }
            if name.eq_ignore_ascii_case("sec-fetch-site")
                && trimmed.eq_ignore_ascii_case("cross-site")
            {
                return true;
            }
        }
    }
    false
}

fn is_lipsync_get_request(request_head: &str) -> bool {
    let Some(first_line) = request_head.lines().next() else {
        return false;
    };
    let mut parts = first_line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return false;
    };
    method == "GET" && (target == "/v1/lipsync" || target.starts_with("/v1/lipsync?"))
}

fn handle_client(mut stream: TcpStream, state: &AtomicLipsyncState) {
    let deadline = Instant::now() + Duration::from_millis(200);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));

    let mut buf = [0u8; 1024];
    let mut filled = 0usize;
    let mut header_complete = false;
    while filled < buf.len() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                if buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
                    header_complete = true;
                    break;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if filled == 0 || !header_complete {
        return;
    }
    let head = match std::str::from_utf8(&buf[..filled]) {
        Ok(s) => s,
        Err(_) => {
            let _ = stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
    };

    if is_lipsync_get_request(head) {
        if is_cross_origin_browser_request(head) {
            let body = r#"{"error":"forbidden"}"#;
            let response = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            return;
        }
        state.record_heartbeat();
        let snap = state.load();
        let body = format_lipsync_json(snap, true);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    } else {
        let body = r#"{"error":"not_found"}"#;
        let response = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    }
}

/// Loopback-only (`127.0.0.1`) HTTP server serving `GET /v1/lipsync`.
///
/// Strictly refuses non-loopback binds and shuts down cleanly on [`Drop`] without hanging.
pub struct LipsyncSyncServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

const MAX_CONCURRENT_LIPSYNC_CLIENTS: usize = 8;

impl LipsyncSyncServer {
    /// Bind exclusively to `127.0.0.1:<port>` (pass `0` for an ephemeral test port).
    pub fn bind(port: u16, state: Arc<AtomicLipsyncState>) -> std::io::Result<Self> {
        let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        debug_assert!(addr.ip().is_loopback());

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let active_clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let thread = thread::Builder::new()
            .name("audioshare-lipsync-http".to_string())
            .spawn(move || {
                while !stop_thread.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            if stop_thread.load(Ordering::Acquire) {
                                break;
                            }
                            let mut cur = active_clients.load(Ordering::Acquire);
                            let acquired = loop {
                                if cur >= MAX_CONCURRENT_LIPSYNC_CLIENTS {
                                    break false;
                                }
                                match active_clients.compare_exchange_weak(
                                    cur,
                                    cur + 1,
                                    Ordering::AcqRel,
                                    Ordering::Acquire,
                                ) {
                                    Ok(_) => break true,
                                    Err(next) => cur = next,
                                }
                            };
                            if !acquired {
                                drop(stream);
                                continue;
                            }
                            let active_bg = Arc::clone(&active_clients);
                            let state_bg = Arc::clone(&state);
                            if thread::Builder::new()
                                .name("audioshare-lipsync-req".to_string())
                                .spawn(move || {
                                    struct ActiveGuard(Arc<std::sync::atomic::AtomicUsize>);
                                    impl Drop for ActiveGuard {
                                        fn drop(&mut self) {
                                            self.0.fetch_sub(1, Ordering::Release);
                                        }
                                    }
                                    let _guard = ActiveGuard(active_bg);
                                    handle_client(stream, &state_bg);
                                })
                                .is_err()
                            {
                                active_clients.fetch_sub(1, Ordering::Release);
                            }
                        }
                        Err(_) => {
                            if stop_thread.load(Ordering::Acquire) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            })?;

        Ok(Self {
            addr,
            stop,
            thread: Some(thread),
        })
    }

    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    #[inline]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Idempotent graceful shutdown.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the blocking `accept()` call on loopback so `join()` never hangs.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LipsyncSyncServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn kani_lipsync_controller_bounds_and_stop() {
        let deadband_ms: u16 = kani::any();
        let hold_ms: u64 = kani::any();
        let mut ctrl = LipsyncSyncController::new(deadband_ms, hold_ms);

        let s1 = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: kani::any(),
            jitter_ms: kani::any(),
            hw_output_ms: kani::any(),
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: kani::any(),
            streaming: kani::any(),
        };
        let t1: u64 = kani::any();
        let out1 = ctrl.update(s1, t1);
        assert!(out1 <= MAX_LIPSYNC_LATENCY_MS);
        if !s1.streaming {
            assert_eq!(out1, 0);
        }

        let s2 = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: kani::any(),
            jitter_ms: kani::any(),
            hw_output_ms: kani::any(),
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: kani::any(),
            streaming: kani::any(),
        };
        let t2: u64 = kani::any();
        let out2 = ctrl.update(s2, t2);
        assert!(out2 <= MAX_LIPSYNC_LATENCY_MS);
        if !s2.streaming {
            assert_eq!(out2, 0);
        }

        let s3 = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: kani::any(),
            jitter_ms: kani::any(),
            hw_output_ms: kani::any(),
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: kani::any(),
            streaming: false,
        };
        let t3: u64 = kani::any();
        assert_eq!(ctrl.update(s3, t3), 0);

        let base_floor_ms: u16 = kani::any();
        let inactive_floor = recommended_buffer_floor_ms(base_floor_ms, false);
        assert_eq!(inactive_floor, base_floor_ms);

        let active_floor = recommended_buffer_floor_ms(base_floor_ms, true);
        assert!(active_floor >= base_floor_ms);
        assert!(active_floor >= CINEMA_BUFFER_FLOOR_MS);
    }

    #[kani::proof]
    fn kani_adaptive_buffer_floor_bounds_and_zero_overhead() {
        let base_floor_ms: u16 = kani::any();
        let jitter_p95_ms: u16 = kani::any();
        let cinema_active: bool = kani::any();

        let out = recommended_buffer_floor_ms_adaptive(base_floor_ms, jitter_p95_ms, cinema_active);

        if !cinema_active {
            // Interactive/gaming guarantee: 0 ms extra latency when cinema sync is inactive.
            assert_eq!(out, base_floor_ms);
        } else {
            let cap = MAX_CINEMA_ADAPTIVE_FLOOR_MS.max(base_floor_ms);
            assert!(out >= base_floor_ms);
            assert!(out >= CINEMA_BUFFER_FLOOR_MS);
            assert!(out <= cap);
            let expected = base_floor_ms
                .saturating_add(jitter_p95_ms)
                .max(CINEMA_BUFFER_FLOOR_MS)
                .min(cap);
            assert_eq!(out, expected);
        }
    }

    #[kani::proof]
    fn kani_slew_lipsync_target_monotonic_no_overshoot() {
        let published_ms: u16 = kani::any();
        let target_ms: u16 = kani::any();
        let max_step_ms: u16 = kani::any();

        let out = slew_lipsync_target_ms(published_ms, target_ms, max_step_ms);

        // Rate limit always respected.
        assert!(out.abs_diff(published_ms) <= max_step_ms);

        // Monotonic and never overshoots.
        if target_ms > published_ms {
            assert!(out >= published_ms && out <= target_ms);
        } else if target_ms < published_ms {
            assert!(out <= published_ms && out >= target_ms);
        } else {
            assert_eq!(out, published_ms);
        }

        // Exact convergence when within one step; exact max step otherwise.
        if target_ms.abs_diff(published_ms) <= max_step_ms {
            assert_eq!(out, target_ms);
        } else {
            assert_eq!(out.abs_diff(published_ms), max_step_ms);
        }

        if max_step_ms == 0 {
            assert_eq!(out, published_ms);
        }
    }

    #[kani::proof]
    fn kani_lipsync_controller_update_smooth_bounds_and_reversal() {
        let deadband_ms: u16 = kani::any();
        let hold_ms: u64 = kani::any();
        let max_step_ms: u16 = kani::any();
        let mut ctrl = LipsyncSyncController::new(deadband_ms, hold_ms);

        let s1 = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: 0,
            jitter_ms: 0,
            hw_output_ms: 0,
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: 1,
            streaming: true,
        };
        let t1: u64 = kani::any();
        let out1 = ctrl.update_smooth(s1, t1, max_step_ms);
        assert!(out1 <= MAX_LIPSYNC_LATENCY_MS);

        let s2 = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: 0,
            jitter_ms: 0,
            hw_output_ms: 0,
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: 1,
            streaming: true,
        };
        let t2: u64 = kani::any();
        let out2 = ctrl.update_smooth(s2, t2, max_step_ms);
        assert!(out2 <= MAX_LIPSYNC_LATENCY_MS);
        assert!(out2.abs_diff(out1) <= max_step_ms);

        let s3 = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: 0,
            jitter_ms: 0,
            hw_output_ms: 0,
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: 1,
            streaming: true,
        };
        let t3: u64 = kani::any();
        let prev_target_2 = ctrl.target_latency_ms;
        let shield_cleared_3 = !s3.scan_shield_active && ctrl.last_scan_shield_active;
        let cand3 = if s3.total_latency_ms > MAX_LIPSYNC_LATENCY_MS {
            MAX_LIPSYNC_LATENCY_MS
        } else {
            s3.total_latency_ms
        };
        let out3 = ctrl.update_smooth(s3, t3, max_step_ms);
        assert!(out3 <= MAX_LIPSYNC_LATENCY_MS);
        assert!(out3.abs_diff(out2) <= max_step_ms);
        let large_drop_while_slewing_up =
            out2 < prev_target_2 && prev_target_2.saturating_sub(cand3) > deadband_ms;
        if (shield_cleared_3 || large_drop_while_slewing_up)
            && cand3 < prev_target_2
            && s3.bt_active == s2.bt_active
            && !(s3.scan_shield_active && !s2.scan_shield_active)
        {
            let upper = if cand3 > out2 { cand3 } else { out2 };
            assert!(out3 <= upper);
            assert!(ctrl.target_latency_ms <= upper);
            if shield_cleared_3 {
                assert!(ctrl.pending_since_ms.is_none());
                if cand3 < out2 && max_step_ms > 0 {
                    assert!(out3 < out2);
                }
            }
        }

        // Stop immediately resets published_latency_ms to 0.
        let s_stop = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: 0,
            jitter_ms: 0,
            hw_output_ms: 0,
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: 0,
            streaming: false,
        };
        let t4: u64 = kani::any();
        assert_eq!(ctrl.update_smooth(s_stop, t4, max_step_ms), 0);
        assert_eq!(ctrl.published_latency_ms(), 0);

        // Restart immediately snaps to the new candidate without slewing from 0.
        let s_restart = LipsyncSnapshot {
            total_latency_ms: kani::any(),
            rtt_half_ms: 0,
            jitter_ms: 0,
            hw_output_ms: 0,
            bt_active: kani::any(),
            scan_shield_active: kani::any(),
            active_peers: 1,
            streaming: true,
        };
        let t5: u64 = kani::any();
        let expected_restart = if s_restart.total_latency_ms > MAX_LIPSYNC_LATENCY_MS {
            MAX_LIPSYNC_LATENCY_MS
        } else {
            s_restart.total_latency_ms
        };
        assert_eq!(ctrl.update_smooth(s_restart, t5, max_step_ms), expected_restart);
        assert_eq!(ctrl.published_latency_ms(), expected_restart);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub mod pure {
        use super::*;

        fn snap(total_latency_ms: u16, bt_active: bool, scan_shield_active: bool, streaming: bool) -> LipsyncSnapshot {
            LipsyncSnapshot {
                total_latency_ms,
                rtt_half_ms: 9,
                jitter_ms: 25,
                hw_output_ms: 48,
                bt_active,
                scan_shield_active,
                active_peers: 1,
                streaming,
            }
        }

        #[test]
        fn atomic_snapshot_pack_unpack_roundtrip() {
            let state = AtomicLipsyncState::new();
            let input = LipsyncSnapshot {
                total_latency_ms: 82,
                rtt_half_ms: 9,
                jitter_ms: 25,
                hw_output_ms: 48,
                bt_active: true,
                scan_shield_active: true,
                active_peers: 7,
                streaming: true,
            };
            state.publish(input);
            assert_eq!(state.load(), input);

            // Clamps total_latency_ms to MAX_LIPSYNC_LATENCY_MS.
            let over = LipsyncSnapshot {
                total_latency_ms: 2500,
                ..input
            };
            state.publish(over);
            assert_eq!(state.load().total_latency_ms, MAX_LIPSYNC_LATENCY_MS);
            assert_eq!(
                state.load().recommended_audio_delay_ms(),
                -(MAX_LIPSYNC_LATENCY_MS as i32)
            );
        }

        #[test]
        fn controller_hysteresis_deadband_and_hold() {
            let mut ctrl = LipsyncSyncController::default(); // deadband=12, hold=1500
            // Stream start snaps immediately.
            assert_eq!(ctrl.update(snap(80, false, false, true), 0), 80);

            // Within deadband (< 12 ms): stays at 80 even past hold_ms.
            assert_eq!(ctrl.update(snap(90, false, false, true), 500), 80);
            assert_eq!(ctrl.update(snap(91, false, false, true), 5000), 80);

            // Outside deadband (>= 12 ms): held until continuous hold_ms elapses.
            assert_eq!(ctrl.update(snap(100, false, false, true), 5100), 80);
            assert_eq!(ctrl.update(snap(102, false, false, true), 6599), 80);
            assert_eq!(ctrl.update(snap(102, false, false, true), 6600), 102);

            // Dipping back inside deadband cancels pending timer.
            assert_eq!(ctrl.update(snap(120, false, false, true), 7000), 102);
            assert_eq!(ctrl.update(snap(105, false, false, true), 7500), 102);
            assert_eq!(ctrl.update(snap(120, false, false, true), 8000), 102);
            assert_eq!(ctrl.update(snap(120, false, false, true), 9499), 102);
            assert_eq!(ctrl.update(snap(120, false, false, true), 9500), 120);
        }

        #[test]
        fn controller_mode_transitions_and_stop_snap_immediately() {
            let mut ctrl = LipsyncSyncController::default();
            assert_eq!(ctrl.update(snap(80, false, false, true), 100), 80);

            // bt_active flip snaps immediately.
            assert_eq!(ctrl.update(snap(240, true, false, true), 120), 240);

            // scan_shield_active arm snaps immediately.
            assert_eq!(ctrl.update(snap(290, true, true, true), 130), 290);

            // streaming=false snaps immediately to 0.
            assert_eq!(ctrl.update(snap(290, true, true, false), 140), 0);

            // Hard clamp to 1000 ms.
            assert_eq!(ctrl.update(snap(5000, true, true, true), 150), 1000);
        }

        #[test]
        fn cinema_sync_state_ttl_and_buffer_floor() {
            let mut cinema = CinemaSyncState::default();
            assert!(!cinema.is_active(0));
            assert_eq!(recommended_buffer_floor_ms(30, false), 30);
            assert_eq!(recommended_buffer_floor_ms(30, true), CINEMA_BUFFER_FLOOR_MS);
            assert_eq!(recommended_buffer_floor_ms(90, true), 90);

            cinema.record_heartbeat(1000);
            assert!(cinema.is_active(1000));
            assert!(cinema.is_active(1000 + CINEMA_HEARTBEAT_TTL_MS));
            assert!(!cinema.is_active(1000 + CINEMA_HEARTBEAT_TTL_MS + 1));

            let state = AtomicLipsyncState::new();
            assert!(!state.cinema_sync_active_at(0, CINEMA_HEARTBEAT_TTL_MS));
            state.record_heartbeat_at(200);
            assert!(state.cinema_sync_active_at(5200, CINEMA_HEARTBEAT_TTL_MS));
            assert!(!state.cinema_sync_active_at(5201, CINEMA_HEARTBEAT_TTL_MS));
        }

        #[test]
        fn format_lipsync_json_fields_match_contract() {
            let json = format_lipsync_json(snap(82, false, false, true), true);
            assert_eq!(
                json,
                r#"{"streaming":true,"total_latency_ms":82,"recommended_audio_delay_ms":-82,"rtt_half_ms":9,"jitter_ms":25,"hw_output_ms":48,"bt_active":false,"scan_shield_active":false,"active_peers":1,"cinema_sync_active":true}"#
            );
            let stopped = format_lipsync_json(snap(82, false, false, false), false);
            assert!(stopped.contains(r#""streaming":false"#));
            assert!(stopped.contains(r#""recommended_audio_delay_ms":0"#));
            assert!(stopped.contains(r#""cinema_sync_active":false"#));
        }

        #[test]
        fn adaptive_buffer_floor_zero_overhead_jitter_and_cap() {
            // Interactive/gaming: cinema_active=false returns exact base_floor_ms regardless of jitter.
            assert_eq!(recommended_buffer_floor_ms_adaptive(15, 0, false), 15);
            assert_eq!(recommended_buffer_floor_ms_adaptive(15, 120, false), 15);
            assert_eq!(recommended_buffer_floor_ms_adaptive(300, 5000, false), 300);

            // Cinema active with low jitter still honors CINEMA_BUFFER_FLOOR_MS.
            assert_eq!(
                recommended_buffer_floor_ms_adaptive(20, 10, true),
                CINEMA_BUFFER_FLOOR_MS
            );

            // Cinema active absorbs Wi-Fi jitter_p95_ms on top of base_floor_ms.
            assert_eq!(recommended_buffer_floor_ms_adaptive(30, 80, true), 110);
            assert_eq!(recommended_buffer_floor_ms_adaptive(65, 45, true), 110);

            // Cap enforced safely at MAX_CINEMA_ADAPTIVE_FLOOR_MS (250 ms) with saturation.
            assert_eq!(
                recommended_buffer_floor_ms_adaptive(100, 200, true),
                MAX_CINEMA_ADAPTIVE_FLOOR_MS
            );
            // Existing base floor above 250 ms is preserved (never shrunk by Cinema Mode).
            assert_eq!(
                recommended_buffer_floor_ms_adaptive(u16::MAX, u16::MAX, true),
                u16::MAX
            );
            assert_eq!(recommended_buffer_floor_ms_adaptive(300, 0, true), 300);
            assert_eq!(recommended_buffer_floor_ms_adaptive(300, 80, true), 300);
        }

        #[test]
        fn slew_lipsync_target_and_update_smooth_converge_monotonically() {
            // Pure slew upward without overshoot.
            assert_eq!(slew_lipsync_target_ms(80, 200, 25), 105);
            assert_eq!(slew_lipsync_target_ms(190, 200, 25), 200);
            // Pure slew downward without overshoot.
            assert_eq!(slew_lipsync_target_ms(200, 80, 30), 170);
            assert_eq!(slew_lipsync_target_ms(95, 80, 30), 80);
            // Zero step freezes output; equal target is a no-op; u16 boundaries never overflow.
            assert_eq!(slew_lipsync_target_ms(100, 250, 0), 100);
            assert_eq!(slew_lipsync_target_ms(100, 100, 25), 100);
            assert_eq!(slew_lipsync_target_ms(u16::MAX, 0, u16::MAX), 0);
            assert_eq!(slew_lipsync_target_ms(0, u16::MAX, u16::MAX), u16::MAX);

            // Controller update_smooth snaps on stream start, slews smoothly on BT flip without hold stall.
            let mut ctrl = LipsyncSyncController::default();
            assert_eq!(ctrl.update_smooth(snap(80, false, false, true), 0, 25), 80);
            assert_eq!(ctrl.published_latency_ms(), 80);

            // BT flip triggers target=240; smooth slew steps by 40 ms per tick to exact convergence.
            assert_eq!(ctrl.update_smooth(snap(240, true, false, true), 100, 40), 120);
            assert_eq!(ctrl.update_smooth(snap(240, true, false, true), 150, 40), 160);
            assert_eq!(ctrl.update_smooth(snap(240, true, false, true), 200, 40), 200);
            assert_eq!(ctrl.update_smooth(snap(240, true, false, true), 250, 40), 240);
            assert_eq!(ctrl.update_smooth(snap(240, true, false, true), 300, 40), 240);
            assert_eq!(ctrl.published_latency_ms(), 240);

            // Downward BT flip slews monotonically without overshoot.
            assert_eq!(ctrl.update_smooth(snap(90, false, false, true), 400, 60), 180);
            assert_eq!(ctrl.update_smooth(snap(90, false, false, true), 450, 60), 120);
            assert_eq!(ctrl.update_smooth(snap(90, false, false, true), 500, 60), 90);

            // Stop snaps immediately to 0.
            assert_eq!(ctrl.update_smooth(snap(90, false, false, false), 600, 10), 0);
            assert_eq!(ctrl.published_latency_ms(), 0);
        }

        #[test]
        fn update_smooth_scan_shield_clear_reverses_immediately() {
            let mut ctrl = LipsyncSyncController::default(); // deadband=12, hold=1500
            // Start streaming at 80 ms with scan shield off.
            assert_eq!(ctrl.update_smooth(snap(80, false, false, true), 0, 25), 80);
            // Shield arms with 240 ms latency: target=240, first slew step is 80 + 25 = 105.
            assert_eq!(ctrl.update_smooth(snap(240, false, true, true), 100, 25), 105);
            // One more tick while armed moves to 130 (still far below 240).
            assert_eq!(ctrl.update_smooth(snap(240, false, true, true), 200, 25), 130);
            // Shield clears with latency back at 80 ms: must immediately reverse DOWN
            // toward 80 ms instead of continuing to slew UP toward 240 ms.
            assert_eq!(ctrl.update_smooth(snap(80, false, false, true), 250, 25), 105);
            assert_eq!(ctrl.update_smooth(snap(80, false, false, true), 300, 25), 80);
            assert_eq!(ctrl.published_latency_ms(), 80);
        }

        #[test]
        fn update_smooth_transient_bt_flip_drop_does_not_slew_up() {
            let mut ctrl = LipsyncSyncController::default(); // deadband=12, hold=1500
            // Start streaming at 80 ms with BT off.
            assert_eq!(ctrl.update_smooth(snap(80, false, false, true), 0, 25), 80);
            // Transient BT flip raises target to 240 ms; first slew step is 80 + 25 = 105.
            assert_eq!(ctrl.update_smooth(snap(240, true, false, true), 100, 25), 105);
            // While bt_active stays true, raw candidate drops back to 90 ms during the 1500 ms hold.
            // Must NOT continue slewing upward toward the stale 240 ms spike.
            assert_eq!(ctrl.update_smooth(snap(90, true, false, true), 200, 25), 105);
            assert_eq!(ctrl.update_smooth(snap(90, true, false, true), 500, 25), 105);
            assert_eq!(ctrl.published_latency_ms(), 105);

            // If candidate is between prev_published and stale target (e.g. 150 ms), cap target to candidate.
            let mut ctrl2 = LipsyncSyncController::default();
            assert_eq!(ctrl2.update_smooth(snap(80, false, false, true), 0, 25), 80);
            assert_eq!(ctrl2.update_smooth(snap(240, true, false, true), 100, 25), 105);
            assert_eq!(ctrl2.update_smooth(snap(150, true, false, true), 200, 25), 130);
            assert_eq!(ctrl2.update_smooth(snap(150, true, false, true), 300, 25), 150);
            assert_eq!(ctrl2.update_smooth(snap(150, true, false, true), 400, 25), 150);
        }

        #[test]
        fn update_smooth_small_jitter_dip_does_not_abort_upward_slew() {
            let mut ctrl = LipsyncSyncController::default(); // deadband=12, hold=1500
            // Start at 50 ms, then jump target to 100 ms (first slew step -> 55 ms).
            assert_eq!(ctrl.update_smooth(snap(50, false, false, true), 0, 5), 50);
            assert_eq!(ctrl.update_smooth(snap(100, false, false, true), 100, 5), 50);
            assert_eq!(ctrl.update_smooth(snap(100, false, false, true), 1600, 5), 55);
            // A small 2 ms jitter dip (100 -> 98, within 12 ms deadband) must NOT
            // abort the upward slew or prematurely cap target at 98.
            assert_eq!(ctrl.update_smooth(snap(98, false, false, true), 1616, 5), 60);
            assert_eq!(ctrl.target_latency_ms, 100);
            assert_eq!(ctrl.update_smooth(snap(100, false, false, true), 1632, 5), 65);
        }
    }

    #[test]
    fn loopback_http_get_lipsync_and_clean_drop_shutdown() {
        let state = Arc::new(AtomicLipsyncState::new());
        state.publish(LipsyncSnapshot {
            total_latency_ms: 82,
            rtt_half_ms: 9,
            jitter_ms: 25,
            hw_output_ms: 48,
            bt_active: false,
            scan_shield_active: false,
            active_peers: 1,
            streaming: true,
        });
        assert!(!state.cinema_sync_active());

        let server = LipsyncSyncServer::bind(0, Arc::clone(&state)).expect("bind loopback");
        let addr = server.local_addr();
        assert!(addr.ip().is_loopback());
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

        // Valid GET /v1/lipsync round-trip.
        let mut client = TcpStream::connect(addr).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        client
            .write_all(b"GET /v1/lipsync HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .expect("write");
        let mut resp = String::new();
        client.read_to_string(&mut resp).expect("read");
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(resp.contains(r#""streaming":true"#));
        assert!(resp.contains(r#""total_latency_ms":82"#));
        assert!(resp.contains(r#""recommended_audio_delay_ms":-82"#));
        assert!(resp.contains(r#""cinema_sync_active":true"#));
        assert!(state.cinema_sync_active());

        // Unknown route returns 404.
        let mut client_404 = TcpStream::connect(addr).expect("connect 404");
        client_404
            .write_all(b"GET /unknown HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .expect("write 404");
        let mut resp_404 = String::new();
        client_404.read_to_string(&mut resp_404).expect("read 404");
        assert!(resp_404.starts_with("HTTP/1.1 404 Not Found\r\n"));

        // Clean Drop shutdown must return promptly.
        let drop_start = Instant::now();
        drop(server);
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "LipsyncSyncServer::drop took too long: {:?}",
            drop_start.elapsed()
        );
    }

    #[test]
    fn loopback_http_split_request_returns_200_and_activates_cinema_sync() {
        let state = Arc::new(AtomicLipsyncState::new());
        state.publish(LipsyncSnapshot {
            total_latency_ms: 82,
            rtt_half_ms: 9,
            jitter_ms: 25,
            hw_output_ms: 48,
            bt_active: false,
            scan_shield_active: false,
            active_peers: 1,
            streaming: true,
        });
        assert!(!state.cinema_sync_active());

        let server = LipsyncSyncServer::bind(0, Arc::clone(&state)).expect("bind loopback");
        let addr = server.local_addr();

        let mut client = TcpStream::connect(addr).expect("connect");
        client.set_nodelay(true).expect("nodelay");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        client.write_all(b"GET ").expect("write prefix");
        client.flush().expect("flush prefix");
        thread::sleep(Duration::from_millis(20));
        client
            .write_all(b"/v1/lipsync HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .expect("write rest");
        client.flush().expect("flush rest");

        let mut resp = String::new();
        client.read_to_string(&mut resp).expect("read");
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "resp was: {resp:?}");
        assert!(state.cinema_sync_active());
    }

    #[test]
    fn w2_h7_2_truncated_http_request_without_crlf_terminator_is_rejected() {
        let state = Arc::new(AtomicLipsyncState::new());
        let server = LipsyncSyncServer::bind(0, Arc::clone(&state)).expect("bind loopback");
        let addr = server.local_addr();

        let mut client = TcpStream::connect(addr).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        client
            .write_all(b"GET /v1/lipsync HTTP/1.1\r\n")
            .expect("write truncated request");
        client.flush().expect("flush");
        client
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write");

        let mut resp = String::new();
        client.read_to_string(&mut resp).expect("read");
        assert!(
            resp.is_empty(),
            "truncated request must not return 200 OK, got: {resp:?}"
        );
        assert!(
            !state.cinema_sync_active(),
            "truncated request must not activate cinema_sync_active"
        );
    }
}
