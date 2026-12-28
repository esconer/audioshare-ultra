//! Regression replay tests for the GitHub Issue #5 real-world Wi-Fi trace
//! (`Muxamed241`, OnePlus 10T Android 15, `opus_160k`, `subframes=2`, `4.0 ms` HAL burst).

use std::time::{Duration, Instant};

use audioshare_client_engine::sim_internals::{
    gaming_base_target_subframes, RxCore, RxCoreConfig,
};
use audioshare_sim_tests::engine_sim::SimEventKind;
use audioshare_sim_tests::trace_replay::{parse_trace_str, replay_trace, ReplayConfig};

const MUXAMED241_TRACE_CSV: &str = include_str!("fixtures/muxamed241_opus160k_2sf.csv");

fn load_rebased_trace() -> Vec<audioshare_sim_tests::trace_replay::TracePacketRecord> {
    let mut records = parse_trace_str(MUXAMED241_TRACE_CSV).expect("valid trace CSV");
    let base_ms = records[0].send_ms;
    for r in &mut records {
        r.send_ms -= base_ms;
        r.arrival_ms -= base_ms;
    }
    records
}

#[test]
fn muxamed241_trace_parse_and_clump_sanity() {
    let records = load_rebased_trace();
    assert_eq!(records.len(), 2048);
    let lost_seqs: Vec<u16> = records.iter().filter(|r| r.lost).map(|r| r.seq).collect();
    assert_eq!(lost_seqs, vec![42422, 42424]);
    assert_eq!(records.first().unwrap().send_ms, 0.0);
    assert!((records.last().unwrap().send_ms - 10_235.0).abs() < 1e-6);
}

#[test]
fn muxamed241_trace_replay_balanced_and_gaming_stability() {
    let records_csv_lost = load_rebased_trace();
    let mut records_intact = records_csv_lost.clone();
    for r in &mut records_intact {
        // In the raw trace, seq 42422 and 42424 actually arrived intact in the
        // same 857663.810 ms clump as seq 42426 after a 13.805 ms stall.
        r.lost = false;
    }

    let mut ppm_failures = Vec::new();
    for (label, records, gaming) in [
        ("balanced_csv_lost", &records_csv_lost, false),
        ("gaming_csv_lost", &records_csv_lost, true),
        ("balanced_intact_clump", &records_intact, false),
        ("gaming_intact_clump", &records_intact, true),
    ] {
        let cfg = ReplayConfig {
            hal_period_ms: 4.0, // 192 frames @ 48 kHz (AAudio burst=192)
            gaming,
            ..ReplayConfig::default()
        };
        let out = replay_trace(records, &cfg);
        let c = &out.report.counters;
        let q = &out.report;
        println!(
            "MUXAMED241[{label}]: ppm={} trims={} plc_total={} plc_live={} plc_gap={} max_consec_plc={} fec={} lost={} xruns={} resyncs={} final_target_ms={:.2} p95_target_ms={:.2} max_target_ms={:.2} lat_tail_p50={:.2} lat_p95={:.2} lat_p99={:.2} snr={:.2}dB major_clicks={} micro_clicks={}",
            c.final_locked_ppm,
            c.backlog_trims,
            c.plc_frames,
            c.plc_live_frames,
            c.plc_gap_frames,
            c.max_consecutive_plc,
            c.fec_healed_frames,
            c.packets_lost,
            c.xruns,
            c.resync_stops,
            c.final_target_buffer_ms,
            c.target_buf_p95_ms,
            c.target_buf_max_ms,
            q.lat_tail_p50_ms,
            q.lat_p95_ms,
            q.lat_p99_ms,
            q.snr_db,
            q.click_count_major,
            q.click_count_micro,
        );

        assert_eq!(c.xruns, 0, "{label}: unexpected xruns");
        assert_eq!(c.resync_stops, 0, "{label}: unexpected resync_stops");
        let late_resyncs: Vec<_> = out
            .events
            .iter()
            .filter(|e| {
                e.time_ms > 50.0
                    && matches!(
                        e.kind,
                        SimEventKind::PlcBurstResync { .. } | SimEventKind::StreamResync { .. }
                    )
            })
            .collect();
        assert!(
            late_resyncs.is_empty(),
            "{label}: unexpected late resyncs: {late_resyncs:?}"
        );
        if c.final_locked_ppm.abs() > 60 {
            ppm_failures.push(format!("{label}: ppm={}", c.final_locked_ppm));
        }
    }
    assert!(
        ppm_failures.is_empty(),
        "clock_drift_ppm runaway (>60 ppm): {}",
        ppm_failures.join(", ")
    );
}

#[test]
fn muxamed241_gaming_lock_effective_cushion_stays_bounded() {
    let now = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::production(3.5, false), 48_000, now);
    rx.last_pkt_subframe_count = 2;
    rx.jitter_estimate_us = 1_180.0;
    // Simulate adaptive cushion inflating to 29.5 ms (11.8 sf) as seen in diagnostics.
    rx.adaptive_wifi_subframes = 11.8;

    let gaming_cap = gaming_base_target_subframes(rx.last_pkt_subframe_count, rx.jitter_estimate_us);
    let eff_gaming = rx.effective_cushion_subframes(true, now + Duration::from_millis(50));
    let eff_balanced = rx.effective_cushion_subframes(false, now + Duration::from_millis(50));

    assert!(
        eff_gaming <= gaming_cap + 1e-4,
        "gaming cushion {eff_gaming} exceeded cap {gaming_cap}"
    );
    assert!(
        eff_gaming <= eff_balanced,
        "gaming cushion {eff_gaming} exceeded balanced cushion {eff_balanced}"
    );
}
