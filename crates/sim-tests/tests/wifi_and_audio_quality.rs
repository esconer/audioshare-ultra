use audioshare_sim_tests::engine_sim::{run_sim, CodecChoice, SimConfig, TransportMode};
use audioshare_sim_tests::signals::SignalKind;

#[test]
fn clean_wifi_slow_high_and_music_quality() {
    let cases = [
        (CodecChoice::Lossless16, SignalKind::SlowMelody, 8.0, 45.0, true),
        (CodecChoice::Lossless16, SignalKind::HighMelody, 8.0, 45.0, false),
        (CodecChoice::Lossless16, SignalKind::MusicLike, 8.0, 45.0, true),
        (CodecChoice::Vbr(256), SignalKind::SlowMelody, 8.0, 28.0, true),
        (CodecChoice::Vbr(256), SignalKind::MusicLike, 8.0, 24.0, true),
        (CodecChoice::OpusRld(256), SignalKind::HighMelody, 6.0, 30.0, false),
    ];
    for &(codec, signal, duration_sec, min_tracked_snr, check_untracked) in &cases {
        let cfg = SimConfig {
            name: format!("clean_{}_{}", codec.name(), signal.name()),
            signal,
            transport: TransportMode::WifiClean,
            codec,
            duration_sec,
            ..Default::default()
        };
        let out = run_sim(&cfg);
        let r = &out.report;
        let snr_ok = if check_untracked {
            r.snr_db >= min_tracked_snr && r.tracked_snr_db >= min_tracked_snr
        } else {
            r.tracked_snr_db >= min_tracked_snr
        };
        assert!(
            snr_ok,
            "{}: low SNR snr={:.2} tracked={:.2}",
            cfg.name,
            r.snr_db,
            r.tracked_snr_db
        );
        assert_eq!(r.counters.xruns, 0, "{}: unexpected xruns", cfg.name);
        assert_eq!(r.counters.resync_stops, 0, "{}: unexpected resyncs", cfg.name);
        assert_eq!(r.click_count_major, 0, "{}: major clicks", cfg.name);
        assert_eq!(r.rms_flickers, 0, "{}: rms flickers", cfg.name);
        assert_eq!(r.silence_gaps, 0, "{}: silence gaps", cfg.name);
        assert!(
            r.latency.p50_ms <= 30.0,
            "{}: clean latency too high ({:.2} ms)",
            cfg.name,
            r.latency.p50_ms
        );
    }
}

#[test]
fn usb_clean_and_coalescing_stall_lossless24() {
    for &transport in &[TransportMode::UsbClean, TransportMode::UsbCoalescingStall] {
        let cfg = SimConfig {
            name: format!("usb_{}", transport.name()),
            signal: SignalKind::SlowHighDuo,
            transport,
            codec: CodecChoice::Lossless24,
            subframes_per_pkt: 1,
            cap_period_ms: 2.5,
            hal_period_ms: 2.5,
            duration_sec: 10.0,
            ..Default::default()
        };
        let out = run_sim(&cfg);
        let r = &out.report;
        assert_eq!(r.counters.resync_stops, 0, "{}: unexpected resyncs", cfg.name);
        assert!(r.counters.xruns <= 1, "{}: xruns={}", cfg.name, r.counters.xruns);
        assert_eq!(r.click_count_major, 0, "{}: major clicks", cfg.name);
        let min_tracked = if transport == TransportMode::UsbClean {
            45.0
        } else {
            16.0
        };
        assert!(
            r.tracked_snr_db >= min_tracked,
            "{}: tracked SNR too low ({:.2} dB)",
            cfg.name,
            r.tracked_snr_db
        );
        assert!(
            r.latency.p95_ms <= 60.0,
            "{}: USB p95 latency too high ({:.2} ms)",
            cfg.name,
            r.latency.p95_ms
        );
    }
}

#[test]
fn rate_44k1_to_96k_clock_drift_plus_minus_200ppm() {
    for &drift_ppm in &[200, -200] {
        let cfg = SimConfig {
            name: format!("drift_{drift_ppm}_44k1_96k"),
            signal: SignalKind::Sine1k,
            transport: TransportMode::WifiClean,
            codec: CodecChoice::Lossless16,
            cap_rate_hz: 44_100,
            out_rate_hz: 96_000,
            hal_period_ms: 10.0,
            drift_ppm,
            duration_sec: 30.0,
            ..Default::default()
        };
        let out = run_sim(&cfg);
        let r = &out.report;
        assert_eq!(r.counters.xruns, 0, "{}: xruns", cfg.name);
        assert_eq!(r.counters.resync_stops, 0, "{}: resyncs", cfg.name);
        assert_eq!(r.dropout_samples, 0, "{}: dropouts", cfg.name);
        assert_eq!(r.rms_flickers, 0, "{}: rms_flickers", cfg.name);
        assert_eq!(r.click_count_major, 0, "{}: major clicks", cfg.name);
        assert!(
            r.thdn_pct <= 0.1,
            "{}: THD+N {:.4}%",
            cfg.name,
            r.thdn_pct
        );
        if drift_ppm > 0 {
            assert!(
                r.counters.final_locked_ppm >= 140,
                "{}: expected positive ppm lock (~+200), got {}",
                cfg.name,
                r.counters.final_locked_ppm
            );
        } else {
            assert!(
                r.counters.final_locked_ppm <= -140,
                "{}: expected negative ppm lock (~-200), got {}",
                cfg.name,
                r.counters.final_locked_ppm
            );
        }
    }
}

#[test]
fn wifi_latency_ramp190_and_step180_slow_high_smoothness() {
    let ramp_cfg = SimConfig {
        name: "ramp190_slow".into(),
        signal: SignalKind::SlowMelody,
        transport: TransportMode::WifiLatencyRamp190,
        codec: CodecChoice::SmartAuto,
        duration_sec: 18.0,
        ..Default::default()
    };
    let ramp_out = run_sim(&ramp_cfg);
    let rr = &ramp_out.report;
    assert_eq!(rr.counters.xruns, 0, "ramp190 xruns={}", rr.counters.xruns);
    assert_eq!(rr.counters.resync_stops, 0, "ramp190 resyncs");
    assert!(
        rr.counters.target_buf_max_ms >= 90.0,
        "expected adaptive buffer to expand under 190ms ramp, got {:.1} ms",
        rr.counters.target_buf_max_ms
    );
    assert!(
        rr.tracked_snr_db >= 14.0,
        "ramp190 tracked SNR {:.2} dB",
        rr.tracked_snr_db
    );

    let step_cfg = SimConfig {
        name: "step180_high_vbr".into(),
        signal: SignalKind::HighMelody,
        transport: TransportMode::WifiStepSpike180,
        codec: CodecChoice::Vbr(256),
        duration_sec: 17.0,
        ..Default::default()
    };
    let step_out = run_sim(&step_cfg);
    let sr = &step_out.report;
    assert_eq!(sr.counters.xruns, 0, "step180 xruns");
    assert_eq!(sr.counters.resync_stops, 0, "step180 resyncs");
    assert!(sr.cadence_burst_pct < 12.0, "step180 cadence burst {:.2}%", sr.cadence_burst_pct);
}

#[test]
fn dolby_large_hal_26_67ms_session2() {
    let cfg = SimConfig {
        name: "dolby_session2_short".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiDolbySession2,
        codec: CodecChoice::OpusRld(160),
        subframes_per_pkt: 4,
        hal_period_ms: 26.67,
        duration_sec: 9.0,
        ..Default::default()
    };
    let out = run_sim(&cfg);
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0, "dolby xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "dolby resyncs");
    assert!(r.click_count_major <= 4, "dolby major clicks={}", r.click_count_major);
    assert!(r.cadence_burst_pct < 12.0, "dolby cadence_burst={:.2}%", r.cadence_burst_pct);
}

#[test]
#[ignore = "longer 20s+ Opus latency sweep for release/stress verification"]
fn wifi_step180_and_bimodal170_opus_long_stress() {
    let step_out = run_sim(&SimConfig {
        name: "long_wifi_step180_smart_auto".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiStepSpike180,
        codec: CodecChoice::SmartAuto,
        duration_sec: 20.0,
        ..Default::default()
    });
    assert_eq!(step_out.report.counters.xruns, 0);
    assert_eq!(step_out.report.counters.resync_stops, 0);
    assert!(
        step_out.report.tracked_snr_db >= 11.0,
        "wifi_step180 tracked_snr_db={:.2}",
        step_out.report.tracked_snr_db
    );
    assert!(
        step_out.report.cadence_burst_pct < 10.0,
        "wifi_step180 cadence_burst_pct={:.2}",
        step_out.report.cadence_burst_pct
    );

    // 28% independent 135-185ms per-packet outliers exceed the 22-sf live-wait cap and
    // trigger RED/PLC concealment (`~5 dB` SNR) while holding zero XRuns / false resyncs.
    let bimodal_out = run_sim(&SimConfig {
        name: "long_wifi_bimodal170_opus".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiBimodal170,
        codec: CodecChoice::OpusRld(256),
        duration_sec: 20.0,
        ..Default::default()
    });
    assert_eq!(bimodal_out.report.counters.xruns, 0);
    assert_eq!(bimodal_out.report.counters.resync_stops, 0);
    assert_eq!(bimodal_out.report.silence_gaps, 0);
    assert_eq!(bimodal_out.report.dropout_samples, 0);
    assert!(
        bimodal_out.report.cadence_burst_pct < 10.0,
        "wifi_bimodal170 cadence_burst_pct={:.2}",
        bimodal_out.report.cadence_burst_pct
    );
    assert!(
        bimodal_out.report.tracked_snr_db >= 4.0,
        "wifi_bimodal170 tracked_snr_db={:.2}",
        bimodal_out.report.tracked_snr_db
    );
}
