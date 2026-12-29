//! Wave 3 regression tests (`T-06`) locking in the `v1.3.0-beta.1` bug fixes:
//! - `G-01`: Gaming Lock effective cushion clamp under Wi-Fi jitter/clump bursts
//!   and `in_flight_wait_for_cushion` non-panicking invariant for large bundles.
//! - `G-02`: USB transient stall floor step-down recovery from `6.0 sf` (15 ms)
//!   back to `4.0 sf` (10 ms) after clean recovery windows.
//! - `G-03`: Pure 0%-wire-loss AP clump stalls (`plc_gap == 0`, `plc_live > 0`)
//!   report `0`‰ `fec_rate_permille` / `true_loss_permille` and do not trip
//!   host `SmartAuto` into `OpusRld`.

use std::time::{Duration, Instant};

use audioshare_client_engine::sim_internals::{
    gaming_base_target_subframes, in_flight_wait_for_cushion, usb_clean_floor_subframes,
    LossWindow, RxCore, RxCoreConfig, USB_ADAPTIVE_MIN_SUBFRAMES, USB_CLEAN_FLOOR_SUBFRAMES,
    USB_CLEAN_STEPDOWN_WINDOWS,
};
use audioshare_host_engine::sim_internals::{
    update_smart_auto_governor, CodecMode, LossGovernor, QualityProfile, SmartAutoProbeGate,
    SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE,
};
use audioshare_protocol::wire::StreamPreset;
use audioshare_sim_tests::engine_sim::{run_sim, CodecChoice, SimConfig, TransportMode};
use audioshare_sim_tests::signals::SignalKind;

/// `G-01`: Under Gaming Lock on Wi-Fi with elevated jitter/clump pressure and
/// an active medium-blackout relock window, effective cushion must remain
/// bounded by `gaming_base_target_subframes` (no 190 ms hold window or runaway
/// trim/expand oscillation), and `in_flight_wait_for_cushion` must never panic
/// even when `pkt_subframes >= 39`.
#[test]
fn gaming_lock_wifi_jitter_clump_stays_bounded_without_oscillation() {
    let now = Instant::now();
    let mut cfg = RxCoreConfig::production(10.0, false);
    cfg.usb_link = false;
    cfg.initial_jitter_estimate_us = 12_000.0;
    let mut rx = RxCore::new(cfg, 48_000, now);

    // Simulate inflated adaptive cushion and medium-blackout relock state.
    rx.adaptive_wifi_subframes = 40.0;
    rx.medium_blackout_relock_until = Some(now + Duration::from_secs(5));

    let ceiling = gaming_base_target_subframes(rx.last_pkt_subframe_count, rx.jitter_estimate_us);
    let eff = rx.effective_cushion_subframes(true, now);
    assert!(
        eff <= ceiling,
        "Gaming Lock effective cushion ({eff:.2} sf) exceeded ceiling ({ceiling:.2} sf)"
    );
    assert!(
        eff < 20.0,
        "Gaming Lock must not hold a multi-tens-of-subframes cushion on Wi-Fi (got {eff:.2} sf)"
    );

    // Clamp panic regression: `pkt_subframes >= 39` previously yielded min > max.
    for pkt_sf in [39u8, 40, 64, 255] {
        assert_eq!(in_flight_wait_for_cushion(pkt_sf, 10.0), 76);
        assert_eq!(in_flight_wait_for_cushion(pkt_sf, 80.0), 76);
    }

    // End-to-end Wi-Fi AP clump simulation confirms bounded latency & no xruns.
    let out = run_sim(&SimConfig {
        name: "t06_gaming_wifi_clump".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiApClumpResync184,
        codec: CodecChoice::OpusRld(128),
        stream_preset: StreamPreset::Gaming,
        duration_sec: 8.0,
        ..Default::default()
    });
    assert_eq!(out.report.counters.xruns, 0, "unexpected xruns");
    assert!(
        out.report.counters.resync_stops <= 1,
        "expected at most 1 resync stop under 184-sf AP clump, got {}",
        out.report.counters.resync_stops
    );
    assert!(
        out.report.latency.p50_ms < 190.0,
        "expected bounded p50 latency (< 190 ms), got {:.2} ms",
        out.report.latency.p50_ms
    );
}

/// `G-03`: A 0%-wire-loss AP clump stall (`plc_gap == 0`, `plc_live > 0`) must
/// report `0`‰ `fec_rate_permille` and `0`‰ `true_loss_permille` and must NOT
/// trip host `SmartAuto` into `OpusRld` / compressed mode. Conversely, when real
/// FEC/wire loss occurs in the same window, live-edge stalls count so genuine
/// loss still escalates promptly.
#[test]
fn pure_live_edge_ap_clump_reports_zero_loss_and_does_not_trip_smart_auto() {
    let mut win = LossWindow::default();
    for _ in 0..200 {
        win.record_primary();
    }
    // Pure live-edge clump stalls with zero wire loss / FEC recovery.
    for _ in 0..16 {
        win.record_plc_event(true);
    }
    let fec_pm = win.close();
    let true_loss_pm = win.last_true_loss_permille();
    assert_eq!(
        fec_pm, 0,
        "pure live-edge clump stall must report 0 permille fec_rate (got {fec_pm})"
    );
    assert_eq!(
        true_loss_pm, 0,
        "pure live-edge clump stall must report 0 permille true_loss (got {true_loss_pm})"
    );

    // Feed those feedback windows into host SmartAuto governor and probe gate.
    let t0 = Instant::now();
    let mut gov = LossGovernor::new(t0);
    let mut gate = SmartAutoProbeGate::default();
    for i in 0..6 {
        let t = t0 + Duration::from_secs(i * 3);
        update_smart_auto_governor(
            fec_pm,
            QualityProfile::SmartAuto,
            false,
            &mut gov,
            &mut gate,
            t,
        );
        assert!(
            gov.value() < SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE,
            "SmartAuto governor must stay below compress threshold on 0-permille clump stall (tick {i}, gov={})",
            gov.value()
        );
        assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, fec_pm, t));
    }
    assert_eq!(gate.fast_collapses(), 0);
    assert!(gate.lockout_until().is_none());

    // Contrast: real wire loss (FEC > 0) combined with live-edge PLC must still count.
    let mut lossy = LossWindow::default();
    for _ in 0..100 {
        lossy.record_primary();
    }
    for _ in 0..4 {
        lossy.record_fec();
    }
    for _ in 0..6 {
        lossy.record_plc_event(true);
    }
    let lossy_fec_pm = lossy.close();
    assert!(
        lossy_fec_pm >= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE,
        "expected combined wire loss + live-edge PLC to stay >= threshold, got {lossy_fec_pm}pm"
    );
    assert_eq!(
        lossy.last_true_loss_permille(),
        0,
        "pure FEC-healed frames + live-edge stalls with 0 unrecovered gap PLC must report 0 true_loss_permille"
    );

    // Real unrecovered gap PLC + live-edge stalls: fec_rate escalates SmartAuto while
    // true_loss_permille truthfully reports only the unrecovered gap PLC fraction.
    let mut gap_loss = LossWindow::default();
    for _ in 0..100 {
        gap_loss.record_primary();
    }
    gap_loss.record_plc_event(false);
    for _ in 0..6 {
        gap_loss.record_plc_event(true);
    }
    let gap_fec_pm = gap_loss.close();
    assert!(
        gap_fec_pm >= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE,
        "expected gap PLC + live-edge stalls to stay >= threshold, got {gap_fec_pm}pm"
    );
    assert_eq!(
        gap_loss.last_true_loss_permille(),
        9,
        "expected truthful 1/101 = 9pm true_loss_permille (uninflated by live-edge stalls)"
    );
}

/// `G-02`: After a transient USB stall clears `usb_clean_boot` and raises the
/// floor to `6.0 sf` (15 ms), accruing `USB_CLEAN_STEPDOWN_WINDOWS` clean
/// recovery windows must allow the USB floor/target to step back down to
/// `4.0 sf` (10 ms).
#[test]
fn usb_transient_stall_floor_steps_back_down_after_clean_recovery() {
    // Pure floor contract verification.
    assert_eq!(
        usb_clean_floor_subframes(1.0, 0, false),
        USB_ADAPTIVE_MIN_SUBFRAMES,
        "after a stall (0 clean windows, no gaming lock), USB floor must hold at 6.0 sf"
    );
    assert_eq!(
        usb_clean_floor_subframes(1.0, USB_CLEAN_STEPDOWN_WINDOWS - 1, false),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(1.0, USB_CLEAN_STEPDOWN_WINDOWS, false),
        USB_CLEAN_FLOOR_SUBFRAMES,
        "after USB_CLEAN_STEPDOWN_WINDOWS clean windows, USB floor must step down to 4.0 sf"
    );
    assert_eq!(
        usb_clean_floor_subframes(1.0, 0, true),
        USB_CLEAN_FLOOR_SUBFRAMES,
        "Gaming Lock keeps clean USB floor at 4.0 sf"
    );

    // Stateful RxCore verification: stall clears usb_clean_boot and holds at >= 6.0 sf;
    // accruing clean feedback windows steps adaptive_wifi_subframes back down toward 4.0 sf.
    let mut now = Instant::now();
    let mut cfg = RxCoreConfig::production(USB_CLEAN_FLOOR_SUBFRAMES, false);
    cfg.usb_link = true;
    cfg.initial_jitter_estimate_us = 0.0;
    let mut rx = RxCore::new(cfg, 48_000, now);
    rx.prebuffer_ready = true;
    rx.usb_clean_boot = false;
    rx.adaptive_wifi_subframes = USB_ADAPTIVE_MIN_SUBFRAMES;
    rx.initial_wifi_floor = USB_ADAPTIVE_MIN_SUBFRAMES;
    rx.last_hal_burst_sf = 1.0;
    rx.clean_recovery_windows = 0;

    let (stalled_base, _) = rx.compute_base_target(false, 1.0, 0.0, now);
    assert!(
        stalled_base >= USB_ADAPTIVE_MIN_SUBFRAMES,
        "during post-stall hold, USB base target must stay >= 6.0 sf (got {stalled_base:.2})"
    );

    // Advance through clean feedback windows past hold expiry.
    rx.cushion_hold_until = now;
    rx.consecutive_empty_ticks = 0;
    for _ in 0..(USB_CLEAN_STEPDOWN_WINDOWS + 20) {
        now += Duration::from_millis(250);
        let _ = rx.close_feedback_window(now, false);
    }
    assert!(
        rx.clean_recovery_windows >= USB_CLEAN_STEPDOWN_WINDOWS,
        "expected clean_recovery_windows >= {}, got {}",
        USB_CLEAN_STEPDOWN_WINDOWS,
        rx.clean_recovery_windows
    );
    let _ = rx.observe_packet_timing(0, 0, true, false, 1.0, now, true);
    assert_eq!(
        rx.initial_wifi_floor, USB_CLEAN_FLOOR_SUBFRAMES,
        "after clean recovery windows, USB initial_wifi_floor must step down to 4.0 sf (got {:.2})",
        rx.initial_wifi_floor
    );
    now += Duration::from_millis(250);
    let _ = rx.close_feedback_window(now, false);
    assert!(
        rx.adaptive_wifi_subframes < USB_ADAPTIVE_MIN_SUBFRAMES,
        "adaptive_wifi_subframes must decay below 6.0 sf after clean recovery windows (got {:.2})",
        rx.adaptive_wifi_subframes
    );
}
