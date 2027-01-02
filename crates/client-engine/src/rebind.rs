use super::*;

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


/// Floor that covers one sender packet plus one subframe of margin.
///
/// Tracking the current framing instead of ratcheting upward lets the client
/// return to 2.5/5 ms framing after a SmartAuto excursion into 10 ms mode.
#[inline]
pub fn wifi_floor_for_packet(configured_floor: f32, subframe_count: u8) -> f32 {
    configured_floor.max((subframe_count.max(1) as f32) * 2.0 + 1.0)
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
pub(crate) fn is_usb_or_loopback_addr(addr: SocketAddr) -> bool {
    addr.ip().is_loopback() || audioshare_host_engine::is_usb_subnet_ip(addr.ip())
}

/// Validates a warm-standby LAN Wi-Fi fallback target for USB -> Wi-Fi
/// cord-pull failover.
///
/// Rejects port `0`, loopback (`127.0.0.1` / `::1`), unspecified, multicast,
/// broadcast, and link-local addresses so failover never loops back onto a dead
/// ADB reverse tunnel.
#[inline]
pub fn plan_usb_to_wifi_failover_target(wifi_fallback: SocketAddr) -> Option<SocketAddr> {
    if wifi_fallback.port() == 0 {
        return None;
    }
    let ip = wifi_fallback.ip();
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return None;
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_broadcast() || v4.is_link_local() {
                return None;
            }
        }
        IpAddr::V6(v6) => {
            if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                return None;
            }
        }
    }
    Some(wifi_fallback)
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
    // Send a best-effort BYE on the departing socket only when handing off to a
    // different target (e.g. Wi-Fi <-> USB). Same-target Wi-Fi rebinds rely on
    // `HostEngine::evict_same_ip_stale_ports` to replace the old port without
    // evicting the client or resetting host governors.
    // Skip BYE when departing from a USB ADB loopback bridge (dead tunnel).
    if staged_handoff_target.is_some_and(|target| target != *effective_server_addr) {
        if let Some(old_sock) = departing_socket {
            if !(*usb_link && effective_server_addr.ip().is_loopback()) {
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
            // Preserve `*configured_floor` (the user's Wi-Fi floor) so a subsequent
            // USB -> Wi-Fi failover restores it; USB mode always enforces USB_ADAPTIVE_MIN_SUBFRAMES.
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

/// Maximum number of retries after a failed UDP bind for a staged USB handoff
/// target so transient socket errors recover without spinning indefinitely.
pub(super) const STAGED_HANDOFF_MAX_RETRIES: u8 = 3;

/// Cooldown between retry attempts of a failed staged USB handoff bind so
/// persistent socket errors never hot-spin the RX loop.
pub(super) const STAGED_HANDOFF_RETRY_COOLDOWN: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StagedHandoffRetry {
    retries_used: u8,
    rebind_seq: u32,
    target: SocketAddr,
    retry_after: Instant,
}

/// Restores a failed `staged_handoff_target` back into `pending_rebind_target`
/// (only if no newer target has been staged) under a bounded retry budget and
/// cooldown. Returns `true` if a retry was scheduled.
pub(super) fn on_staged_handoff_bind_failed(
    staged_handoff_target: Option<SocketAddr>,
    rebind_seq: u32,
    pending_rebind_target: &Mutex<Option<SocketAddr>>,
    retry_state: &mut Option<StagedHandoffRetry>,
    now: Instant,
) -> bool {
    let Some(target) = staged_handoff_target else {
        return false;
    };
    let prev_retries = match *retry_state {
        Some(prev) if prev.target == target && prev.rebind_seq == rebind_seq => prev.retries_used,
        _ => 0,
    };
    if prev_retries >= STAGED_HANDOFF_MAX_RETRIES {
        *retry_state = None;
        return false;
    }
    let next_retries = prev_retries + 1;
    *retry_state = Some(StagedHandoffRetry {
        retries_used: next_retries,
        rebind_seq,
        target,
        retry_after: now + STAGED_HANDOFF_RETRY_COOLDOWN,
    });
    let mut guard = pending_rebind_target
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(target);
    }
    true
}

/// Clears any pending staged-handoff retry state after a successful rebind.
#[inline]
pub(super) fn on_staged_handoff_bind_succeeded(retry_state: &mut Option<StagedHandoffRetry>) {
    *retry_state = None;
}

/// Returns whether a direct-UDP USB route error may initiate a fresh
/// USB -> Wi-Fi failover attempt on this RX loop pass.
///
/// Suppresses hot-spinning while a prior failed bind is already waiting on
/// `STAGED_HANDOFF_RETRY_COOLDOWN` (`retry_state.is_some()`) or after the
/// retry budget (`STAGED_HANDOFF_MAX_RETRIES`) has been exhausted for the
/// current route-error episode (`failover_exhausted`).
#[inline]
pub(super) fn should_trigger_usb_route_error_failover(
    has_wifi_fallback: bool,
    usb_link: bool,
    consecutive_send_route_errors: u32,
    retry_state: Option<StagedHandoffRetry>,
    failover_exhausted: bool,
) -> bool {
    has_wifi_fallback
        && usb_link
        && consecutive_send_route_errors >= 1
        && retry_state.is_none()
        && !failover_exhausted
}

/// Returns whether the output reopen lifecycle (`finish_output_reopen!`,
/// hardware delay reset, and immediate feedback) should run for a reopen
/// attempt: true only when a previous stream was torn down or a new stream
/// actually opened.
#[inline]
pub(super) fn should_run_output_reopen_lifecycle(had_stream: bool, opened: bool) -> bool {
    had_stream || opened
}

/// Discards stale departing-link loss/FEC/PLC/late-drop counters and cached
/// permille rates on a successful UDP socket rebind or transport failover so
/// the first 500 ms feedback window on the new transport starts clean.
#[inline]
pub(crate) fn reset_rx_loss_window_on_rebind(loss_window: &mut LossWindow) {
    loss_window.reset();
}

/// Discards stale departing-link OWD/jitter/gradient accumulators and timestamp
/// references on a successful UDP socket rebind or transport failover so
/// post-rebind feedback and first-packet OWD/scan_shield start clean.
#[inline]
pub(crate) fn reset_rx_owd_tracker_on_rebind(owd_tracker: &mut OwdTracker) {
    owd_tracker.reset();
}

/// Discards stale departing-link RFC3550 jitter EWMA and telemetry gauge on a
/// successful UDP socket rebind or transport failover so Wi-Fi jitter cannot
/// re-pin a USB cushion or skew Gaming mode effective delay.
#[inline]
pub(crate) fn reset_rx_jitter_on_rebind(
    jitter_estimate_us: &mut f32,
    network_jitter_us: &AtomicU32,
) {
    *jitter_estimate_us = 0.0;
    network_jitter_us.store(0, Ordering::Relaxed);
}

/// Returns `true` when a previously failed staged handoff target is ready to
/// be retried after its cooldown deadline.
#[inline]
pub(super) fn is_staged_handoff_retry_due(
    retry_state: Option<StagedHandoffRetry>,
    now: Instant,
) -> bool {
    match retry_state {
        Some(state) => now >= state.retry_after,
        None => false,
    }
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
    fb.echo_tx_timestamp_us = 0;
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

/// Initial delay (ms) between silence-blackout or route-error UDP socket rebinds.
pub(crate) const REBIND_BACKOFF_INITIAL_MS: u64 = 3_000;

/// Maximum delay (ms) between silence-blackout or route-error UDP socket rebinds.
pub(crate) const REBIND_BACKOFF_MAX_MS: u64 = 60_000;

/// Initial delay between silence-blackout or route-error UDP socket rebinds.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const REBIND_BACKOFF_INITIAL: Duration = Duration::from_millis(REBIND_BACKOFF_INITIAL_MS);

/// Maximum delay between silence-blackout or route-error UDP socket rebinds.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const REBIND_BACKOFF_MAX: Duration = Duration::from_millis(REBIND_BACKOFF_MAX_MS);

/// Initial interval (ms) for capability probes during sustained silence blackout.
pub(crate) const BLACKOUT_PROBE_INTERVAL_INITIAL_MS: u64 = 150;

/// Maximum interval (ms) for capability probes during sustained silence blackout.
pub(crate) const BLACKOUT_PROBE_INTERVAL_MAX_MS: u64 = 5_000;

/// Pure, deterministic, overflow-free exponential backoff state machine backed
/// by `u64` milliseconds.
///
/// Tracks consecutive failed attempts and computes `min(base_ms * 2^attempts, cap_ms)`
/// using saturating arithmetic so it can never overflow `u32`, `u64`, or `Duration`.
/// Shared by silence-blackout/route-error UDP rebinds (Wave 2 `lib.rs`) and
/// `AdbTcpClientBridge` supervisor reconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RebindBackoff {
    base_ms: u64,
    cap_ms: u64,
    consecutive_attempts: u32,
}

impl RebindBackoff {
    /// Creates a backoff state machine starting at `base_ms` and capped at `cap_ms`.
    /// Enforces `cap_ms >= base_ms` so the invariant always holds.
    #[inline]
    pub(crate) const fn new(base_ms: u64, cap_ms: u64) -> Self {
        let normalized_cap = if cap_ms < base_ms { base_ms } else { cap_ms };
        Self {
            base_ms,
            cap_ms: normalized_cap,
            consecutive_attempts: 0,
        }
    }

    /// Default backoff for UDP silence-blackout and route-error rebinds (3 s -> 60 s).
    #[inline]
    pub(crate) const fn default_blackout() -> Self {
        Self::new(REBIND_BACKOFF_INITIAL_MS, REBIND_BACKOFF_MAX_MS)
    }

    /// Default backoff for capability probes during sustained silence blackout (150 ms -> 5 s).
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) const fn default_capability_probe() -> Self {
        Self::new(
            BLACKOUT_PROBE_INTERVAL_INITIAL_MS,
            BLACKOUT_PROBE_INTERVAL_MAX_MS,
        )
    }

    /// Returns the number of consecutive backoff steps taken since creation or last `reset()`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) const fn consecutive_attempts(&self) -> u32 {
        self.consecutive_attempts
    }

    /// Computes the current backoff delay in milliseconds without advancing state.
    #[inline]
    pub(crate) const fn current_delay_ms(&self) -> u64 {
        let shift = if self.consecutive_attempts > 63 {
            63
        } else {
            self.consecutive_attempts
        };
        let scaled = if self.base_ms == 0 || shift == 0 {
            self.base_ms
        } else if shift > self.base_ms.leading_zeros() {
            u64::MAX
        } else {
            self.base_ms << shift
        };
        if scaled > self.cap_ms {
            self.cap_ms
        } else {
            scaled
        }
    }

    /// Computes the current backoff delay as a `Duration` without advancing state.
    #[inline]
    pub(crate) const fn current_delay(&self) -> Duration {
        Duration::from_millis(self.current_delay_ms())
    }

    /// Returns the current backoff delay in milliseconds and saturating-increments
    /// `consecutive_attempts`.
    #[inline]
    pub(crate) fn next_delay_ms(&mut self) -> u64 {
        let delay = self.current_delay_ms();
        self.consecutive_attempts = self.consecutive_attempts.saturating_add(1);
        delay
    }

    /// Returns the current backoff delay as a `Duration` and saturating-increments
    /// `consecutive_attempts`.
    #[inline]
    pub(crate) fn next_delay(&mut self) -> Duration {
        Duration::from_millis(self.next_delay_ms())
    }

    /// Resets the backoff state after packet receipt or a successful reconnect.
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.consecutive_attempts = 0;
    }

    /// Returns the bounded capability probe interval (ms) during a sustained
    /// silence blackout, scaled by `self.consecutive_attempts` from 150 ms up to
    /// 5_000 ms without mutating `self`.
    #[inline]
    pub(crate) const fn probe_interval_ms_during_blackout(&self) -> u64 {
        let probe = Self {
            base_ms: BLACKOUT_PROBE_INTERVAL_INITIAL_MS,
            cap_ms: BLACKOUT_PROBE_INTERVAL_MAX_MS,
            consecutive_attempts: self.consecutive_attempts,
        };
        probe.current_delay_ms()
    }

    /// Returns the bounded capability probe interval during a sustained silence
    /// blackout as a `Duration` without mutating `self`.
    #[inline]
    pub(crate) const fn probe_interval_during_blackout(&self) -> Duration {
        Duration::from_millis(self.probe_interval_ms_during_blackout())
    }
}

#[cfg(test)]
mod rebind_backoff_tests {
    use super::*;

    #[test]
    fn blackout_backoff_doubles_to_cap_and_resets() {
        let mut backoff = RebindBackoff::default_blackout();
        assert_eq!(backoff.consecutive_attempts(), 0);
        assert_eq!(backoff.current_delay(), REBIND_BACKOFF_INITIAL);

        let expected_ms = [3_000, 6_000, 12_000, 24_000, 48_000, 60_000, 60_000];
        for (idx, &expected) in expected_ms.iter().enumerate() {
            assert_eq!(backoff.consecutive_attempts(), idx as u32);
            assert_eq!(backoff.next_delay_ms(), expected);
        }
        assert_eq!(backoff.current_delay(), REBIND_BACKOFF_MAX);

        backoff.reset();
        assert_eq!(backoff.consecutive_attempts(), 0);
        assert_eq!(backoff.current_delay_ms(), REBIND_BACKOFF_INITIAL_MS);
    }

    #[test]
    fn blackout_capability_probe_interval_is_bounded() {
        let mut backoff = RebindBackoff::default_blackout();
        let expected_ms = [150, 300, 600, 1_200, 2_400, 4_800, 5_000, 5_000];
        for &expected in &expected_ms {
            assert_eq!(backoff.probe_interval_ms_during_blackout(), expected);
            assert_eq!(
                backoff.probe_interval_during_blackout(),
                Duration::from_millis(expected)
            );
            let _ = backoff.next_delay_ms();
        }
        backoff.reset();
        assert_eq!(
            backoff.probe_interval_ms_during_blackout(),
            BLACKOUT_PROBE_INTERVAL_INITIAL_MS
        );

        let mut probe_only = RebindBackoff::default_capability_probe();
        assert_eq!(probe_only.next_delay_ms(), 150);
        assert_eq!(probe_only.next_delay_ms(), 300);
    }

    #[test]
    fn backoff_handles_extreme_values_without_overflow() {
        let mut backoff = RebindBackoff::new(u64::MAX / 2, u64::MAX);
        assert_eq!(backoff.next_delay_ms(), u64::MAX / 2);
        assert_eq!(backoff.next_delay_ms(), u64::MAX - 1);
        assert_eq!(backoff.next_delay_ms(), u64::MAX);

        let mut cap_below_base = RebindBackoff::new(5_000, 1_000);
        assert_eq!(cap_below_base.next_delay_ms(), 5_000);
        assert_eq!(cap_below_base.next_delay_ms(), 5_000);
    }

    #[test]
    fn backoff_does_not_interfere_with_staged_handoff_retry() {
        let now = Instant::now();
        let target: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let mut retry_state = Some(StagedHandoffRetry {
            retries_used: 1,
            rebind_seq: 42,
            target,
            retry_after: now + STAGED_HANDOFF_RETRY_COOLDOWN,
        });
        let snapshot = retry_state;

        let mut backoff = RebindBackoff::default_blackout();
        let _ = backoff.next_delay();
        let _ = backoff.next_delay();
        backoff.reset();

        assert_eq!(retry_state, snapshot);
        on_staged_handoff_bind_succeeded(&mut retry_state);
        assert!(retry_state.is_none());
    }
}

#[cfg(kani)]
mod kani_rebind_backoff_proofs {
    use super::*;

    #[kani::proof]
    fn kani_rebind_backoff_bounded_and_no_overflow() {
        let base_ms: u64 = kani::any();
        let cap_ms: u64 = kani::any();
        let attempts: u32 = kani::any();
        kani::assume(cap_ms >= base_ms);

        let backoff = RebindBackoff {
            base_ms,
            cap_ms,
            consecutive_attempts: attempts,
        };
        let delay_ms = backoff.current_delay_ms();
        assert!(delay_ms >= base_ms);
        assert!(delay_ms <= cap_ms);

        // Concrete totality check: `Duration::from_millis` handles `u64::MAX` without overflow.
        let max_backoff = RebindBackoff::new(u64::MAX, u64::MAX);
        assert!(max_backoff.current_delay() == Duration::from_millis(u64::MAX));
    }

    #[kani::proof]
    fn kani_rebind_backoff_monotonic_up_to_cap() {
        let base_ms: u64 = kani::any();
        let cap_ms: u64 = kani::any();
        let attempts: u32 = kani::any();
        kani::assume(cap_ms >= base_ms);

        let mut backoff = RebindBackoff {
            base_ms,
            cap_ms,
            consecutive_attempts: attempts,
        };
        let d1 = backoff.next_delay_ms();
        let d2 = backoff.next_delay_ms();
        let d3 = backoff.current_delay_ms();

        assert!(d1 >= base_ms && d1 <= cap_ms);
        assert!(d2 >= d1 && d2 <= cap_ms);
        assert!(d3 >= d2 && d3 <= cap_ms);
        assert!(backoff.consecutive_attempts() >= attempts);
    }

    #[kani::proof]
    fn kani_rebind_backoff_reset_clears_state() {
        let base_ms: u64 = kani::any();
        let cap_ms: u64 = kani::any();
        let attempts: u32 = kani::any();

        let mut backoff = RebindBackoff::new(base_ms, cap_ms);
        backoff.consecutive_attempts = attempts;
        let _ = backoff.next_delay_ms();
        backoff.reset();

        assert!(backoff.consecutive_attempts() == 0);
        assert!(backoff.current_delay_ms() == base_ms);
    }

    #[kani::proof]
    fn kani_rebind_backoff_blackout_probe_bounded() {
        let attempts: u32 = kani::any();
        let mut backoff = RebindBackoff::default_blackout();
        backoff.consecutive_attempts = attempts;

        let p1 = backoff.probe_interval_ms_during_blackout();
        assert!(p1 >= BLACKOUT_PROBE_INTERVAL_INITIAL_MS);
        assert!(p1 <= BLACKOUT_PROBE_INTERVAL_MAX_MS);

        let _ = backoff.next_delay_ms();
        let p2 = backoff.probe_interval_ms_during_blackout();
        assert!(p2 >= p1);
        assert!(p2 <= BLACKOUT_PROBE_INTERVAL_MAX_MS);
    }

    #[kani::proof]
    fn kani_rebind_backoff_does_not_interfere_with_staged_handoff_retry() {
        let mut backoff = RebindBackoff::default_blackout();
        let mut retry_state: Option<StagedHandoffRetry> = None;

        let attempts: u32 = kani::any();
        backoff.consecutive_attempts = attempts;
        let _ = backoff.next_delay_ms();
        backoff.reset();

        assert!(retry_state.is_none());
        on_staged_handoff_bind_succeeded(&mut retry_state);
        assert!(retry_state.is_none());
        assert!(backoff.consecutive_attempts() == 0);
    }
}

#[cfg(test)]
mod r2_t01_tests {
    use super::*;

    #[test]
    fn build_post_rebind_feedback_clears_echo_tx_timestamp_us() {
        let fb = ClientFeedbackPacket {
            echo_tx_timestamp_us: 0x1234_5678,
            jitter_p95_us: 9_500,
            ..Default::default()
        };
        let mut feedback_seq = 10u32;
        let encoded = build_post_rebind_feedback(
            fb,
            &mut feedback_seq,
            true,
            false,
            2,
            6.0,
            0.0,
            0,
            0,
            None,
        );
        let decoded = ClientFeedbackPacket::decode_verified(&encoded, None)
            .expect("encoded feedback packet must decode");
        assert_eq!(decoded.echo_tx_timestamp_us, 0);
        assert_eq!(decoded.jitter_p95_us, 0);
    }

    #[test]
    fn reset_rx_jitter_on_rebind_clears_jitter_and_prevents_usb_repin() {
        let now = Instant::now();
        let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, now);
        // Simulate high Wi-Fi jitter before handoff.
        rx.usb_link = false;
        rx.last_pkt_subframe_count = 2;
        rx.jitter_estimate_us = 25_000.0;
        rx.adaptive_wifi_subframes = 18.0;
        let network_jitter_us = AtomicU32::new(25_000);

        // Execute Wi-Fi -> USB handoff.
        let mut config_addr: SocketAddr = "192.168.1.10:5000".parse().unwrap();
        let mut effective_addr = config_addr;
        let active_addr = Mutex::new(config_addr);
        let usb_target: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        execute_udp_rebind(
            None,
            Some(usb_target),
            &mut config_addr,
            &mut effective_addr,
            &active_addr,
            &mut rx.usb_link,
            &mut rx.configured_floor,
            rx.last_pkt_subframe_count,
            &mut rx.initial_wifi_floor,
            &mut rx.adaptive_wifi_subframes,
            None,
            1,
            |_| Ok(()),
        )
        .expect("USB rebind succeeds");

        reset_rx_loss_window_on_rebind(&mut rx.loss_window);
        reset_rx_owd_tracker_on_rebind(&mut rx.owd_tracker);
        reset_rx_jitter_on_rebind(&mut rx.jitter_estimate_us, &network_jitter_us);

        assert!(rx.usb_link);
        assert_eq!(rx.jitter_estimate_us, 0.0);
        assert_eq!(network_jitter_us.load(Ordering::Relaxed), 0);

        // First post-handoff USB packet with clean timing must not re-pin to 12.0 sf.
        // Start from the USB floor (6.0 sf) to verify proactive_floor does not lift it.
        rx.adaptive_wifi_subframes = USB_ADAPTIVE_MIN_SUBFRAMES;
        rx.observe_packet_timing(10_000, 10_000, true, false, 0.0, now, true);
        rx.observe_packet_timing(15_000, 15_000, true, false, 0.0, now, true);
        assert!(
            rx.adaptive_wifi_subframes < 12.0,
            "first post-handoff USB packet must not re-pin cushion to 12.0 sf, got {}",
            rx.adaptive_wifi_subframes
        );
    }

    #[test]
    fn test_ce_rebind_02_same_target_wifi_rebind_does_not_send_bye() {
        let host_sock = UdpSocket::bind("127.0.0.1:0").expect("bind host");
        host_sock
            .set_read_timeout(Some(Duration::from_millis(80)))
            .unwrap();
        let host_addr = host_sock.local_addr().unwrap();
        let old_sock = UdpSocket::bind("127.0.0.1:0").expect("bind old");

        let mut cfg_addr = host_addr;
        let mut eff_addr = host_addr;
        let active_addr = Mutex::new(host_addr);
        let mut usb_link = false;
        let mut cfg_floor = 6.0f32;
        let mut init_floor = 6.0f32;
        let mut cur_target = 6.0f32;

        execute_udp_rebind(
            Some(&old_sock),
            None,
            &mut cfg_addr,
            &mut eff_addr,
            &active_addr,
            &mut usb_link,
            &mut cfg_floor,
            2,
            &mut init_floor,
            &mut cur_target,
            None,
            1,
            |_| Ok(()),
        )
        .expect("rebind succeeds");

        let mut buf = [0u8; 64];
        assert!(
            host_sock.recv_from(&mut buf).is_err(),
            "same-target Wi-Fi rebind (staged_handoff_target=None) must not send ASULBYE1"
        );

        // Passing Some(host_addr) matching effective_server_addr must also skip BYE.
        execute_udp_rebind(
            Some(&old_sock),
            Some(host_addr),
            &mut cfg_addr,
            &mut eff_addr,
            &active_addr,
            &mut usb_link,
            &mut cfg_floor,
            2,
            &mut init_floor,
            &mut cur_target,
            None,
            2,
            |_| Ok(()),
        )
        .expect("same-target Some rebind succeeds");
        assert!(
            host_sock.recv_from(&mut buf).is_err(),
            "same-target rebind (staged_handoff_target=Some(effective_server_addr)) must not send ASULBYE1"
        );
    }
}
