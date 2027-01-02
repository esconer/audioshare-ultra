//! Automated `sim_probe` audio-quality regression gate for CI.
//!
//! Runs deterministic closed-loop simulation presets and enforces strict
//! audio-quality, continuity, PLC, and SNR ceilings so any PR that
//! re-introduces clicks, PLC blowups, false resyncs, or SNR regressions fails
//! CI immediately.

use audioshare_sim_tests::engine_sim::{build_preset, run_sim};
use audioshare_sim_tests::metrics::QualityReport;

fn run_preset_by_id(id: &str) -> QualityReport {
    let preset = build_preset(id).unwrap_or_else(|| panic!("unknown sim_probe preset '{id}'"));
    run_sim(&preset.config).report
}

#[test]
fn gate_wifi_clean_music() {
    let r = run_preset_by_id("wifi_clean_music");
    assert_eq!(r.counters.xruns, 0, "wifi_clean_music xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "wifi_clean_music resyncs={}", r.counters.resync_stops);
    assert_eq!(r.counters.plc_frames, 0, "wifi_clean_music plc={}", r.counters.plc_frames);
    assert_eq!(r.click_count_major, 0, "wifi_clean_music major_clicks={}", r.click_count_major);
    assert_eq!(r.rms_flickers, 0, "wifi_clean_music rms_flickers={}", r.rms_flickers);
    assert_eq!(r.silence_gaps, 0, "wifi_clean_music silence_gaps={}", r.silence_gaps);
    assert!(
        r.snr_db >= 45.0 && r.tracked_snr_db >= 50.0,
        "wifi_clean_music SNR regression: snr={:.2} dB tracked={:.2} dB",
        r.snr_db,
        r.tracked_snr_db
    );
    assert!(
        r.latency.p50_ms <= 30.0,
        "wifi_clean_music p50 latency regression: {:.2} ms",
        r.latency.p50_ms
    );
}

#[test]
fn gate_wifi_dtx_clean() {
    let r = run_preset_by_id("wifi_dtx_clean");
    assert_eq!(r.counters.xruns, 0, "wifi_dtx_clean xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "wifi_dtx_clean resyncs={}", r.counters.resync_stops);
    assert_eq!(r.counters.plc_frames, 0, "wifi_dtx_clean plc={}", r.counters.plc_frames);
    assert_eq!(r.click_count_major, 0, "wifi_dtx_clean major_clicks={}", r.click_count_major);
    assert_eq!(r.silence_gaps, 0, "wifi_dtx_clean silence_gaps={}", r.silence_gaps);
    assert!(
        r.rms_flickers <= 2,
        "wifi_dtx_clean rms_flickers regression: {}",
        r.rms_flickers
    );
    assert!(
        r.counters.dtx_heartbeats_tx >= 10,
        "wifi_dtx_clean expected DTX heartbeats, got {}",
        r.counters.dtx_heartbeats_tx
    );
    assert!(
        r.latency.p50_ms <= 30.0,
        "wifi_dtx_clean p50 latency regression: {:.2} ms",
        r.latency.p50_ms
    );
}

#[test]
fn gate_wifi_dolby_session2() {
    let r = run_preset_by_id("wifi_dolby_session2");
    assert_eq!(r.counters.xruns, 0, "wifi_dolby_session2 xruns={}", r.counters.xruns);
    assert_eq!(
        r.counters.resync_stops, 0,
        "wifi_dolby_session2 resyncs={}",
        r.counters.resync_stops
    );
    assert!(
        r.tracked_snr_db >= 9.0,
        "wifi_dolby_session2 tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.click_count_major <= 8,
        "wifi_dolby_session2 major clicks regression: {}",
        r.click_count_major
    );
    assert!(
        r.counters.plc_frames <= 450,
        "wifi_dolby_session2 PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.cadence_burst_pct <= 10.0,
        "wifi_dolby_session2 cadence burst regression: {:.2}%",
        r.cadence_burst_pct
    );
}

#[test]
fn gate_wifi_ramp190_slow() {
    let r = run_preset_by_id("wifi_ramp190_slow");
    assert_eq!(r.counters.xruns, 0, "wifi_ramp190_slow xruns={}", r.counters.xruns);
    assert_eq!(
        r.counters.resync_stops, 0,
        "wifi_ramp190_slow resyncs={}",
        r.counters.resync_stops
    );
    assert!(
        r.tracked_snr_db >= 16.0,
        "wifi_ramp190_slow tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.click_count_major <= 15,
        "wifi_ramp190_slow major clicks regression: {}",
        r.click_count_major
    );
    assert!(
        r.counters.plc_frames <= 140,
        "wifi_ramp190_slow PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.cadence_burst_pct <= 5.0,
        "wifi_ramp190_slow cadence burst regression: {:.2}%",
        r.cadence_burst_pct
    );
    assert!(
        r.counters.target_buf_max_ms >= 90.0,
        "wifi_ramp190_slow adaptive buffer failed to expand: {:.1} ms",
        r.counters.target_buf_max_ms
    );
}

#[test]
fn gate_wifi_step180_slow_high() {
    let r = run_preset_by_id("wifi_step180_slow_high");
    assert_eq!(
        r.counters.xruns, 0,
        "wifi_step180_slow_high xruns={}",
        r.counters.xruns
    );
    assert_eq!(
        r.counters.resync_stops, 0,
        "wifi_step180_slow_high resyncs={}",
        r.counters.resync_stops
    );
    assert!(
        r.tracked_snr_db >= 12.0,
        "wifi_step180_slow_high tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.click_count_major <= 4,
        "wifi_step180_slow_high major clicks regression: {}",
        r.click_count_major
    );
    assert!(
        r.counters.plc_frames <= 160,
        "wifi_step180_slow_high PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.cadence_burst_pct <= 8.0,
        "wifi_step180_slow_high cadence burst regression: {:.2}%",
        r.cadence_burst_pct
    );
}

#[test]
fn gate_drift_plus200_44k1_96k() {
    let r = run_preset_by_id("drift_plus200_44k1_96k");
    assert_eq!(
        r.counters.xruns, 0,
        "drift_plus200_44k1_96k xruns={}",
        r.counters.xruns
    );
    assert_eq!(
        r.counters.resync_stops, 0,
        "drift_plus200_44k1_96k resyncs={}",
        r.counters.resync_stops
    );
    assert_eq!(
        r.dropout_samples, 0,
        "drift_plus200_44k1_96k dropout_samples={}",
        r.dropout_samples
    );
    assert_eq!(
        r.silence_gaps, 0,
        "drift_plus200_44k1_96k silence_gaps={}",
        r.silence_gaps
    );
    assert!(
        r.tracked_snr_db >= 15.0,
        "drift_plus200_44k1_96k tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.counters.plc_frames <= 25,
        "drift_plus200_44k1_96k PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.counters.final_locked_ppm >= 120,
        "drift_plus200_44k1_96k clock drift lock regression: {} ppm",
        r.counters.final_locked_ppm
    );
    assert!(
        r.cadence_burst_pct <= 2.0,
        "drift_plus200_44k1_96k cadence burst regression: {:.2}%",
        r.cadence_burst_pct
    );
}

#[test]
fn gate_usb_coalesce_stall() {
    let r = run_preset_by_id("usb_coalesce_stall");
    assert!(
        r.counters.xruns <= 1,
        "usb_coalesce_stall xruns regression: {}",
        r.counters.xruns
    );
    assert_eq!(
        r.counters.resync_stops, 0,
        "usb_coalesce_stall resyncs={}",
        r.counters.resync_stops
    );
    assert_eq!(
        r.click_count_major, 0,
        "usb_coalesce_stall major clicks regression: {}",
        r.click_count_major
    );
    assert!(
        r.tracked_snr_db >= 18.0,
        "usb_coalesce_stall tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.counters.plc_frames <= 30,
        "usb_coalesce_stall PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.cadence_burst_pct <= 3.0,
        "usb_coalesce_stall cadence burst regression: {:.2}%",
        r.cadence_burst_pct
    );
    assert!(
        r.latency.p95_ms <= 65.0,
        "usb_coalesce_stall p95 latency regression: {:.2} ms",
        r.latency.p95_ms
    );
}

#[test]
fn gate_wifi_bimodal170_opus() {
    let r = run_preset_by_id("wifi_bimodal170_opus");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.silence_gaps, 0, "silence_gaps={}", r.silence_gaps);
    assert_eq!(r.dropout_samples, 0, "dropouts={}", r.dropout_samples);
    assert!(
        r.cadence_burst_pct <= 5.0,
        "wifi_bimodal170_opus cadence_burst_pct regressed: {:.2}%",
        r.cadence_burst_pct
    );
    assert!(
        r.latency.p50_ms <= 60.0,
        "wifi_bimodal170_opus p50 latency regressed: {:.2} ms",
        r.latency.p50_ms
    );
    assert!(
        r.tracked_snr_db >= 4.0,
        "wifi_bimodal170_opus tracked_snr_db regressed: {:.2}",
        r.tracked_snr_db
    );
}

#[test]
fn gate_wifi_track_switch_short_gap() {
    let r = run_preset_by_id("wifi_track_switch_short_gap");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(
        r.counters.resync_stops, 0,
        "sub-DTX host capture pauses must not trigger resync_stops: {}",
        r.counters.resync_stops
    );
    assert_eq!(r.clipped_samples, 0, "clipped_samples={}", r.clipped_samples);
    assert_eq!(r.switch_clicks, 0, "switch_clicks={}", r.switch_clicks);
    assert!(
        r.click_count_major <= 12,
        "wifi_track_switch_short_gap major clicks regression: {}",
        r.click_count_major
    );
    assert!(
        r.counters.plc_frames <= 450,
        "wifi_track_switch_short_gap PLC blowup: {}",
        r.counters.plc_frames
    );
}

#[test]
fn gate_wifi_dtx_reordered_hb_resume() {
    use audioshare_sim_tests::engine_sim::SimEventKind;
    let preset = build_preset("wifi_dtx_reordered_hb_resume")
        .expect("unknown preset wifi_dtx_reordered_hb_resume");
    let out = run_sim(&preset.config);
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.counters.plc_frames, 0, "plc={}", r.counters.plc_frames);
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.click_count_micro, 0, "click_micro={}", r.click_count_micro);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert!(
        r.counters.dtx_heartbeats_tx >= 10,
        "expected DTX heartbeats, got {}",
        r.counters.dtx_heartbeats_tx
    );
    assert!(
        r.counters.packets_reordered >= 1,
        "expected reordered SilenceHeartbeat injection, got {}",
        r.counters.packets_reordered
    );
    assert!(
        r.lat_tail_p50_ms <= 30.0,
        "wifi_dtx_reordered_hb_resume tail latency regression: {:.2} ms",
        r.lat_tail_p50_ms
    );
    let dtx_enters = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::DtxEnter))
        .count();
    let dtx_wakes = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::DtxWake))
        .count();
    assert_eq!(dtx_enters, 1, "expected 1 DtxEnter, got {dtx_enters}");
    assert!(
        (1..=2).contains(&dtx_wakes),
        "reordered SilenceHeartbeat must not cause spurious re-wake loops (dtx_wakes={dtx_wakes})"
    );
}

#[test]
fn gate_wifi_spike_then_clean_recovery() {
    let r = run_preset_by_id("wifi_spike_then_clean_recovery");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert_eq!(r.switch_clicks, 0, "switch_clicks={}", r.switch_clicks);
    assert!(
        r.counters.plc_frames <= 140,
        "wifi_spike_then_clean_recovery PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.counters.target_buf_max_ms >= 90.0,
        "adaptive buffer did not expand during AP clumps: {:.1} ms",
        r.counters.target_buf_max_ms
    );
    assert!(
        r.counters.backlog_trims <= 6,
        "post-spike recovery should consolidate trims rather than cliff-skipping: trims={}",
        r.counters.backlog_trims
    );
    assert!(
        r.lat_tail_p50_ms <= 36.0 && r.lat_tail_p50_ms < r.latency.p95_ms - 40.0,
        "tail latency failed to recover after clumps: tail_p50={:.2} ms p95={:.2} ms",
        r.lat_tail_p50_ms,
        r.latency.p95_ms
    );
}

#[test]
fn gate_wifi_bt_a2dp_44k1_coex() {
    let r = run_preset_by_id("wifi_bt_a2dp_44k1_coex");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert_eq!(r.switch_clicks, 0, "switch_clicks={}", r.switch_clicks);
    assert!(
        r.counters.plc_frames <= 60,
        "wifi_bt_a2dp_44k1_coex PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.tracked_snr_db >= 18.0,
        "wifi_bt_a2dp_44k1_coex tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.latency.p95_ms <= 75.0,
        "wifi_bt_a2dp_44k1_coex p95 latency regression: {:.2} ms",
        r.latency.p95_ms
    );
}

#[test]
fn gate_wifi_dup_and_reorder_storm() {
    let r = run_preset_by_id("wifi_dup_and_reorder_storm");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(
        r.counters.backlog_trims, 0,
        "duplicate packets must not trigger false backlog trims: {}",
        r.counters.backlog_trims
    );
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert!(
        r.rms_flickers <= 2,
        "wifi_dup_and_reorder_storm rms_flickers regression: {}",
        r.rms_flickers
    );
    assert!(
        r.counters.plc_frames <= 30,
        "wifi_dup_and_reorder_storm PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.tracked_snr_db >= 18.0,
        "wifi_dup_and_reorder_storm tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.lat_jitter_span_ms <= 15.0,
        "duplicate packets polluted latency jitter span: {:.2} ms",
        r.lat_jitter_span_ms
    );
}

#[test]
fn gate_seq_wrap_mid_clump() {
    let r = run_preset_by_id("seq_wrap_mid_clump");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(
        r.counters.resync_stops, 0,
        "u16 seq wraparound mid-clump triggered resync_stops: {}",
        r.counters.resync_stops
    );
    assert!(
        r.click_count_major <= 2,
        "seq_wrap_mid_clump major clicks regression: {}",
        r.click_count_major
    );
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert_eq!(r.switch_clicks, 0, "switch_clicks={}", r.switch_clicks);
    assert!(
        r.counters.plc_frames <= 400,
        "seq_wrap_mid_clump PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.tracked_snr_db >= 10.0,
        "seq_wrap_mid_clump tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
}

#[test]
fn gate_hard_panned_stereo_clean() {
    let r = run_preset_by_id("hard_panned_stereo_clean");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.counters.plc_frames, 0, "plc={}", r.counters.plc_frames);
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert!(
        r.stereo_crosstalk_db <= -60.0,
        "stereo L/R bleed regression: stereo_crosstalk_db={:.2} dB (expected <= -60 dB)",
        r.stereo_crosstalk_db
    );
    assert!(
        r.true_peak_dbfs <= -5.0,
        "hard_panned_stereo_clean unexpected peak: {:.2} dBFS",
        r.true_peak_dbfs
    );
}

#[test]
fn gate_hot_master_0dbfs_no_clipping() {
    use audioshare_sim_tests::engine_sim::{CodecChoice, SimConfig, TransportMode};
    use audioshare_sim_tests::signals::SignalKind;
    let cfg = SimConfig {
        name: "hot_master_0dbfs_44k1".into(),
        signal: SignalKind::HotMaster0dbfs,
        transport: TransportMode::WifiModerate,
        codec: CodecChoice::SmartAuto,
        out_rate_hz: 44_100,
        duration_sec: 10.0,
        ..Default::default()
    };
    let r = run_sim(&cfg).report;
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(
        r.clipped_samples, 0,
        "TruePeakLimiter/resample clipping regression: {} clipped samples (peak={:.2} dBFS)",
        r.clipped_samples, r.true_peak_dbfs
    );
    assert!(
        r.true_peak_dbfs <= 0.0,
        "hot_master_0dbfs true_peak_dbfs exceeded 0 dBFS: {:.2}",
        r.true_peak_dbfs
    );
    assert!(
        r.click_count_major <= 2,
        "hot_master_0dbfs major clicks regression: {}",
        r.click_count_major
    );
}

#[test]
fn gate_hotpath_cpu_budgets() {
    use std::hint::black_box;
    use std::time::Instant;

    use audioshare_host_engine::sim_internals::{
        encode_lossless_subframe, MAX_LOSSLESS_SUBFRAME_BYTES,
    };
    use audioshare_protocol::dsp::{BurstDecouplerRing, ClockDriftResampler};
    use audioshare_protocol::sequencer::ZeroJitterSequencer;
    use audioshare_protocol::wire::WireHeader;
    use audioshare_protocol::SUBFRAME_STEREO_SAMPLES;

    // 1. ClockDriftResampler::process_from_ring (unity 48k -> 48k)
    let mut resampler = ClockDriftResampler::new();
    resampler.set_sample_rates(48_000, 48_000);
    let ring = BurstDecouplerRing::new();
    let input_block = [0.25f32; SUBFRAME_STEREO_SAMPLES];
    let mut out_block = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut rng = 1u32;
    let iters_resamp: u32 = 20_000;
    let t0 = Instant::now();
    for _ in 0..iters_resamp {
        let _ = ring.push_samples(black_box(&input_block));
        resampler.process_from_ring(&ring, &mut rng, black_box(&mut out_block));
    }
    let resamp_ns = t0.elapsed().as_nanos() as f64 / (iters_resamp as f64);

    // 2. WireHeader::compute_crc16
    let hdr_bytes = [0xA5u8; 16];
    let iters_crc: u32 = 500_000;
    let t1 = Instant::now();
    let mut crc_acc = 0u16;
    for _ in 0..iters_crc {
        crc_acc ^= WireHeader::compute_crc16(black_box(&hdr_bytes));
    }
    black_box(crc_acc);
    let crc_ns = t1.elapsed().as_nanos() as f64 / (iters_crc as f64);

    // 3. ZeroJitterSequencer::pop_next (active WSOLA PLC path)
    let mut seq = ZeroJitterSequencer::new();
    let mut prime = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let v = (i as f32 * 0.08).sin() * 0.4;
        prime[i * 2] = v;
        prime[i * 2 + 1] = v;
    }
    for s in 0..6u16 {
        seq.push_primary(s, &prime);
        let mut tmp = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let _ = seq.pop_next(s, &mut tmp);
    }
    let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let iters_wsola: u32 = 5_000;
    let mut wsola_total_ns: u128 = 0;
    let mut cur_seq = 6u16;
    for k in 0..iters_wsola {
        if k % 4 == 0 {
            // Re-prime periodically so WSOLA never decays into silent fast-path.
            seq.push_primary(cur_seq, &prime);
            let _ = seq.pop_next(cur_seq, &mut plc_out);
            cur_seq = cur_seq.wrapping_add(1);
        }
        let t_call = Instant::now();
        let st = seq.pop_next(black_box(cur_seq), black_box(&mut plc_out));
        wsola_total_ns += t_call.elapsed().as_nanos();
        black_box(st);
        cur_seq = cur_seq.wrapping_add(1);
    }
    let wsola_ns = wsola_total_ns as f64 / (iters_wsola as f64);

    // 4. encode_lossless_subframe
    let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let v = ((i as f32 * 0.09).sin() * 14_000.0) as i16;
        pcm_i16[i * 2] = v;
        pcm_i16[i * 2 + 1] = v.saturating_sub(120);
    }
    let mut enc_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let iters_enc: u32 = 20_000;
    let t3 = Instant::now();
    for _ in 0..iters_enc {
        let n = encode_lossless_subframe(black_box(&pcm_i16), black_box(&mut enc_buf));
        black_box(n);
    }
    let enc_ns = t3.elapsed().as_nanos() as f64 / (iters_enc as f64);

    eprintln!(
        "hotpath_cpu_budgets: resampler_unity={resamp_ns:.1} ns, crc16={crc_ns:.1} ns, wsola_plc={wsola_ns:.1} ns, encode_lossless={enc_ns:.1} ns"
    );

    // Generous release-build ceilings (>= 5x observed baseline to prevent CI flake
    // while still catching O(N^2) or accidental heap allocations on the audio hot path).
    #[cfg(not(debug_assertions))]
    {
        assert!(
            resamp_ns < 2_500.0,
            "ClockDriftResampler::process_from_ring (unity) budget exceeded: {resamp_ns:.1} ns/sf"
        );
        assert!(
            crc_ns < 200.0,
            "WireHeader::compute_crc16 budget exceeded: {crc_ns:.1} ns/hdr"
        );
        assert!(
            wsola_ns < 50_000.0,
            "ZeroJitterSequencer::pop_next (WSOLA) budget exceeded: {wsola_ns:.1} ns/sf"
        );
        assert!(
            enc_ns < 5_000.0,
            "encode_lossless_subframe budget exceeded: {enc_ns:.1} ns/sf"
        );
    }
}

#[test]
fn gate_packet_trace_ring_csv_roundtrip() {
    use audioshare_client_engine::{PacketTraceEntry, PacketTraceRing};
    use audioshare_protocol::wire::CodecMode;
    use audioshare_sim_tests::signals::SignalKind;
    use audioshare_sim_tests::trace_replay::{parse_trace_csv, replay_trace, ReplayConfig};

    let mut ring = PacketTraceRing::with_capacity(2048);
    let total_pkts = 500u16;
    let mut seq = 0u16;
    let mut send_ms = 0.0f64;
    for i in 0..total_pkts {
        let lost = i == 150 || i == 350;
        let (mode, sf): (CodecMode, u8) = if i < 250 {
            (CodecMode::StudioLosslessLpc, 2)
        } else {
            (CodecMode::OpusRld, 4)
        };
        let jitter = ((i % 4) as f64) * 0.5;
        ring.push(PacketTraceEntry {
            seq,
            send_ms,
            arrival_ms: send_ms + 1.5 + jitter,
            lost,
            subframes: sf,
            codec_mode: mode,
        });
        seq = seq.wrapping_add(sf as u16);
        send_ms += (sf as f64) * 2.5;
    }

    let csv = ring.export_csv();
    let parsed = parse_trace_csv(&csv).expect("PacketTraceRing CSV must parse cleanly");
    assert_eq!(parsed.len(), total_pkts as usize);
    assert_eq!(parsed[0].seq, 0);
    assert!(parsed[150].lost);
    assert!(parsed[350].lost);

    let outcome = replay_trace(
        &parsed,
        &ReplayConfig {
            signal: SignalKind::SlowHighDuo,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            is_usb: false,
            bt_coex: false,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        },
    );
    let r = &outcome.report;
    assert_eq!(r.counters.xruns, 0, "roundtrip replay xruns={}", r.counters.xruns);
    assert_eq!(
        r.counters.resync_stops, 0,
        "roundtrip replay resync_stops={}",
        r.counters.resync_stops
    );
    assert_eq!(
        r.clipped_samples, 0,
        "roundtrip replay clipped_samples={}",
        r.clipped_samples
    );
    assert!(
        r.counters.primary_frames >= 1_000,
        "expected >= 1000 replayed primary frames, got {}",
        r.counters.primary_frames
    );
}

#[test]
fn gate_wifi_bt_a2dp_coex_torture() {
    let r = run_preset_by_id("wifi_bt_a2dp_coex_torture");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert_eq!(r.switch_clicks, 0, "switch_clicks={}", r.switch_clicks);
    assert_eq!(r.counters.backlog_trims, 0, "trims={}", r.counters.backlog_trims);
    assert!(
        r.counters.plc_frames <= 80,
        "wifi_bt_a2dp_coex_torture PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.tracked_snr_db >= 16.0,
        "wifi_bt_a2dp_coex_torture tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.latency.p95_ms <= 125.0,
        "wifi_bt_a2dp_coex_torture p95 latency regression: {:.2} ms",
        r.latency.p95_ms
    );
}

#[test]
fn gate_wifi_mesh_roaming_blackout() {
    let r = run_preset_by_id("wifi_mesh_roaming_blackout");
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert!(
        r.click_count_major <= 2,
        "wifi_mesh_roaming_blackout major clicks regression: {}",
        r.click_count_major
    );
    assert!(
        r.counters.plc_frames <= 180,
        "wifi_mesh_roaming_blackout PLC blowup: {}",
        r.counters.plc_frames
    );
    assert!(
        r.tracked_snr_db >= 16.0,
        "wifi_mesh_roaming_blackout tracked SNR regression: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.lat_tail_p50_ms <= 45.0,
        "wifi_mesh_roaming_blackout failed to recover latency after roam: tail_p50={:.2} ms",
        r.lat_tail_p50_ms
    );
}

#[test]
fn gate_wifi_multi_spike_30s_recovery() {
    let preset = build_preset("wifi_multi_spike_30s_recovery")
        .expect("wifi_multi_spike_30s_recovery preset must exist");
    let out = run_sim(&preset.config);
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "resyncs={}", r.counters.resync_stops);
    assert_eq!(r.click_count_major, 0, "click_major={}", r.click_count_major);
    assert_eq!(r.clipped_samples, 0, "clipped={}", r.clipped_samples);
    assert_eq!(r.switch_clicks, 0, "switch_clicks={}", r.switch_clicks);
    assert!(
        r.counters.backlog_trims <= 6,
        "wifi_multi_spike_30s_recovery excessive trims: {}",
        r.counters.backlog_trims
    );
    let recovery_trims = out
        .events
        .iter()
        .filter(|e| {
            e.time_ms >= 16_000.0
                && matches!(
                    e.kind,
                    audioshare_sim_tests::engine_sim::SimEventKind::BacklogTrim { .. }
                )
        })
        .count();
    assert!(
        recovery_trims <= 2,
        "30s clean tail should not repeatedly cliff-trim: recovery_trims={recovery_trims}"
    );
    assert!(
        r.lat_tail_p50_ms <= 30.0,
        "30s clean tail failed to recover to low latency: tail_p50={:.2} ms",
        r.lat_tail_p50_ms
    );
}

#[test]
fn gate_gaming_vs_balanced_wifi_moderate() {
    use audioshare_protocol::wire::StreamPreset;

    let gaming_preset = build_preset("gaming_vs_balanced_wifi_moderate")
        .expect("gaming_vs_balanced_wifi_moderate preset must exist");
    assert_eq!(gaming_preset.config.stream_preset, StreamPreset::Gaming);
    let mut balanced_cfg = gaming_preset.config.clone();
    balanced_cfg.stream_preset = StreamPreset::Balanced;

    let gaming = run_sim(&gaming_preset.config).report;
    let balanced = run_sim(&balanced_cfg).report;

    for (label, r) in [("gaming", &gaming), ("balanced", &balanced)] {
        assert_eq!(r.counters.xruns, 0, "{label} xruns={}", r.counters.xruns);
        assert_eq!(r.counters.resync_stops, 0, "{label} resyncs={}", r.counters.resync_stops);
        assert_eq!(r.click_count_major, 0, "{label} click_major={}", r.click_count_major);
        assert_eq!(r.clipped_samples, 0, "{label} clipped={}", r.clipped_samples);
        assert_eq!(r.counters.backlog_trims, 0, "{label} trims={}", r.counters.backlog_trims);
        assert!(
            r.tracked_snr_db >= 25.0,
            "{label} tracked SNR regression: {:.2} dB",
            r.tracked_snr_db
        );
    }

    assert!(
        gaming.counters.target_buf_max_ms <= 25.0,
        "StreamPreset::Gaming must keep target_buf_max_ms capped (got {:.1} ms)",
        gaming.counters.target_buf_max_ms
    );
    assert!(
        balanced.counters.target_buf_max_ms >= gaming.counters.target_buf_max_ms + 25.0,
        "Balanced should expand adaptive cushion beyond Gaming cap: gaming={:.1} ms balanced={:.1} ms",
        gaming.counters.target_buf_max_ms,
        balanced.counters.target_buf_max_ms
    );
}

#[test]
fn gate_plc_burst_resync_400_ticks_recovers_cleanly() {
    use audioshare_sim_tests::engine_sim::SimEventKind;
    use audioshare_sim_tests::signals::SignalKind;
    use audioshare_sim_tests::trace_replay::{
        replay_trace, ReplayConfig, TraceCodecMode, TracePacketRecord,
    };

    // 0..2000 ms clean -> 2000..3500 ms complete blackout (1500 ms, >= 400 PLC ticks)
    // -> 3500..6500 ms clean recovery.
    let mut trace = Vec::with_capacity(1300);
    let mut seq = 0u16;
    for i in 0..1300u32 {
        let send_ms = (i as f64) * 5.0;
        let lost = (2_000.0..3_500.0).contains(&send_ms);
        trace.push(TracePacketRecord {
            seq,
            send_ms,
            arrival_ms: send_ms + 1.5,
            lost,
            subframes: 2,
            codec_mode: TraceCodecMode::Lossless16,
        });
        seq = seq.wrapping_add(2);
    }

    let outcome = replay_trace(
        &trace,
        &ReplayConfig {
            signal: SignalKind::SlowHighDuo,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            is_usb: false,
            bt_coex: false,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        },
    );
    let r = &outcome.report;

    assert_eq!(
        r.counters.resync_plc_400, 1,
        "1500 ms blackout must trigger exactly 1 >= 400-tick PLC burst resync (got {})",
        r.counters.resync_plc_400
    );
    let plc_resync_event = outcome.events.iter().find_map(|ev| match ev.kind {
        SimEventKind::PlcBurstResync { consecutive_plc } => Some(consecutive_plc),
        _ => None,
    });
    assert_eq!(
        plc_resync_event,
        Some(400),
        "PlcBurstResync must fire at exactly 400 consecutive empty ticks"
    );
    assert_eq!(
        r.counters.resync_stops, 1,
        "recovery after PLC burst resync must not cascade into extra resyncs (resync_stops={})",
        r.counters.resync_stops
    );
    assert_eq!(
        r.clipped_samples, 0,
        "PLC burst resync recovery must not clip (clipped={})",
        r.clipped_samples
    );
    assert!(
        r.lat_tail_p50_ms <= 45.0,
        "tail latency failed to recover after 1500 ms blackout: tail_p50={:.2} ms",
        r.lat_tail_p50_ms
    );
}
