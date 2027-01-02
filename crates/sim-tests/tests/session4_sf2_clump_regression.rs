//! Regression replay test for real-device Session 4 (`SM-M356B`, Wi-Fi `sf=2` `opus_160k`,
//! deep-cushion `scan_shield` regime, ~0.1–0.2% loss, rhythmic 80–190 ms AP clumps).
//!
//! Prior to widening `trigger_extra` for low-loss `pkt_subframes == 2` at
//! `target_buf >= DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES` (`48.0 sf = 120 ms`),
//! every AP clump flush exceeded the legacy `(max_over, 3.0) = (6.0, 3.0)` ceiling
//! (`22.5 ms`), causing repeated `BacklogTrim` skips that drained the buffer and
//! starved playback before the next clump arrived (trim-starve loop).

use audioshare_sim_tests::trace_replay::{
    replay_trace, ReplayConfig, TraceCodecMode, TracePacketRecord,
};

/// Build a deterministic 20-second `opus_160k` `sf=2` packet trace with rhythmic
/// 80–190 ms Wi-Fi AP power-save clumps and ~0.15% packet loss.
fn build_session4_sf2_clump_trace() -> Vec<TracePacketRecord> {
    let mut records = Vec::with_capacity(4_000);
    let total_packets = 4_000u32; // 4000 * 5 ms = 20 s
    let pkt_ms = 5.0f64;

    // Clump pattern: every 120 packets (600 ms), stall for 80..190 ms then flush the clump
    // together with slight inter-packet arrival spacing (0.05 ms).
    let mut seq = 1_000u16;
    for i in 0..total_packets {
        let send_ms = i as f64 * pkt_ms;
        let in_cycle = i % 120;
        let cycle_idx = i / 120;
        // Skip clumps during the first 1.5 s warmup.
        let stall_ms = if cycle_idx >= 3 {
            let durations = [90.0, 140.0, 185.0, 110.0, 160.0, 80.0, 190.0];
            durations[(cycle_idx as usize) % durations.len()]
        } else {
            0.0
        };
        let stall_pkts = (stall_ms / pkt_ms).round() as u32;

        let arrival_ms = if stall_pkts > 0 && in_cycle < stall_pkts {
            // Release all stalled packets in a burst right as the AP wakes up.
            let flush_ms = (cycle_idx * 120 + stall_pkts) as f64 * pkt_ms;
            flush_ms + (in_cycle as f64) * 0.05
        } else {
            // Normal baseline arrival jitter (+0.3..1.5 ms).
            send_ms + 0.3 + ((i % 5) as f64) * 0.25
        };

        // ~0.15% loss (6 lost packets out of 4000), mimicking Session 4's ~0.05-0.2% loss.
        let lost = matches!(i, 650 | 1_300 | 1_950 | 2_600 | 3_250 | 3_800);

        records.push(TracePacketRecord {
            seq,
            send_ms,
            arrival_ms,
            lost,
            subframes: 2,
            codec_mode: TraceCodecMode::OpusRld(160),
        });
        seq = seq.wrapping_add(2);
    }
    records
}

#[test]
fn session4_sf2_deep_cushion_clumps_avoid_trim_starve_loop() {
    let records = build_session4_sf2_clump_trace();
    let cfg = ReplayConfig {
        hal_period_ms: 4.0,
        gaming: false,
        ..ReplayConfig::default()
    };
    let out = replay_trace(&records, &cfg);
    let c = &out.report.counters;
    let q = &out.report;

    println!(
        "SESSION4_SF2: trims={} plc_total={} plc_live={} plc_gap={} max_consec_plc={} fec={} lost={} xruns={} resyncs={} final_target_ms={:.2} p95_target_ms={:.2} max_target_ms={:.2} lat_tail_p50={:.2} lat_p95={:.2} lat_p99={:.2}",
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
    );

    assert_eq!(c.xruns, 0, "unexpected xruns");
    assert_eq!(c.resync_stops, 0, "unexpected resync_stops");
    // Verify the trace actually pushed the client into the deep-cushion regime (>= 120 ms = 48 sf).
    assert!(
        c.target_buf_max_ms >= 120.0,
        "expected deep cushion >= 120 ms, got {:.2} ms",
        c.target_buf_max_ms
    );
    // With ~30 rhythmic 80-190 ms clumps over 20 s, trims must stay near zero (actual: 0).
    assert!(
        c.backlog_trims <= 2,
        "expected bounded backlog_trims <= 2, got {}",
        c.backlog_trims
    );
    // Tail latency must stay well-behaved without permanent post-trim bloat (actual: ~196.5 ms).
    assert!(
        q.lat_p99_ms <= 240.0,
        "expected lat_p99_ms <= 240 ms, got {:.2} ms",
        q.lat_p99_ms
    );
    // Bound live-edge PLC dropouts so trim-starve regressions cannot pass silently
    // (actual: plc_total=64, plc_live=64, max_consec_plc=34).
    assert!(
        c.plc_frames <= 120 && c.plc_live_frames <= 120,
        "expected bounded PLC frames <= 120, got total={} live={}",
        c.plc_frames,
        c.plc_live_frames
    );
    assert!(
        c.max_consecutive_plc <= 45,
        "expected max_consecutive_plc <= 45, got {}",
        c.max_consecutive_plc
    );
}
