//! Deterministic Cinema Mode lip-sync drift stability simulation suite.
//!
//! Exercises `audioshare_host_engine::lipsync_sync::LipsyncSyncController` across
//! five synthetic, `sim_probe`-style delay traces to quantify visible A/V updates,
//! 12 ms deadband suppression, hold-timer suppression, sync error (max / p95), and
//! recovery time after spikes or stream stops.

use audioshare_host_engine::lipsync_sync::{
    LipsyncSnapshot, LipsyncSyncController, DEFAULT_LIPSYNC_DEADBAND_MS, DEFAULT_LIPSYNC_HOLD_MS,
};

const STEP_MS: u64 = 20; // 50 Hz telemetry polling cadence

#[derive(Debug, Clone, Copy)]
struct TraceSample {
    now_ms: u64,
    total_latency_ms: u16,
    bt_active: bool,
    scan_shield_active: bool,
    streaming: bool,
}

#[derive(Debug, Clone)]
struct SimMetrics {
    name: &'static str,
    samples: usize,
    duration_s: f64,
    visible_updates: usize,
    deadband_suppressed: usize,
    hold_suppressed: usize,
    max_abs_err_ms: u16,
    p95_abs_err_ms: u16,
    recovery_label: String,
    recovery_ms: Option<u64>,
    final_published_ms: u16,
}

/// Deterministic xorshift64* PRNG so simulation results are identical across runs.
#[derive(Debug, Clone, Copy)]
struct DeterministicRng(u64);

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Returns a deterministic integer in `[-bound, +bound]`.
    fn next_signed(&mut self, bound: i32) -> i32 {
        let span = (bound as u64) * 2 + 1;
        ((self.next_u64() % span) as i32) - bound
    }
}

fn make_snapshot(s: TraceSample) -> LipsyncSnapshot {
    LipsyncSnapshot {
        total_latency_ms: s.total_latency_ms,
        rtt_half_ms: s.total_latency_ms / 4,
        jitter_ms: s.total_latency_ms / 3,
        hw_output_ms: s.total_latency_ms.saturating_sub(s.total_latency_ms / 2),
        bt_active: s.bt_active,
        scan_shield_active: s.scan_shield_active,
        active_peers: 1,
        streaming: s.streaming,
    }
}

fn percentile_u16(sorted: &[u16], pct: usize) -> u16 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * pct).div_ceil(100).saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}

fn run_trace(
    name: &'static str,
    trace: &[TraceSample],
    recovery_event_ms: Option<(u64, u16, u16)>, // (event_start_ms, target_ms, tolerance_ms)
) -> (SimMetrics, Vec<(u64, u16)>) {
    let mut ctrl = LipsyncSyncController::new(DEFAULT_LIPSYNC_DEADBAND_MS, DEFAULT_LIPSYNC_HOLD_MS);
    let mut prev_published: Option<u16> = None;
    let mut visible_updates = 0usize;
    let mut deadband_suppressed = 0usize;
    let mut hold_suppressed = 0usize;
    let mut abs_errors = Vec::with_capacity(trace.len());
    let mut timeline = Vec::with_capacity(trace.len());
    let mut recovery_ms: Option<u64> = None;

    for &sample in trace {
        let prev_before = prev_published;
        let snap = make_snapshot(sample);
        let published = ctrl.update(snap, sample.now_ms);
        timeline.push((sample.now_ms, published));

        if let Some(prev) = prev_before {
            if published.abs_diff(prev) >= 1 {
                visible_updates += 1;
            } else if sample.streaming {
                let diff = sample.total_latency_ms.abs_diff(published);
                if diff > 0 && diff < DEFAULT_LIPSYNC_DEADBAND_MS {
                    deadband_suppressed += 1;
                } else if diff >= DEFAULT_LIPSYNC_DEADBAND_MS {
                    hold_suppressed += 1;
                }
            }
        }

        let target = if sample.streaming {
            sample.total_latency_ms
        } else {
            0
        };
        abs_errors.push(published.abs_diff(target));

        if let Some((ev_ms, ev_target, tol)) = recovery_event_ms {
            if recovery_ms.is_none()
                && sample.now_ms >= ev_ms
                && published.abs_diff(ev_target) <= tol
            {
                recovery_ms = Some(sample.now_ms - ev_ms);
            }
        }

        prev_published = Some(published);
    }

    abs_errors.sort_unstable();
    let max_abs_err_ms = abs_errors.last().copied().unwrap_or(0);
    let p95_abs_err_ms = percentile_u16(&abs_errors, 95);
    let duration_s = trace
        .last()
        .map(|s| (s.now_ms + STEP_MS) as f64 / 1000.0)
        .unwrap_or(0.0);

    let recovery_label = match (recovery_event_ms, recovery_ms) {
        (None, _) => "n/a (steady)".to_string(),
        (Some(_), Some(ms)) => format!("{ms} ms"),
        (Some(_), None) => "unrecovered".to_string(),
    };

    let metrics = SimMetrics {
        name,
        samples: trace.len(),
        duration_s,
        visible_updates,
        deadband_suppressed,
        hold_suppressed,
        max_abs_err_ms,
        p95_abs_err_ms,
        recovery_label,
        recovery_ms,
        final_published_ms: prev_published.unwrap_or(0),
    };
    (metrics, timeline)
}

/// Steady 32 ms +/- 4 ms jitter over 20 s.
fn trace_wifi_clean_jitter() -> Vec<TraceSample> {
    let mut rng = DeterministicRng::new(0x51A0_0001);
    let count = (20_000 / STEP_MS) as usize;
    (0..count)
        .map(|i| {
            let jitter = rng.next_signed(4);
            TraceSample {
                now_ms: (i as u64) * STEP_MS,
                total_latency_ms: (32 + jitter).max(0) as u16,
                bt_active: false,
                scan_shield_active: false,
                streaming: true,
            }
        })
        .collect()
}

/// 28 ms baseline -> ramp to 190 ms -> hold 4 s -> ramp down to 35 ms -> hold 4 s.
fn trace_wifi_ramp190() -> Vec<TraceSample> {
    let mut rng = DeterministicRng::new(0x51A0_0002);
    let count = (24_000 / STEP_MS) as usize;
    (0..count)
        .map(|i| {
            let now_ms = (i as u64) * STEP_MS;
            let base = if now_ms < 4_000 {
                28.0
            } else if now_ms < 10_000 {
                let frac = (now_ms - 4_000) as f64 / 6_000.0;
                28.0 + frac * (190.0 - 28.0)
            } else if now_ms < 14_000 {
                190.0
            } else if now_ms < 20_000 {
                let frac = (now_ms - 14_000) as f64 / 6_000.0;
                190.0 - frac * (190.0 - 35.0)
            } else {
                35.0
            };
            let noise = rng.next_signed(2) as f64;
            TraceSample {
                now_ms,
                total_latency_ms: (base + noise).round().max(0.0) as u16,
                bt_active: false,
                scan_shield_active: false,
                streaming: true,
            }
        })
        .collect()
}

/// 4 s @ 32 ms -> 4 s @ 120 ms clumps -> 14 s @ 32 ms clean recovery.
fn trace_wifi_spike_then_clean_recovery() -> Vec<TraceSample> {
    let mut rng = DeterministicRng::new(0x51A0_0003);
    let count = (22_000 / STEP_MS) as usize;
    (0..count)
        .map(|i| {
            let now_ms = (i as u64) * STEP_MS;
            let base = if (4_000..8_000).contains(&now_ms) {
                120
            } else {
                32
            };
            let noise = rng.next_signed(3);
            TraceSample {
                now_ms,
                total_latency_ms: (base + noise).max(0) as u16,
                bt_active: false,
                scan_shield_active: false,
                streaming: true,
            }
        })
        .collect()
}

/// 150 ms BT baseline +/- 18 ms periodic scan bursts (400 ms every 2 s).
fn trace_wifi_bt_a2dp_coex() -> Vec<TraceSample> {
    let mut rng = DeterministicRng::new(0x51A0_0004);
    let count = (20_000 / STEP_MS) as usize;
    (0..count)
        .map(|i| {
            let now_ms = (i as u64) * STEP_MS;
            let phase = now_ms % 2_000;
            let burst = if phase >= 1_600 {
                if (now_ms / 2_000).is_multiple_of(2) {
                    18
                } else {
                    -18
                }
            } else {
                0
            };
            let noise = rng.next_signed(3);
            TraceSample {
                now_ms,
                total_latency_ms: (150 + burst + noise).max(0) as u16,
                bt_active: true,
                scan_shield_active: false,
                streaming: true,
            }
        })
        .collect()
}

/// Mid-stream BT toggle on/off followed by stream stop instant snap to 0 ms.
fn trace_bt_flip_and_stop() -> Vec<TraceSample> {
    let count = (12_000 / STEP_MS) as usize;
    (0..count)
        .map(|i| {
            let now_ms = (i as u64) * STEP_MS;
            let (total_latency_ms, bt_active, streaming) = if now_ms < 4_000 {
                (35, false, true)
            } else if now_ms < 8_000 {
                (185, true, true)
            } else if now_ms < 10_000 {
                (38, false, true)
            } else {
                (38, false, false)
            };
            TraceSample {
                now_ms,
                total_latency_ms,
                bt_active,
                scan_shield_active: false,
                streaming,
            }
        })
        .collect()
}

fn format_markdown_table(rows: &[SimMetrics]) -> String {
    let mut out = String::new();
    out.push_str(
        "| Scenario | Duration | Samples | Visible Updates (>=1 ms) | Deadband Suppressed (<12 ms) | Hold Suppressed (>=12 ms) | Max Abs Err (ms) | p95 Abs Err (ms) | Recovery Time |\n",
    );
    out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    for r in rows {
        out.push_str(&format!(
            "| `{}` | {:.1} s | {} | {} | {} | {} | {} | {} | {} |\n",
            r.name,
            r.duration_s,
            r.samples,
            r.visible_updates,
            r.deadband_suppressed,
            r.hold_suppressed,
            r.max_abs_err_ms,
            r.p95_abs_err_ms,
            r.recovery_label,
        ));
    }
    out
}

#[test]
fn exp_lipsync_drift_stability_sims() {
    let (m_clean, _) = run_trace("wifi_clean_jitter", &trace_wifi_clean_jitter(), None);
    let (m_ramp, _) = run_trace("wifi_ramp190", &trace_wifi_ramp190(), Some((20_000, 35, 11)));
    let (m_spike, _) = run_trace(
        "wifi_spike_then_clean_recovery",
        &trace_wifi_spike_then_clean_recovery(),
        Some((8_000, 32, 11)),
    );
    let (m_coex, _) = run_trace("wifi_bt_a2dp_coex", &trace_wifi_bt_a2dp_coex(), None);
    let (m_flip, flip_timeline) = run_trace(
        "bt_flip_and_stop",
        &trace_bt_flip_and_stop(),
        Some((10_000, 0, 0)),
    );

    let all = [
        m_clean.clone(),
        m_ramp.clone(),
        m_spike.clone(),
        m_coex.clone(),
        m_flip.clone(),
    ];

    println!("\n### Cinema Mode Lip-Sync Drift Stability (`deadband=12 ms, hold=1500 ms, step=20 ms`)\n");
    print!("{}", format_markdown_table(&all));

    // 1. Clean jitter: zero visible A/V updates; all deviations suppressed by 12 ms deadband.
    assert_eq!(
        m_clean.visible_updates, 0,
        "clean jitter +/-4 ms must produce 0 visible A/V updates"
    );
    assert!(
        m_clean.deadband_suppressed > 0,
        "expected deadband to actively suppress jitter samples"
    );
    assert_eq!(m_clean.hold_suppressed, 0);
    assert!(
        m_clean.max_abs_err_ms < DEFAULT_LIPSYNC_DEADBAND_MS,
        "clean jitter error ({}) must stay strictly below deadband ({})",
        m_clean.max_abs_err_ms,
        DEFAULT_LIPSYNC_DEADBAND_MS
    );

    // 2. Ramp 28 -> 190 -> 35 ms: bounded error and clean recovery within hold window + small margin.
    assert!(
        m_ramp.visible_updates > 0 && m_ramp.visible_updates <= 12,
        "ramp should step smoothly without thrashing, got {} updates",
        m_ramp.visible_updates
    );
    assert!(
        m_ramp.max_abs_err_ms <= 85,
        "ramp max error too high: {} ms",
        m_ramp.max_abs_err_ms
    );
    assert!(
        m_ramp.p95_abs_err_ms <= 55,
        "ramp p95 error too high: {} ms",
        m_ramp.p95_abs_err_ms
    );
    let ramp_rec = m_ramp.recovery_ms.expect("ramp must recover to 35 ms");
    assert!(
        ramp_rec <= STEP_MS,
        "ramp recovery took {ramp_rec} ms (expected <= {STEP_MS} ms)"
    );

    // 3. Spike clump 32 -> 120 -> 32 ms: tracks clump, then recovers back to ~32 ms in ~1 hold cycle.
    assert!(
        m_spike.visible_updates >= 2 && m_spike.visible_updates <= 6,
        "spike should track up and down cleanly, got {} updates",
        m_spike.visible_updates
    );
    assert!(
        m_spike.max_abs_err_ms <= 95,
        "spike max error exceeded bound: {} ms",
        m_spike.max_abs_err_ms
    );
    assert!(
        m_spike.p95_abs_err_ms <= 92,
        "spike p95 error exceeded bound: {} ms",
        m_spike.p95_abs_err_ms
    );
    let spike_rec = m_spike.recovery_ms.expect("spike must recover to 32 ms");
    assert!(
        spike_rec <= DEFAULT_LIPSYNC_HOLD_MS + STEP_MS,
        "spike recovery took {spike_rec} ms (expected <= {} ms)",
        DEFAULT_LIPSYNC_HOLD_MS + STEP_MS
    );

    // 4. Wi-Fi + BT A2DP coex (150 ms +/- 18 ms periodic 400 ms scan bursts):
    //    400 ms bursts are shorter than 1500 ms hold, so zero A/V hunting!
    assert_eq!(
        m_coex.visible_updates, 0,
        "400 ms BT scan bursts must be absorbed by 1500 ms hold timer"
    );
    assert!(
        m_coex.hold_suppressed > 0,
        "expected hold timer to absorb periodic +/-18 ms scan bursts"
    );
    assert!(
        m_coex.max_abs_err_ms <= 25,
        "coex max error too high: {} ms",
        m_coex.max_abs_err_ms
    );

    // 5. BT flip on/off and stream stop: exact 0 ms instant snap at t=4000, t=8000, t=10000.
    let val_at = |t: u64| -> u16 {
        flip_timeline
            .iter()
            .find(|(ms, _)| *ms == t)
            .map(|(_, v)| *v)
            .expect("timestamp present")
    };
    assert_eq!(val_at(3_980), 35);
    assert_eq!(val_at(4_000), 185, "BT on must snap immediately to 185 ms");
    assert_eq!(val_at(7_980), 185);
    assert_eq!(val_at(8_000), 38, "BT off must snap immediately to 38 ms");
    assert_eq!(val_at(9_980), 38);
    assert_eq!(val_at(10_000), 0, "stream stop must snap immediately to 0 ms");
    assert_eq!(m_flip.max_abs_err_ms, 0, "instant snaps must have 0 ms error");
    assert_eq!(m_flip.recovery_ms, Some(0), "stop snap must recover in 0 ms");
    assert_eq!(m_flip.final_published_ms, 0);
    assert_eq!(m_flip.visible_updates, 3);
}
