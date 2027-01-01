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

/// Stepped-down adaptive cushion floor for sustained clean wired USB links
/// (`4.0 sf` = `10.0 ms`), reached after [`USB_CLEAN_STEPDOWN_WINDOWS`]
/// consecutive clean 500 ms feedback windows when `hal_burst_sf <= 2.0`.
pub const USB_CLEAN_FLOOR_SUBFRAMES: f32 = 4.0;

/// Number of consecutive clean 500 ms feedback windows (`3.0 s`) required
/// before a wired USB link with `hal_burst_sf <= 2.0` steps its floor down
/// from [`USB_ADAPTIVE_MIN_SUBFRAMES`] (`6.0 sf` / `15.0 ms`) to
/// [`USB_CLEAN_FLOOR_SUBFRAMES`] (`4.0 sf` / `10.0 ms`).
pub const USB_CLEAN_STEPDOWN_WINDOWS: u16 = 6;

/// Effective adaptive cushion floor for a wired USB link.
///
/// Preserves [`USB_ADAPTIVE_MIN_SUBFRAMES`] (`6.0 sf` / `15.0 ms`) at startup,
/// after any spike/loss/PLC stall, or when the client HAL drains more than
/// `5.0 ms` (`hal_burst_sf > 2.0` or non-finite). Steps down to
/// [`USB_CLEAN_FLOOR_SUBFRAMES`] (`4.0 sf` / `10.0 ms`) when `gaming_lock`
/// is active or after [`USB_CLEAN_STEPDOWN_WINDOWS`] consecutive clean
/// feedback windows on a low-HAL-burst USB link.
#[inline]
pub fn usb_clean_floor_subframes(hal_burst_sf: f32, clean_windows: u16, gaming_lock: bool) -> f32 {
    if hal_burst_sf.is_finite()
        && (0.0..=2.0).contains(&hal_burst_sf)
        && (gaming_lock || clean_windows >= USB_CLEAN_STEPDOWN_WINDOWS)
    {
        USB_CLEAN_FLOOR_SUBFRAMES
    } else {
        USB_ADAPTIVE_MIN_SUBFRAMES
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
    let floor = in_flight_wait_subframes(pkt_subframes).min(76);
    (adaptive_wifi_subframes.floor() as i16)
        .saturating_sub(4)
        .clamp(floor, 76)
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
///   `floor` in a single step (regardless of `scan_shield_subframes`) and
///   signals `consolidate_trim = true` so the RX loop waits for the decoupler
///   to drain and performs one single declicked trim instead of 8 fragmented
///   500 ms skips.
/// - Otherwise (low-FEC Wi-Fi `1..=15‰`, clean Wi-Fi with
///   `clean_recovery_windows < 2`, or small `<= 6.0 sf` excess), caps the
///   per-window step from [`decay_adaptive_cushion_for_link`] at
///   `SCAN_SHIELD_DECAY_STEP_SUBFRAMES * 2.0` (`0.40` sf) when
///   `scan_shield_subframes > 0.0 || fec_permille > 0` or `0.50` sf otherwise,
///   clamped to `>= floor`, so the clock resampler drains it smoothly without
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
    pub group_sync_active: bool,
}

/// Zero-allocation 5-slot lower-median + deadband/hysteresis filter for Android
/// AAudio hardware latency polling (`downstream_hw_delay_ms`).
///
/// Rejects upward HAL-burst sawtooth peaks via lower-median sorting on a stack
/// array, snaps immediately on the first sample or any genuine `>= 6 ms` shift,
/// holds within a `±2 ms` deadband, and clears cleanly on stream reopen/route
/// switch via [`Self::reset`].
#[cfg_attr(
    not(any(target_os = "android", test, feature = "sim-internals")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HwLatencyFilter {
    samples: [u16; 5],
    len: u8,
    write_idx: u8,
    published: u16,
}

#[cfg_attr(
    not(any(target_os = "android", test, feature = "sim-internals")),
    allow(dead_code)
)]
impl HwLatencyFilter {
    #[inline]
    pub const fn new() -> Self {
        Self {
            samples: [0; 5],
            len: 0,
            write_idx: 0,
            published: 0,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.len = 0;
        self.write_idx = 0;
        self.published = 0;
    }

    #[inline]
    pub fn published(&self) -> u16 {
        self.published
    }

    #[inline]
    pub fn push(&mut self, raw_ms: u16) -> u16 {
        self.samples[self.write_idx as usize] = raw_ms;
        self.write_idx = (self.write_idx + 1) % 5;
        if self.len < 5 {
            self.len += 1;
        }
        let len = self.len as usize;
        let mut sorted = [0u16; 5];
        sorted[..len].copy_from_slice(&self.samples[..len]);
        // Insertion sort over at most 5 elements (zero allocations).
        for i in 1..len {
            let key = sorted[i];
            let mut j = i;
            while j > 0 && sorted[j - 1] > key {
                sorted[j] = sorted[j - 1];
                j -= 1;
            }
            sorted[j] = key;
        }
        let baseline = sorted[(len - 1) / 2];
        if self.published == 0 || baseline.abs_diff(self.published) >= 6 {
            self.published = baseline;
        } else if baseline.abs_diff(self.published) <= 2 {
            // Hold published value within ±2 ms deadband.
        } else {
            self.published = baseline;
        }
        self.published
    }
}

/// Computes exact stereo-aligned sample padding for fractional Group Sync
/// lead-in cushion injection so alignment lands within 1 stereo frame (2 samples).
#[inline]
pub fn group_sync_fractional_pad_samples(
    target_buf_sf: f32,
    base_target_sf: f32,
    net_now_sf: f32,
    fifo_now_sf: f32,
    one_sf_samples: f32,
) -> usize {
    if !target_buf_sf.is_finite()
        || !base_target_sf.is_finite()
        || !net_now_sf.is_finite()
        || !fifo_now_sf.is_finite()
        || !one_sf_samples.is_finite()
        || one_sf_samples <= 0.0
    {
        return 0;
    }
    let extra_sf = (target_buf_sf - (net_now_sf + fifo_now_sf))
        .clamp(0.0, (target_buf_sf - base_target_sf).max(0.0));
    ((extra_sf * one_sf_samples).round() as usize) & !1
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
    pending_drop_sf: f32,
    live_edge_offset_sf: f32,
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
        self.pending_drop_sf = 0.0;
        self.live_edge_offset_sf = 0.0;
    }

    /// Account for a discrete playhead hold when a live-edge PLC tick pushes
    /// concealment audio into `burst_fifo` without advancing `next_play_seq`.
    ///
    /// Shifting the active anchor by the bounded hold step keeps `obs - anchor`
    /// centered around zero so the clock-drift PI loop does not wind positive
    /// from synthetic PLC depth when `raw_setpoint` stays flat or decays.
    /// Maximum cumulative live-edge PLC hold offset (`2.0 sf` = 5 ms).
    /// Larger deficits belong to adaptive cushion / backlog-trim / resync,
    /// not a permanent anchor shift.
    pub const MAX_LIVE_EDGE_OFFSET_SF: f32 = 2.0;

    #[inline]
    pub fn on_live_edge_plc_hold(&mut self, max_step_sf: f32) -> bool {
        let cur_offset = if self.live_edge_offset_sf.is_finite() {
            self.live_edge_offset_sf.clamp(0.0, Self::MAX_LIVE_EDGE_OFFSET_SF)
        } else {
            0.0
        };
        self.live_edge_offset_sf = cur_offset;
        if !max_step_sf.is_finite() || max_step_sf <= 0.0 {
            return false;
        }
        let remaining = (Self::MAX_LIVE_EDGE_OFFSET_SF - cur_offset).max(0.0);
        let step = max_step_sf.min(1.0).min(remaining);
        if step <= 0.0 {
            return false;
        }
        let mut applied_shift = false;
        if let Some(anchor) = self.anchored {
            let base = if anchor.is_finite() {
                anchor.clamp(1.0, 200.0)
            } else {
                1.0
            };
            let next = (base + step).clamp(1.0, 200.0);
            if next.is_finite() {
                let applied = (next - base).max(0.0);
                self.anchored = Some(next);
                self.live_edge_offset_sf =
                    (cur_offset + applied).clamp(0.0, Self::MAX_LIVE_EDGE_OFFSET_SF);
                applied_shift = applied > 0.0;
            }
        }
        self.win_obs_sum = 0.0;
        self.win_obs_count = 0;
        applied_shift
    }

    /// Reduce the tracked live-edge PLC offset (and undo the corresponding
    /// portion of any synthetic live-edge anchor lift) after a backlog trim,
    /// live jump, or sustained-gap rollback.
    #[inline]
    pub fn on_backlog_trim(&mut self, skipped_sf: f32) -> bool {
        let live_offset = if self.live_edge_offset_sf.is_finite() {
            self.live_edge_offset_sf.clamp(0.0, Self::MAX_LIVE_EDGE_OFFSET_SF)
        } else {
            0.0
        };
        if !skipped_sf.is_finite() || skipped_sf <= 0.0 {
            self.live_edge_offset_sf = live_offset;
            return false;
        }
        let consumed = live_offset.min(skipped_sf);
        self.live_edge_offset_sf = (live_offset - consumed).max(0.0);
        if consumed > 0.0 {
            if let Some(anchor) = self.anchored {
                let base = if anchor.is_finite() {
                    anchor.clamp(1.0, 200.0)
                } else {
                    1.0
                };
                self.anchored = Some((base - consumed).clamp(1.0, 200.0));
            }
            self.win_obs_sum = 0.0;
            self.win_obs_count = 0;
            true
        } else {
            false
        }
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
        if !sample.obs.is_finite()
            || !sample.raw_setpoint.is_finite()
            || !lower_bound.is_finite()
            || !upper_bound.is_finite()
        {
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
        if sample.group_sync_active {
            let delta = sample.raw_setpoint - prev_raw;
            if delta.abs() > 0.05 {
                anchor = (anchor + delta).clamp(lower_bound, upper_bound);
                self.win_obs_sum = 0.0;
                self.win_obs_count = 0;
                self.pending_drop_sf = 0.0;
                resampler.reset_clock_window();
                self.prev_raw = Some(sample.raw_setpoint);
            }
            self.anchored = Some(anchor);
            return Some(anchor);
        }
        let live_offset = if self.live_edge_offset_sf.is_finite() {
            self.live_edge_offset_sf.clamp(0.0, Self::MAX_LIVE_EDGE_OFFSET_SF)
        } else {
            0.0
        };
        let live_inflated = live_offset > 0.0 && anchor > sample.raw_setpoint + 0.25;
        if sample.raw_setpoint < prev_raw - 0.1 {
            let delta = prev_raw - sample.raw_setpoint;
            let drop_floor = anchor
                .min(sample.raw_setpoint.min(sample.base_setpoint) + live_offset)
                .clamp(1.0, upper_bound);
            anchor = (anchor - delta).max(drop_floor);
            self.win_obs_sum = 0.0;
            self.win_obs_count = 0;
            self.pending_drop_sf += delta;
            if self.pending_drop_sf >= 0.5 {
                resampler.reset_clock_window();
                self.pending_drop_sf = 0.0;
            }
        } else if sample.raw_setpoint > anchor + 1.0
            || inflated_above_raw
            || live_inflated
            || below_raw
        {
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
                        let raised = target_up - anchor;
                        self.live_edge_offset_sf = (live_offset - raised).max(0.0);
                        anchor = target_up;
                        self.pending_drop_sf = 0.0;
                        resampler.reset_clock_window();
                    }
                } else if (inflated_above_raw || live_inflated) && mean < anchor - 0.6 {
                    let target_down =
                        mean.max(sample.raw_setpoint).clamp(lower_bound, upper_bound);
                    if target_down < anchor {
                        let dropped = anchor - target_down;
                        self.live_edge_offset_sf = (live_offset - dropped).max(0.0);
                        anchor = target_down;
                        self.pending_drop_sf = 0.0;
                        resampler.reset_clock_window();
                    }
                }
            }
        } else {
            self.win_obs_sum = 0.0;
            self.win_obs_count = 0;
        }
        if sample.raw_setpoint > prev_raw {
            self.pending_drop_sf =
                (self.pending_drop_sf - (sample.raw_setpoint - prev_raw)).max(0.0);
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
    live_edge_plc: u32,
    late_drops: u32,
    last_permille: u16,
    last_true_loss_permille: u16,
    last_late_drop_permille: u16,
    elevated_loss_windows: u8,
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

    /// Record a PLC tick, distinguishing true in-flight gap loss
    /// (`was_live_edge == false`) from live-edge clump stalls
    /// (`was_live_edge == true`).
    ///
    /// Pure 0%-wire-loss AP clump stalls (windows with zero gap loss / FEC
    /// recovery) do not pollute `fec_rate_permille` or `true_loss_permille`.
    /// When real gap loss or FEC recovery also occurs in the same window,
    /// live-edge stalls count toward the loss rate so host `SmartAuto`
    /// downshifts promptly under sustained ramp starvation.
    #[inline]
    pub fn record_plc_event(&mut self, was_live_edge: bool) {
        if was_live_edge {
            self.live_edge_plc = self.live_edge_plc.saturating_add(1);
        } else {
            self.record_plc();
        }
    }

    /// Record late-arrival subframe drops for v3 `late_drop_permille`.
    #[inline]
    pub fn record_late_drop(&mut self, count: u32) {
        self.late_drops = self.late_drops.saturating_add(count);
    }

    /// Close the window and return the FEC recovery / congestion rate in permille.
    ///
    /// `last_true_loss_permille` strictly reports real unrecovered gap PLC
    /// (`self.plc`) and is never inflated by live-edge starvation stalls or
    /// FEC-healed frames. `last_permille` folds `live_edge_plc` only when
    /// genuine multi-frame wire loss (`self.plc > 0 || self.fec >= 2`) occurs
    /// in the same window—eliminating the single-FEC-heal amplification cliff—
    /// while preserving `SmartAuto`'s additive `late_drop` sensitivity during
    /// real congestion.
    #[inline]
    pub fn close(&mut self) -> u16 {
        let has_wire_loss = self.plc > 0 || self.fec >= 2;
        let live_edge = if has_wire_loss {
            self.live_edge_plc
        } else {
            0
        };
        let primary = u64::from(self.primary);
        let fec = u64::from(self.fec.saturating_add(live_edge));
        let plc = u64::from(self.plc);
        let late_drops = u64::from(self.late_drops);
        let total = (primary + fec).max(1);
        let plc_denom = (primary + u64::from(self.fec).max(plc)).max(1);
        let wire_permille = ((fec * 1000) / total).min(1000).min(u64::from(u16::MAX)) as u16;
        self.last_true_loss_permille =
            ((plc * 1000) / plc_denom).min(1000).min(u64::from(u16::MAX)) as u16;
        let late_denom = (primary + fec + late_drops).max(1);
        self.last_late_drop_permille =
            ((late_drops * 1000) / late_denom).min(1000).min(u64::from(u16::MAX)) as u16;
        let legacy_plc_plus_live_and_late =
            if has_wire_loss && live_edge > 0 && self.late_drops > 0 {
                let legacy_plc_plus_live = ((u64::from(self.plc.saturating_add(live_edge))
                    * 1000)
                    / total)
                    .min(1000) as u16;
                legacy_plc_plus_live.saturating_add(self.last_late_drop_permille)
            } else {
                0
            };
        self.last_permille = wire_permille.max(legacy_plc_plus_live_and_late).min(1000);
        if wire_permille >= LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE {
            self.elevated_loss_windows = self.elevated_loss_windows.saturating_add(1);
        } else {
            self.elevated_loss_windows = 0;
        }
        self.primary = 0;
        self.fec = 0;
        self.plc = 0;
        self.live_edge_plc = 0;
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

    /// Count of consecutive closed 500 ms windows with
    /// `last_permille >= LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE`.
    #[inline]
    pub fn elevated_loss_windows(&self) -> u8 {
        self.elevated_loss_windows
    }

    /// Discard partial and cached counters across HAL stream reopens so
    /// blocking AAudio/CPAL reopens never report a false loss spike to the host.
    #[inline]
    pub fn reset(&mut self) {
        self.primary = 0;
        self.fec = 0;
        self.plc = 0;
        self.live_edge_plc = 0;
        self.late_drops = 0;
        self.last_permille = 0;
        self.last_true_loss_permille = 0;
        self.last_late_drop_permille = 0;
        self.elevated_loss_windows = 0;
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
        self.last_tx_timestamp_us = 0;
    }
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

/// Deep-cushion threshold (120 ms = 48 subframes, strictly above the 36 sf
/// non-BT Wi-Fi base ceiling) above which post-stall backlog trims drain down
/// to `keep_margin` while keeping the legacy `max_over + 3.0` trigger ceiling.
pub const DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES: f32 = 48.0;

/// Minimum recent loss rate (150 permille = 15%) before deep-cushion backlog
/// trims reduce `keep_margin` below legacy `max_over`. Keeps low-loss ramps and
/// AP clumps (`wifi_ramp190_slow`, `wifi_ap_clump_184`) from taking extra-deep
/// trim bites while preserving `wifi_loss_30pct` trim count bounds.
pub const DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE: u16 = 150;

/// Maximum recent loss rate (25 permille = 2.5%) for clean/low-loss Wi-Fi AP
/// clump slack on `pkt_subframes >= 4` framing (and `pkt_subframes >= 2` at or
/// above [`DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES`]). Losses in `25..150‰` stay on
/// the legacy `(max_over, 3.0)` hysteresis so crossing `149 -> 150‰` keeps
/// `trigger_ceiling` continuous at `max_over + 3.0` (`13.0 sf` for `sf=4`).
pub const LOW_LOSS_CLUMP_SLACK_MAX_PERMILLE: u16 = 25;

/// Returns `(margin_sf, trigger_extra_sf)` for `trim_post_stall_backlog_with_hal_and_loss`.
///
/// - High-loss (`last_loss_permille >= DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE`) at or above
///   [`DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES`]: reduces `keep_margin` to
///   `(max_over - pkt.max(4.0)).max(hal_burst_sf)` while preserving the legacy
///   `max_over + 3.0` trigger ceiling.
/// - Clean/low-loss (`last_loss_permille < LOW_LOSS_CLUMP_SLACK_MAX_PERMILLE`) with
///   `pkt_subframes >= 4` framing (e.g. `opus_160k sf=4`), or `pkt_subframes >= 2`
///   strictly in the deep-cushion regime (`target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES`,
///   120 ms): widens `trigger_extra` by `+pkt.max(4.0)` subframes while keeping
///   `keep_margin` at `max_over` so transient Wi-Fi AP clump flushes are absorbed
///   without firing premature `BacklogTrim` skips (trim-starve loops) or leaving
///   permanent post-trim latency behind. Including `sf=3` keeps trigger ceilings
///   monotonic across `sf=1..=4`.
/// - Otherwise (`25..150‰`, `pkt_subframes <= 1`, `pkt_subframes` in `2..=3` below the deep
///   threshold, or high-loss below deep threshold): preserves exact legacy
///   `(max_over, 3.0)` hysteresis.
#[inline]
pub fn post_stall_trim_slack_for_loss(
    target_buf: f32,
    pkt_subframes: u8,
    hal_burst_sf: f32,
    last_loss_permille: u16,
) -> (f32, f32) {
    let pkt = pkt_subframes.max(1) as f32;
    let max_over = max_backlog_over_target_subframes(pkt_subframes).max(hal_burst_sf + pkt + 1.0);
    if last_loss_permille >= DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE
        && target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES
    {
        let trigger_ceiling = max_over + 3.0;
        let keep_margin = (max_over - pkt.max(4.0)).max(hal_burst_sf);
        let trigger_extra = (trigger_ceiling - keep_margin).max(3.0);
        (keep_margin, trigger_extra)
    } else if last_loss_permille < LOW_LOSS_CLUMP_SLACK_MAX_PERMILLE
        && (pkt_subframes >= 4
            || (pkt_subframes >= 2 && target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES))
    {
        (max_over, 3.0 + pkt.max(4.0))
    } else {
        (max_over, 3.0)
    }
}

/// Returns `(margin_sf, trigger_extra_sf)` for `trim_post_stall_backlog_with_hal`.
///
/// Below [`DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES`] preserves the full low-latency
/// 2-packet + 2 + 3 sf hysteresis untouched. At or above 48.0 sf (deep-cushion /
/// scan-shield regime), preserves the legacy `target_buf + max_over + 3.0`
/// trigger ceiling so ramp/step/clump scenarios do not micro-trim prematurely,
/// while widening hysteresis by at least `max(pkt, 4)` sf so trailing burst
/// packets are absorbed without firing a fragmented second micro-trim or
/// taking overly deep trim bites.
#[inline]
#[allow(dead_code)]
pub fn post_stall_trim_slack(target_buf: f32, pkt_subframes: u8, hal_burst_sf: f32) -> (f32, f32) {
    post_stall_trim_slack_for_loss(
        target_buf,
        pkt_subframes,
        hal_burst_sf,
        DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn trim_post_stall_backlog_with_hal_and_loss(
    latest_rx_seq: u16,
    next_play_seq: &mut u16,
    net_subframes: &mut f32,
    fifo_subframes: f32,
    target_buf: f32,
    pkt_subframes: u8,
    hal_burst_sf: f32,
    last_loss_permille: u16,
) -> bool {
    let (max_over, trigger_extra) = post_stall_trim_slack_for_loss(
        target_buf,
        pkt_subframes,
        hal_burst_sf,
        last_loss_permille,
    );
    trim_backlog_to_margin(
        latest_rx_seq,
        next_play_seq,
        net_subframes,
        fifo_subframes,
        target_buf,
        max_over,
        trigger_extra,
        0.0,
    )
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
    trim_post_stall_backlog_with_hal_and_loss(
        latest_rx_seq,
        next_play_seq,
        net_subframes,
        fifo_subframes,
        target_buf,
        pkt_subframes,
        hal_burst_sf,
        DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE,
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
/// Minimum total arrival-spike span (34 sf = 85 ms, safely above the 70 ms
/// 2-sf non-BT Wi-Fi ceiling) that arms `scan_shield` via arrival-spike
/// detection without waiting for 120 ms of post-drain empty ticks.
pub const NON_BT_SPIKE_SHIELD_MIN_SUBFRAMES: u16 = 34;
/// Required margin above the route's active `normal_ceiling` (6 sf = 15 ms)
/// before a non-BT arrival spike arms `scan_shield`: 28+6=34 sf (85 ms) on
/// standard 2-sf Wi-Fi, 36+6=42 sf (105 ms) on 4-sf Wi-Fi, and 37+6=43 sf
/// (107.5 ms) on 20 ms HAL routes, preventing false shield arms inside or
/// right at the route's normal jitter ceiling.
pub const NON_BT_SPIKE_SHIELD_MARGIN_SUBFRAMES: u16 = 6;
/// Minimum separation between two distinct scan-shield bursts so packets in
/// the same post-stall flush clump do not count as a repeat burst.
pub const SCAN_SHIELD_REPEAT_BURST_DEBOUNCE: Duration = Duration::from_millis(500);
/// Window within which a second distinct scan-shield burst promotes the shield
/// from fast 3 s clean-window disarm to the periodic-scan hold.
pub const SCAN_SHIELD_REPEAT_BURST_WINDOW: Duration = Duration::from_secs(20);
/// Hold duration for periodic non-BT Wi-Fi scan bursts (6 s, refreshed on each
/// new burst): bridges periodic OS/firmware scan cadences continuously while
/// still allowing clean recovery within ~10 s once the link settles.
pub const SCAN_SHIELD_REPEAT_BURST_HOLD: Duration = Duration::from_secs(6);

/// USB tethering repeat-stall protection: isolated USB hiccups stay capped at
/// `USB_ADAPTIVE_MAX_SUBFRAMES` (30 ms), while repeated `>= 25 ms` stalls
/// within 10 s temporarily lift the USB ceiling to 42.5 ms for 8 s so RNDIS/NCM
/// 30-40 ms stall clusters play cleanly without raising clean-USB latency.
pub const USB_REPEAT_STALL_THRESHOLD_US: f32 = 25_000.0;
pub const USB_REPEAT_STALL_DEBOUNCE: Duration = Duration::from_millis(250);
pub const USB_REPEAT_STALL_WINDOW: Duration = Duration::from_secs(10);
pub const USB_REPEAT_STALL_HOLD: Duration = Duration::from_secs(8);
pub const USB_REPEAT_STALL_MAX_SUBFRAMES: f32 = 17.0; // 42.5 ms

#[inline]
fn next_scan_shield_subframes(current: f32, consecutive_empty_ticks: u16) -> f32 {
    let needed = (consecutive_empty_ticks as f32 + 12.0).min(SCAN_SHIELD_MAX_SUBFRAMES);
    current.max(needed)
}

/// Arms `scan_shield` from an arrival-spike span (total stall duration, rather
/// than post-drain empty ticks). On BT links, `>= 20 sf` (50 ms) arms the
/// shield; on non-BT Wi-Fi, spikes must exceed the route's active
/// `normal_ceiling_sf` by at least `NON_BT_SPIKE_SHIELD_MARGIN_SUBFRAMES`
/// (+15 ms, floor `NON_BT_SPIKE_SHIELD_MIN_SUBFRAMES` = 85 ms) so periodic
/// 85-135 ms off-channel radio pauses on standard 2-sf routes are absorbed
/// without falsely arming on 4-sf or high-HAL routes whose normal ceiling is
/// already 90-100 ms.
#[inline]
pub fn update_scan_shield_from_spike(
    bt_active: bool,
    normal_ceiling_sf: f32,
    spike_subframes: u16,
    now: Instant,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
) -> bool {
    let trigger = if bt_active {
        spike_subframes >= SCAN_SHIELD_TRIGGER_EMPTY_TICKS
    } else {
        if !normal_ceiling_sf.is_finite() {
            return false;
        }
        let min_trigger = (normal_ceiling_sf.ceil().max(0.0) as u16)
            .saturating_add(NON_BT_SPIKE_SHIELD_MARGIN_SUBFRAMES)
            .max(NON_BT_SPIKE_SHIELD_MIN_SUBFRAMES);
        spike_subframes >= min_trigger
    };
    if trigger {
        let headroom = if bt_active || spike_subframes >= SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS {
            12.0
        } else {
            6.0
        };
        let needed = (spike_subframes as f32 + headroom).min(SCAN_SHIELD_MAX_SUBFRAMES);
        *shield_until = Some(now + SCAN_SHIELD_HOLD);
        *shield_subframes = shield_subframes.max(needed);
        return true;
    }
    false
}

/// Records a scan-shield arming burst. An isolated burst keeps the fast 3 s
/// clean-window disarm; a second distinct burst arriving `0.5 s ..= 20 s` later
/// arms `repeat_until` for `SCAN_SHIELD_REPEAT_BURST_HOLD` (6 s) so periodic off-channel
/// Wi-Fi scans do not repeatedly drop and re-starve the buffer.
#[inline]
pub fn record_scan_shield_burst(
    now: Instant,
    last_burst: &mut Option<Instant>,
    repeat_until: &mut Option<Instant>,
) -> bool {
    if let Some(prev) = *last_burst {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < SCAN_SHIELD_REPEAT_BURST_DEBOUNCE {
            return false;
        }
        if elapsed <= SCAN_SHIELD_REPEAT_BURST_WINDOW {
            *last_burst = Some(now);
            *repeat_until = Some(now + SCAN_SHIELD_REPEAT_BURST_HOLD);
            return true;
        }
    }
    *last_burst = Some(now);
    false
}

/// Tracks repeated `>= 25 ms` USB tethering stalls. Isolated stalls keep the
/// 30 ms base USB ceiling; a second distinct `>= 25 ms` stall arriving
/// `0.25 s ..= 10 s` later arms `repeat_until` for 8 s.
#[inline]
pub fn update_usb_repeat_stall(
    raw_spike_us: f32,
    now: Instant,
    last_stall: &mut Option<Instant>,
    repeat_until: &mut Option<Instant>,
) -> bool {
    if !raw_spike_us.is_finite() || raw_spike_us < USB_REPEAT_STALL_THRESHOLD_US {
        return false;
    }
    if let Some(prev) = *last_stall {
        let elapsed = now.saturating_duration_since(prev);
        if elapsed < USB_REPEAT_STALL_DEBOUNCE {
            return false;
        }
        if elapsed <= USB_REPEAT_STALL_WINDOW {
            *last_stall = Some(now);
            *repeat_until = Some(now + USB_REPEAT_STALL_HOLD);
            return true;
        }
    }
    *last_stall = Some(now);
    false
}

/// Effective USB adaptive ceiling: 30 ms (`USB_ADAPTIVE_MAX_SUBFRAMES`) on
/// normal/clean USB, temporarily lifted to 42.5 ms (`USB_REPEAT_STALL_MAX_SUBFRAMES`)
/// while repeated `>= 25 ms` USB stalls are active.
#[inline]
pub fn effective_usb_ceiling(
    hal_burst_sf: f32,
    hal_margin_sf: f32,
    repeat_stall_active: bool,
) -> f32 {
    let base = if repeat_stall_active {
        USB_REPEAT_STALL_MAX_SUBFRAMES
    } else {
        USB_ADAPTIVE_MAX_SUBFRAMES
    };
    base.max(hal_burst_sf + hal_margin_sf + 4.0)
}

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
        *shield_subframes = next_scan_shield_subframes(*shield_subframes, consecutive_empty_ticks);
        return true;
    }
    false
}

/// Returns `true` when a `STATUS_EMPTY` streak reflects genuine RX radio
/// silence (packets stopped arriving) rather than active random packet loss
/// where packets are still flowing (`rx_silence` stays near zero).
#[inline]
pub fn should_escalate_scan_shield(
    bt_active: bool,
    consecutive_empty_ticks: u16,
    rx_silence: Duration,
) -> bool {
    let trigger_ticks = if bt_active {
        SCAN_SHIELD_TRIGGER_EMPTY_TICKS
    } else {
        SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS
    };
    consecutive_empty_ticks >= trigger_ticks
        && rx_silence >= Duration::from_micros((trigger_ticks as u64) * 2_500)
}

/// Minimum forward jump span (90 ms, matching `base_wifi_ceiling(false, 4)`)
/// that promotes a non-BT `LiveJump` to arm `scan_shield` when recent loss/RED
/// recovery is active (`last_loss_permille >= LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE`).
pub const SCAN_SHIELD_RED_BURST_MIN_DELTA_SF: i16 = 36;

/// Minimum recent loss rate (20 permille = 2.0%) required before a non-BT
/// `LiveJump` promotes `scan_shield` arming. Prevents low-loss ramp scenarios
/// (e.g. `wifi_ramp190_high` at 0.7%) from prematurely arming `scan_shield`,
/// while keeping harsh bursting links (e.g. `seq_wrap_mid_clump` at 7.0%) protected.
pub const LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE: u16 = 20;

/// Minimum number of consecutive elevated 500 ms loss windows required before
/// a non-BT `LiveJump` promotes `scan_shield` arming. Prevents a single stall
/// burst (e.g. `wifi_ramp190_high`) from inflating one window and arming
/// `scan_shield`, while sustained bursting/clumping links remain protected.
pub const LIVE_JUMP_SCAN_SHIELD_MIN_ELEVATED_WINDOWS: u8 = 2;

/// Returns the effective stall span passed to [`update_scan_shield`] when a
/// live-edge jump occurs.
///
/// On non-BT Wi-Fi with sustained multi-window loss/RED
/// (`last_loss_permille >= 20`, i.e. 2%, for at least
/// [`LIVE_JUMP_SCAN_SHIELD_MIN_ELEVATED_WINDOWS`] consecutive 500 ms windows),
/// a live-edge jump whose forward span reaches at least 90 ms (`d_max >= 36 sf`)
/// after at least 40 ms of starvation (`pre_batch_empty_ticks >= 16`) indicates
/// a harsh bursting link rather than an isolated jitter glitch or single ramp
/// burst. Promoting the span to `SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS` (48 sf /
/// 120 ms) closes the 90-120 ms blind spot that otherwise causes repeated
/// `LiveJump`s.
#[inline]
pub fn live_jump_scan_shield_span(
    bt_active: bool,
    pre_batch_empty_ticks: u16,
    d_max: i16,
    last_loss_permille: u16,
    last_late_drop_permille: u16,
    elevated_loss_windows: u8,
) -> u16 {
    let stall_span = pre_batch_empty_ticks.max(d_max.max(0) as u16);
    let ramp_dominated = last_late_drop_permille.saturating_mul(2) >= last_loss_permille;
    let red_burst_jump = !bt_active
        && last_loss_permille >= LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE
        && elevated_loss_windows >= LIVE_JUMP_SCAN_SHIELD_MIN_ELEVATED_WINDOWS
        && !ramp_dominated
        && d_max >= SCAN_SHIELD_RED_BURST_MIN_DELTA_SF
        && pre_batch_empty_ticks >= 16;
    if red_burst_jump {
        stall_span.max(SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS)
    } else {
        stall_span
    }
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

/// Consecutive `0‰` clean 500 ms feedback windows (12.0 s) required to disarm a
/// Bluetooth coexistence `scan_shield` early once TDD clump bursts have stopped.
/// Longer than the 6-window (3.0 s) non-BT threshold to preserve BT clump protection.
pub const SCAN_SHIELD_BT_CLEAN_DISARM_WINDOWS: u16 = 24;

/// Disarm a Bluetooth `scan_shield` cleanly once `clean_windows` consecutive
/// `0‰` feedback windows have elapsed with zero empty ticks and an expired
/// cushion hold.
#[inline]
pub fn disarm_bt_scan_shield_on_clean_windows(
    bt_active: bool,
    clean_windows: u16,
    shield_until: &mut Option<Instant>,
    shield_subframes: &mut f32,
) -> bool {
    if !bt_active || clean_windows < SCAN_SHIELD_BT_CLEAN_DISARM_WINDOWS {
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

#[cfg(test)]
mod r2_t01_tests {
    use super::*;

    #[test]
    fn owd_tracker_reset_clears_last_tx_timestamp_us() {
        let mut tracker = OwdTracker::new();
        tracker.observe(10_000, 5_000, true);
        tracker.observe(22_000, 15_000, true);
        assert_eq!(tracker.last_tx_timestamp_us(), 15_000);
        tracker.reset();
        assert_eq!(tracker.last_tx_timestamp_us(), 0);
    }

    #[test]
    fn live_jump_scan_shield_span_promotes_only_non_bt_red_bursts() {
        // Non-BT with sustained multi-window loss/RED (>= 20 permille, >= 2 windows),
        // non-ramp-dominated late drops, >= 16 empty ticks, d_max >= 36 sf -> promoted to 48 sf.
        assert_eq!(
            live_jump_scan_shield_span(false, 20, 40, 70, 20, 2),
            SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS
        );
        assert_eq!(
            live_jump_scan_shield_span(false, 20, 40, 71, 20, 3),
            SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS
        );
        // Exact lower promotion boundary (20 permille = 2.0%, 2 elevated windows).
        assert_eq!(
            live_jump_scan_shield_span(
                false,
                16,
                SCAN_SHIELD_RED_BURST_MIN_DELTA_SF,
                LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE,
                9,
                LIVE_JUMP_SCAN_SHIELD_MIN_ELEVATED_WINDOWS,
            ),
            SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS
        );
        // Ramp-dominated late drops (e.g. wifi_ramp190_high: loss=208, late=130) must NOT promote.
        assert_eq!(live_jump_scan_shield_span(false, 16, 41, 208, 130, 16), 41);
        assert_eq!(live_jump_scan_shield_span(false, 16, 41, 208, 104, 16), 41);
        // Clumping loss (e.g. seq_wrap_mid_clump: loss=91, late=26) MUST promote.
        assert_eq!(
            live_jump_scan_shield_span(false, 16, 41, 91, 26, 3),
            SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS
        );
        // Single-window burst (even with high loss like 208 permille) must NOT promote.
        assert_eq!(live_jump_scan_shield_span(false, 20, 40, 208, 0, 0), 40);
        assert_eq!(live_jump_scan_shield_span(false, 20, 40, 208, 0, 1), 40);
        // Clean and low-loss links (0, 7, 19 permille) must NOT promote even across multiple windows.
        assert_eq!(live_jump_scan_shield_span(false, 20, 40, 0, 0, 4), 40);
        assert_eq!(live_jump_scan_shield_span(false, 20, 40, 7, 0, 4), 40);
        assert_eq!(live_jump_scan_shield_span(false, 20, 40, 19, 0, 4), 40);
        // Short starvation (< 16 empty ticks) must NOT promote.
        assert_eq!(live_jump_scan_shield_span(false, 15, 40, 100, 0, 2), 40);
        // Short jump delta (< 36 sf) must NOT promote.
        assert_eq!(live_jump_scan_shield_span(false, 20, 35, 100, 0, 2), 35);
        // Already >= 48 sf preserves larger span.
        assert_eq!(live_jump_scan_shield_span(false, 55, 62, 100, 0, 2), 62);
        // Negative d_max never underflows or wraps.
        assert_eq!(live_jump_scan_shield_span(false, 20, -10, 100, 0, 2), 20);
        // BT keeps existing stall_span unchanged.
        assert_eq!(live_jump_scan_shield_span(true, 20, 40, 100, 0, 2), 40);
    }

    #[test]
    fn t04_in_flight_wait_for_cushion_never_panics() {
        // pkt_subframes >= 39 previously made floor = 78 > 76 and panicked in .clamp().
        assert_eq!(in_flight_wait_for_cushion(39, 10.0), 76);
        assert_eq!(in_flight_wait_for_cushion(255, 10.0), 76);
        assert_eq!(in_flight_wait_for_cushion(1, f32::NAN), 3);
        assert_eq!(in_flight_wait_for_cushion(1, f32::NEG_INFINITY), 3);
        assert_eq!(in_flight_wait_for_cushion(1, f32::INFINITY), 76);
        assert_eq!(in_flight_wait_for_cushion(2, 20.0), 16);
    }
}

#[allow(unexpected_cfgs)]
mod kani_proofs {
    #[cfg(kani)]
    use super::*;

    #[cfg(kani)]
    #[kani::proof]
    fn kani_live_jump_scan_shield_span_safety_and_gating() {
        // Fully unconstrained inputs — ZERO `kani::assume`.
        let bt_active: bool = kani::any();
        let pre_batch_empty_ticks: u16 = kani::any();
        let d_max: i16 = kani::any();
        let last_loss_permille: u16 = kani::any();
        let last_late_drop_permille: u16 = kani::any();
        let elevated_loss_windows: u8 = kani::any();

        // (a) Zero panic / overflow across all i16::MIN..=i16::MAX and 0..=u16::MAX.
        let res = live_jump_scan_shield_span(
            bt_active,
            pre_batch_empty_ticks,
            d_max,
            last_loss_permille,
            last_late_drop_permille,
            elevated_loss_windows,
        );

        // (b) Result is always >= pre_batch_empty_ticks.
        assert!(res >= pre_batch_empty_ticks);

        // (c) Gating: when any of the 6 promotion conditions is false, return stall_span verbatim.
        let ramp_dominated = last_late_drop_permille.saturating_mul(2) >= last_loss_permille;
        let gated_out = bt_active
            || last_loss_permille < LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE
            || elevated_loss_windows < LIVE_JUMP_SCAN_SHIELD_MIN_ELEVATED_WINDOWS
            || ramp_dominated
            || pre_batch_empty_ticks < 16
            || d_max < SCAN_SHIELD_RED_BURST_MIN_DELTA_SF;
        let base_stall_span = pre_batch_empty_ticks.max(d_max.max(0) as u16);
        if gated_out {
            assert!(res == base_stall_span);
        } else {
            // (d) Promotion: when all 6 conditions hold, result is >= 48 sf (120 ms).
            assert!(res >= SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS);
            assert!(res == base_stall_span.max(SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS));
        }

        // Anti-vacuity witnesses confirming every branch and boundary is reachable.
        kani::cover!(
            !gated_out && base_stall_span < SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS,
            "promoted red burst jump"
        );
        kani::cover!(
            gated_out
                && !bt_active
                && last_loss_permille == 19
                && elevated_loss_windows >= 2
                && pre_batch_empty_ticks >= 16
                && d_max >= 36,
            "low-loss ramp just below 2% threshold gated out"
        );
        kani::cover!(
            gated_out
                && !bt_active
                && last_loss_permille >= 200
                && elevated_loss_windows == 1
                && pre_batch_empty_ticks >= 16
                && d_max >= 36,
            "single-window high-loss burst gated out"
        );
        kani::cover!(gated_out && d_max < 0, "negative d_max gated out");
        kani::cover!(
            gated_out
                && bt_active
                && last_loss_permille >= LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE
                && elevated_loss_windows >= 2
                && d_max >= 36,
            "BT excluded from promotion"
        );
        kani::cover!(
            pre_batch_empty_ticks == u16::MAX && d_max == i16::MIN,
            "extreme integer bounds"
        );
    }

    #[cfg(kani)]
    #[kani::proof]
    fn kani_scan_shield_bounded_cushion() {
        let consecutive_empty_ticks: u16 = kani::any();
        let initial_shield_sf: f32 = kani::any();
        kani::assume(
            initial_shield_sf.is_nan()
                || (initial_shield_sf.is_finite()
                    && initial_shield_sf >= 0.0
                    && initial_shield_sf <= SCAN_SHIELD_MAX_SUBFRAMES)
        );

        let next = next_scan_shield_subframes(initial_shield_sf, consecutive_empty_ticks);

        // Cushion never exceeds SCAN_SHIELD_MAX_SUBFRAMES and is never NaN/Inf.
        assert!(next.is_finite());
        assert!(next >= 12.0 && next <= SCAN_SHIELD_MAX_SUBFRAMES);
        if !initial_shield_sf.is_nan() {
            assert!(next >= initial_shield_sf);
        }

        // Anti-vacuity witnesses.
        kani::cover!(
            consecutive_empty_ticks == 0 && !initial_shield_sf.is_nan(),
            "zero empty ticks keeps floor >= 12.0"
        );
        kani::cover!(
            consecutive_empty_ticks == u16::MAX && !initial_shield_sf.is_nan(),
            "max empty ticks clamped to SCAN_SHIELD_MAX_SUBFRAMES"
        );
        kani::cover!(initial_shield_sf.is_nan(), "NaN current recovers to finite");
    }

    #[cfg(kani)]
    #[kani::proof]
    fn kani_usb_clean_floor_subframes_bounds_and_monotonicity() {
        let hal_burst_sf: f32 = kani::any();
        let clean_windows: u16 = kani::any();
        let next_clean_windows: u16 = clean_windows.saturating_add(1);
        let gaming_lock: bool = kani::any();

        let floor = usb_clean_floor_subframes(hal_burst_sf, clean_windows, gaming_lock);
        let next_floor = usb_clean_floor_subframes(hal_burst_sf, next_clean_windows, gaming_lock);

        // Strictly either 4.0 sf (10 ms) or 6.0 sf (15 ms), never NaN/Inf.
        assert!(floor.is_finite());
        assert!(floor == USB_CLEAN_FLOOR_SUBFRAMES || floor == USB_ADAPTIVE_MIN_SUBFRAMES);

        // Monotonic non-increasing as clean_windows grows.
        assert!(next_floor <= floor);

        // Non-finite, negative, or > 2.0 sf HAL burst always stays at 6.0 sf.
        if !hal_burst_sf.is_finite() || !(0.0..=2.0).contains(&hal_burst_sf) {
            assert!(floor == USB_ADAPTIVE_MIN_SUBFRAMES);
        }

        // Anti-vacuity witnesses.
        kani::cover!(
            hal_burst_sf.is_finite()
                && (0.0..=2.0).contains(&hal_burst_sf)
                && !gaming_lock
                && clean_windows == USB_CLEAN_STEPDOWN_WINDOWS,
            "clean USB steps down at threshold"
        );
        kani::cover!(
            hal_burst_sf.is_finite()
                && (0.0..=2.0).contains(&hal_burst_sf)
                && !gaming_lock
                && clean_windows == USB_CLEAN_STEPDOWN_WINDOWS - 1,
            "clean USB holds 6.0 sf just below threshold"
        );
        kani::cover!(
            hal_burst_sf.is_finite()
                && (0.0..=2.0).contains(&hal_burst_sf)
                && gaming_lock
                && clean_windows == 0,
            "gaming lock immediately unlocks 4.0 sf"
        );
        kani::cover!(hal_burst_sf.is_nan(), "NaN hal_burst_sf holds 6.0 sf");
        kani::cover!(hal_burst_sf.is_infinite(), "Inf hal_burst_sf holds 6.0 sf");
        kani::cover!(
            hal_burst_sf.is_finite() && hal_burst_sf < 0.0,
            "negative hal_burst_sf holds 6.0 sf"
        );
        kani::cover!(
            hal_burst_sf.is_finite() && hal_burst_sf > 2.0,
            "large HAL burst holds 6.0 sf"
        );
    }

    #[cfg(kani)]
    #[kani::proof]
    fn kani_in_flight_wait_for_cushion_panic_free_and_bounded() {
        let pkt_subframes: u8 = kani::any();
        let adaptive_wifi_subframes: f32 = kani::any();

        let res = in_flight_wait_for_cushion(pkt_subframes, adaptive_wifi_subframes);
        let floor = in_flight_wait_subframes(pkt_subframes).min(76);

        assert!(res >= floor);
        assert!(res >= 3);
        assert!(res <= 76);

        kani::cover!(pkt_subframes >= 39, "large pkt_subframes >= 39 never panics");
        kani::cover!(adaptive_wifi_subframes.is_nan(), "NaN cushion recovers to floor");
        kani::cover!(
            adaptive_wifi_subframes.is_infinite() && adaptive_wifi_subframes.is_sign_negative(),
            "negative infinity cushion recovers to floor"
        );
        kani::cover!(
            adaptive_wifi_subframes.is_infinite() && adaptive_wifi_subframes.is_sign_positive(),
            "positive infinity cushion clamps to 76"
        );
        kani::cover!(
            adaptive_wifi_subframes.is_finite()
                && adaptive_wifi_subframes >= 10.0
                && adaptive_wifi_subframes <= 40.0
                && pkt_subframes <= 2,
            "typical Wi-Fi cushion scales linearly"
        );
    }

    #[cfg(kani)]
    #[kani::proof]
    fn kani_take_expand_step_bounds_and_decrement() {
        let initial_budget: u8 = kani::any();
        let fifo_sf: f32 = kani::any();
        let adaptive_wifi_subframes: f32 = kani::any();

        let mut tracker = LateDropCushionTracker::new();
        tracker.pending_expand_sf = initial_budget;
        let took = tracker.take_expand_step(fifo_sf, adaptive_wifi_subframes);

        let expected = initial_budget > 0 && fifo_sf + 1.0 < adaptive_wifi_subframes;
        assert!(took == expected);
        if took {
            assert!(tracker.pending_expand_sf == initial_budget - 1);
        } else {
            assert!(tracker.pending_expand_sf == initial_budget);
        }

        kani::cover!(took, "expand step consumed");
        kani::cover!(!took && initial_budget > 0, "expand step blocked by cushion");
        kani::cover!(!took && initial_budget == 0, "expand step blocked by empty budget");
    }

    #[cfg(kani)]
    #[kani::proof]
    fn kani_hal_burst_margin_for_mode_bounds() {
        let hal_burst_sf: f32 = kani::any();
        let usb_link: bool = kani::any();
        let gaming_lock: bool = kani::any();

        let margin = hal_burst_margin_for_mode(hal_burst_sf, usb_link, gaming_lock);

        assert!(margin.is_finite());
        assert!(margin == 2.0 || margin == 3.0 || margin == 4.0 || margin == 7.0);
        if gaming_lock && usb_link && hal_burst_sf <= 2.0 {
            assert!(margin == 2.0);
        } else if hal_burst_sf >= 6.0 {
            assert!(margin == 7.0);
        } else if usb_link {
            assert!(margin == 3.0);
        } else {
            assert!(margin == 4.0);
        }

        kani::cover!(
            gaming_lock && usb_link && hal_burst_sf.is_finite() && hal_burst_sf <= 2.0,
            "gaming lock USB tightens to 2.0"
        );
        kani::cover!(hal_burst_sf >= 6.0, "large HAL burst gets 7.0");
        kani::cover!(hal_burst_sf.is_nan(), "NaN HAL burst stays safe");
    }

    #[cfg(kani)]
    #[kani::proof]
    fn kani_loss_window_live_edge_zero_loss() {
        let primary_ticks: u32 = kani::any();
        let late_drops: u32 = kani::any();
        let live_edge_ticks: u32 = kani::any();
        let fec_heals: u32 = kani::any();
        let has_gap_plc: bool = kani::any();
        kani::assume(primary_ticks <= 10_000);
        kani::assume(live_edge_ticks > 0 && live_edge_ticks <= 100);
        kani::assume(fec_heals <= 4);

        let mut win = LossWindow::default();
        win.primary = primary_ticks;
        win.fec = fec_heals;
        win.late_drops = late_drops;
        win.live_edge_plc = live_edge_ticks;
        if has_gap_plc {
            win.record_plc_event(false);
        }
        let raw_fec = u64::from(fec_heals) + u64::from(u32::from(has_gap_plc));
        let raw_plc = u64::from(u32::from(has_gap_plc));
        let has_wire_loss = has_gap_plc || raw_fec >= 2;
        let fec = win.close();

        let folded_live = if has_wire_loss { u64::from(live_edge_ticks) } else { 0 };
        let expected_fec = raw_fec + folded_live;
        let denom = (u64::from(primary_ticks) + expected_fec).max(1);
        let wire_expected = ((expected_fec * 1000) / denom).min(1000) as u16;
        let plc_denom = (u64::from(primary_ticks) + raw_fec.max(raw_plc)).max(1);
        let expected_true_loss = ((raw_plc * 1000) / plc_denom).min(1000) as u16;
        let late_denom = (u64::from(primary_ticks) + expected_fec + u64::from(late_drops)).max(1);
        let expected_late = ((u64::from(late_drops) * 1000) / late_denom).min(1000) as u16;
        let expected_permille = if has_wire_loss && folded_live > 0 && late_drops > 0 {
            let legacy_plc_plus_live = (((raw_plc + folded_live) * 1000) / denom).min(1000) as u16;
            wire_expected
                .max(legacy_plc_plus_live.saturating_add(expected_late))
                .min(1000)
        } else {
            wire_expected
        };
        assert!(fec == expected_permille);
        assert!(win.last_permille() == expected_permille);
        assert!(win.last_true_loss_permille() == expected_true_loss);
        assert!(
            win.elevated_loss_windows()
                == u8::from(wire_expected >= LIVE_JUMP_SCAN_SHIELD_MIN_LOSS_PERMILLE)
        );
        if !has_gap_plc {
            assert!(win.last_true_loss_permille() == 0);
        }

        // Verify reset() clears live_edge_plc so a subsequent window with wire loss
        // cannot inherit stale pre-reset live-edge counts.
        win.live_edge_plc = live_edge_ticks;
        win.reset();
        win.primary = 10;
        win.record_plc_event(false);
        let after_reset_fec = win.close();
        assert!(after_reset_fec == (1000u64 / 11u64) as u16);
        assert!(win.last_true_loss_permille() == (1000u64 / 11u64) as u16);

        kani::cover!(
            !has_wire_loss && primary_ticks > 0,
            "live-edge-only window with primary frames reports 0 permille"
        );
        kani::cover!(
            !has_wire_loss && primary_ticks == 0 && late_drops > 0,
            "live-edge-only window with late drops reports 0 permille"
        );
        kani::cover!(
            has_wire_loss && live_edge_ticks > 0 && fec > 0,
            "gap PLC window with live_edge_plc counts both"
        );
    }
}

#[cfg(test)]
mod w8_4_tests {
    use super::*;

    #[test]
    fn loss_window_counts_live_edge_plc_when_gap_plc_occurs_without_fec() {
        let mut win = LossWindow {
            primary: 10,
            plc: 1,
            fec: 0,
            live_edge_plc: 2,
            ..Default::default()
        };
        let rate = win.close();
        // has_wire_loss is true because plc > 0 even with fec == 0.
        // fec_rate folds live_edge: (0 + 2) / (10 + 2) = 166‰.
        // true_loss_permille stays strictly pure gap PLC: 1 / (10 + 1) = 90‰.
        assert_eq!(rate, 166);
        assert_eq!(win.last_permille(), 166);
        assert_eq!(win.last_true_loss_permille(), 90);

        // Single FEC heal + live-edge clump stalls must NOT amplify into SmartAuto hold.
        let mut single_fec = LossWindow {
            primary: 200,
            fec: 1,
            plc: 0,
            live_edge_plc: 16,
            ..Default::default()
        };
        assert_eq!(single_fec.close(), 4);
        assert_eq!(single_fec.last_permille(), 4);
        assert_eq!(single_fec.last_true_loss_permille(), 0);

        // Pure live-edge stall (plc == 0 && fec == 0) must still be excluded.
        let mut pure = LossWindow {
            primary: 10,
            live_edge_plc: 2,
            ..Default::default()
        };
        assert_eq!(pure.close(), 0);
        assert_eq!(pure.last_permille(), 0);
        assert_eq!(pure.last_true_loss_permille(), 0);
    }

    #[test]
    fn loss_window_reset_clears_live_edge_plc() {
        let mut win = LossWindow::default();
        win.record_plc_event(true);
        win.record_plc_event(true);
        win.record_plc_event(true);
        win.reset();

        // Subsequent window with real wire loss (plc = 1, primary = 9) must
        // NOT inherit the 3 pre-reset live_edge_plc events.
        for _ in 0..9 {
            win.record_primary();
        }
        win.record_plc_event(false);
        assert_eq!(win.close(), 100);
        assert_eq!(win.last_permille(), 100);
        assert_eq!(win.last_true_loss_permille(), 100);
    }

    #[test]
    fn post_stall_trim_slack_keeps_legacy_trigger_with_deep_keep_margin() {
        // Low-latency / normal / ramping cushions (< 48 sf / 120 ms) keep exact legacy hysteresis.
        assert_eq!(post_stall_trim_slack(8.0, 2, 2.0), (6.0, 3.0));
        assert_eq!(post_stall_trim_slack(12.0, 4, 2.0), (10.0, 3.0));
        assert_eq!(post_stall_trim_slack(36.0, 4, 2.0), (10.0, 3.0));
        assert_eq!(post_stall_trim_slack(47.9, 4, 2.0), (10.0, 3.0));

        // Deep-cushion regime (>= 48 sf / 120 ms) preserves the legacy trigger ceiling
        // (max_over + 3.0 = 9 sf for 2-sf, 13 sf for 4-sf) while widening hysteresis by
        // max(pkt, 4) sf so trailing burst packets are absorbed without double micro-trims
        // or overly deep trim bites.
        assert_eq!(post_stall_trim_slack(48.0, 2, 1.0), (2.0, 7.0));
        assert_eq!(post_stall_trim_slack(60.0, 4, 2.0), (6.0, 7.0));
        // Still respects hal_burst_sf floor on keep_margin and legacy max_over + 3.0 ceiling.
        assert_eq!(post_stall_trim_slack(60.0, 4, 8.0), (9.0, 7.0));

        // Below legacy trigger ceiling (60 + 10 + 3 = 73 sf), total=72 sf must not micro-trim.
        let mut next_play = 100u16;
        let mut net_sf = 62.0f32;
        assert!(!trim_post_stall_backlog_with_hal(
            161,
            &mut next_play,
            &mut net_sf,
            10.0,
            60.0,
            4,
            2.0,
        ));
        assert_eq!(next_play, 100);
        assert_eq!(net_sf, 62.0);

        // Above legacy trigger ceiling (60 + 10 + 3 = 73 sf), trims cleanly back to target + 6 sf.
        let mut over_net_sf = 65.0f32;
        assert!(trim_post_stall_backlog_with_hal(
            164,
            &mut next_play,
            &mut over_net_sf,
            10.0,
            60.0,
            4,
            2.0,
        ));
        assert_eq!(next_play, 109);
        assert_eq!(over_net_sf, 56.0);

        // A trailing 4-sf burst packet right after the trim must be absorbed without
        // firing a fragmented second micro-trim.
        let mut trailing_net = over_net_sf + 4.0;
        assert!(!trim_post_stall_backlog_with_hal(
            168,
            &mut next_play,
            &mut trailing_net,
            10.0,
            60.0,
            4,
            2.0,
        ));
    }

    #[test]
    fn post_stall_trim_slack_for_loss_absorbs_clean_sf4_clumps() {
        // Clean/low-loss (< 25‰) sf=4 widens trigger_extra by +pkt (3.0 -> 7.0, ceiling 17.0 sf)
        // while preserving keep_margin.
        assert_eq!(post_stall_trim_slack_for_loss(36.0, 4, 0.8, 0), (10.0, 7.0));
        assert_eq!(post_stall_trim_slack_for_loss(36.0, 4, 0.8, 24), (10.0, 7.0));
        assert_eq!(post_stall_trim_slack_for_loss(60.0, 4, 0.8, 0), (10.0, 7.0));
        assert_eq!(post_stall_trim_slack_for_loss(60.0, 4, 0.8, 24), (10.0, 7.0));
        // Mid-loss (25..150‰) sf=4 keeps legacy (10.0, 3.0) -> 13.0 sf trigger ceiling.
        for loss in [25u16, 50, 149] {
            let (m, extra) = post_stall_trim_slack_for_loss(36.0, 4, 0.8, loss);
            assert_eq!((m, extra), (10.0, 3.0), "loss={loss}‰ below deep threshold");
            assert_eq!(m + extra, 13.0);
            let (m_deep, extra_deep) = post_stall_trim_slack_for_loss(48.0, 4, 0.8, loss);
            assert_eq!((m_deep, extra_deep), (10.0, 3.0), "loss={loss}‰ at deep threshold");
            assert_eq!(m_deep + extra_deep, 13.0);
        }
        // Crossing 149 -> 150‰ at target_buf >= 48.0 sf keeps trigger_ceiling continuous at 13.0 sf
        // and only steps keep_margin down from 10.0 to 6.0.
        let (m149, e149) = post_stall_trim_slack_for_loss(48.0, 4, 0.8, 149);
        let (m150, e150) = post_stall_trim_slack_for_loss(48.0, 4, 0.8, 150);
        assert_eq!((m149, e149), (10.0, 3.0));
        assert_eq!((m150, e150), (6.0, 7.0));
        assert_eq!(m149 + e149, 13.0);
        assert_eq!(m150 + e150, 13.0);
        // Low-loss sf < 4 keeps exact legacy (max_over, 3.0) hysteresis untouched.
        assert_eq!(post_stall_trim_slack_for_loss(36.0, 1, 0.8, 0), (6.0, 3.0));
        assert_eq!(post_stall_trim_slack_for_loss(36.0, 2, 0.8, 0), (6.0, 3.0));
        // High-loss sf=4 below deep threshold stays at legacy (10.0, 3.0).
        assert_eq!(
            post_stall_trim_slack_for_loss(36.0, 4, 0.8, DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE),
            (10.0, 3.0)
        );

        // 0%-loss sf=4 clump flush with total=51.8 sf (5.8 sf above target+max_over=46.0)
        // must NOT trigger BacklogTrim under low loss, but still trims under high loss.
        let mut next_play_clean = 100u16;
        let mut net_clean = 15.0f32;
        assert!(!trim_post_stall_backlog_with_hal_and_loss(
            151,
            &mut next_play_clean,
            &mut net_clean,
            36.8,
            36.0,
            4,
            0.8,
            0,
        ));
        assert_eq!(next_play_clean, 100);

        let mut next_play_lossy = 100u16;
        let mut net_lossy = 15.0f32;
        assert!(trim_post_stall_backlog_with_hal_and_loss(
            151,
            &mut next_play_lossy,
            &mut net_lossy,
            36.8,
            36.0,
            4,
            0.8,
            DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE,
        ));
        assert_eq!(next_play_lossy, 143);
        assert_eq!(net_lossy, 9.0);

        // Genuine stall above low-loss ceiling (36 + 10 + 7 = 53 sf) still trims back to
        // legacy target + max_over = 46 sf (no permanent latency bloat).
        let mut next_play_stall = 100u16;
        let mut net_stall = 20.0f32;
        assert!(trim_post_stall_backlog_with_hal_and_loss(
            156,
            &mut next_play_stall,
            &mut net_stall,
            36.8,
            36.0,
            4,
            0.8,
            0,
        ));
        assert_eq!(net_stall, 9.0);
    }

    #[test]
    fn post_stall_trim_slack_for_loss_absorbs_deep_cushion_sf2_clumps() {
        // USB sf=1 stays on exact legacy (6.0, 3.0) everywhere, even in deep-cushion regime.
        for target in [12.0, 36.0, 48.0, 60.0, 102.0] {
            for loss in [0u16, 10, 24, 25, 149] {
                assert_eq!(
                    post_stall_trim_slack_for_loss(target, 1, 0.8, loss),
                    (6.0, 3.0),
                    "sf=1 target={target} loss={loss}‰ must stay unchanged"
                );
            }
        }

        // sf=2 below DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES (48.0 sf) stays legacy (6.0, 3.0).
        for target in [12.0, 36.0, 47.9] {
            for loss in [0u16, 24, 25, 149, 150] {
                assert_eq!(
                    post_stall_trim_slack_for_loss(target, 2, 0.8, loss),
                    (6.0, 3.0),
                    "sf=2 target={target} loss={loss}‰ below 48 sf must stay unchanged"
                );
            }
        }

        // sf=2 at/above 48.0 sf with low loss (< 25‰) widens trigger_extra to 7.0 (ceiling 13.0 sf)
        // while keeping keep_margin at legacy 6.0 sf (no permanent post-trim latency bloat).
        for target in [48.0, 60.0, 102.0] {
            assert_eq!(post_stall_trim_slack_for_loss(target, 2, 0.8, 0), (6.0, 7.0));
            assert_eq!(post_stall_trim_slack_for_loss(target, 2, 0.8, 24), (6.0, 7.0));
        }

        // Mid-loss (25..150‰) sf=2 at deep cushion keeps legacy (6.0, 3.0) -> 9.0 sf ceiling.
        for loss in [25u16, 50, 149] {
            let (m, extra) = post_stall_trim_slack_for_loss(48.0, 2, 0.8, loss);
            assert_eq!((m, extra), (6.0, 3.0), "sf=2 loss={loss}‰");
            assert_eq!(m + extra, 9.0);
        }

        // Crossing 149 -> 150‰ at target_buf >= 48.0 sf keeps trigger_ceiling continuous at 9.0 sf.
        let (m149, e149) = post_stall_trim_slack_for_loss(48.0, 2, 0.8, 149);
        let (m150, e150) = post_stall_trim_slack_for_loss(48.0, 2, 0.8, 150);
        assert_eq!((m149, e149), (6.0, 3.0));
        assert_eq!((m150, e150), (2.0, 7.0));
        assert_eq!(m149 + e149, 9.0);
        assert_eq!(m150 + e150, 9.0);

        // Behavioral check: sf=2 deep-cushion (target=60 sf) 0%-loss clump flush of +11 sf
        // (total=71.0 sf, 2 sf above legacy 69.0 sf ceiling, 2 sf below 73.0 sf ceiling)
        // must NOT trigger BacklogTrim under low loss, but still trims under high loss.
        let mut next_play_clean = 100u16;
        let mut net_clean = 11.0f32;
        assert!(!trim_post_stall_backlog_with_hal_and_loss(
            171,
            &mut next_play_clean,
            &mut net_clean,
            60.0,
            60.0,
            2,
            0.8,
            0,
        ));
        assert_eq!(next_play_clean, 100);

        // Genuine stall above low-loss ceiling (60 + 6 + 7 = 73 sf) still trims back to
        // legacy keep_margin (target + 6 = 66 sf, so net_sf = 6.0 with fifo = 60.0).
        let mut next_play_stall = 100u16;
        let mut net_stall = 14.0f32;
        assert!(trim_post_stall_backlog_with_hal_and_loss(
            174,
            &mut next_play_stall,
            &mut net_stall,
            60.0,
            60.0,
            2,
            0.8,
            0,
        ));
        assert_eq!(net_stall, 6.0);

        // Same +11 sf flush (total=71.0 sf) MUST trim under mid-loss (25‰) and high-loss (150‰).
        let mut next_play_mid = 100u16;
        let mut net_mid = 11.0f32;
        assert!(trim_post_stall_backlog_with_hal_and_loss(
            171,
            &mut next_play_mid,
            &mut net_mid,
            60.0,
            60.0,
            2,
            0.8,
            25,
        ));
        assert_eq!(net_mid, 6.0);

        let mut next_play_high = 100u16;
        let mut net_high = 11.0f32;
        assert!(trim_post_stall_backlog_with_hal_and_loss(
            171,
            &mut next_play_high,
            &mut net_high,
            60.0,
            60.0,
            2,
            0.8,
            150,
        ));
        assert_eq!(net_high, 2.0);

        // Deep-cushion low-loss trigger ceilings must be monotonic across sf=1..=4.
        let ceil = |sf: u8| {
            let (m, e) = post_stall_trim_slack_for_loss(48.0, sf, 0.8, 0);
            m + e
        };
        assert_eq!(ceil(1), 9.0);
        assert_eq!(ceil(2), 13.0);
        assert_eq!(ceil(3), 15.0);
        assert_eq!(ceil(4), 17.0);
    }

    #[test]
    fn scan_shield_escalation_requires_rx_silence() {
        // Active random loss: consecutive_empty_ticks climbs past 48 while packets still arrive.
        assert!(!should_escalate_scan_shield(
            false,
            60,
            Duration::from_millis(0)
        ));
        assert!(!should_escalate_scan_shield(
            false,
            80,
            Duration::from_millis(15)
        ));
        assert!(!should_escalate_scan_shield(
            false,
            48,
            Duration::from_millis(119)
        ));

        // Genuine non-BT Wi-Fi blackout (>= 48 empty ticks AND >= 120 ms RX silence).
        assert!(should_escalate_scan_shield(
            false,
            48,
            Duration::from_millis(120)
        ));
        assert!(should_escalate_scan_shield(
            false,
            90,
            Duration::from_millis(225)
        ));

        // Genuine BT blackout (>= 20 empty ticks AND >= 50 ms RX silence).
        assert!(!should_escalate_scan_shield(
            true,
            20,
            Duration::from_millis(49)
        ));
        assert!(should_escalate_scan_shield(
            true,
            20,
            Duration::from_millis(50)
        ));
    }

    #[test]
    fn scan_shield_decay_preserves_resampler_clock_window_while_step_drop_resets() {
        let warm_anchor = |resampler: &mut ClockDriftResampler| {
            let mut anchor = ClockSetpointAnchor::default();
            for _ in 0..224 {
                let sample = ClockAnchorSample {
                    obs: 16.0,
                    raw_setpoint: 16.0,
                    base_setpoint: 4.0,
                    wm_sf: 4.0,
                    hal_burst_sf: 1.0,
                    pkt_subframes: 1,
                    group_sync_active: false,
                };
                let _ = anchor.update(sample, resampler);
            }
            anchor
        };

        // Case A: Consecutive 0.20 sf ScanShield decay ticks must NOT reset the
        // resampler's in-progress clock window or sustained excess counter.
        let mut res_decay = ClockDriftResampler::new();
        let mut anchor_decay = warm_anchor(&mut res_decay);
        for _ in 0..200 {
            res_decay.update_clock_loop(24.0, 16.0);
        }
        let ratio_after_w1 = res_decay.ratio;
        assert!(ratio_after_w1 > res_decay.base_ratio);

        for _ in 0..100 {
            res_decay.update_clock_loop(24.0, 16.0);
        }
        // Two consecutive 0.20 sf ScanShield decay ticks.
        let _ = anchor_decay.update(
            ClockAnchorSample {
                obs: 24.0,
                raw_setpoint: 15.8,
                base_setpoint: 4.0,
                wm_sf: 4.0,
                hal_burst_sf: 1.0,
                pkt_subframes: 1,
                group_sync_active: false,
            },
            &mut res_decay,
        );
        let _ = anchor_decay.update(
            ClockAnchorSample {
                obs: 24.0,
                raw_setpoint: 15.6,
                base_setpoint: 4.0,
                wm_sf: 4.0,
                hal_burst_sf: 1.0,
                pkt_subframes: 1,
                group_sync_active: false,
            },
            &mut res_decay,
        );
        // Completing the remaining 100 ticks must close window 2 and step ratio up.
        for _ in 0..100 {
            res_decay.update_clock_loop(24.0, 15.6);
        }
        assert!(
            res_decay.ratio > ratio_after_w1,
            "0.20 sf decay ticks must not reset resampler clock window (ratio_after_w1={}, after={})",
            ratio_after_w1,
            res_decay.ratio
        );

        // Case B: A >= 0.50 sf step drop MUST reset the resampler's clock window.
        let mut res_drop = ClockDriftResampler::new();
        let mut anchor_drop = warm_anchor(&mut res_drop);
        for _ in 0..200 {
            res_drop.update_clock_loop(24.0, 16.0);
        }
        let ratio_drop_w1 = res_drop.ratio;
        for _ in 0..100 {
            res_drop.update_clock_loop(24.0, 16.0);
        }
        let _ = anchor_drop.update(
            ClockAnchorSample {
                obs: 24.0,
                raw_setpoint: 15.5,
                base_setpoint: 4.0,
                wm_sf: 4.0,
                hal_burst_sf: 1.0,
                pkt_subframes: 1,
                group_sync_active: false,
            },
            &mut res_drop,
        );
        // Window was reset, so 100 more ticks must NOT close a window yet.
        for _ in 0..100 {
            res_drop.update_clock_loop(24.0, 15.5);
        }
        assert_eq!(
            res_drop.ratio, ratio_drop_w1,
            "0.50 sf drop must reset resampler clock window"
        );
    }

    #[test]
    fn clock_setpoint_anchor_cumulative_sub_half_drops_reset_window() {
        let mut anchor = ClockSetpointAnchor::default();
        let mut res = ClockDriftResampler::new();
        // Warm up & anchor at raw_setpoint = 16.0.
        for _ in 0..230 {
            let _ = anchor.update(
                ClockAnchorSample {
                    obs: 16.0,
                    raw_setpoint: 16.0,
                    base_setpoint: 4.0,
                    wm_sf: 4.0,
                    hal_burst_sf: 1.0,
                    pkt_subframes: 1,
                    group_sync_active: false,
                },
                &mut res,
            );
        }
        // Complete first clock window so ratio moves off 1.0, then half-fill next window.
        for _ in 0..360 {
            res.update_clock_loop(24.0, 16.0);
        }
        let ratio_before = res.ratio;
        // Two consecutive 0.30 sf drops sum to 0.60 sf (>= 0.5) and must reset the window.
        for raw in [15.7f32, 15.4f32] {
            let _ = anchor.update(
                ClockAnchorSample {
                    obs: raw,
                    raw_setpoint: raw,
                    base_setpoint: 4.0,
                    wm_sf: 4.0,
                    hal_burst_sf: 1.0,
                    pkt_subframes: 1,
                    group_sync_active: false,
                },
                &mut res,
            );
        }
        // Because the second drop reset the clock window, 100 ticks must not close a window.
        for _ in 0..100 {
            res.update_clock_loop(24.0, 15.4);
        }
        assert_eq!(
            res.ratio, ratio_before,
            "cumulative 0.30 + 0.30 sf drops must reset resampler clock window"
        );

        // Sawtooth oscillation (15.4 -> 15.2 -> 15.4 -> 15.2 -> 15.4 -> 15.2) has zero net
        // downward drift and must decay pending_drop_sf rather than spuriously resetting.
        let mut res_osc = ClockDriftResampler::new();
        for _ in 0..320 {
            res_osc.update_clock_loop(24.0, 15.4);
        }
        let ratio_osc = res_osc.ratio;
        for raw in [15.2f32, 15.4, 15.2, 15.4, 15.2] {
            let _ = anchor.update(
                ClockAnchorSample {
                    obs: raw,
                    raw_setpoint: raw,
                    base_setpoint: 4.0,
                    wm_sf: 4.0,
                    hal_burst_sf: 1.0,
                    pkt_subframes: 1,
                    group_sync_active: false,
                },
                &mut res_osc,
            );
        }
        for _ in 0..100 {
            res_osc.update_clock_loop(24.0, 15.2);
        }
        assert_ne!(
            res_osc.ratio, ratio_osc,
            "sawtooth oscillation must not reset resampler clock window"
        );
    }

    #[test]
    fn clock_setpoint_anchor_live_edge_plc_hold_shifts_and_bounds() {
        let mut anchor = ClockSetpointAnchor {
            win_obs_sum: 12.0,
            win_obs_count: 3,
            ..Default::default()
        };
        // During warmup (anchored == None), hold is a no-op except clearing win_obs.
        anchor.on_live_edge_plc_hold(1.0);
        assert_eq!(anchor.anchored, None);
        assert_eq!(anchor.win_obs_count, 0);
        assert_eq!(anchor.win_obs_sum, 0.0);

        // Active anchor shifts by bounded step <= 1.0 sf.
        anchor.anchored = Some(5.5);
        anchor.win_obs_sum = 42.0;
        anchor.win_obs_count = 7;
        anchor.on_live_edge_plc_hold(1.0);
        assert_eq!(anchor.anchored, Some(6.5));
        assert_eq!(anchor.win_obs_count, 0);
        assert_eq!(anchor.win_obs_sum, 0.0);

        // Oversized step is clamped to 1.0 sf and cumulative offset caps at MAX_LIVE_EDGE_OFFSET_SF (2.0 sf).
        anchor.on_live_edge_plc_hold(10.0);
        assert_eq!(anchor.anchored, Some(7.5));
        assert_eq!(anchor.live_edge_offset_sf, ClockSetpointAnchor::MAX_LIVE_EDGE_OFFSET_SF);

        // Further holds at cap are no-ops.
        anchor.on_live_edge_plc_hold(1.0);
        assert_eq!(anchor.anchored, Some(7.5));

        // Non-finite and non-positive steps are ignored.
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            anchor.on_live_edge_plc_hold(bad);
            assert_eq!(anchor.anchored, Some(7.5));
        }

        // on_backlog_trim symmetrically lowers both live_edge_offset_sf and anchored.
        assert!(anchor.on_backlog_trim(1.0));
        assert_eq!(anchor.anchored, Some(6.5));
        assert_eq!(anchor.live_edge_offset_sf, 1.0);
        assert!(anchor.on_backlog_trim(5.0));
        assert_eq!(anchor.anchored, Some(5.5));
        assert_eq!(anchor.live_edge_offset_sf, 0.0);
        assert!(!anchor.on_backlog_trim(1.0));

        // Upper bound capped at 200.0 sf.
        anchor.anchored = Some(199.75);
        anchor.on_live_edge_plc_hold(1.0);
        assert_eq!(anchor.anchored, Some(200.0));
        assert!((anchor.live_edge_offset_sf - 0.25).abs() < 1e-6);
    }
}




#[cfg(kani)]
mod kani_exp_audio_peak {
    use super::*;

    #[kani::proof]
    fn kani_post_stall_trim_slack_for_loss_bounds_and_ceiling() {
        let target_buf: f32 = kani::any();
        let pkt_subframes: u8 = kani::any();
        let hal_burst_sf: f32 = kani::any();
        let last_loss_permille: u16 = kani::any();

        kani::assume(target_buf.is_finite() && target_buf >= 0.0 && target_buf <= 512.0);
        kani::assume(hal_burst_sf.is_finite() && hal_burst_sf >= 0.0 && hal_burst_sf <= 128.0);
        kani::assume(last_loss_permille <= 1000);

        let pkt = pkt_subframes.max(1) as f32;
        let max_over =
            max_backlog_over_target_subframes(pkt_subframes).max(hal_burst_sf + pkt + 1.0);
        let (keep_margin, trigger_extra) = post_stall_trim_slack_for_loss(
            target_buf,
            pkt_subframes,
            hal_burst_sf,
            last_loss_permille,
        );

        assert!(keep_margin.is_finite());
        assert!(trigger_extra.is_finite());
        assert!(keep_margin >= hal_burst_sf);
        assert!(trigger_extra >= 3.0);
        assert!(trigger_extra <= 3.0 + pkt.max(4.0) + 1e-3);
        assert!(keep_margin + trigger_extra >= max_over + 3.0 - 1e-3);

        let high_loss = last_loss_permille >= DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE;
        let low_loss = last_loss_permille < LOW_LOSS_CLUMP_SLACK_MAX_PERMILLE;
        if !high_loss || target_buf < DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES {
            assert!(keep_margin == max_over);
            if low_loss
                && (pkt_subframes >= 4
                    || (pkt_subframes >= 2 && target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES))
            {
                assert!(trigger_extra == 3.0 + pkt.max(4.0));
            } else {
                assert!(trigger_extra == 3.0);
            }
        }

        // Continuity of trigger_ceiling across 149 -> 150‰ in the deep-cushion regime.
        if target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES {
            let (m149, e149) = post_stall_trim_slack_for_loss(
                target_buf,
                pkt_subframes,
                hal_burst_sf,
                DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE - 1,
            );
            let (m150, e150) = post_stall_trim_slack_for_loss(
                target_buf,
                pkt_subframes,
                hal_burst_sf,
                DEEP_CUSHION_TRIM_HIGH_LOSS_PERMILLE,
            );
            assert!(m149 == max_over && e149 == 3.0);
            assert!((m150 + e150 - (m149 + e149)).abs() <= 1e-3);
        }

        kani::cover!(low_loss && pkt_subframes >= 4, "low-loss sf>=4 clump slack");
        kani::cover!(
            low_loss && pkt_subframes == 2 && target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES,
            "low-loss sf=2 deep cushion clump slack"
        );
        kani::cover!(
            low_loss && pkt_subframes == 3 && target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES,
            "low-loss sf=3 deep cushion clump slack"
        );
        kani::cover!(
            !low_loss && !high_loss && pkt_subframes >= 4,
            "mid-loss 25..150‰ legacy sf>=4 ceiling"
        );
        kani::cover!(
            !low_loss && !high_loss && pkt_subframes == 2,
            "mid-loss 25..150‰ legacy sf=2 ceiling"
        );
        kani::cover!(
            high_loss && target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES,
            "high-loss deep cushion trim"
        );
    }

    #[cfg(target_arch = "x86_64")]
    fn stub_cpuid_count(_leaf: u32, _sub_leaf: u32) -> std::arch::x86_64::CpuidResult {
        std::arch::x86_64::CpuidResult {
            eax: 0,
            ebx: 0,
            ecx: 0,
            edx: 0,
        }
    }

    #[kani::proof]
    #[cfg_attr(
        target_arch = "x86_64",
        kani::stub(std::arch::x86_64::__cpuid_count, stub_cpuid_count)
    )]
    fn kani_clock_setpoint_anchor_invariants_and_reset() {
        let mut anchor = ClockSetpointAnchor::default();
        let init_anchor: f32 = kani::any();
        let init_prev_raw: f32 = kani::any();
        let init_pending: f32 = kani::any();
        kani::assume(init_anchor.is_finite() && init_anchor >= 1.0 && init_anchor <= 200.0);
        kani::assume(init_prev_raw.is_finite() && init_prev_raw >= 1.0 && init_prev_raw <= 200.0);
        kani::assume(init_pending.is_finite() && init_pending >= 0.0 && init_pending < 0.5);

        anchor.anchored = Some(init_anchor);
        anchor.prev_raw = Some(init_prev_raw);
        anchor.pending_drop_sf = init_pending;

        let obs: f32 = kani::any();
        let raw_setpoint: f32 = kani::any();
        let base_setpoint: f32 = kani::any();
        let wm_sf: f32 = kani::any();
        let pkt_subframes: u8 = kani::any();
        let hal_burst_sf: f32 = kani::any();
        let group_sync_active: bool = kani::any();

        kani::assume(obs.is_finite() && obs >= 0.0 && obs <= 250.0);
        kani::assume(raw_setpoint.is_finite() && raw_setpoint >= 1.0 && raw_setpoint <= 200.0);
        kani::assume(base_setpoint.is_finite() && base_setpoint >= 1.0 && base_setpoint <= 200.0);
        kani::assume(wm_sf.is_finite() && wm_sf >= 1.0 && wm_sf <= 200.0);
        kani::assume(hal_burst_sf.is_finite() && hal_burst_sf >= 0.0 && hal_burst_sf <= 64.0);

        let sample = ClockAnchorSample {
            obs,
            raw_setpoint,
            base_setpoint,
            wm_sf,
            pkt_subframes,
            hal_burst_sf,
            group_sync_active,
        };
        let mut resampler = ClockDriftResampler::new();
        let out = anchor.update(sample, &mut resampler);

        assert!(out.is_some());
        let val = out.unwrap();
        assert!(val.is_finite());
        assert!(val >= 1.0);
        assert!(anchor.pending_drop_sf.is_finite());
        assert!(anchor.pending_drop_sf >= 0.0);
        assert!(anchor.pending_drop_sf < 0.5);
    }

    #[kani::proof]
    fn kani_clock_setpoint_anchor_live_edge_plc_hold_bounds() {
        let mut anchor = ClockSetpointAnchor::default();
        let has_anchor: bool = kani::any();
        let init_anchor: f32 = kani::any();
        let init_offset: f32 = kani::any();
        let step_sf: f32 = kani::any();
        if has_anchor {
            anchor.anchored = Some(init_anchor);
        }
        anchor.live_edge_offset_sf = init_offset;
        anchor.on_live_edge_plc_hold(step_sf);
        assert!(anchor.live_edge_offset_sf.is_finite());
        assert!(anchor.live_edge_offset_sf >= 0.0);
        assert!(anchor.live_edge_offset_sf <= ClockSetpointAnchor::MAX_LIVE_EDGE_OFFSET_SF);
        if let Some(val) = anchor.anchored {
            let cur_off = if init_offset.is_finite() {
                init_offset.clamp(0.0, ClockSetpointAnchor::MAX_LIVE_EDGE_OFFSET_SF)
            } else {
                0.0
            };
            let will_apply = step_sf.is_finite()
                && step_sf > 0.0
                && cur_off < ClockSetpointAnchor::MAX_LIVE_EDGE_OFFSET_SF;
            if will_apply {
                assert!(val.is_finite());
                assert!(val >= 1.0 && val <= 200.0);
                if init_anchor.is_finite() && init_anchor >= 1.0 && init_anchor <= 200.0 {
                    assert!(val >= init_anchor);
                    assert!(val <= init_anchor + 1.0 || val == 200.0);
                }
                assert!(anchor.live_edge_offset_sf >= cur_off);
                assert_eq!(anchor.win_obs_count, 0);
                assert_eq!(anchor.win_obs_sum, 0.0);
            } else {
                assert!(has_anchor);
            }
        }
    }

    #[kani::proof]
    fn kani_clock_setpoint_anchor_backlog_trim_and_reset_invariants() {
        let mut anchor = ClockSetpointAnchor::default();
        let init_anchor: f32 = kani::any();
        let init_offset: f32 = kani::any();
        let skipped_sf: f32 = kani::any();
        kani::assume(init_anchor.is_finite() && init_anchor >= 1.0 && init_anchor <= 200.0);
        anchor.anchored = Some(init_anchor);
        anchor.live_edge_offset_sf = init_offset;

        let trimmed = anchor.on_backlog_trim(skipped_sf);
        assert!(anchor.live_edge_offset_sf.is_finite());
        assert!(anchor.live_edge_offset_sf >= 0.0);
        assert!(anchor.live_edge_offset_sf <= ClockSetpointAnchor::MAX_LIVE_EDGE_OFFSET_SF);
        let a = anchor.anchored.unwrap();
        assert!(a.is_finite() && a >= 1.0 && a <= 200.0);
        if trimmed {
            assert!(skipped_sf.is_finite() && skipped_sf > 0.0);
            assert!(a <= init_anchor);
            assert_eq!(anchor.win_obs_count, 0);
            assert_eq!(anchor.win_obs_sum, 0.0);
        } else {
            assert_eq!(a, init_anchor);
        }

        anchor.reset();
        assert!(anchor.anchored.is_none());
        assert!(anchor.prev_raw.is_none());
        assert_eq!(anchor.live_edge_offset_sf, 0.0);
        assert_eq!(anchor.pending_drop_sf, 0.0);
        assert_eq!(anchor.win_obs_count, 0);
        assert_eq!(anchor.win_obs_sum, 0.0);
    }
}
