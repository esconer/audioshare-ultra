//! Pure Android Dynamic Performance Framework (ADPF) scheduling policy,
//! work-duration budgeting, and zero-allocation TID deduplication helpers.
//!
//! Kept platform-independent so every state transition, overflow boundary, and
//! rate-limiting invariant can be unit-tested and Miri-verified on Linux x86_64.

/// Lower bound for ADPF target work duration (1.0 ms).
pub const ADPF_MIN_TARGET_DURATION_NS: i64 = 1_000_000;
/// Upper bound for ADPF target work duration (40.0 ms).
pub const ADPF_MAX_TARGET_DURATION_NS: i64 = 40_000_000;
/// Default minimum interval between `reportActualWorkDuration` binder IPC calls (2.0 ms).
pub const ADPF_MIN_REPORT_INTERVAL_NS: u64 = 2_000_000;
/// Target 80% of the HAL burst period so the scheduler boosts CPU frequency
/// before the audio callback misses its hardware deadline.
pub const ADPF_HEADROOM_NUM: u128 = 80;
pub const ADPF_HEADROOM_DEN: u128 = 100;
/// Skip redundant binder IPC when actual duration changes by less than 5%
/// and remains comfortably below the target deadline.
pub const ADPF_DEADBAND_PCT: u128 = 5;

/// Compute the ADPF target work duration in nanoseconds for an AAudio burst.
///
/// Targets 80% of the burst period (`frames_per_burst / sample_rate_hz`),
/// clamped to `[ADPF_MIN_TARGET_DURATION_NS, ADPF_MAX_TARGET_DURATION_NS]`.
/// Returns `0` if either input is zero.
#[inline]
pub const fn adpf_target_work_duration_ns(frames_per_burst: u32, sample_rate_hz: u32) -> i64 {
    if frames_per_burst == 0 || sample_rate_hz == 0 {
        return 0;
    }
    let burst_ns =
        (frames_per_burst as u128) * 1_000_000_000u128 / (sample_rate_hz as u128);
    let budgeted_ns = burst_ns * ADPF_HEADROOM_NUM / ADPF_HEADROOM_DEN;
    if budgeted_ns < ADPF_MIN_TARGET_DURATION_NS as u128 {
        ADPF_MIN_TARGET_DURATION_NS
    } else if budgeted_ns > ADPF_MAX_TARGET_DURATION_NS as u128 {
        ADPF_MAX_TARGET_DURATION_NS
    } else {
        budgeted_ns as i64
    }
}

/// Convert a measured microsecond work duration to a strictly positive
/// nanosecond value suitable for `APerformanceHint_reportActualWorkDuration`.
///
/// Returns `None` for idle/DTX (`<= 0`) and saturates on overflow.
#[inline]
pub const fn adpf_sanitize_actual_duration_us(actual_us: i64) -> Option<i64> {
    if actual_us <= 0 {
        return None;
    }
    Some(actual_us.saturating_mul(1_000))
}

/// Pure rate-limiter and deadband filter for ADPF `reportActualWorkDuration`
/// binder IPC calls. Ensures we never spam the system server during steady
/// state while reporting immediately whenever work approaches or exceeds the
/// target deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdpfReportPolicy {
    preferred_update_rate_ns: u64,
    last_report_ns: Option<u64>,
    last_actual_ns: i64,
}

impl AdpfReportPolicy {
    #[inline]
    pub const fn new(preferred_update_rate_ns: i64) -> Self {
        let rate = if preferred_update_rate_ns > 0 {
            let r = preferred_update_rate_ns as u64;
            if r < ADPF_MIN_REPORT_INTERVAL_NS {
                ADPF_MIN_REPORT_INTERVAL_NS
            } else {
                r
            }
        } else {
            ADPF_MIN_REPORT_INTERVAL_NS
        };
        Self {
            preferred_update_rate_ns: rate,
            last_report_ns: None,
            last_actual_ns: 0,
        }
    }

    #[inline]
    pub const fn preferred_update_rate_ns(&self) -> u64 {
        self.preferred_update_rate_ns
    }

    #[inline]
    pub fn reset(&mut self) {
        self.last_report_ns = None;
        self.last_actual_ns = 0;
    }

    /// Returns `true` when `actual_ns` should be forwarded to
    /// `APerformanceHint_reportActualWorkDuration`.
    #[inline]
    pub fn should_report(&self, now_ns: u64, actual_ns: i64, target_ns: i64) -> bool {
        if actual_ns <= 0 || target_ns <= 0 {
            return false;
        }
        let Some(prev_ns) = self.last_report_ns else {
            return true;
        };
        let elapsed_ns = now_ns.saturating_sub(prev_ns);
        if elapsed_ns < self.preferred_update_rate_ns {
            return false;
        }
        // Always report if work reached or exceeded the target budget so the
        // governor boosts immediately without being suppressed by the deadband.
        if actual_ns >= target_ns {
            return true;
        }
        let diff = (actual_ns as i128 - self.last_actual_ns as i128).unsigned_abs();
        let ref_val = (self.last_actual_ns.max(1)) as u128;
        diff.saturating_mul(100) >= ref_val.saturating_mul(ADPF_DEADBAND_PCT)
    }

    /// Record that a report was sent at `now_ns` with duration `actual_ns`.
    #[inline]
    pub fn record_reported(&mut self, now_ns: u64, actual_ns: i64) {
        self.last_report_ns = Some(now_ns);
        self.last_actual_ns = actual_ns;
    }
}

impl Default for AdpfReportPolicy {
    fn default() -> Self {
        Self::new(0)
    }
}

/// Zero-allocation deduplication of up to 4 positive kernel thread IDs (TIDs)
/// for ADPF hint session registration (`nativeGetRealtimeTids`).
#[inline]
pub fn collect_unique_tids(candidates: &[i32]) -> ([i32; 4], usize) {
    let mut out = [0i32; 4];
    let mut count = 0usize;
    for &tid in candidates {
        if tid <= 0 {
            continue;
        }
        let mut seen = false;
        for existing in &out[..count] {
            if *existing == tid {
                seen = true;
                break;
            }
        }
        if !seen && count < out.len() {
            out[count] = tid;
            count += 1;
        }
    }
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_work_duration_scales_and_clamps() {
        assert_eq!(adpf_target_work_duration_ns(0, 48_000), 0);
        assert_eq!(adpf_target_work_duration_ns(192, 0), 0);
        // 48 frames @ 48 kHz = 1 ms burst -> 0.8 ms -> clamped to 1.0 ms floor.
        assert_eq!(
            adpf_target_work_duration_ns(48, 48_000),
            ADPF_MIN_TARGET_DURATION_NS
        );
        // 192 frames @ 48 kHz = 4.0 ms burst -> 80% = 3.2 ms.
        assert_eq!(adpf_target_work_duration_ns(192, 48_000), 3_200_000);
        // 960 frames @ 48 kHz = 20.0 ms burst -> 80% = 16.0 ms.
        assert_eq!(adpf_target_work_duration_ns(960, 48_000), 16_000_000);
        // Huge burst clamps cleanly at 40 ms without overflowing.
        assert_eq!(
            adpf_target_work_duration_ns(u32::MAX, 8_000),
            ADPF_MAX_TARGET_DURATION_NS
        );
    }

    #[test]
    fn sanitize_actual_duration_handles_idle_and_overflow() {
        assert_eq!(adpf_sanitize_actual_duration_us(0), None);
        assert_eq!(adpf_sanitize_actual_duration_us(-5), None);
        assert_eq!(adpf_sanitize_actual_duration_us(1250), Some(1_250_000));
        assert_eq!(adpf_sanitize_actual_duration_us(i64::MAX), Some(i64::MAX));
    }

    #[test]
    fn report_policy_throttles_deadbands_and_bypasses_on_overrun() {
        let mut policy = AdpfReportPolicy::new(5_000_000); // 5 ms preferred rate
        assert_eq!(policy.preferred_update_rate_ns(), 5_000_000);

        // First report always fires.
        assert!(policy.should_report(10_000_000, 1_000_000, 3_200_000));
        policy.record_reported(10_000_000, 1_000_000);

        // Too soon (elapsed < 5 ms): suppressed even on overrun.
        assert!(!policy.should_report(12_000_000, 4_000_000, 3_200_000));

        // After 5 ms, < 5% change below target: suppressed by deadband.
        assert!(!policy.should_report(15_000_000, 1_040_000, 3_200_000));

        // After 5 ms, >= 5% change below target: reported.
        assert!(policy.should_report(15_000_000, 1_060_000, 3_200_000));
        policy.record_reported(15_000_000, 1_060_000);

        // Overrun (>= target) after interval always bypasses deadband.
        assert!(policy.should_report(20_000_000, 3_200_000, 3_200_000));
        policy.record_reported(20_000_000, 3_200_000);
        assert!(policy.should_report(25_000_000, 3_200_000, 3_200_000));

        // Invalid durations are never reported.
        assert!(!policy.should_report(30_000_000, 0, 3_200_000));
        assert!(!policy.should_report(30_000_000, 1_000_000, 0));

        // Reset allows immediate reporting again.
        policy.reset();
        assert!(policy.should_report(30_000_000, 1_000_000, 3_200_000));
    }

    #[test]
    fn report_policy_clamps_small_or_negative_preferred_rate() {
        assert_eq!(
            AdpfReportPolicy::new(-1).preferred_update_rate_ns(),
            ADPF_MIN_REPORT_INTERVAL_NS
        );
        assert_eq!(
            AdpfReportPolicy::new(100).preferred_update_rate_ns(),
            ADPF_MIN_REPORT_INTERVAL_NS
        );
    }

    #[test]
    fn collect_unique_tids_filters_non_positive_and_deduplicates() {
        let (tids, len) = collect_unique_tids(&[0, -3, 101, 202, 101, 303, 404, 505]);
        assert_eq!(len, 4);
        assert_eq!(&tids[..len], &[101, 202, 303, 404]);

        let (empty, elen) = collect_unique_tids(&[0, -1]);
        assert_eq!(elen, 0);
        assert_eq!(empty, [0; 4]);
    }
}
