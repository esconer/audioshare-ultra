//! Host control plane: client registry, loss/probe/BT governors, FEC & datagram planning,
//! and `ASULCTR3`/`ASULHST3`/`ASULBYE1` packet helpers.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use audioshare_protocol::crypto::{CipherSuite, SessionKey};
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lpc_red_subframe, QualityProfile, ADPCM_FEC_BYTES,
    MAX_LPC_RED_BYTES,
};
use audioshare_protocol::opus_codec::{OpusFrameSize, OpusStreamEncoder, MAX_OPUS_SUBFRAME_BYTES};
use audioshare_protocol::wire::{
    local_supported_caps, negotiate_capabilities, negotiate_cipher_suite,
    pack_datagram_with_capabilities, CapabilityPacket, CodecMode, FeedbackReplayWindow,
    HostStatePacket, NowPlayingPacket, StreamPreset, WireHeader, CAPABILITY_LEN,
    CAP_EXT_NEGOTIATION, HEADER_LEN,
    HOST_STATE_LEN, MAC_TAG_LEN,
};
#[cfg(test)]
use audioshare_protocol::wire::LOCAL_SUPPORTED_CAPS;
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_STEREO_SAMPLES};

use crate::telemetry::HostTelemetry;
use crate::HostEngine;

#[path = "udp_batch_tx.rs"]
pub(crate) mod udp_batch_tx;
use udp_batch_tx::{send_single, UdpBatchTx};

pub(crate) const CONTROL_MAGIC_HELLO: &[u8; 8] = b"ASULTRA1";
/// Goodbye datagram emitted by a registered client or `AdbUsbWatcher` when
/// disconnecting or switching transports (Wi-Fi <-> USB) so `HostEngine`
/// evicts that exact known `src_addr` immediately instead of stalling for 10 s.
pub(crate) const CONTROL_MAGIC_BYE: &[u8; 8] = b"ASULBYE1";

/// Drop an idle warm Tier-0 Opus encoder after 15 s of spotless lossless audio.
pub(crate) const OPUS_WARM_IDLE_COOLDOWN: Duration = Duration::from_secs(15);
/// Hard cap on tracked clients. `active_clients_count` is a `u8`, so an
/// unbounded map would silently wrap to 0 at 256 clients and disable the
/// virtual-speaker guard in the middle of a live stream. New peers are
/// rejected at capacity; existing clients are never evicted to make room.
pub(crate) const MAX_CONNECTED_CLIENTS: usize = 32;

/// Smart Auto selects compressed audio above this reported loss.
pub(crate) const SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE: u16 = 45;
/// Above this loss Smart Auto also drops to 4-subframe (10 ms) stability
/// framing. Escalating from 2 sf to 4 sf additionally requires two consecutive
/// high-loss feedback windows (see [`HighLossWindowGate`]); one Wi-Fi scan-like
/// spike must not immediately change the packetization.
pub(crate) const SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE: u16 = 120;
/// Above this loss even the 2.4 GHz stability framing steps down to the
/// 96 kbps rung. 200 permille = 20% packet loss.
pub(crate) const CRITICAL_LOSS_THRESHOLD_PERMILLE: u16 = 200;
/// Above this sustained loss (25%), 10 ms Opus RED widens strides from `(1, 4)`
/// to `(2, 6)` to decorrelate both redundancy copies across 5-6 packet bursts
/// without regressing low-latency 5 ms links.
pub(crate) const EXTREME_LOSS_STRIDE_THRESHOLD_PERMILLE: u16 = 250;
/// Severe/slow networks (above 28% loss) no longer drop to a 64 kbps survival
/// rung. Exact [P-1]/[P-2] Opus RED still fits at the floors below, so the
/// stability ladder keeps audio continuous without the audible 64 kbps floor.
pub(crate) const SEVERE_LOSS_THRESHOLD_PERMILLE: u16 = 280;
/// Smart Auto's compressed Opus floor. Four 2.5 ms subframes at 160 kbps pack
/// into ~212 B (4 B RED header + 4 x (1 B length + 51 B tagged Opus payload))
/// inside the 255 B `OpusRedHistory` slot, leaving ~43 B of headroom while
/// preserving clean 2.5 ms CELT transient resolution.
pub(crate) const SMART_AUTO_OPUS_FLOOR_KBPS: u16 = 160;
/// Quiet duration before Smart DTX tears down the encoder and parks clients
/// (1200 x 2.5 ms = 3.0 s) so natural movie/dialogue pauses never chop whispers.
pub(crate) const SMART_DTX_SILENT_SUBFRAMES: u32 = 1200;
/// Floor for the explicit 2.4 GHz stability profile under severe loss.
pub(crate) const MAX_STABILITY_OPUS_FLOOR_KBPS: u16 = 96;
/// Consecutive ~500 ms feedback windows above
/// [`SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE`] required before Smart Auto may
/// escalate from 5 ms (2 sf) to 10 ms (4 sf) framing.
pub(crate) const SMART_AUTO_HIGH_LOSS_ESCALATION_WINDOWS: u8 = 2;
/// Single-window severe FEC threshold (45%, ~225 ms lost inside a 500 ms
/// feedback window) that bypasses the 2-window scan delay and arms 10 ms (4 sf)
/// stability framing on the very first report. Keeping this above ~105-200 ms
/// Android Wi-Fi background scan stalls (~210-400‰) stops single isolated OS
/// scans from jumping straight to 10 ms framing after the scan already cleared.
pub(crate) const SMART_AUTO_SEVERE_ESCALATION_PERMILLE: u16 = 450;
/// Minimum spacing between distinct ~500 ms feedback observations. 350 ms
/// collapses multi-client bursts inside one window without dropping a single
/// client's 500 ms heartbeat that arrives a few ms early due to Wi-Fi jitter.
pub(crate) const SMART_AUTO_FEEDBACK_WINDOW: Duration = Duration::from_millis(350);
/// Minimum interval between Opus encoder recreation attempts after a genuine
/// creation/encode failure. One attempt per 2 s instead of one per 2.5 ms TX
/// tick (200 Hz) keeps recovery bounded while still healing transient errors.
pub(crate) const OPUS_ENCODER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Grace window during which a newcomer joining an already-active multi-peer
/// session cannot override the host's quality profile or target bitrate.
pub(crate) const JOIN_PROFILE_OVERRIDE_GRACE: Duration = Duration::from_secs(2);
/// Grace window after a host-side or peer-initiated `ASULHST3` state change
/// during which stale in-flight 2 s periodic `40`/`41` heartbeats cannot
/// mutate `host_gaming_lock` or `stream_preset`.
pub(crate) const LEGACY_GAMING_LOCK_SUPPRESS_WINDOW: Duration = Duration::from_millis(2500);
/// Any loss above 0.5% immediately steps back from 24-bit Master to 16-bit
/// Lossless (zero-click, identical CodecMode::StudioLosslessLpc & 0 ms lookahead).
pub(crate) const SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE: u16 = 5;
/// Clean dwell required in Opus `<= 120‰` (`224k/320k sf=2`) before Smart Auto
/// may probe back into 16-bit `StudioLosslessLpc` when `fast_collapses == 0`.
pub(crate) const SMART_AUTO_PROBE_DWELL: Duration = Duration::from_secs(15);
/// Doubled clean dwell required before re-probing Lossless once at least one
/// fast collapse has been observed (`fast_collapses >= 1`), slowing down
/// re-probes before the 2nd collapse engages the 300 s lockout.
pub(crate) const SMART_AUTO_PROBE_DWELL_BACKOFF: Duration = Duration::from_secs(30);
/// Collapse out of Lossless back into Opus faster than this indicates the
/// Wi-Fi link cannot sustain lossless airtime (covers real-device 7.7s/11.7s/15.1s collapses).
pub(crate) const SMART_AUTO_FAST_COLLAPSE_WINDOW: Duration = Duration::from_secs(25);
/// Consecutive fast (`< 25 s`) collapses before engaging the Lossless lockout.
pub(crate) const SMART_AUTO_LOCKOUT_COLLAPSE_COUNT: u8 = 2;
/// Duration Smart Auto stays pinned to Opus (`release_floor = 46‰`) after
/// repeated fast collapses out of Lossless.
pub(crate) const SMART_AUTO_LOSSLESS_LOCKOUT: Duration = Duration::from_secs(300);
/// Clean Lossless hold required to clear the fast-collapse counter and re-enable
/// opportunistic `pair_fec`.
pub(crate) const SMART_AUTO_COLLAPSE_RESET_AFTER: Duration = Duration::from_secs(60);
/// Floor passed to [`LossGovernor::update_with_floor`] while the probe dwell or
/// Lossless lockout is active so the governor holds at `Opus 256k/320k sf=2`
/// without stamping `last_release_at`.
pub(crate) const SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE: u16 = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 1;
/// Keep compressed mode for this long after the last high-loss report. A 12 s
/// base hold (backing off 12 -> 36 -> 90 s on repeat dips) prevents SmartAuto
/// from flapping back into Lossless every time Wi-Fi regains a bar for a few
/// seconds.
pub(crate) const SMART_AUTO_LOSS_HOLD: Duration = Duration::from_secs(12);
/// Release pace after the hold expires. The estimate steps down by this much
/// at most once per interval, so a 130 permille report walks
/// Tier 2 -> Tier 1 -> Tier 0 instead of jumping back to lossless in one
/// feedback tick and immediately re-congesting the link.
pub(crate) const SMART_AUTO_RELEASE_STEP_PERMILLE: u16 = 25;
pub(crate) const SMART_AUTO_RELEASE_INTERVAL: Duration = Duration::from_millis(500);
/// A loss report within this window of a release below threshold is the
/// periodic-flapping pattern seen on fluctuating Wi-Fi links and periodic
/// ~25-70 s Android Wi-Fi background scans; it escalates the hold window
/// (12 -> 36 -> 90 s) instead of re-using the base 12 s every time.
pub(crate) const SMART_AUTO_RELEASE_REARM_WINDOW: Duration = Duration::from_secs(75);
/// Continuous sub-threshold operation this long clears an escalated hold.
pub(crate) const SMART_AUTO_HOLD_RESET_AFTER: Duration = Duration::from_secs(90);
/// Ceiling for the escalated hold window (12 -> 36 -> 90 s).
pub(crate) const SMART_AUTO_MAX_HOLD_SECS: u64 = 90;

/// Deadband (ms) inside which small downstream delay fluctuations are ignored
/// and the consecutive hysteresis streak is reset.
pub(crate) const GROUP_DELAY_HYST_DEADBAND_MS: u16 = 2;
/// Jump threshold (ms) at or above which downstream delay snaps immediately
/// without waiting for consecutive confirmation ticks.
pub(crate) const GROUP_DELAY_HYST_SNAP_MS: u16 = 6;
/// Consecutive ticks in the same direction (within `3..=5` ms) required to
/// publish a new downstream delay value.
pub(crate) const GROUP_DELAY_HYST_CONFIRM_TICKS: u8 = 3;

/// Pure, zero-allocation hysteresis step for `max_client_downstream_delay_ms`.
///
/// Returns `(next_published_ms, next_signed_streak)`:
/// - `raw_max == 0` -> `(0, 0)` (immediate reset when all clients mute/disconnect).
/// - `published == 0` -> `(raw_max, 0)` (immediate first-client acquisition).
/// - `|raw_max - published| >= 6` -> `(raw_max, 0)` (immediate snap on large jump).
/// - `|raw_max - published| <= 2` -> `(published, 0)` (deadband absorbs noise).
/// - `3..=5` ms -> increment signed streak in direction `+1`/`-1` (reversing
///   direction resets streak to `±1`). Once `streak.unsigned_abs() >= 3`, publish
///   `raw_max` and reset streak to `0`.
#[inline]
pub(crate) fn step_group_delay_hysteresis(
    published: u16,
    raw_max: u16,
    streak: i8,
) -> (u16, i8) {
    if raw_max == 0 {
        return (0, 0);
    }
    if published == 0 {
        return (raw_max, 0);
    }
    let diff = raw_max as i32 - published as i32;
    let abs_diff = diff.unsigned_abs() as u16;
    if abs_diff >= GROUP_DELAY_HYST_SNAP_MS {
        return (raw_max, 0);
    }
    if abs_diff <= GROUP_DELAY_HYST_DEADBAND_MS {
        return (published, 0);
    }
    let dir: i8 = if diff > 0 { 1 } else { -1 };
    let next_streak = if (dir > 0 && streak > 0) || (dir < 0 && streak < 0) {
        streak.saturating_add(dir)
    } else {
        dir
    };
    if next_streak.unsigned_abs() >= GROUP_DELAY_HYST_CONFIRM_TICKS {
        (raw_max, 0)
    } else {
        (published, next_streak)
    }
}

/// Zero-cost monotonic clock abstraction so production runs on `Instant` while
/// Kani harnesses execute the exact same governor logic on `Duration` offsets
/// with zero `unsafe` and zero `clock_gettime` FFI calls.
pub(crate) trait GovernorClock: Copy + Ord + std::ops::Add<Duration, Output = Self> {
    fn saturating_duration_since(self, earlier: Self) -> Duration;
    fn saturating_add(self, duration: Duration) -> Self;
}

impl GovernorClock for Instant {
    #[inline]
    fn saturating_duration_since(self, earlier: Self) -> Duration {
        Instant::saturating_duration_since(&self, earlier)
    }

    #[inline]
    fn saturating_add(self, duration: Duration) -> Self {
        self.checked_add(duration).unwrap_or(self)
    }
}

impl GovernorClock for Duration {
    #[inline]
    fn saturating_duration_since(self, earlier: Self) -> Duration {
        self.saturating_sub(earlier)
    }

    #[inline]
    fn saturating_add(self, duration: Duration) -> Self {
        Duration::saturating_add(self, duration)
    }
}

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
/// (`hold_secs`) 12 -> 36 -> 90 s, so repeated oscillations progressively slow
/// the codec churn instead of recreating Opus at a fixed 12 s cadence. A long,
/// uninterrupted sub-threshold stretch (`SMART_AUTO_HOLD_RESET_AFTER`) clears
/// the back-off back to the base 12 s hold.
#[derive(Debug)]
pub(crate) struct LossGovernorGeneric<T> {
    pub(crate) value: u16,
    pub(crate) hold_until: T,
    pub(crate) last_step: T,
    /// Instant the estimate last crossed from compressed to sub-threshold.
    /// `None` while compressed or before the first release.
    pub(crate) last_release_at: Option<T>,
    /// Length of the current hold window in seconds (12 -> 36 -> 90).
    pub(crate) hold_secs: u64,
}

pub(crate) type LossGovernor = LossGovernorGeneric<Instant>;

impl<T: GovernorClock> LossGovernorGeneric<T> {
    pub(crate) fn new(now: T) -> Self {
        Self {
            value: 0,
            hold_until: now,
            last_step: now,
            last_release_at: None,
            hold_secs: SMART_AUTO_LOSS_HOLD.as_secs(),
        }
    }

    #[cfg(any(test, feature = "sim-internals"))]
    pub(crate) fn update(&mut self, raw: u16, now: T) -> u16 {
        self.update_with_floor(raw, 0, now)
    }

    /// Update the paced loss estimate with an optional `release_floor`.
    ///
    /// When `release_floor > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE` (46‰), the
    /// governor still steps down through compressed rungs (`160k sf4` ->
    /// `224k sf2` -> `256k/320k sf2`) without crossing into lossless or
    /// prematurely stamping `last_release_at`.
    pub(crate) fn update_with_floor(&mut self, raw: u16, release_floor: u16, now: T) -> u16 {
        if raw > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
            // Loss returned shortly after a release: that is the flapping
            // pattern the plain 12 s hold could not damp. Back the hold window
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
/// permitting `LossGovernor` to release below `46‰` (doubled to 30 s once
/// `fast_collapses >= 1`), suppresses 2-sf opportunistic `pair_fec` after a
/// `< 25 s` collapse out of Lossless, and engages a 300 s Lossless lockout
/// after 2 consecutive `< 25 s` collapses.
#[derive(Debug)]
pub(crate) struct SmartAutoProbeGateGeneric<T> {
    pub(crate) dwell_since: Option<T>,
    pub(crate) last_entered_lossless: Option<T>,
    pub(crate) last_tick: Option<T>,
    pub(crate) was_lossless: bool,
    pub(crate) fast_collapses: u8,
    pub(crate) lockout_until: Option<T>,
    pub(crate) suppress_pair_fec: bool,
}

pub(crate) type SmartAutoProbeGate = SmartAutoProbeGateGeneric<Instant>;

/// Worst active client p95 jitter threshold (12 ms) at or above which
/// `SmartAutoProbeGate` clears/pauses its clean dwell timer so Smart Auto does
/// not unlock `StudioLosslessLpc` in the middle of sustained AP clumping.
/// Strictly above typical clean Wi-Fi jitter (1-5 ms) and above
/// [`SMART_AUTO_4SF_CLEAN_RELEASE_MAX_JITTER_US`] (8 ms).
pub(crate) const SMART_AUTO_LOSSLESS_PROBE_MAX_JITTER_US: u16 = 12_000;

impl<T: GovernorClock> SmartAutoProbeGateGeneric<T> {
    pub(crate) fn new() -> Self {
        Self {
            dwell_since: None,
            last_entered_lossless: None,
            last_tick: None,
            was_lossless: false,
            fast_collapses: 0,
            lockout_until: None,
            suppress_pair_fec: false,
        }
    }

    /// Clear all probe-gate state. Returns `true` if a Lossless lockout was
    /// active and has just been cleared.
    pub(crate) fn reset(&mut self) -> bool {
        let cleared_lockout = self.lockout_until.take().is_some();
        self.dwell_since = None;
        self.last_entered_lossless = None;
        self.last_tick = None;
        self.was_lossless = false;
        self.fast_collapses = 0;
        self.suppress_pair_fec = false;
        cleared_lockout
    }

    /// Compute `release_floor` for [`LossGovernor::update_with_floor`] and
    /// return `(release_floor, lockout_expired)` (assuming low jitter).
    #[cfg(any(test, feature = "sim-internals"))]
    pub(crate) fn release_floor(
        &mut self,
        raw_loss_permille: u16,
        governor: &LossGovernorGeneric<T>,
        now: T,
    ) -> (u16, bool) {
        self.release_floor_with_jitter(raw_loss_permille, 0, governor, now)
    }

    /// Compute `release_floor` for [`LossGovernor::update_with_floor`] and
    /// return `(release_floor, lockout_expired)`, clearing/pausing probe dwell
    /// whenever `jitter_p95_us >= SMART_AUTO_LOSSLESS_PROBE_MAX_JITTER_US`.
    pub(crate) fn release_floor_with_jitter(
        &mut self,
        raw_loss_permille: u16,
        jitter_p95_us: u16,
        governor: &LossGovernorGeneric<T>,
        now: T,
    ) -> (u16, bool) {
        let mut lockout_expired = false;
        if let Some(until) = self.lockout_until {
            if now >= until {
                self.lockout_until = None;
                lockout_expired = true;
            }
        }
        self.sync_dwell_with_jitter(raw_loss_permille, jitter_p95_us, governor, now);
        if self.lockout_until.is_some() {
            return (SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE, lockout_expired);
        }
        if governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
            return (0, lockout_expired);
        }
        let required_dwell = if self.fast_collapses >= 1 {
            SMART_AUTO_PROBE_DWELL_BACKOFF
        } else {
            SMART_AUTO_PROBE_DWELL
        };
        let dwell_met = self
            .dwell_since
            .map(|since| now.saturating_duration_since(since) >= required_dwell)
            .unwrap_or(false);
        let floor = if dwell_met {
            0
        } else {
            SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE
        };
        (floor, lockout_expired)
    }

    /// Arm or clear `dwell_since` based on current governor state (assuming low jitter).
    #[cfg(feature = "sim-internals")]
    pub(crate) fn sync_dwell(
        &mut self,
        raw_loss_permille: u16,
        governor: &LossGovernorGeneric<T>,
        now: T,
    ) {
        self.sync_dwell_with_jitter(raw_loss_permille, 0, governor, now);
    }

    /// Arm or clear `dwell_since` based on current governor state and worst
    /// active client `jitter_p95_us`.
    pub(crate) fn sync_dwell_with_jitter(
        &mut self,
        raw_loss_permille: u16,
        jitter_p95_us: u16,
        governor: &LossGovernorGeneric<T>,
        now: T,
    ) {
        if governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            || raw_loss_permille > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            || governor.value > SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE
            || jitter_p95_us >= SMART_AUTO_LOSSLESS_PROBE_MAX_JITTER_US
            || now < governor.hold_until
        {
            self.dwell_since = None;
        } else {
            self.dwell_since.get_or_insert(now);
        }
    }

    /// Pause the active Lossless and dwell timers across a DTX silence gap so
    /// silent intervals do not count toward the 25 s fast-collapse window, the
    /// 60 s collapse-reset threshold, or the 15 s / 30 s probe dwell window.
    ///
    /// Note: `lockout_until` intentionally keeps ticking on wall-clock time
    /// across silence gaps (300 s cooldown design tradeoff).
    pub(crate) fn observe_dtx_silence(&mut self, now: T) {
        if let Some(prev) = self.last_tick {
            if now < prev {
                return;
            }
        }
        let delta = self
            .last_tick
            .map(|prev| now.saturating_duration_since(prev))
            .unwrap_or(Duration::ZERO);
        self.last_tick = Some(now);
        if self.was_lossless {
            if let Some(entered_at) = self.last_entered_lossless {
                self.last_entered_lossless = Some(entered_at.saturating_add(delta));
            }
        }
        if let Some(dwell_at) = self.dwell_since {
            self.dwell_since = Some(dwell_at.saturating_add(delta));
        }
    }

    /// Observe the final transmitted codec mode for `SmartAuto` Wi-Fi packets.
    /// Returns `true` when 2 consecutive `< 25 s` collapses engage the 300 s
    /// Lossless lockout.
    pub(crate) fn observe_tx_mode(
        &mut self,
        codec_mode: CodecMode,
        worst_loss_permille: u16,
        now: T,
    ) -> bool {
        self.observe_tx_mode_with_jitter(codec_mode, worst_loss_permille, false, now)
    }

    pub(crate) fn observe_tx_mode_with_jitter(
        &mut self,
        codec_mode: CodecMode,
        worst_loss_permille: u16,
        jitter_forced_exit: bool,
        now: T,
    ) -> bool {
        if let Some(prev) = self.last_tick {
            if now < prev {
                return false;
            }
        }
        self.last_tick = Some(now);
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
            // Off-BT jitter-forced Lossless exits (`jitter_forced_exit == true`)
            // still count as a collapse so 0%-loss high-jitter links cannot churn.
            if worst_loss_permille > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE || jitter_forced_exit {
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
                // Note: do NOT reset `fast_collapses` on a 25..60 s collapse;
                // only surviving >= SMART_AUTO_COLLAPSE_RESET_AFTER (60 s) in
                // Lossless clears `fast_collapses` (handled above). This stops
                // links with periodic Wi-Fi clumps from ping-ponging
                // Opus <-> Lossless indefinitely.
            }
        }
        false
    }

    #[inline]
    pub(crate) fn should_suppress_pair_fec(&self) -> bool {
        self.suppress_pair_fec
    }
}

#[inline]
pub(crate) fn reset_probe_gate(probe_gate: &mut SmartAutoProbeGate, reason: &str) {
    if probe_gate.reset() {
        audioshare_protocol::diagnostics::info(
            "host-tx",
            format!("lossless_lockout=cleared reason={}", reason),
        );
    }
}

#[cfg(any(test, feature = "sim-internals"))]
pub(crate) fn update_smart_auto_governor(
    raw_worst: u16,
    profile: QualityProfile,
    all_usb: bool,
    loss_governor: &mut LossGovernor,
    probe_gate: &mut SmartAutoProbeGate,
    now: Instant,
) {
    update_smart_auto_governor_with_jitter(
        raw_worst,
        0,
        profile,
        all_usb,
        loss_governor,
        probe_gate,
        now,
    );
}

pub(crate) fn update_smart_auto_governor_with_jitter(
    raw_worst: u16,
    jitter_p95_us: u16,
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
    let (release_floor, lockout_expired) =
        probe_gate.release_floor_with_jitter(raw_worst, jitter_p95_us, loss_governor, now);
    if lockout_expired {
        audioshare_protocol::diagnostics::info("host-tx", "lossless_lockout=cleared reason=expired");
    }
    loss_governor.update_with_floor(raw_worst, release_floor, now);
    probe_gate.sync_dwell_with_jitter(raw_worst, jitter_p95_us, loss_governor, now);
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
/// Sustained high p95 jitter with low packet loss (e.g. rhythmic Wi-Fi AP
/// clumping) also arms 4-subframe framing via `jitter_armed` after
/// [`SMART_AUTO_HIGH_JITTER_4SF_ESCALATION_WINDOWS`] consecutive feedback
/// windows at or above [`SMART_AUTO_HIGH_JITTER_4SF_THRESHOLD_US`].
///
/// Once armed, the gate stays armed while the governor's paced estimate still
/// reports high loss (its 12-90 s hold) or while jitter remains elevated, so
/// framing does not flap back to 5 ms prematurely.
/// Clean feedback threshold (`<= 15‰`) and consecutive window count (`12` = 6.0 s)
/// to step Smart Auto framing back from `Opus sf=4` to `Opus sf=2` after a roam
/// or storm recovery without waiting for `LossGovernor`'s 12 s hold + crawl,
/// while staying armed across multi-spike inter-spike gaps (e.g. 4 s).
pub(crate) const SMART_AUTO_4SF_CLEAN_RELEASE_PERMILLE: u16 = 15;
pub(crate) const SMART_AUTO_4SF_CLEAN_RELEASE_WINDOWS: u8 = 12;
pub(crate) const SMART_AUTO_4SF_CLEAN_RELEASE_MAX_JITTER_US: u16 = 8_000;
/// Worst active client p95 jitter threshold (45 ms) and consecutive feedback
/// window count (6 windows = ~3.0 s at 500 ms cadence) required to arm
/// `jitter_armed` (`Opus sf=4`) during sustained clumpy low-loss Wi-Fi.
/// Strictly above clean Wi-Fi jitter (1-5 ms) and above
/// [`SMART_AUTO_LOSSLESS_PROBE_MAX_JITTER_US`] (12 ms).
pub(crate) const SMART_AUTO_HIGH_JITTER_4SF_THRESHOLD_US: u16 = 45_000;
pub(crate) const SMART_AUTO_HIGH_JITTER_4SF_ESCALATION_WINDOWS: u8 = 6;

#[derive(Debug)]
pub(crate) struct HighLossWindowGate {
    pub(crate) consecutive_windows: u8,
    pub(crate) consecutive_jitter_windows: u8,
    pub(crate) consecutive_clean_windows: u8,
    pub(crate) armed: bool,
    pub(crate) jitter_armed: bool,
    pub(crate) last_observed_at: Option<Instant>,
}

impl HighLossWindowGate {
    pub(crate) fn new() -> Self {
        Self {
            consecutive_windows: 0,
            consecutive_jitter_windows: 0,
            consecutive_clean_windows: 0,
            armed: false,
            jitter_armed: false,
            last_observed_at: None,
        }
    }

    /// Feed one window's worst *raw* client report plus the governor's paced
    /// estimate (assuming low jitter). Returns whether 4-subframe framing is permitted.
    #[cfg(any(test, feature = "sim-internals"))]
    pub(crate) fn observe(&mut self, raw_loss_permille: u16, governed_loss_permille: u16, now: Instant) -> bool {
        self.observe_with_jitter(raw_loss_permille, governed_loss_permille, 0, now)
    }

    /// Feed one window's worst *raw* client report, the governor's paced
    /// estimate, and the worst active client's 95th-percentile jitter in
    /// microseconds. Returns whether 4-subframe framing is permitted.
    ///
    /// - High loss (`> 120‰`) arms `self.armed` after 2 consecutive windows
    ///   (or 1 window at `>= 450‰`).
    /// - Sustained severe AP-clump jitter (`>= 45_000 us`) arms `self.jitter_armed` after
    ///   6 consecutive windows even when raw loss stays near 0%.
    /// - The 6 s fast clean release (`sf=4 -> sf=2`) requires both
    ///   `raw_loss_permille <= 15‰` and `jitter_p95_us < 8_000` (8 ms) so
    ///   clumpy Wi-Fi APs do not flap `sf=4 <-> sf=2` every 6 s.
    pub(crate) fn observe_with_jitter(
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
            return self.allows_four_subframes();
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
        if jitter_p95_us >= SMART_AUTO_HIGH_JITTER_4SF_THRESHOLD_US {
            self.consecutive_jitter_windows = self
                .consecutive_jitter_windows
                .saturating_add(1)
                .min(SMART_AUTO_HIGH_JITTER_4SF_ESCALATION_WINDOWS);
            self.consecutive_clean_windows = 0;
        } else {
            self.consecutive_jitter_windows = 0;
        }
        if self.consecutive_windows >= SMART_AUTO_HIGH_LOSS_ESCALATION_WINDOWS {
            self.armed = true;
            self.consecutive_clean_windows = 0;
        }
        if self.consecutive_jitter_windows >= SMART_AUTO_HIGH_JITTER_4SF_ESCALATION_WINDOWS {
            self.jitter_armed = true;
            self.consecutive_clean_windows = 0;
        }
        if governed_loss_permille <= SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE
            || (self.armed
                && self.consecutive_clean_windows >= SMART_AUTO_4SF_CLEAN_RELEASE_WINDOWS)
        {
            self.armed = false;
        }
        if self.jitter_armed
            && self.consecutive_clean_windows >= SMART_AUTO_4SF_CLEAN_RELEASE_WINDOWS
        {
            self.jitter_armed = false;
        }
        self.allows_four_subframes()
    }

    /// Disarm the loss-armed path once the paced governor decays below the
    /// high-loss tier without counting stale per-client loss reports as a fresh
    /// consecutive window. Does NOT wipe `jitter_armed` (or its clean-release
    /// counter) when low loss coincides with sustained high jitter.
    pub(crate) fn sync_governor(&mut self, governed_loss_permille: u16) {
        if governed_loss_permille <= SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE {
            self.armed = false;
            self.consecutive_windows = 0;
            if !self.jitter_armed {
                self.consecutive_clean_windows = 0;
            }
        }
    }

    #[inline]
    pub(crate) fn allows_four_subframes(&self) -> bool {
        self.armed || self.jitter_armed
    }

    #[inline]
    pub(crate) fn is_jitter_armed(&self) -> bool {
        self.jitter_armed
    }
}

/// Schmitt-trigger release threshold (1.0%) for BT 2.4 GHz coex 10 ms framing.
/// Once armed at >= 2.0% loss, 10 ms (`sf=4`) framing is held for at least
/// [`BT_COEX_10MS_MIN_HOLD`] and only disarms once loss drops strictly below
/// this threshold (or BT disconnects), preventing rapid `2 sf <-> 4 sf` ping-pong.
pub(crate) const BT_COEX_10MS_RELEASE_THRESHOLD_PERMILLE: u16 = 10;
pub(crate) const BT_COEX_10MS_MIN_HOLD: Duration = Duration::from_secs(15);

/// Hysteresis + minimum-hold gate for Smart Auto's BT 2.4 GHz 10 ms (`sf=4`)
/// framing escalation.
#[derive(Debug, Default)]
pub(crate) struct BtCoex10msGate {
    pub(crate) armed: bool,
    pub(crate) hold_until: Option<Instant>,
}

impl BtCoex10msGate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.armed = false;
        self.hold_until = None;
    }

    /// Update the gate for the current tick and return whether BT coex 10 ms
    /// (`sf=4`) framing is currently held active.
    pub(crate) fn update(&mut self, bt_active: bool, worst_loss_permille: u16, now: Instant) -> bool {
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
    pub(crate) fn update_with_dtx(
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
pub(crate) struct OpusEncoderRetry {
    pub(crate) failed: bool,
    pub(crate) next_attempt_at: Instant,
}

impl OpusEncoderRetry {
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

    /// True when the backoff has expired and a recreate may be attempted.
    #[inline]
    pub(crate) fn retry_due(&self, now: Instant) -> bool {
        self.failed && now >= self.next_attempt_at
    }

    /// Consume the single retry slot granted by the backoff window.
    pub(crate) fn take_retry(&mut self, now: Instant) {
        if self.retry_due(now) {
            self.failed = false;
            // Arm the next slot now so a persistent failure cannot be retried
            // again on the very next 2.5 ms tick.
            self.next_attempt_at = now + OPUS_ENCODER_RETRY_INTERVAL;
        }
    }

    pub(crate) fn note_failure(&mut self, now: Instant) {
        self.failed = true;
        self.next_attempt_at = now + OPUS_ENCODER_RETRY_INTERVAL;
    }

    pub(crate) fn clear(&mut self) {
        self.failed = false;
        self.next_attempt_at = Instant::now();
    }
}

/// True when a remote quality/bitrate command from a peer is outside any
/// newcomer join-grace window.
#[inline]
pub(crate) fn should_apply_remote_profile_cmd(grace_until: Option<Instant>, now: Instant) -> bool {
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
pub(crate) fn should_apply_legacy_gaming_lock_to_host_state(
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
pub(crate) fn effective_raw_gaming_lock(client_gaming_lock: bool, host_gaming_lock: bool) -> bool {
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
pub(crate) fn advance_host_state_broadcast(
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
pub(crate) fn clear_all_peer_gaming_locks(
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
pub(crate) fn warm_opus_lookahead(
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
pub(crate) struct CleanLinkPromoter {
    pub(crate) master_24bit: bool,
}

impl CleanLinkPromoter {
    pub(crate) fn new() -> Self {
        Self {
            master_24bit: false,
        }
    }

    pub(crate) fn update(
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
    pub(crate) fn is_master_24bit(&self) -> bool {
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
pub(crate) fn stability_bitrate_kbps(selected_kbps: u16, worst_loss_permille: u16) -> u16 {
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


/// Per-slot byte budget for stateless Hybrid Exact-LPC / 9-bit LPC-RED side-FEC
/// on lossless streams. Fits 100% bit-exact (`shift=0`) copies for typical music
/// and speech, falls back to stateless 9-bit (`shift=7`, ~54 dB SNR) on complex
/// passages, and leaves room for two FEC slots alongside 2-subframe primary
/// payloads inside `MAX_SAFE_UDP_PAYLOAD` (1380 B).
pub(crate) const LPC_RED_SLOT_BUDGET_BYTES: usize = 340;
/// High p95 jitter (25 ms) or steep positive OWD gradient (+10 ms) threshold
/// for widening Opus RED stride inside already-active 10 ms (`sf=4`) framing
/// without triggering codec or framing switches.
pub(crate) const HIGH_JITTER_STRIDE_THRESHOLD_US: u16 = 25_000;
pub(crate) const HIGH_OWD_GRADIENT_STRIDE_THRESHOLD_X10: i16 = 100;

/// Map the packet subframe count (`1`, `2`, `4`) to the corresponding native
/// Opus CELT frame duration (`2.5 ms`, `5.0 ms`, `10.0 ms`).
#[inline]
pub(crate) const fn opus_frame_size_for_subframes(subframes_per_pkt: usize) -> Option<OpusFrameSize> {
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
pub(crate) fn encode_lossless_side_fec(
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
pub(crate) const BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE: u16 = 20;

#[cfg(test)]
#[inline]
pub(crate) fn opus_red_strides_for_link(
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
pub(crate) fn opus_red_strides_for_link_with_bt(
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
pub(crate) fn select_tx_profile(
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


/// Datagram layout decision for one encoded packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatagramPlan {
    /// The primary payload fits; the flags say which FEC frames fit with it.
    Single { n1: bool, n2: bool },
    /// Even the primary alone exceeds the safe MTU: send one subframe per
    /// datagram instead of dropping audio.
    SplitPerSubframe,
}

/// True when `primary_len` plus the exact FEC payload bytes and the wire
/// overhead fit inside the safe UDP payload budget.
#[inline]
pub(crate) fn datagram_fits(primary_len: usize, encrypted: bool, fec_bytes: usize) -> bool {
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
pub(crate) fn plan_datagram_with_fec(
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
pub(crate) fn plan_datagram(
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
pub(crate) const MAX_CTRL_PACKETS_PER_TICK: usize = 64;

/// `StudioLosslessLpc` side-FEC (`TAG_LPC_RED`) is only needed when at least
/// one unmuted client is on Wi-Fi; wired USB has no 802.11 loss to heal.
#[inline]
pub(crate) fn should_use_lpc_red_fec(mode: CodecMode, all_usb: bool) -> bool {
    mode == CodecMode::StudioLosslessLpc && !all_usb
}

/// Zero-copy circular-ring variant of `pack_fec_history` where `head` points
/// to `N-1`, `(head + 1) & 3` to `N-2`, `(head + 2) & 3` to `N-3`, and
/// `(head + 3) & 3` to `N-4`.
pub(crate) fn pack_fec_history_ring(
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
pub(crate) fn pack_fec_history(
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
pub(crate) struct SplitFec<'a> {
    pub(crate) want_n1: bool,
    pub(crate) n1: &'a [u8],
    pub(crate) want_n2: bool,
    pub(crate) n2: &'a [u8],
}

/// Re-base the packet-level FEC history for a one-subframe split datagram.
///
/// For packet `i` (sequence `base + i`), N-1 is the subframe encoded at
/// `i - 1` and N-2 is the subframe at `i - 2`. Index 0 therefore uses the
/// history carried into the bundle, index 1 uses subframe 0 plus the old N-1,
/// and later indexes use the in-packet copies.
#[inline]
pub(crate) fn split_packet_fec<'a>(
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

pub(crate) const ROUTE_ERROR_EVICT_THRESHOLD: u16 = 20;

#[inline]
pub(crate) fn is_fatal_route_error(err: &std::io::Error) -> bool {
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
pub(crate) enum PeerSendOutcome {
    Sent,
    FatalRouteError,
}

pub(crate) fn apply_peer_send_outcomes(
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
pub(crate) fn try_lock_recover<T>(mutex: &Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn reset_governors_on_all_usb_transition(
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
pub(crate) fn reconcile_peer_send_outcomes(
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
) -> Option<(bool, bool, bool)> {
    if outcomes.is_empty() {
        return None;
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
        let cap_exts = (
            batch_has_capability_ext(&map, cached_targets),
            batch_has_capability_ext(&map, cached_clean_wired_targets),
            batch_has_capability_ext(&map, cached_adaptive_wireless_targets),
        );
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
        return Some(cap_exts);
    }
    None
}

/// True when `targets` is non-empty and every peer in the batch has negotiated
/// [`CAP_EXT_NEGOTIATION`]. Enforces the `B-02` batch-level `0x80` invariant so
/// a frame is never encrypted twice with different `0x80` flags.
#[inline]
pub(crate) fn batch_has_capability_ext(
    map: &HashMap<SocketAddr, ConnectedClient>,
    targets: &[SocketAddr],
) -> bool {
    !targets.is_empty()
        && targets.iter().all(|addr| {
            map.get(addr)
                .is_some_and(|c| (c.negotiated_caps & CAP_EXT_NEGOTIATION) != 0)
        })
}

/// Compute the effective session [`CipherSuite`] across all `targets`.
///
/// Intersects `host_caps` with every target's negotiated `ASULCAP1` capability
/// bitmask. Returns [`CipherSuite::Aes128Gcm`] **only** when `targets` is
/// non-empty, `host_caps` advertises `CAP_CIPHER_AES128_GCM`, and every
/// connected peer in `targets` also advertised `CAP_CIPHER_AES128_GCM`.
/// Missing peers, empty target lists, or any legacy peer lacking the bit safely
/// fall back to [`CipherSuite::ChaCha20Poly1305`].
#[cfg_attr(not(test), allow(dead_code))]
#[inline]
pub(crate) fn effective_batch_cipher_suite(
    host_caps: u32,
    map: &HashMap<SocketAddr, ConnectedClient>,
    targets: &[SocketAddr],
) -> CipherSuite {
    if targets.is_empty() {
        return CipherSuite::ChaCha20Poly1305;
    }
    let mut all_peers_caps = u32::MAX;
    for addr in targets {
        match map.get(addr) {
            Some(client) => all_peers_caps &= client.negotiated_caps,
            None => return CipherSuite::ChaCha20Poly1305,
        }
    }
    negotiate_cipher_suite(host_caps, all_peers_caps)
}

/// Maximum number of recent `ASULCAP1` handshake salts remembered per peer for
/// replay suppression.
pub(crate) const MAX_SEEN_CAPABILITY_SALTS: usize = 128;

/// Handle an incoming `ASULCAP1` capability probe from an already-admitted peer.
///
/// Never admits unknown clients, never refreshes `entry.last_seen`, and never
/// resets `entry.consecutive_send_errors` (liveness belongs to replay-checked
/// `ASULCTR3` feedback). Returns `Some(negotiated_caps)` when a valid client
/// probe (`!is_host && !is_ack`) matched an existing `ConnectedClient`, and
/// writes the negotiated bitmask into `entry.negotiated_caps`.
#[cfg(test)]
pub(crate) fn apply_capability_probe(
    buf: &[u8],
    src_addr: SocketAddr,
    active_key: Option<&SessionKey>,
    map: &mut HashMap<SocketAddr, ConnectedClient>,
) -> Result<Option<u32>, &'static str> {
    let mut seen_salts = HashMap::new();
    apply_capability_probe_with_replay_guard(buf, src_addr, active_key, map, &mut seen_salts)
}

/// Replay-guarded variant of [`apply_capability_probe`] that remembers recently
/// consumed `session_salt` values per peer when `active_key` is present so a
/// replayed `ASULCAP1` cannot revert `negotiated_caps` or trigger ACK floods.
pub(crate) fn apply_capability_probe_with_replay_guard(
    buf: &[u8],
    src_addr: SocketAddr,
    active_key: Option<&SessionKey>,
    map: &mut HashMap<SocketAddr, ConnectedClient>,
    seen_salts: &mut HashMap<SocketAddr, VecDeque<[u8; 16]>>,
) -> Result<Option<u32>, &'static str> {
    let Some(pkt) = CapabilityPacket::decode_verified(buf, active_key) else {
        return Err("invalid ASULCAP1 packet or MAC");
    };
    if pkt.is_host || pkt.is_ack {
        return Err("unexpected ASULCAP1 role flags");
    }
    let Some(entry) = map.get_mut(&src_addr) else {
        return Ok(None);
    };
    if active_key.is_some() {
        let ring = seen_salts.entry(src_addr).or_default();
        if ring.contains(&pkt.session_salt) {
            return Ok(None);
        }
        if ring.len() >= MAX_SEEN_CAPABILITY_SALTS {
            ring.pop_front();
        }
        ring.push_back(pkt.session_salt);
    }
    let negotiated = negotiate_capabilities(local_supported_caps(), pkt.cap_bits);
    entry.negotiated_caps = negotiated;
    Ok(Some(negotiated))
}

#[inline]
pub(crate) fn send_capability_ack(
    socket: &UdpSocket,
    dst: SocketAddr,
    active_key: Option<&SessionKey>,
    negotiated_caps: u32,
    probe_salt: [u8; 16],
) {
    let mut ack = CapabilityPacket::new(true, true, negotiated_caps);
    // Echo the client probe's handshake salt so the client can bind this ACK
    // cryptographically to its pending probe and reject replayed/unsolicited ACKs.
    ack.session_salt = probe_salt;
    let mut raw = [0u8; CAPABILITY_LEN];
    ack.encode_signed(active_key, &mut raw);
    let _ = socket.send_to(&raw, dst);
}

thread_local! {
    /// Thread-local reusable batch transmitter for multi-peer UDP fan-out.
    ///
    /// Hoisting `UdpBatchTx<MAX_CONNECTED_CLIENTS>` (~6 KiB on Linux/Android)
    /// out of `pack_and_send` and `send_host_state_packet` eliminates per-call
    /// stack zero-initialization while keeping zero steady-state heap
    /// allocations and preserving the existing `pack_and_send` signature.
    static THREAD_BATCH_TX: RefCell<UdpBatchTx<MAX_CONNECTED_CLIENTS>> =
        RefCell::new(UdpBatchTx::new());
}

#[inline]
fn send_batch_with_thread_local(
    socket: &UdpSocket,
    payload: &[u8],
    targets: &[SocketAddr],
    any_peer_has_send_errors: bool,
    outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
) -> udp_batch_tx::BatchSendStats {
    THREAD_BATCH_TX.with(|cell| match cell.try_borrow_mut() {
        Ok(mut batch_tx) => {
            batch_tx.send_batch(socket, payload, targets, any_peer_has_send_errors, outcomes)
        }
        Err(_) => {
            // Re-entrant fallback: should never happen on the TX thread.
            let mut batch_tx = UdpBatchTx::<MAX_CONNECTED_CLIENTS>::new();
            batch_tx.send_batch(socket, payload, targets, any_peer_has_send_errors, outcomes)
        }
    })
}

#[inline]
fn record_tx_stats(
    telemetry: &HostTelemetry,
    pkt_len: usize,
    stats: udp_batch_tx::BatchSendStats,
) {
    if stats.sent_pkts > 0 {
        telemetry
            .packets_sent
            .fetch_add(stats.sent_pkts, Ordering::Relaxed);
        telemetry
            .bytes_sent
            .fetch_add(stats.sent_pkts * pkt_len as u64, Ordering::Relaxed);
    }
    if stats.send_errs > 0 {
        telemetry
            .tx_send_errors
            .fetch_add(stats.send_errs, Ordering::Relaxed);
    }
}

/// Packs and sends a datagram using a caller-owned reusable [`UdpBatchTx`]
/// to eliminate both per-call stack zeroing and TLS borrow overhead on the
/// hot audio TX path.
#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn pack_and_send_with_batch(
    socket: &UdpSocket,
    datagram: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
    header: WireHeader,
    has_capability_ext: bool,
    primary: &[u8],
    fec_n1: &[u8],
    fec_n2: &[u8],
    session_key: Option<&SessionKey>,
    targets: &[SocketAddr],
    telemetry: &HostTelemetry,
    any_peer_has_send_errors: bool,
    outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
    batch_tx: &mut UdpBatchTx<MAX_CONNECTED_CLIENTS>,
) -> bool {
    outcomes.clear();
    if targets.is_empty() {
        return false;
    }
    let Ok(pkt_len) = pack_datagram_with_capabilities(
        header,
        has_capability_ext,
        primary,
        fec_n1,
        fec_n2,
        session_key,
        datagram,
    ) else {
        return false;
    };
    let stats = if targets.len() == 1 {
        send_single(
            socket,
            &datagram[..pkt_len],
            targets[0],
            any_peer_has_send_errors,
            outcomes,
        )
    } else {
        batch_tx.send_batch(
            socket,
            &datagram[..pkt_len],
            targets,
            any_peer_has_send_errors,
            outcomes,
        )
    };
    record_tx_stats(telemetry, pkt_len, stats);
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_and_send(
    socket: &UdpSocket,
    datagram: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
    header: WireHeader,
    has_capability_ext: bool,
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
    let Ok(pkt_len) = pack_datagram_with_capabilities(
        header,
        has_capability_ext,
        primary,
        fec_n1,
        fec_n2,
        session_key,
        datagram,
    ) else {
        return false;
    };
    let stats = if targets.len() == 1 {
        send_single(
            socket,
            &datagram[..pkt_len],
            targets[0],
            any_peer_has_send_errors,
            outcomes,
        )
    } else {
        send_batch_with_thread_local(
            socket,
            &datagram[..pkt_len],
            targets,
            any_peer_has_send_errors,
            outcomes,
        )
    };
    record_tx_stats(telemetry, pkt_len, stats);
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
    /// Mutually negotiated `ASULCAP1` capability bits (`0` for legacy peers).
    pub negotiated_caps: u32,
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
pub(crate) fn send_host_state_packet(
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
    if targets.len() == 1 {
        let _ = socket.send_to(&raw, targets[0]);
    } else {
        let mut ignored_outcomes = Vec::new();
        let _ = send_batch_with_thread_local(socket, &raw, targets, false, &mut ignored_outcomes);
    }
}

/// Send an authenticated (and AEAD-encrypted when PIN is active) `ASULMET1`
/// Now-Playing metadata packet unicast to connected clients only.
pub(crate) fn send_now_playing_packet(
    socket: &UdpSocket,
    targets: &[SocketAddr],
    active_key: Option<&SessionKey>,
    now_playing: Option<&crate::media_metadata::NowPlayingMetadata>,
    meta_seq: u32,
) {
    if targets.is_empty() {
        return;
    }
    let pkt = match now_playing {
        Some(np) => NowPlayingPacket {
            seq: meta_seq,
            is_playing: np.is_playing,
            title: np.title.clone(),
            artist: np.artist.clone(),
        },
        None => NowPlayingPacket {
            seq: meta_seq,
            is_playing: false,
            title: String::new(),
            artist: String::new(),
        },
    };
    let raw = pkt.encode_verified(active_key);
    if raw.is_empty() {
        return;
    }
    if targets.len() == 1 {
        let _ = socket.send_to(&raw, targets[0]);
    } else {
        let mut ignored_outcomes = Vec::new();
        let _ = send_batch_with_thread_local(socket, &raw, targets, false, &mut ignored_outcomes);
    }
}


/// Bare (unauthenticated) `CONTROL_MAGIC_BYE` is allowed for loopback peers
/// (local ADB TCP bridge) even when PIN encryption is active, and for any
/// registered LAN/Wi-Fi peer when unencrypted. Non-loopback bare `BYE` is
/// rejected under PIN encryption so a LAN attacker cannot spoof evictions.
#[inline]
pub(crate) fn bare_bye_allowed(src_addr: SocketAddr, encrypted: bool) -> bool {
    !encrypted || src_addr.ip().is_loopback()
}

/// Maximum number of consumed authenticated `(src_addr, bye_seq, tag)` tuples
/// retained per active session key to block `ASULBYE1` replay per peer.
pub(crate) const MAX_CONSUMED_BYES: usize = 64;

/// Maximum forward distance allowed between a peer's `last_feedback_seq` and
/// its authenticated `ASULBYE1` `bye_seq` (clients emit `feedback_seq + 1`).
pub(crate) const MAX_BYE_SEQ_FORWARD_DELTA: u32 = 64;

/// Authorize a `CONTROL_MAGIC_BYE` (`ASULBYE1`) datagram from `src_addr`.
///
/// Under PIN encryption, non-loopback peers must send a 28-byte replay-resistant
/// authenticated BYE `[ASULBYE1 (8B) | bye_seq (4B BE) | tag (16B)]` whose
/// `bye_seq` is non-zero and strictly newer than the registered client's
/// `last_feedback_seq` (within [`MAX_BYE_SEQ_FORWARD_DELTA`]), whose
/// `(src_addr, bye_seq, tag)` tuple has not already been consumed in the
/// current session, and whose HMAC tag verifies under `active_key`. Bare
/// loopback BYE remains allowed for local ADB bridges; bare non-loopback BYE
/// is rejected.
#[cfg(test)]
pub(crate) fn bye_packet_authorized(
    src_addr: SocketAddr,
    ctrl_buf: &[u8],
    active_key: Option<&SessionKey>,
    last_feedback_seq: Option<u32>,
) -> bool {
    let mut consumed = VecDeque::new();
    bye_packet_authorized_with_replay_guard(
        src_addr,
        ctrl_buf,
        active_key,
        last_feedback_seq,
        &mut consumed,
    )
}

/// Replay-guarded `ASULBYE1` authorization tracking consumed
/// `(src_addr, bye_seq, tag)` tuples so a replayed BYE from the same peer is
/// rejected while distinct peers (or a client reconnecting on a new ephemeral
/// port) with matching `bye_seq` remain allowed.
pub(crate) fn bye_packet_authorized_with_replay_guard(
    src_addr: SocketAddr,
    ctrl_buf: &[u8],
    active_key: Option<&SessionKey>,
    last_feedback_seq: Option<u32>,
    consumed_byes: &mut VecDeque<(
        SocketAddr,
        u32,
        [u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
    )>,
) -> bool {
    match active_key {
        None => true,
        Some(key) => {
            if let Some(last_seq) = last_feedback_seq {
                if ctrl_buf.len() == 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN {
                    let bye_seq = u32::from_be_bytes(ctrl_buf[8..12].try_into().unwrap());
                    let tag: [u8; audioshare_protocol::crypto::AEAD_TAG_LEN] = ctrl_buf
                        [12..12 + audioshare_protocol::crypto::AEAD_TAG_LEN]
                        .try_into()
                        .unwrap();
                    let seq_ok = bye_seq != 0
                        && if last_seq == 0 {
                            bye_seq <= MAX_BYE_SEQ_FORWARD_DELTA
                        } else {
                            let delta = bye_seq.wrapping_sub(last_seq) as i32;
                            delta > 0 && delta <= MAX_BYE_SEQ_FORWARD_DELTA as i32
                        };
                    if seq_ok
                        && !consumed_byes
                            .iter()
                            .any(|&(addr, s, t)| addr == src_addr && s == bye_seq && t == tag)
                        && key.verify_bye(bye_seq, &tag)
                    {
                        if consumed_byes.len() >= MAX_CONSUMED_BYES {
                            consumed_byes.pop_front();
                        }
                        consumed_byes.push_back((src_addr, bye_seq, tag));
                        return true;
                    }
                }
            }
            bare_bye_allowed(src_addr, true)
        }
    }
}

#[cfg(test)]
pub(crate) fn evict_registered_client_on_bye(
    map: &mut HashMap<SocketAddr, ConnectedClient>,
    src_addr: SocketAddr,
    encrypted: bool,
) -> bool {
    bare_bye_allowed(src_addr, encrypted) && map.remove(&src_addr).is_some()
}

#[cfg(test)]
mod replay_guard_tests {
    use super::*;

    fn make_auth_bye(key: &SessionKey, bye_seq: u32) -> [u8; 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN] {
        let mut buf = [0u8; 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN];
        buf[..8].copy_from_slice(CONTROL_MAGIC_BYE);
        buf[8..12].copy_from_slice(&bye_seq.to_be_bytes());
        buf[12..].copy_from_slice(&key.sign_bye(bye_seq));
        buf
    }

    #[test]
    fn bye_replay_guard_blocks_cross_client_replay_and_excessive_forward_jump() {
        let key = SessionKey::from_pin("4829");
        let client_a: SocketAddr = "192.168.1.10:65530".parse().unwrap();
        let client_b: SocketAddr = "192.168.1.20:65530".parse().unwrap();
        let mut consumed = VecDeque::new();

        // Client A sends valid authenticated BYE for seq 501 (last_feedback_seq = 500).
        let bye_a = make_auth_bye(&key, 501);
        assert!(bye_packet_authorized_with_replay_guard(
            client_a,
            &bye_a,
            Some(&key),
            Some(500),
            &mut consumed,
        ));
        assert_eq!(consumed.len(), 1);

        // Replaying Client A's consumed BYE from Client A's own address must be rejected.
        assert!(!bye_packet_authorized_with_replay_guard(
            client_a,
            &bye_a,
            Some(&key),
            Some(500),
            &mut consumed,
        ));

        // Replaying Client A's consumed BYE from Client B while Client B is at seq 0
        // is still rejected by the MAX_BYE_SEQ_FORWARD_DELTA check.
        assert!(!bye_packet_authorized_with_replay_guard(
            client_b,
            &bye_a,
            Some(&key),
            Some(0),
            &mut consumed,
        ));

        // Even an unconsumed BYE far ahead of Client B's last_feedback_seq is rejected.
        let far_bye = make_auth_bye(&key, 500);
        assert!(!bye_packet_authorized_with_replay_guard(
            client_b,
            &far_bye,
            Some(&key),
            Some(10),
            &mut consumed,
        ));

        // Client B legitimately at last_feedback_seq = 500 sending bye_seq = 501 is accepted
        // because replay tracking is scoped per peer SocketAddr.
        assert!(bye_packet_authorized_with_replay_guard(
            client_b,
            &bye_a,
            Some(&key),
            Some(500),
            &mut consumed,
        ));
        // Clearing consumed set (e.g., on SessionKey change) allows fresh session BYE.
        consumed.clear();
        assert!(bye_packet_authorized_with_replay_guard(
            client_a,
            &bye_a,
            Some(&key),
            Some(500),
            &mut consumed,
        ));
    }

    #[test]
    fn bye_replay_guard_is_scoped_per_peer_addr() {
        let key = SessionKey::from_pin("4829");
        let client_a: SocketAddr = "192.168.1.10:50001".parse().unwrap();
        let client_b: SocketAddr = "192.168.1.20:50002".parse().unwrap();
        let client_a_reconnected: SocketAddr = "192.168.1.10:50099".parse().unwrap();
        let mut consumed = VecDeque::new();

        // Both clients start at feedback_seq = 0 and emit deterministic bye_seq = 1.
        let bye_1 = make_auth_bye(&key, 1);
        assert!(bye_packet_authorized_with_replay_guard(
            client_a,
            &bye_1,
            Some(&key),
            Some(0),
            &mut consumed,
        ));
        // Replaying the same BYE from the SAME src_addr must still be rejected.
        assert!(!bye_packet_authorized_with_replay_guard(
            client_a,
            &bye_1,
            Some(&key),
            Some(0),
            &mut consumed,
        ));
        // A different peer (Party Mode) with the same bye_seq must be accepted.
        assert!(bye_packet_authorized_with_replay_guard(
            client_b,
            &bye_1,
            Some(&key),
            Some(0),
            &mut consumed,
        ));
        // The same IP reconnecting on a new ephemeral port must also be accepted.
        assert!(bye_packet_authorized_with_replay_guard(
            client_a_reconnected,
            &bye_1,
            Some(&key),
            Some(0),
            &mut consumed,
        ));
        // Key rotation clearing allows client_a to reuse bye_seq = 1 in a new session.
        consumed.clear();
        assert!(bye_packet_authorized_with_replay_guard(
            client_a,
            &bye_1,
            Some(&key),
            Some(0),
            &mut consumed,
        ));
    }

    #[test]
    fn capability_probe_replay_does_not_refresh_liveness_clear_errors_or_revert_caps() {
        let key = SessionKey::from_pin("6123");
        let peer: SocketAddr = "192.168.1.30:65530".parse().unwrap();
        let stale_last_seen = Instant::now() - Duration::from_secs(8);
        let mut map = HashMap::new();
        map.insert(
            peer,
            ConnectedClient {
                addr: peer,
                last_seen: stale_last_seen,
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
                consecutive_send_errors: 3,
                negotiated_caps: 0,
            },
        );
        let mut seen_salts = HashMap::new();

        // First probe (caps = 0) is accepted, does NOT refresh last_seen or clear send errors.
        let old_probe = CapabilityPacket::new(false, false, 0);
        let mut old_buf = [0u8; CAPABILITY_LEN];
        old_probe.encode_signed(Some(&key), &mut old_buf);
        assert_eq!(
            apply_capability_probe_with_replay_guard(
                &old_buf,
                peer,
                Some(&key),
                &mut map,
                &mut seen_salts
            ),
            Ok(Some(0))
        );
        let entry = map.get(&peer).unwrap();
        assert_eq!(entry.last_seen, stale_last_seen);
        assert_eq!(entry.consecutive_send_errors, 3);

        // Fresh second probe upgrades negotiated_caps.
        let new_probe = CapabilityPacket::new(false, false, LOCAL_SUPPORTED_CAPS);
        let mut new_buf = [0u8; CAPABILITY_LEN];
        new_probe.encode_signed(Some(&key), &mut new_buf);
        assert_eq!(
            apply_capability_probe_with_replay_guard(
                &new_buf,
                peer,
                Some(&key),
                &mut map,
                &mut seen_salts
            ),
            Ok(Some(LOCAL_SUPPORTED_CAPS))
        );
        assert_eq!(map.get(&peer).unwrap().negotiated_caps, LOCAL_SUPPORTED_CAPS);

        // Replaying old_buf must be ignored and must NOT revert negotiated_caps,
        // refresh last_seen, or clear consecutive_send_errors.
        assert_eq!(
            apply_capability_probe_with_replay_guard(
                &old_buf,
                peer,
                Some(&key),
                &mut map,
                &mut seen_salts
            ),
            Ok(None)
        );
        let entry = map.get(&peer).unwrap();
        assert_eq!(entry.negotiated_caps, LOCAL_SUPPORTED_CAPS);
        assert_eq!(entry.last_seen, stale_last_seen);
        assert_eq!(entry.consecutive_send_errors, 3);
    }

    #[test]
    fn sync_targets_and_telemetry_ignores_stale_client_jitter_p95() {
        let now = Instant::now();
        let fresh_addr: SocketAddr = "192.168.1.10:59010".parse().unwrap();
        let stale_addr: SocketAddr = "192.168.1.11:59010".parse().unwrap();

        let make_client = |addr: SocketAddr, last_seen: Instant, jitter_p95_us: u16| ConnectedClient {
            addr,
            last_seen,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 12,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us,
            owd_gradient_ms_x10: 0,
            is_usb: false,
            muted: false,
            gaming_lock: false,
            client_volume: 100,
            feedback_window: FeedbackReplayWindow::default(),
            negotiated_caps: LOCAL_SUPPORTED_CAPS,
            consecutive_send_errors: 0,
        };

        let mut map = HashMap::new();
        map.insert(fresh_addr, make_client(fresh_addr, now - Duration::from_secs(1), 4_500));
        map.insert(stale_addr, make_client(stale_addr, now - Duration::from_secs(5), 45_000));

        let telemetry = HostTelemetry::default();
        let mut targets = Vec::new();
        let mut all_usb = false;
        let mut cw = Vec::new();
        let mut aw = Vec::new();

        HostEngine::sync_targets_and_telemetry(
            &map,
            &telemetry,
            &mut targets,
            &mut all_usb,
            &mut cw,
            &mut aw,
            Some(now),
        );
        // Stale client (>= 3 s since last_seen) must not inflate max_client_jitter_p95_us.
        assert_eq!(telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed), 4_500);
    }
}

#[cfg(test)]
mod smart_auto_boundary_tests {
    use super::*;

    #[test]
    fn fast_collapse_window_exact_ms_bounds_and_25_to_60s_preservation() {
        let base = Instant::now();
        let mut gate = SmartAutoProbeGate::new();

        // 24,999 ms (< 25 s) is a fast collapse -> increments count and suppresses pair_fec.
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 1,
            base + Duration::from_millis(24_999),
        ));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.should_suppress_pair_fec());
        assert!(gate.lockout_until.is_none());

        // 25,000 ms (== SMART_AUTO_FAST_COLLAPSE_WINDOW) is NOT fast and < 60 s:
        // preserves fast_collapses without incrementing or resetting.
        let t1 = base + Duration::from_secs(40);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t1));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            80,
            t1 + Duration::from_millis(25_000),
        ));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.should_suppress_pair_fec());
        assert!(gate.lockout_until.is_none());

        // 59,999 ms (< 60 s) in Lossless does NOT reset fast_collapses or pair_fec suppression.
        let t2 = base + Duration::from_secs(80);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t2));
        assert!(!gate.observe_tx_mode(
            CodecMode::StudioLosslessLpc,
            0,
            t2 + Duration::from_millis(59_999),
        ));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.should_suppress_pair_fec());

        // 60,000 ms (== SMART_AUTO_COLLAPSE_RESET_AFTER) resets both.
        assert!(!gate.observe_tx_mode(
            CodecMode::StudioLosslessLpc,
            0,
            t2 + Duration::from_millis(60_000),
        ));
        assert_eq!(gate.fast_collapses, 0);
        assert!(!gate.should_suppress_pair_fec());
    }

    #[test]
    fn dtx_silence_pauses_fast_collapse_and_reset_windows() {
        let base = Instant::now();
        let mut gate = SmartAutoProbeGate::new();

        // Enter Lossless, stay in DTX silence for 20 s, then stream 6 s active Lossless
        // and collapse under real Wi-Fi loss (> 45‰). Active Lossless is 6 s (< 25 s),
        // so it must still count as a fast collapse even though wall-clock elapsed is 26 s.
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        gate.observe_dtx_silence(base + Duration::from_secs(20));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 1,
            base + Duration::from_secs(26),
        ));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.should_suppress_pair_fec());

        // Re-enter Lossless, stay in DTX silence for 58 s, then stream 3 s active Lossless.
        // Active Lossless is 3 s (< 60 s), so `fast_collapses` and `suppress_pair_fec`
        // must NOT reset even though wall-clock elapsed is 61 s.
        let t1 = base + Duration::from_secs(40);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t1));
        gate.observe_dtx_silence(t1 + Duration::from_secs(58));
        assert!(!gate.observe_tx_mode(
            CodecMode::StudioLosslessLpc,
            0,
            t1 + Duration::from_secs(61),
        ));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.should_suppress_pair_fec());
    }

    #[test]
    fn real_device_collapses_engage_lockout_and_60s_reset_clears_state() {
        // 7.7 s then 15.1 s collapses both fall inside 25 s and engage 300 s lockout.
        let base = Instant::now();
        let mut gate = SmartAutoProbeGate::new();
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            90,
            base + Duration::from_millis(7_700),
        ));
        assert_eq!(gate.fast_collapses, 1);
        assert!(gate.should_suppress_pair_fec());
        assert!(gate.lockout_until.is_none());

        let t1 = base + Duration::from_secs(40);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t1));
        assert!(gate.observe_tx_mode(
            CodecMode::OpusRld,
            110,
            t1 + Duration::from_millis(15_100),
        ));
        assert_eq!(gate.fast_collapses, 2);
        assert_eq!(
            gate.lockout_until,
            Some(t1 + Duration::from_millis(15_100) + SMART_AUTO_LOSSLESS_LOCKOUT)
        );

        // 24.0 s collapse also counts as fast on a fresh gate.
        let mut gate2 = SmartAutoProbeGate::new();
        assert!(!gate2.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        assert!(!gate2.observe_tx_mode(
            CodecMode::OpusRld,
            75,
            base + Duration::from_secs(24),
        ));
        assert_eq!(gate2.fast_collapses, 1);
        assert!(gate2.should_suppress_pair_fec());

        // Holding Lossless cleanly for 60 s resets fast_collapses and pair_fec suppression.
        let t_clean = base + Duration::from_secs(60);
        assert!(!gate2.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t_clean));
        assert!(!gate2.observe_tx_mode(
            CodecMode::StudioLosslessLpc,
            0,
            t_clean + Duration::from_secs(60),
        ));
        assert_eq!(gate2.fast_collapses, 0);
        assert!(!gate2.should_suppress_pair_fec());
    }

    #[test]
    fn progressive_probe_dwell_doubles_to_30s_after_first_collapse() {
        let base = Instant::now();
        let mut governor = LossGovernor::new(base);
        let mut gate = SmartAutoProbeGate::new();

        // Trigger a single fast collapse (7.7 s < 25 s) -> fast_collapses == 1.
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            80,
            base + Duration::from_millis(7_700),
        ));
        assert_eq!(gate.fast_collapses, 1);

        governor.update_with_floor(80, 0, base + Duration::from_millis(7_700));
        let after_hold = base + Duration::from_millis(7_700) + SMART_AUTO_LOSS_HOLD;

        // First call arms dwell_since and holds at 46‰.
        let (floor, expired) = gate.release_floor(0, &governor, after_hold);
        assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(!expired);

        // At 15,000 ms (old dwell) and 29,999 ms, progressive backoff still blocks Lossless.
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_millis(15_000));
        assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(!expired);
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_millis(29_999));
        assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(!expired);

        // At exactly 30,000 ms, backed-off dwell is met and release_floor unlocks to 0.
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_millis(30_000));
        assert_eq!(floor, 0);
        assert!(!expired);
    }

    #[test]
    fn bt_earbud_low_loss_switches_never_lock_out_lossless() {
        let base = Instant::now();
        let mut gate = SmartAutoProbeGate::new();

        for i in 0..4u64 {
            let enter = base + Duration::from_secs(i * 30);
            let exit = enter + Duration::from_millis(7_700);
            assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, enter));
            assert!(!gate.observe_tx_mode(
                CodecMode::OpusRld,
                SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE,
                exit,
            ));
            assert_eq!(gate.fast_collapses, 0);
            assert!(!gate.should_suppress_pair_fec());
            assert!(gate.lockout_until.is_none());
        }
    }

    #[test]
    fn probe_gate_dwell_exact_ms_boundary_and_lockout_priority() {
        let base = Instant::now();
        let mut governor = LossGovernor::new(base);
        let mut gate = SmartAutoProbeGate::new();

        governor.update_with_floor(80, 0, base);
        let after_hold = base + SMART_AUTO_LOSS_HOLD;

        // First call at hold expiry arms dwell_since and holds at 46‰.
        let (floor, expired) = gate.release_floor(0, &governor, after_hold);
        assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(!expired);
        assert_eq!(gate.dwell_since, Some(after_hold));

        // At 14,999 ms of clean dwell, release_floor must still block Lossless.
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_millis(14_999));
        assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(!expired);

        // At exactly 15,000 ms, probe dwell is met and release_floor unlocks to 0.
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_millis(15_000));
        assert_eq!(floor, 0);
        assert!(!expired);

        // Active lockout overrides satisfied dwell until lockout_until expires.
        gate.lockout_until = Some(after_hold + Duration::from_secs(300));
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_millis(299_999));
        assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(!expired);
        let (floor, expired) = gate.release_floor(0, &governor, after_hold + Duration::from_secs(300));
        assert_eq!(floor, 0);
        assert!(expired);
        assert!(gate.lockout_until.is_none());
    }

    #[test]
    fn loss_governor_hold_backoff_cap_and_reset_exact_bounds() {
        let base = Instant::now();
        let mut gov = LossGovernor::new(base);
        assert_eq!(gov.hold_secs, 12);

        // Episode 1: 12 s hold -> release.
        gov.update(60, base);
        assert_eq!(gov.hold_secs, 12);
        assert_eq!(gov.hold_until, base + Duration::from_secs(12));
        // 1 ms before hold expiry must not release.
        assert_eq!(gov.update(0, base + Duration::from_millis(11_999)), 60);
        // Step down after hold expiry: 60 -> 35 (<= 45‰) stamps last_release_at.
        let r1 = base + Duration::from_secs(12);
        assert_eq!(gov.update(0, r1), 35);
        assert_eq!(gov.last_release_at, Some(r1));

        // Episode 2 inside rearm window (< 75 s): 12 -> 36 s.
        let a2 = r1 + Duration::from_secs(10);
        gov.update(60, a2);
        assert_eq!(gov.hold_secs, 36);
        assert_eq!(gov.hold_until, a2 + Duration::from_secs(36));
        let r2 = a2 + Duration::from_secs(36);
        assert_eq!(gov.update(0, r2), 35);

        // Episode 3 inside rearm window: 36 -> 90 s (capped from 108 s).
        let a3 = r2 + Duration::from_secs(10);
        gov.update(60, a3);
        assert_eq!(gov.hold_secs, 90);
        assert_eq!(gov.hold_until, a3 + Duration::from_secs(90));
        let r3 = a3 + Duration::from_secs(90);
        assert_eq!(gov.update(0, r3), 35);

        // Episode 4 inside rearm window: stays capped at 90 s.
        let a4 = r3 + Duration::from_secs(10);
        gov.update(60, a4);
        assert_eq!(gov.hold_secs, 90);
        let r4 = a4 + Duration::from_secs(90);
        assert_eq!(gov.update(0, r4), 35);

        // 89,999 ms uninterrupted sub-threshold keeps escalated 90 s hold.
        gov.update(0, r4 + Duration::from_millis(89_999));
        assert_eq!(gov.hold_secs, 90);

        // 90,000 ms uninterrupted sub-threshold resets hold back to 12 s.
        gov.update(0, r4 + Duration::from_millis(90_000));
        assert_eq!(gov.hold_secs, 12);
    }

    #[test]
    fn high_loss_gate_sustained_high_jitter_arms_and_disarms_cleanly() {
        let t0 = Instant::now();
        let mut gate = HighLossWindowGate::new();

        // Moderate home Wi-Fi jitter (25 ms < 45 ms threshold) must NEVER arm 4 sf.
        for i in 0..10u64 {
            let t = t0 + Duration::from_millis(i * 500);
            assert!(!gate.observe_with_jitter(0, 0, 25_000, t));
            assert!(!gate.is_jitter_armed());
        }

        let t_clump = t0 + Duration::from_millis(10 * 500);
        // 5 consecutive windows at 50 ms p95 jitter with 0% loss must NOT arm yet.
        for i in 0..5u64 {
            let t = t_clump + Duration::from_millis(i * 500);
            assert!(
                !gate.observe_with_jitter(0, 0, 50_000, t),
                "must not arm on jitter window {}",
                i + 1
            );
            assert!(!gate.is_jitter_armed());
        }

        // Duplicate report inside the same 350 ms window must NOT count as window 6.
        assert!(!gate.observe_with_jitter(0, 0, 50_000, t_clump + Duration::from_millis(2_100)));
        assert!(!gate.is_jitter_armed());

        // 6th distinct consecutive window at >= 45 ms p95 jitter arms jitter_armed (sf=4)
        // even though raw and governed loss stay at 0%.
        assert!(gate.observe_with_jitter(0, 0, 50_000, t_clump + Duration::from_millis(2_500)));
        assert!(gate.is_jitter_armed());
        assert!(gate.allows_four_subframes());

        // sync_governor with low loss MUST NOT wipe jitter_armed.
        gate.sync_governor(0);
        assert!(gate.is_jitter_armed());
        assert!(gate.allows_four_subframes());

        // Moderate jitter (10 ms >= 8 ms clean-release ceiling) keeps jitter_armed held.
        for i in 1..=14u64 {
            let t = t_clump + Duration::from_millis(2_500 + i * 500);
            assert!(gate.observe_with_jitter(0, 0, 10_000, t));
            assert!(gate.is_jitter_armed());
        }

        // First 11 clean windows (< 8 ms jitter, <= 15‰ loss) still hold jitter_armed.
        let t_clean = t_clump + Duration::from_millis(2_500 + 14 * 500);
        for i in 1..=11u64 {
            let t = t_clean + Duration::from_millis(i * 500);
            assert!(gate.observe_with_jitter(0, 0, 4_000, t));
            assert!(gate.is_jitter_armed());
        }

        // sync_governor(0) during clean release MUST NOT reset clean-release progress.
        gate.sync_governor(0);
        assert!(gate.is_jitter_armed());

        // 12th clean window disarms jitter_armed cleanly back to sf=2.
        assert!(!gate.observe_with_jitter(0, 0, 4_000, t_clean + Duration::from_millis(12 * 500)));
        assert!(!gate.is_jitter_armed());
        assert!(!gate.allows_four_subframes());
    }

    #[test]
    fn high_loss_gate_single_window_jitter_spike_does_not_arm() {
        let t0 = Instant::now();
        let mut gate = HighLossWindowGate::new();

        // Single severe jitter spike (e.g. 250 ms Wi-Fi scan) must NOT arm 4 sf.
        assert!(!gate.observe_with_jitter(0, 0, 55_000, t0));
        assert!(!gate.is_jitter_armed());
        assert!(!gate.allows_four_subframes());

        // Followed by clean jitter resets the counter.
        assert!(!gate.observe_with_jitter(0, 0, 3_000, t0 + Duration::from_millis(500)));
        assert_eq!(gate.consecutive_jitter_windows, 0);
        assert!(!gate.is_jitter_armed());
    }

    #[test]
    fn clean_wifi_jitter_never_arms_4sf_or_blocks_probe_dwell() {
        let t0 = Instant::now();
        let mut gate = HighLossWindowGate::new();
        for i in 0..30u64 {
            let jitter_us = 2_000 + ((i % 4) as u16) * 1_000; // 2..=5 ms
            assert!(!gate.observe_with_jitter(0, 0, jitter_us, t0 + Duration::from_millis(i * 500)));
        }
        assert!(!gate.is_jitter_armed());
        assert!(!gate.allows_four_subframes());

        // Clean jitter (4 ms < 12 ms) must not delay SmartAutoProbeGate dwell.
        let mut gov = LossGovernor::new(t0);
        let mut probe = SmartAutoProbeGate::new();
        gov.value = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 10;
        gov.hold_until = t0;

        let (floor0, _) = probe.release_floor_with_jitter(0, 4_000, &gov, t0);
        assert_eq!(floor0, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert_eq!(probe.dwell_since, Some(t0));

        let (floor_ready, _) =
            probe.release_floor_with_jitter(0, 4_000, &gov, t0 + SMART_AUTO_PROBE_DWELL);
        assert_eq!(floor_ready, 0);
    }

    #[test]
    fn elevated_jitter_blocks_probe_gate_lossless_unlock_until_cleared() {
        let t0 = Instant::now();
        let mut gov = LossGovernor::new(t0);
        let mut probe = SmartAutoProbeGate::new();
        gov.value = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 10;
        gov.hold_until = t0;

        // Clean dwell starts normally at t0.
        update_smart_auto_governor_with_jitter(
            0,
            4_000,
            QualityProfile::SmartAuto,
            false,
            &mut gov,
            &mut probe,
            t0,
        );
        assert_eq!(probe.dwell_since, Some(t0));

        // 10 s into dwell, p95 jitter jumps to 14 ms (>= 12 ms) -> clears dwell.
        let t_clump = t0 + Duration::from_secs(10);
        update_smart_auto_governor_with_jitter(
            0,
            14_000,
            QualityProfile::SmartAuto,
            false,
            &mut gov,
            &mut probe,
            t_clump,
        );
        assert_eq!(probe.dwell_since, None);

        // Even after 20 s of 0% loss, staying at >= 12 ms jitter keeps Lossless locked.
        let t_still_clumpy = t0 + Duration::from_secs(20);
        update_smart_auto_governor_with_jitter(
            0,
            12_000,
            QualityProfile::SmartAuto,
            false,
            &mut gov,
            &mut probe,
            t_still_clumpy,
        );
        assert_eq!(probe.dwell_since, None);
        assert!(gov.value > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);

        // Once jitter clears below 12 ms, dwell restarts fresh from t_clear.
        let t_clear = t0 + Duration::from_secs(25);
        update_smart_auto_governor_with_jitter(
            0,
            5_000,
            QualityProfile::SmartAuto,
            false,
            &mut gov,
            &mut probe,
            t_clear,
        );
        assert_eq!(probe.dwell_since, Some(t_clear));

        // After a full clean SMART_AUTO_PROBE_DWELL from t_clear, release_floor opens.
        let (floor, _) = probe.release_floor_with_jitter(
            0,
            5_000,
            &gov,
            t_clear + SMART_AUTO_PROBE_DWELL,
        );
        assert_eq!(floor, 0);
    }

    #[test]
    fn usb_bypasses_probe_gate_even_with_high_jitter() {
        let t0 = Instant::now();
        let mut gov = LossGovernor::new(t0);
        let mut probe = SmartAutoProbeGate::new();
        gov.value = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 10;
        gov.hold_until = t0;
        probe.fast_collapses = 2;
        probe.lockout_until = Some(t0 + SMART_AUTO_LOSSLESS_LOCKOUT);

        update_smart_auto_governor_with_jitter(
            0,
            30_000,
            QualityProfile::SmartAuto,
            true,
            &mut gov,
            &mut probe,
            t0,
        );
        assert_eq!(probe.lockout_until, None);
        assert_eq!(probe.dwell_since, None);
        assert_eq!(probe.fast_collapses, 0);

        // LossGovernor paces down immediately without any probe-gate floor or jitter hold.
        update_smart_auto_governor_with_jitter(
            0,
            30_000,
            QualityProfile::SmartAuto,
            true,
            &mut gov,
            &mut probe,
            t0 + SMART_AUTO_RELEASE_INTERVAL,
        );
        assert_eq!(gov.value, 30);
        assert_eq!(probe.dwell_since, None);
    }

    #[test]
    fn smart_auto_jitter_exact_boundaries_and_all_usb_reset() {
        let t0 = Instant::now();
        let mut gov = LossGovernor::new(t0);
        let mut probe = SmartAutoProbeGate::new();
        gov.value = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 10;
        gov.hold_until = t0;

        // Probe gate boundary: 11_999 us allows dwell; 12_000 us blocks dwell.
        let (f_below, _) = probe.release_floor_with_jitter(0, 11_999, &gov, t0);
        assert!(probe.dwell_since.is_some());
        assert_eq!(f_below, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        let (f_at, _) = probe.release_floor_with_jitter(0, 12_000, &gov, t0);
        assert!(probe.dwell_since.is_none());
        assert_eq!(f_at, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);

        // HighLossWindowGate boundary: 44_999 us never arms even at 0% loss.
        let mut gate = HighLossWindowGate::new();
        for w in 0..8u64 {
            gate.observe_with_jitter(0, 0, 44_999, t0 + Duration::from_millis(w * 500));
        }
        assert!(!gate.is_jitter_armed());

        // 45_000 us arms after exactly 6 windows even when raw_loss == 0 and gov == 0.
        let base = t0 + Duration::from_secs(10);
        for w in 0..5u64 {
            gate.observe_with_jitter(0, 0, 45_000, base + Duration::from_millis(w * 500));
            assert!(!gate.is_jitter_armed(), "must not arm before window 6 (w={w})");
        }
        gate.observe_with_jitter(0, 0, 45_000, base + Duration::from_millis(5 * 500));
        assert!(gate.is_jitter_armed(), "must arm on window 6 at 45_000 us and 0% loss");

        // Release boundary: 8_000 us keeps clean counter at 0; 7_999 us counts up and disarms at 12.
        let rel = base + Duration::from_secs(10);
        for w in 0..15u64 {
            gate.observe_with_jitter(0, 0, 8_000, rel + Duration::from_millis(w * 500));
        }
        assert!(gate.is_jitter_armed(), "8_000 us must hold jitter_armed");
        assert_eq!(gate.consecutive_clean_windows, 0);

        let clr = rel + Duration::from_secs(10);
        for w in 0..11u64 {
            gate.observe_with_jitter(0, 0, 7_999, clr + Duration::from_millis(w * 500));
            assert!(gate.is_jitter_armed(), "must stay armed before clean window 12 (w={w})");
        }
        gate.observe_with_jitter(0, 0, 7_999, clr + Duration::from_millis(11 * 500));
        assert!(!gate.is_jitter_armed(), "must disarm on clean window 12 at 7_999 us");

        // u16::MAX jitter saturates cleanly and arms; reset_governors_on_all_usb_transition clears it.
        let hi = clr + Duration::from_secs(10);
        for w in 0..6u64 {
            gate.observe_with_jitter(0, 0, u16::MAX, hi + Duration::from_millis(w * 500));
        }
        assert!(gate.is_jitter_armed());
        let mut bt_gate = BtCoex10msGate::new();
        let tel = HostTelemetry::new();
        reset_governors_on_all_usb_transition(
            0,
            hi + Duration::from_secs(5),
            &mut gov,
            &mut gate,
            &mut bt_gate,
            &mut probe,
            &tel,
        );
        assert!(!gate.is_jitter_armed());
        assert_eq!(gate.consecutive_jitter_windows, 0);
    }

    #[test]
    fn test_he03_jitter_forced_exit_engages_lockout_and_preserves_bt_guard() {
        let base = Instant::now();
        // BT-earbud switch (0% loss, jitter_forced_exit = false) must NOT trip fast-collapse lockout (P-03).
        let mut bt_gate = SmartAutoProbeGate::new();
        assert!(!bt_gate.observe_tx_mode_with_jitter(CodecMode::StudioLosslessLpc, 0, false, base));
        assert!(!bt_gate.observe_tx_mode_with_jitter(
            CodecMode::CompressedLowDelay,
            0,
            false,
            base + Duration::from_secs(3),
        ));
        assert!(!bt_gate.observe_tx_mode_with_jitter(
            CodecMode::StudioLosslessLpc,
            0,
            false,
            base + Duration::from_secs(6),
        ));
        assert!(!bt_gate.observe_tx_mode_with_jitter(
            CodecMode::CompressedLowDelay,
            0,
            false,
            base + Duration::from_secs(9),
        ));
        assert_eq!(bt_gate.fast_collapses, 0);
        assert!(bt_gate.lockout_until.is_none());

        // Off-BT jitter-forced exit (0% loss, jitter_forced_exit = true) MUST count fast collapses and lock out.
        let mut jitter_gate = SmartAutoProbeGate::new();
        assert!(!jitter_gate.observe_tx_mode_with_jitter(CodecMode::StudioLosslessLpc, 0, false, base));
        assert!(!jitter_gate.observe_tx_mode_with_jitter(
            CodecMode::CompressedLowDelay,
            0,
            true,
            base + Duration::from_secs(3),
        ));
        assert_eq!(jitter_gate.fast_collapses, 1);
        assert!(!jitter_gate.observe_tx_mode_with_jitter(
            CodecMode::StudioLosslessLpc,
            0,
            false,
            base + Duration::from_secs(6),
        ));
        assert!(jitter_gate.observe_tx_mode_with_jitter(
            CodecMode::CompressedLowDelay,
            0,
            true,
            base + Duration::from_secs(9),
        ));
        assert_eq!(jitter_gate.fast_collapses, 2);
        assert!(jitter_gate.lockout_until.is_some());
    }
}

#[cfg(kani)]
mod kani_smart_auto_governors {
    use super::*;

    /// Safe deterministic starting timestamp for Kani (zero `unsafe`, zero FFI).
    #[inline]
    fn kani_epoch() -> Duration {
        Duration::ZERO
    }

    #[inline]
    fn release_via_steps(
        gov: &mut LossGovernorGeneric<Duration>,
        raw_quiet: u16,
        start: Duration,
    ) -> (u16, Duration) {
        let mut t = start;
        let mut v_rel = gov.update_with_floor(raw_quiet, 0, t);
        for _ in 0..2 {
            if v_rel <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
                break;
            }
            t += SMART_AUTO_RELEASE_INTERVAL;
            v_rel = gov.update_with_floor(raw_quiet, 0, t);
        }
        (v_rel, t)
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_loss_governor_hold_backoff_and_no_premature_release() {
        let base = kani_epoch();
        let raw_attack: u16 = kani::any();
        let raw_quiet: u16 = kani::any();
        let dt_before_hold_ms: u64 = kani::any();
        let dt_rearm_s: u64 = kani::any();
        let dt_reset_s: u64 = kani::any();

        // Bounded to <= 120‰ so at most 3 real 500 ms release steps of 25‰
        // cross <= 45‰ without direct `gov.value` mutation.
        kani::assume(
            raw_attack > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
                && raw_attack <= SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE,
        );
        kani::assume(raw_quiet <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        kani::assume(dt_before_hold_ms < SMART_AUTO_LOSS_HOLD.as_millis() as u64);
        kani::assume(dt_rearm_s < SMART_AUTO_RELEASE_REARM_WINDOW.as_secs());
        kani::assume(dt_reset_s < 200);

        let mut gov = LossGovernorGeneric::new(base);
        assert_eq!(gov.hold_secs, 12);

        // Initial attack sets hold_until = base + 12 s and keeps value >= raw_attack.
        let v1 = gov.update_with_floor(raw_attack, 0, base);
        assert_eq!(v1, raw_attack);
        assert_eq!(gov.hold_secs, 12);
        assert_eq!(gov.hold_until, base + Duration::from_secs(12));
        assert!(gov.last_release_at.is_none());

        // No premature release before hold deadline.
        let t_hold = base + Duration::from_millis(dt_before_hold_ms);
        let v_hold = gov.update_with_floor(raw_quiet, 0, t_hold);
        assert!(v_hold >= v1);
        assert!(gov.last_release_at.is_none());

        // Real multi-step release after hold expiry (500 ms / 25‰ per step).
        let (v_rel, mut t) = release_via_steps(&mut gov, raw_quiet, base + Duration::from_secs(12));
        assert!(v_rel <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert_eq!(gov.last_release_at, Some(t));

        // Escalation 1: 12 -> 36 s on re-arm within 75 s.
        t += Duration::from_secs(dt_rearm_s);
        let prev_hold = gov.hold_secs;
        gov.update_with_floor(raw_attack, 0, t);
        assert_eq!(gov.hold_secs, 36);
        assert!(gov.hold_secs >= prev_hold);
        assert!(gov.hold_secs <= SMART_AUTO_MAX_HOLD_SECS);
        assert_eq!(gov.hold_until, t + Duration::from_secs(36));

        // Release again via real steps and escalate 2: 36 -> 90 s (cap).
        let (v_rel2, t2) = release_via_steps(&mut gov, raw_quiet, t + Duration::from_secs(36));
        assert!(v_rel2 <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert_eq!(gov.last_release_at, Some(t2));
        t = t2;

        t += Duration::from_secs(dt_rearm_s);
        let prev_hold = gov.hold_secs;
        gov.update_with_floor(raw_attack, 0, t);
        assert_eq!(gov.hold_secs, 90);
        assert!(gov.hold_secs >= prev_hold);
        assert!(gov.hold_secs <= SMART_AUTO_MAX_HOLD_SECS);

        // Release again via real steps and verify clean reset iff uninterrupted quiet >= 90 s.
        let (v_rel3, t_rel) = release_via_steps(&mut gov, raw_quiet, t + Duration::from_secs(90));
        assert!(v_rel3 <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert_eq!(gov.last_release_at, Some(t_rel));

        let t_check = t_rel + Duration::from_secs(dt_reset_s);
        let _ = gov.update_with_floor(raw_quiet, 0, t_check);
        if dt_reset_s >= SMART_AUTO_HOLD_RESET_AFTER.as_secs() {
            assert_eq!(gov.hold_secs, SMART_AUTO_LOSS_HOLD.as_secs());
            kani::cover!(true, "hold_reset_reached");
        } else {
            assert_eq!(gov.hold_secs, SMART_AUTO_MAX_HOLD_SECS);
            kani::cover!(true, "hold_preserved_before_reset");
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_loss_governor_release_floor_blocks_lossless_and_release_stamp() {
        let base = kani_epoch();
        let raw_attack: u16 = kani::any();
        let raw_quiet: u16 = kani::any();
        let dt_after_hold_s: u64 = kani::any();

        kani::assume(raw_attack > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE && raw_attack <= 1000);
        kani::assume(raw_quiet <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        kani::assume(dt_after_hold_s >= SMART_AUTO_LOSS_HOLD.as_secs() && dt_after_hold_s < 120);

        let mut gov = LossGovernorGeneric::new(base);
        gov.update_with_floor(raw_attack, 0, base);

        let t_after = base + Duration::from_secs(dt_after_hold_s);
        let out = gov.update_with_floor(raw_quiet, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE, t_after);

        // Floor keeps governor strictly above lossless threshold and never stamps last_release_at.
        assert!(out >= SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert!(out > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
        assert!(gov.last_release_at.is_none());
        kani::cover!(out == SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE, "clamped_to_floor");
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_smart_auto_probe_gate_dwell_and_no_premature_unlock() {
        let base = kani_epoch();
        let gov_value: u16 = kani::any();
        let raw_loss: u16 = kani::any();
        let hold_secs: u64 = kani::any();
        let dwell_elapsed_s: u64 = kani::any();
        let fast_collapses: u8 = kani::any();
        let lockout_active: bool = kani::any();
        let lockout_remaining_s: u64 = kani::any();

        kani::assume(gov_value > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE && gov_value <= 1000);
        kani::assume(raw_loss <= 1000);
        kani::assume(hold_secs <= SMART_AUTO_LOSS_HOLD.as_secs());
        kani::assume(dwell_elapsed_s <= 45);
        kani::assume(lockout_remaining_s <= 300);

        let mut gov = LossGovernorGeneric::new(base);
        gov.value = gov_value;
        gov.hold_until = base + Duration::from_secs(hold_secs);

        let mut gate = SmartAutoProbeGateGeneric::new();
        gate.dwell_since = Some(base);
        gate.fast_collapses = fast_collapses;
        let now = base + Duration::from_secs(dwell_elapsed_s);
        if lockout_active {
            gate.lockout_until = Some(now + Duration::from_secs(lockout_remaining_s));
        }

        let (floor, expired) = gate.release_floor(raw_loss, &gov, now);

        // Lockout expiry check.
        if lockout_active && lockout_remaining_s == 0 {
            assert!(expired);
            assert!(gate.lockout_until.is_none());
            kani::cover!(true, "lockout_expired");
        } else {
            assert!(!expired);
        }

        let required_dwell_s = if fast_collapses >= 1 {
            SMART_AUTO_PROBE_DWELL_BACKOFF.as_secs()
        } else {
            SMART_AUTO_PROBE_DWELL.as_secs()
        };

        // Open lockout, active hold window, or high loss must never unlock Lossless.
        if lockout_active && lockout_remaining_s > 0 {
            assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
            kani::cover!(true, "lockout_blocks_probe");
        } else if now < gov.hold_until {
            assert!(gate.dwell_since.is_none());
            assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
            kani::cover!(true, "hold_window_blocks_probe");
        } else if raw_loss > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE
            || gov_value > SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE
        {
            assert!(gate.dwell_since.is_none());
            assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
            kani::cover!(true, "high_loss_clears_dwell");
        } else if dwell_elapsed_s < required_dwell_s {
            assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
            if fast_collapses >= 1 && dwell_elapsed_s >= SMART_AUTO_PROBE_DWELL.as_secs() {
                kani::cover!(true, "backoff_dwell_blocks_after_15s");
            } else {
                kani::cover!(true, "dwell_not_yet_met");
            }
        } else {
            assert_eq!(floor, 0);
            if fast_collapses >= 1 {
                kani::cover!(true, "backoff_dwell_met_unlocks");
            } else {
                kani::cover!(true, "base_dwell_met_unlocks");
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_smart_auto_probe_gate_fast_collapse_lockout_and_reset() {
        let base = kani_epoch();
        let prior_collapses: u8 = kani::any();
        let prior_suppress: bool = kani::any();
        let elapsed_s: u64 = kani::any();
        let worst_loss: u16 = kani::any();
        let collapse_to_opus: bool = kani::any();

        kani::assume(elapsed_s <= 90);
        kani::assume(worst_loss <= 1000);

        let mut gate = SmartAutoProbeGateGeneric::new();
        gate.was_lossless = true;
        gate.last_entered_lossless = Some(base);
        gate.fast_collapses = prior_collapses;
        gate.suppress_pair_fec = prior_suppress;

        let now = base + Duration::from_secs(elapsed_s);
        let next_mode = if collapse_to_opus {
            CodecMode::OpusRld
        } else {
            CodecMode::StudioLosslessLpc
        };

        let locked_out = gate.observe_tx_mode(next_mode, worst_loss, now);

        if !collapse_to_opus {
            assert!(gate.was_lossless);
            assert!(!locked_out);
            if elapsed_s >= SMART_AUTO_COLLAPSE_RESET_AFTER.as_secs() {
                assert_eq!(gate.fast_collapses, 0);
                assert!(!gate.suppress_pair_fec);
                kani::cover!(true, "lossless_resets_collapses_at_60s");
            } else {
                assert_eq!(gate.fast_collapses, prior_collapses);
                assert_eq!(gate.suppress_pair_fec, prior_suppress);
                kani::cover!(true, "lossless_preserves_before_60s");
            }
        } else {
            assert!(!gate.was_lossless);
            assert!(gate.last_entered_lossless.is_none());
            if worst_loss <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE {
                // BT-switch guard: must not count as fast collapse.
                assert_eq!(gate.fast_collapses, prior_collapses);
                assert_eq!(gate.suppress_pair_fec, prior_suppress);
                assert!(!locked_out);
                kani::cover!(true, "bt_guard_ignores_low_loss");
            } else if elapsed_s < SMART_AUTO_FAST_COLLAPSE_WINDOW.as_secs() {
                let expected = prior_collapses.saturating_add(1);
                assert_eq!(gate.fast_collapses, expected);
                assert!(gate.suppress_pair_fec);
                if expected >= SMART_AUTO_LOCKOUT_COLLAPSE_COUNT {
                    assert!(locked_out);
                    assert_eq!(gate.lockout_until, Some(now + SMART_AUTO_LOSSLESS_LOCKOUT));
                    kani::cover!(true, "fast_collapse_triggers_lockout");
                } else {
                    assert!(!locked_out);
                    assert!(gate.lockout_until.is_none());
                    kani::cover!(true, "first_fast_collapse_no_lockout");
                }
            } else {
                // 25..60 s (and >= 60 s) collapses intentionally preserve fast_collapses.
                assert_eq!(gate.fast_collapses, prior_collapses);
                assert_eq!(gate.suppress_pair_fec, prior_suppress);
                assert!(!locked_out);
                kani::cover!(true, "non_fast_collapse_preserves_count");
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_smart_auto_probe_gate_dtx_silence_pauses_timers() {
        let base = kani_epoch();
        let pre_dtx_s: u64 = kani::any();
        let dtx1_s: u64 = kani::any();
        let dtx2_s: u64 = kani::any();
        let active_s: u64 = kani::any();
        kani::assume(pre_dtx_s > 0 && pre_dtx_s <= 20);
        kani::assume(dtx1_s <= 60);
        kani::assume(dtx2_s <= 60);
        kani::assume(active_s <= 90);

        // Initial silence before any TX tick (`last_tick == None`) is a clean no-op
        // that only seeds `last_tick`.
        let mut fresh = SmartAutoProbeGateGeneric::new();
        fresh.observe_dtx_silence(base);
        assert_eq!(fresh.last_tick, Some(base));
        assert_eq!(fresh.last_entered_lossless, None);
        assert_eq!(fresh.dwell_since, None);

        let mut gate = SmartAutoProbeGateGeneric::new();
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
        // Advance active time before DTX starts.
        let t_pre = base + Duration::from_secs(pre_dtx_s);
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t_pre));

        // Two consecutive DTX silence ticks accumulate pause duration.
        let t_dtx1 = t_pre + Duration::from_secs(dtx1_s);
        gate.observe_dtx_silence(t_dtx1);
        let t_dtx2 = t_dtx1 + Duration::from_secs(dtx2_s);
        gate.observe_dtx_silence(t_dtx2);
        let total_dtx = Duration::from_secs(dtx1_s + dtx2_s);

        // Active Lossless duration must shift forward by exact accumulated DTX duration.
        assert_eq!(gate.last_entered_lossless, Some(base + total_dtx));
        assert_eq!(gate.last_tick, Some(t_dtx2));

        // Rollback guard: timestamps earlier than last_tick must be ignored by both methods.
        gate.observe_dtx_silence(base);
        assert!(!gate.observe_tx_mode(
            CodecMode::OpusRld,
            SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 1,
            base,
        ));
        assert_eq!(gate.last_tick, Some(t_dtx2));
        assert_eq!(gate.last_entered_lossless, Some(base + total_dtx));
        assert_eq!(gate.fast_collapses, 0);

        let t_collapse = t_dtx2 + Duration::from_secs(active_s);
        let _ = gate.observe_tx_mode(
            CodecMode::OpusRld,
            SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 1,
            t_collapse,
        );
        if pre_dtx_s + active_s < SMART_AUTO_FAST_COLLAPSE_WINDOW.as_secs() {
            assert_eq!(gate.fast_collapses, 1);
            kani::cover!(true, "dtx_gap_preserves_fast_collapse");
        } else {
            assert_eq!(gate.fast_collapses, 0);
            kani::cover!(true, "active_lossless_past_25s_not_fast");
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_smart_auto_probe_gate_dtx_silence_pauses_release_floor_dwell() {
        let base = kani_epoch();
        let pre_dwell_s: u64 = kani::any();
        let dtx1_s: u64 = kani::any();
        let dtx2_s: u64 = kani::any();
        let post_dwell_s: u64 = kani::any();
        kani::assume(pre_dwell_s <= 10);
        kani::assume(dtx1_s <= 60);
        kani::assume(dtx2_s <= 60);
        kani::assume(post_dwell_s <= 25);

        let mut gate = SmartAutoProbeGateGeneric::new();
        // Governor in Tier-1 compressed band (46..=90‰) with hold already expired.
        let mut gov = LossGovernorGeneric::new(base);
        gov.value = SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 10;
        gov.hold_until = base;
        // Arm dwell_since legitimately through release_floor (while was_lossless == false).
        let (floor0, _) = gate.release_floor(0, &gov, base);
        assert_eq!(floor0, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
        assert_eq!(gate.dwell_since, Some(base));
        assert!(!gate.observe_tx_mode(CodecMode::OpusRld, 0, base));

        // Advance active pre-DTX time, then pause across two DTX silence ticks.
        let t_pre = base + Duration::from_secs(pre_dwell_s);
        assert!(!gate.observe_tx_mode(CodecMode::OpusRld, 0, t_pre));
        let t_dtx1 = t_pre + Duration::from_secs(dtx1_s);
        gate.observe_dtx_silence(t_dtx1);
        let t_dtx2 = t_dtx1 + Duration::from_secs(dtx2_s);
        gate.observe_dtx_silence(t_dtx2);
        let total_dtx = Duration::from_secs(dtx1_s + dtx2_s);
        assert_eq!(gate.dwell_since, Some(base + total_dtx));

        // Evaluate release_floor after post_dwell_s of active audio: only active
        // time (pre_dwell_s + post_dwell_s) counts toward SMART_AUTO_PROBE_DWELL.
        let t_eval = t_dtx2 + Duration::from_secs(post_dwell_s);
        let (floor_after, _) = gate.release_floor(0, &gov, t_eval);
        if pre_dwell_s + post_dwell_s >= SMART_AUTO_PROBE_DWELL.as_secs() {
            assert_eq!(floor_after, 0);
            kani::cover!(true, "dwell_met_after_active_time");
        } else {
            assert_eq!(floor_after, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
            kani::cover!(true, "dtx_gap_does_not_satisfy_dwell");
        }
    }
}


