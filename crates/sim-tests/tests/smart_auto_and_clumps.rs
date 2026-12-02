use std::time::{Duration, Instant};

use audioshare_host_engine::sim_internals::{
    update_smart_auto_governor, CodecMode, LossGovernor, QualityProfile, SmartAutoProbeGate,
    SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE,
};
use audioshare_sim_tests::engine_sim::{run_sim, CodecChoice, SimConfig, SimEventKind, TransportMode};
use audioshare_sim_tests::signals::SignalKind;

#[test]
fn smart_auto_roam_host_restart_resyncs_and_recovers() {
    let out = run_sim(&SimConfig {
        name: "roam_restart".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiRoamHostRestart,
        codec: CodecChoice::SmartAuto,
        duration_sec: 10.0,
        ..Default::default()
    });
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert!(
        (1..=2).contains(&r.counters.resync_stops),
        "expected clean single roam restart resync, got {}",
        r.counters.resync_stops
    );
    assert!(
        out.events
            .iter()
            .any(|e| matches!(e.kind, SimEventKind::StreamResync { .. })),
        "expected StreamResync event in timeline"
    );
    assert_eq!(r.click_count_major, 0, "major clicks={}", r.click_count_major);
}

#[test]
fn wifi_live_edge_heavy60_avoids_stream_resyncs() {
    let out = run_sim(&SimConfig {
        name: "live_edge_60".into(),
        signal: SignalKind::SlowMelody,
        transport: TransportMode::WifiLiveEdgeHeavy60,
        codec: CodecChoice::Vbr(256),
        hal_period_ms: 20.0,
        duration_sec: 12.0,
        ..Default::default()
    });
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0, "xruns={}", r.counters.xruns);
    assert_eq!(r.counters.resync_stops, 0, "false stream resyncs under live edge 60");
    assert!(
        r.tracked_snr_db >= 14.0,
        "tracked SNR {:.2} dB",
        r.tracked_snr_db
    );
}

#[test]
fn smart_auto_escalates_on_severe_loss_and_dtx_recovers() {
    // 1) Smart Auto escalates from Lossless16 -> Opus on severe burst loss.
    let esc = run_sim(&SimConfig {
        name: "smart_auto_severe15".into(),
        signal: SignalKind::SlowMelody,
        transport: TransportMode::WifiSevere15,
        codec: CodecChoice::SmartAuto,
        duration_sec: 6.0,
        ..Default::default()
    });
    assert_eq!(esc.report.counters.xruns, 0);
    assert_eq!(esc.report.counters.resync_stops, 0);
    assert!(
        esc.report.counters.codec_switches >= 1,
        "expected SmartAuto codec switch to Opus under 15% loss"
    );
    assert!(
        esc.events.iter().any(|e| matches!(
            &e.kind,
            SimEventKind::CodecSwitch { to, .. } if to.starts_with("opus_")
        )),
        "expected CodecSwitch -> opus_* event"
    );

    // 2) Smart DTX clean entry and dropped entry heartbeat both avoid false resyncs.
    for &transport in &[TransportMode::WifiDtxClean, TransportMode::WifiDtxDropEntry] {
        let dtx = run_sim(&SimConfig {
            name: format!("dtx_{}", transport.name()),
            signal: SignalKind::MelodyThenSilence,
            transport,
            codec: CodecChoice::Lossless16,
            duration_sec: 13.0,
            smart_dtx: true,
            ..Default::default()
        });
        assert_eq!(dtx.report.counters.xruns, 0, "{}: xruns", transport.name());
        assert_eq!(
            dtx.report.counters.resync_stops,
            0,
            "{}: resync_stops",
            transport.name()
        );
        assert!(
            dtx.report.counters.dtx_heartbeats_tx > 0,
            "{}: expected DTX heartbeats",
            transport.name()
        );
        assert!(
            dtx.events.iter().any(|e| matches!(e.kind, SimEventKind::DtxEnter)),
            "{}: expected DtxEnter event",
            transport.name()
        );
    }
}

#[test]
fn smart_auto_probe_gate_locks_out_after_two_fast_collapses() {
    let t0 = Instant::now();
    let mut gov = LossGovernor::new(t0);
    let mut gate = SmartAutoProbeGate::new();

    // First fast collapse (<2s in Lossless then >45 permille loss -> Opus).
    let mut t = t0;
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t));
    t += Duration::from_millis(800);
    assert!(!gate.observe_tx_mode(
        CodecMode::CompressedLowDelay,
        SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 30,
        t,
    ));
    assert_eq!(gate.fast_collapses(), 1);
    assert!(gate.should_suppress_pair_fec());
    assert!(gate.lockout_until().is_none());

    // Dwell 15s clean -> permits probe back to Lossless, then a second <2s collapse triggers 300s lockout.
    t += Duration::from_secs(16);
    update_smart_auto_governor(0, QualityProfile::SmartAuto, false, &mut gov, &mut gate, t);
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t));
    t += Duration::from_millis(750);
    let tripped = gate.observe_tx_mode(
        CodecMode::CompressedLowDelay,
        SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE + 40,
        t,
    );
    assert!(tripped, "second <2s collapse must trigger 300s Lossless lockout");
    assert_eq!(gate.fast_collapses(), 2);
    assert!(gate.lockout_until().is_some());
}

#[test]
#[ignore = "45s long Smart Auto congestion + marginal airtime dwell stress tests"]
fn smart_auto_congested35_10_and_marginal_pingpong_long() {
    let cong = run_sim(&SimConfig {
        name: "smart_auto_cong35_10".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiClean35ToCongested10,
        codec: CodecChoice::SmartAuto,
        duration_sec: 45.0,
        ..Default::default()
    });
    assert_eq!(cong.report.counters.xruns, 0);
    assert_eq!(cong.report.counters.resync_stops, 0);

    let pingpong = run_sim(&SimConfig {
        name: "smart_auto_marginal_pingpong".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiMarginalPingPong300,
        codec: CodecChoice::SmartAuto,
        duration_sec: 45.0,
        ..Default::default()
    });
    assert_eq!(pingpong.report.counters.xruns, 0);
    assert_eq!(pingpong.report.counters.resync_stops, 0);
    assert_eq!(pingpong.report.counters.fast_collapses, 0);
}
