//! Wave 1A (`W1A-EDGE-SIMS`) deep audio stream telemetry & real-world edge-case
//! simulation suite for AudioShare Ultra v1.1:
//! - `edge_bt_a2dp_2g4_coex_torture`: 2.4 GHz BT/Wi-Fi TDM stalls + 44.1->48 kHz ASRC + reordering
//! - `edge_mesh_ap_roaming_blackout`: 420 ms mesh AP roam silence + 20-pkt stale burst recovery
//! - `edge_asymmetric_uplink_congestion`: healthy downlink + 40-100 ms delayed ASULCTR3 uplink
//! - `edge_clock_drift_and_u32_wraparound`: sustained ±150 ppm drift + u32::MAX timestamp rollover
//! - `edge_percussive_rapid_mode_switching`: sharp transients + rapid Lossless <-> Opus switching
//! - `edge_severe_bursty_wifi_15_25_pct`: Gilbert-Elliott 15% & 25% raw PLC vs TAG_OPUS_RED vs LPC-RED

use audioshare_protocol::lpc_lossless::{
    decode_lossless_subframe, decode_lpc_red_to_f32, encode_lossless_subframe,
    encode_lpc_red_subframe, MAX_LOSSLESS_SUBFRAME_BYTES, TAG_LPC_RED,
};
use audioshare_protocol::opus_codec::{
    pack_opus_red_blob, unpack_opus_red_blob, OpusFrameSize, OpusStreamDecoder, OpusStreamEncoder,
    MAX_OPUS_NATIVE_FRAME_BYTES, MAX_OPUS_RED_BYTES,
};
use audioshare_protocol::{CHANNELS, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};
use audioshare_sim_tests::engine_sim::{
    run_sim, CodecChoice, SimConfig, SimEventKind, SimReport, TransportMode,
};
use audioshare_sim_tests::signals::SignalKind;

/// Print a rich, human-readable diagnostic telemetry block for `--nocapture` inspection.
fn print_telemetry(label: &str, r: &SimReport, switches: usize, resyncs: usize) {
    let tx = r.counters.packets_tx.max(1) as f64;
    let loss_pct = (r.counters.packets_lost as f64) * 100.0 / tx;
    println!(
        "\n[EDGE-SIM] {label}\n  \
         Audio:     SNR={:.2}dB | tracked_SNR={:.2}dB | seg_min={:.2}dB | clicks(maj/mic/sw)={}/{}/{} | worst_click={:.1}dBFS | stereo_imb={:.3}dB\n  \
         Latency:   p50={:.1}ms | p95={:.1}ms | p99={:.1}ms | max={:.1}ms | tail_p50={:.1}ms | jitter_span={:.1}ms | headroom_min={:.1}ms\n  \
         Link/RED:  tx={} lost={} ({:.2}%) | reord={} | red_healed={} | plc={} (max_consec={}) | late_drop={} (max={:.1}ms)\n  \
         State:     xruns(full/part)={}/{} | switches={} | resyncs={} | live_jumps={} | trims={} | locked_ppm={}\n  \
         Bottleneck: {}",
        r.snr_db,
        r.tracked_snr_db,
        r.seg_min_snr_db,
        r.click_count_major,
        r.click_count_micro,
        r.switch_clicks,
        r.worst_click_dbfs,
        r.stereo_imbalance_db,
        r.latency.p50_ms,
        r.lat_p95_ms,
        r.lat_p99_ms,
        r.lat_max_ms,
        r.lat_tail_p50_ms,
        r.lat_jitter_span_ms,
        r.cushion_headroom_min_ms,
        r.counters.packets_tx,
        r.counters.packets_lost,
        loss_pct,
        r.counters.packets_reordered,
        r.red_healed_count,
        r.counters.plc_frames,
        r.counters.max_consecutive_plc,
        r.late_drop_count,
        r.late_arrival_max_ms,
        r.counters.xruns,
        r.counters.partial_xruns,
        switches,
        resyncs,
        r.counters.live_jumps,
        r.counters.backlog_trims,
        r.counters.final_locked_ppm,
        r.bottleneck_summary(),
    );
}

/// Deterministic xorshift64* PRNG for repeatable Gilbert-Elliott bursty loss masks.
struct SimRng(u64);

impl SimRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

/// Generate a deterministic Gilbert-Elliott bursty loss mask (`true` = lost).
fn gilbert_elliott_loss_mask(
    len: usize,
    desired_loss: f64,
    p_bg: f64,
    warmup: usize,
    seed: u64,
) -> Vec<bool> {
    let mut rng = SimRng::new(seed);
    let p_gb = desired_loss * p_bg / (1.0 - desired_loss);
    let mut in_bad = false;
    let mut mask = vec![false; len];
    for slot in mask.iter_mut().skip(warmup) {
        if in_bad {
            *slot = true;
            in_bad = rng.next_f64() >= p_bg;
        } else {
            in_bad = rng.next_f64() < p_gb;
            *slot = in_bad;
        }
    }
    mask
}

/// Compute SNR in dB between aligned reference and reconstructed audio slices.
fn compute_snr_db(reference: &[f32], test: &[f32]) -> f64 {
    assert_eq!(reference.len(), test.len());
    let mut sig_pow = 0.0f64;
    let mut err_pow = 0.0f64;
    for (&r, &t) in reference.iter().zip(test.iter()) {
        let rf = r as f64;
        let diff = rf - (t as f64);
        sig_pow += rf * rf;
        err_pow += diff * diff;
    }
    if err_pow <= 1e-20 {
        return 120.0;
    }
    10.0 * (sig_pow / err_pow).log10()
}

/// Synthesize rich multi-tone + percussive transient stereo `i16` audio at 48 kHz.
fn synth_music_transient_i16(frame_offset: usize, frames_per_ch: usize) -> Vec<i16> {
    let mut out = vec![0i16; frames_per_ch * CHANNELS];
    for i in 0..frames_per_ch {
        let idx = frame_offset + i;
        let t = (idx as f64) / (SAMPLE_RATE as f64);
        let base_l = 0.28 * (std::f64::consts::TAU * 220.0 * t).sin()
            + 0.18 * (std::f64::consts::TAU * 554.37 * t).sin()
            + 0.12 * (std::f64::consts::TAU * 1318.5 * t).sin();
        let base_r = 0.26 * (std::f64::consts::TAU * 261.63 * t).sin()
            + 0.19 * (std::f64::consts::TAU * 659.25 * t).sin()
            + 0.11 * (std::f64::consts::TAU * 1760.0 * t).sin();
        let phase_in_beat = idx % 4_800;
        let transient = if phase_in_beat < 120 {
            let env = (-(phase_in_beat as f64) / 28.0).exp();
            0.35 * env * (std::f64::consts::TAU * 3_100.0 * t).sin()
        } else {
            0.0
        };
        let l = (base_l + transient).clamp(-0.98, 0.98);
        let r = (base_r - 0.8 * transient).clamp(-0.98, 0.98);
        out[i * 2] = (l * 32_767.0).round() as i16;
        out[i * 2 + 1] = (r * 32_767.0).round() as i16;
    }
    out
}

// =============================================================================
// 1. 2.4 GHz BT A2DP + Wi-Fi Shared-Antenna Coexistence Torture
// =============================================================================

#[test]
fn edge_bt_a2dp_2g4_coex_torture() {
    let out = run_sim(&SimConfig {
        name: "edge_bt_a2dp_2g4_coex_torture".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiBtA2dpCoexTorture,
        codec: CodecChoice::SmartAuto,
        cap_rate_hz: 44_100,
        out_rate_hz: 48_000,
        drift_ppm: 60,
        bt_coex: true,
        duration_sec: 16.0,
        uplink_feedback_delay_ms: Some((8.0, 22.0)),
        ..Default::default()
    });
    let r = &out.report;
    let switches = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
        .count();
    let resyncs = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
        .count();
    print_telemetry("edge_bt_a2dp_2g4_coex_torture (44.1->48kHz, +60ppm, BT coex)", r, switches, resyncs);

    assert!(r.lat_p95_ms.is_finite() && r.lat_p99_ms.is_finite() && r.lat_max_ms.is_finite());
    assert!(
        r.lat_p95_ms <= r.lat_p99_ms + 1e-6 && r.lat_p99_ms <= r.lat_max_ms + 1e-6,
        "latency percentiles must be monotonic: p95={} p99={} max={}",
        r.lat_p95_ms,
        r.lat_p99_ms,
        r.lat_max_ms
    );
    assert!(
        r.counters.resync_stops == 0,
        "periodic 35-85 ms BT coex stalls must not trigger stream resync stops (got {})",
        r.counters.resync_stops
    );
    assert!(
        r.tracked_snr_db >= 8.0,
        "BT 2.4 GHz coex torture tracked_snr_db collapsed: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.stereo_imbalance_db < 1.5,
        "44.1->48 kHz ASRC + BT coex must preserve stereo balance (got {:.3} dB)",
        r.stereo_imbalance_db
    );
    assert!(!r.bottleneck_summary().is_empty());
}

// =============================================================================
// 2. Mesh AP Roaming Blackout (420 ms silence + 20-packet stale burst)
// =============================================================================

#[test]
fn edge_mesh_ap_roaming_blackout() {
    let out = run_sim(&SimConfig {
        name: "edge_mesh_ap_roaming_blackout".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiMeshRoamingBlackout,
        codec: CodecChoice::SmartAuto,
        duration_sec: 12.0,
        capture_wavs: true,
        uplink_feedback_delay_ms: Some((5.0, 18.0)),
        ..Default::default()
    });
    let r = &out.report;
    let switches = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
        .count();
    let resyncs = out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
        .count();
    print_telemetry("edge_mesh_ap_roaming_blackout (420ms silence + 20-pkt stale burst)", r, switches, resyncs);

    // Verify zero NaN/Inf across entire rendered stereo output.
    let wavs = out.wavs.as_ref().expect("capture_wavs enabled");
    assert!(
        !wavs.out_stereo.is_empty() && wavs.out_stereo.iter().all(|s| s.is_finite()),
        "mesh roaming blackout output must contain finite samples with zero NaN/Inf"
    );
    // Verify clean fade-out (0 major clicks) and bounded latency recovery (strictly below blackout peak).
    assert_eq!(
        r.click_count_major, 0,
        "mesh roaming blackout fade-out and recovery must produce 0 major clicks"
    );
    assert!(
        r.lat_tail_p50_ms < r.lat_max_ms && r.lat_tail_p50_ms < 350.0,
        "tail latency must recover below blackout peak without runaway drift (tail_p50={:.1} ms, max={:.1} ms)",
        r.lat_tail_p50_ms,
        r.lat_max_ms
    );
    assert!(
        r.counters.packets_tx > 1_000 && r.counters.primary_frames > 1_000,
        "simulation must complete full duration without hanging"
    );
    assert!(
        r.tracked_snr_db >= 10.0,
        "post-roam recovery tracked_snr_db too low: {:.2} dB",
        r.tracked_snr_db
    );
    assert!(
        r.stereo_imbalance_db < 1.5,
        "roam blackout recovery must preserve stereo balance (got {:.3} dB)",
        r.stereo_imbalance_db
    );
}

// =============================================================================
// 3. Asymmetric Uplink Congestion (Healthy DL + 40-100 ms Delayed ASULCTR3)
// =============================================================================

#[test]
fn edge_asymmetric_uplink_congestion() {
    let clean_dl = run_sim(&SimConfig {
        name: "edge_asym_ul_clean_dl".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiClean,
        codec: CodecChoice::SmartAuto,
        duration_sec: 16.0,
        uplink_feedback_delay_ms: Some((40.0, 100.0)),
        ..Default::default()
    });
    let mod_dl = run_sim(&SimConfig {
        name: "edge_asym_ul_mod_dl".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiModerate,
        codec: CodecChoice::SmartAuto,
        duration_sec: 16.0,
        uplink_feedback_delay_ms: Some((40.0, 100.0)),
        ..Default::default()
    });

    for (label, out, min_snr) in [
        ("edge_asymmetric_uplink_congestion (WifiClean DL, 40-100ms UL)", &clean_dl, 50.0),
        ("edge_asymmetric_uplink_congestion (WifiModerate DL, 40-100ms UL)", &mod_dl, 12.0),
    ] {
        let switches = out
            .events
            .iter()
            .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
            .count();
        let resyncs = out
            .events
            .iter()
            .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
            .count();
        print_telemetry(label, &out.report, switches, resyncs);

        assert_eq!(
            out.report.switch_clicks, 0,
            "{label}: heavy uplink delay must produce 0 spurious switch clicks"
        );
        assert_eq!(
            out.report.click_count_major, 0,
            "{label}: heavy uplink delay on healthy DL must produce 0 major clicks"
        );
        assert!(
            switches <= 2,
            "{label}: heavy uplink delay must not cause bitrate oscillation (switches={switches})"
        );
        assert!(
            out.report.tracked_snr_db >= min_snr,
            "{label}: tracked_snr_db regressed: {:.2} dB (min {min_snr:.1} dB)",
            out.report.tracked_snr_db
        );
    }
}

// =============================================================================
// 4. Sustained ±150 ppm Clock Drift + u32::MAX Timestamp Wraparound
// =============================================================================

#[test]
fn edge_clock_drift_and_u32_wraparound() {
    // 4a. Direct wrap-safe u32 timestamp delta verification across u32::MAX -> 0 and ±2^31 us.
    let before_wrap: u32 = u32::MAX - 2_500;
    let after_wrap: u32 = 2_499; // +5000 us across rollover
    let delta_fwd = after_wrap.wrapping_sub(before_wrap) as i32;
    assert_eq!(delta_fwd, 5_000, "u32 rollover forward delta must be exact +5000 us");

    let delta_rev = before_wrap.wrapping_sub(after_wrap) as i32;
    assert_eq!(delta_rev, -5_000, "u32 rollover reverse delta must be exact -5000 us");

    let half_pos = (0u32.wrapping_add(i32::MAX as u32)).wrapping_sub(0u32) as i32;
    assert_eq!(half_pos, i32::MAX, "wrap-safe delta must represent +2^31 - 1 us");
    let half_neg = 0u32.wrapping_sub(i32::MAX as u32) as i32;
    assert_eq!(half_neg, -i32::MAX, "wrap-safe delta must represent -(2^31 - 1) us");

    // 4b. Closed-loop +150 ppm & -150 ppm sustained drift with u32::MAX rollover at t=2.0 s (TX)
    //     and t=3.5 s (RX).
    let wrap_offset = u32::MAX - 2_000_000;
    for drift_ppm in [150i32, -150i32] {
        let out = run_sim(&SimConfig {
            name: format!("edge_drift_{drift_ppm}ppm_u32_wrap"),
            signal: SignalKind::Sine1k,
            transport: TransportMode::WifiClean,
            codec: CodecChoice::Lossless16,
            drift_ppm,
            duration_sec: 14.0,
            tx_timestamp_offset_us: wrap_offset,
            ..Default::default()
        });
        let r = &out.report;
        let switches = out
            .events
            .iter()
            .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
            .count();
        let resyncs = out
            .events
            .iter()
            .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
            .count();
        print_telemetry(
            &format!("edge_clock_drift_and_u32_wraparound ({drift_ppm:+} ppm, u32::MAX rollover)"),
            r,
            switches,
            resyncs,
        );

        assert_eq!(
            r.counters.xruns, 0,
            "drift {drift_ppm:+} ppm + u32 wrap must have 0 full xruns"
        );
        assert_eq!(
            r.counters.partial_xruns, 0,
            "drift {drift_ppm:+} ppm + u32 wrap must have 0 partial xruns"
        );
        assert_eq!(
            r.click_count_major, 0,
            "drift {drift_ppm:+} ppm + u32 wrap must have 0 major clicks"
        );
        assert!(
            r.lat_max_ms < 45.0,
            "u32::MAX timestamp wrap must NOT cause OWD/buffer explosion (lat_max={:.1} ms)",
            r.lat_max_ms
        );
        assert!(
            r.counters.target_buf_max_ms < 30.0,
            "u32::MAX wrap must NOT blow up target buffer (target_buf_max={:.1} ms)",
            r.counters.target_buf_max_ms
        );
        // Verify ASRC tracks the sign & magnitude of ±150 ppm drift cleanly.
        let ppm_err = (r.counters.final_locked_ppm - drift_ppm).abs();
        assert!(
            ppm_err <= 80,
            "ASRC failed to track {drift_ppm:+} ppm drift (locked_ppm={}, err={ppm_err})",
            r.counters.final_locked_ppm
        );
        assert!(
            r.tracked_snr_db >= 22.0,
            "drift {drift_ppm:+} ppm + u32 wrap tracked_snr_db regressed: {:.2} dB",
            r.tracked_snr_db
        );
    }
}

// =============================================================================
// 5. Percussive / Transient Signal with Rapid Lossless <-> Opus Mode Switching
// =============================================================================

#[test]
fn edge_percussive_rapid_mode_switching() {
    // 5a. Sharp percussive attacks on musical bed (click_count_major & switch_clicks active).
    let attack_out = run_sim(&SimConfig {
        name: "edge_percussive_rapid_switch_attack".into(),
        signal: SignalKind::TrackFadeAndAttack,
        transport: TransportMode::WifiClean,
        codec: CodecChoice::SmartAuto,
        duration_sec: 10.0,
        forced_codec_toggle_ms: Some(500.0), // 20 rapid Lossless16 <-> Opus192 switches
        ..Default::default()
    });
    let attack_switches = attack_out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
        .count();
    let attack_resyncs = attack_out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
        .count();
    print_telemetry(
        "edge_percussive_rapid_mode_switching (TrackFadeAndAttack, 500ms Lossless<->Opus)",
        &attack_out.report,
        attack_switches,
        attack_resyncs,
    );

    assert!(
        attack_switches >= 10,
        "rapid mode switching test must execute >= 10 Lossless<->Opus transitions (got {attack_switches})"
    );
    assert!(
        attack_out.report.switch_clicks <= 2,
        "rapid Lossless<->Opus switching produced excessive switch clicks: {} (worst_click={:.1} dBFS)",
        attack_out.report.switch_clicks,
        attack_out.report.worst_click_dbfs
    );
    assert!(
        attack_out.report.click_count_major <= 2,
        "rapid Lossless<->Opus switching produced excessive major clicks: {} (worst_click={:.1} dBFS)",
        attack_out.report.click_count_major,
        attack_out.report.worst_click_dbfs
    );
    assert_eq!(attack_out.report.counters.xruns, 0);
    assert!(
        attack_out.report.worst_click_dbfs <= -40.0,
        "rapid Lossless<->Opus switching worst_click_dbfs too loud: {:.1} dBFS",
        attack_out.report.worst_click_dbfs
    );
    assert!(
        attack_out.report.lat_jitter_span_ms <= 5.0,
        "rapid Lossless<->Opus lookahead latency step must stay bounded (got {:.1} ms)",
        attack_out.report.lat_jitter_span_ms
    );
    assert!(
        attack_out.report.stereo_imbalance_db < 0.5,
        "rapid Lossless<->Opus switching must preserve stereo balance (got {:.3} dB)",
        attack_out.report.stereo_imbalance_db
    );

    // 5b. Pure sharp Transient impulses under 400 ms rapid Lossless <-> Opus switching.
    let trans_out = run_sim(&SimConfig {
        name: "edge_percussive_rapid_switch_transient".into(),
        signal: SignalKind::Transient,
        transport: TransportMode::WifiClean,
        codec: CodecChoice::SmartAuto,
        duration_sec: 8.0,
        forced_codec_toggle_ms: Some(400.0),
        capture_wavs: true,
        ..Default::default()
    });
    let trans_switches = trans_out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
        .count();
    let trans_resyncs = trans_out
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
        .count();
    print_telemetry(
        "edge_percussive_rapid_mode_switching (Transient, 400ms Lossless<->Opus)",
        &trans_out.report,
        trans_switches,
        trans_resyncs,
    );

    assert!(trans_switches >= 10);
    let wavs = trans_out.wavs.as_ref().expect("capture_wavs enabled");
    assert!(wavs.out_stereo.iter().all(|s| s.is_finite()));
    assert!(
        trans_out.report.worst_click_dbfs.is_finite(),
        "worst_click_dbfs must be finite"
    );
    assert_eq!(trans_out.report.counters.xruns, 0);
}

// =============================================================================
// 6. Severe Bursty Wi-Fi (15% & 25% Gilbert-Elliott): Raw PLC vs Opus RED vs LPC-RED
// =============================================================================

#[test]
fn edge_severe_bursty_wifi_15_25_pct() {
    println!("\n[EDGE-SIM] edge_severe_bursty_wifi_15_25_pct (Gilbert-Elliott Degradation Curve)");
    println!(
        "  {:<10} | {:<18} | {:>8} | {:>10} | {:>12} | {:>10}",
        "Loss Tier", "Scheme", "SNR (dB)", "Lost Pkts", "RED Heal %", "Resid PLC %"
    );

    // Part A: Direct codec-level Gilbert-Elliott 15% and 25% bursty packet loss comparison.
    let frame_size = OpusFrameSize::Ms5;
    let frames_per_ch = frame_size.frames_per_channel();
    let stereo_samples = frame_size.stereo_samples();
    let num_opus_frames = 300usize; // 1.5 s at 5 ms/frame
    let kbps = 192u16;
    let mut enc = OpusStreamEncoder::new(kbps).expect("create Opus encoder");
    let lookahead_samples = enc.lookahead_samples() * CHANNELS;
    let mut opus_ref_f32: Vec<f32> = Vec::with_capacity(num_opus_frames * stereo_samples);
    let mut encoded_opus: Vec<Vec<u8>> = Vec::with_capacity(num_opus_frames);
    let mut opus_red_blobs: Vec<Vec<u8>> = Vec::with_capacity(num_opus_frames);
    let mut opus_pkt_buf = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
    let mut opus_red_buf = [0u8; MAX_OPUS_RED_BYTES];

    for i in 0..num_opus_frames {
        let pcm_i16 = synth_music_transient_i16(i * frames_per_ch, frames_per_ch);
        for &s in &pcm_i16 {
            opus_ref_f32.push(s as f32 / 32_768.0);
        }
        let n = enc
            .encode_frame(&pcm_i16, frame_size, kbps, &mut opus_pkt_buf)
            .expect("encode 5ms Opus frame");
        encoded_opus.push(opus_pkt_buf[..n].to_vec());
        let rlen = pack_opus_red_blob(i as u16, &[&opus_pkt_buf[..n]], &mut opus_red_buf)
            .expect("pack u16 TAG_OPUS_RED blob");
        opus_red_blobs.push(opus_red_buf[..rlen].to_vec());
    }

    // Prepare Hybrid Adaptive LPC + 9-bit LPC-RED stream (600 x 2.5 ms = 1.5 s).
    let num_lpc_sf = 600usize;
    let mut lpc_src: Vec<[i16; SUBFRAME_STEREO_SAMPLES]> = Vec::with_capacity(num_lpc_sf);
    let mut lpc_prim: Vec<Vec<u8>> = Vec::with_capacity(num_lpc_sf);
    let mut lpc_red: Vec<Vec<u8>> = Vec::with_capacity(num_lpc_sf);
    let mut lpc_enc_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut lpc_red_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];

    for sf in 0..num_lpc_sf {
        let pcm_vec = synth_music_transient_i16(sf * SUBFRAME_FRAMES, SUBFRAME_FRAMES);
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        pcm.copy_from_slice(&pcm_vec);
        let plen = encode_lossless_subframe(&pcm, &mut lpc_enc_buf);
        let rlen = encode_lpc_red_subframe(&pcm, Some(&lpc_enc_buf[..plen]), 480, &mut lpc_red_buf)
            .expect("encode hybrid LPC-RED");
        assert_eq!(lpc_red_buf[0], TAG_LPC_RED);
        lpc_src.push(pcm);
        lpc_prim.push(lpc_enc_buf[..plen].to_vec());
        lpc_red.push(lpc_red_buf[..rlen].to_vec());
    }

    for &(tier_name, loss_rate, p_bg, seed) in &[
        ("GE-15%", 0.15f64, 0.55f64, 0xE150_1515u64),
        ("GE-25%", 0.25f64, 0.50f64, 0xE250_2525u64),
    ] {
        // --- Opus Raw PLC vs u16 TAG_OPUS_RED (N-1 + N-2) ---
        let opus_mask = gilbert_elliott_loss_mask(num_opus_frames, loss_rate, p_bg, 12, seed);
        let opus_lost = opus_mask.iter().filter(|&&l| l).count();
        let mut recovered_opus: Vec<Option<Vec<u8>>> = vec![None; num_opus_frames];
        for i in 0..num_opus_frames {
            if !opus_mask[i] {
                recovered_opus[i] = Some(encoded_opus[i].clone());
                for lag in [1usize, 2usize] {
                    if i >= lag {
                        let target_idx = i - lag;
                        assert!(unpack_opus_red_blob(&opus_red_blobs[target_idx], |seq, payload| {
                            let idx = seq as usize;
                            if recovered_opus[idx].is_none() {
                                recovered_opus[idx] = Some(payload.to_vec());
                            }
                        }));
                    }
                }
            }
        }
        let opus_red_healed = (0..num_opus_frames)
            .filter(|&i| opus_mask[i] && recovered_opus[i].is_some())
            .count();
        let opus_resid_plc = opus_lost.saturating_sub(opus_red_healed);

        let mut dec_plc = OpusStreamDecoder::new().expect("Opus PLC decoder");
        let mut dec_red = OpusStreamDecoder::new().expect("Opus RED decoder");
        let mut out_plc = Vec::with_capacity(num_opus_frames * stereo_samples);
        let mut out_red = Vec::with_capacity(num_opus_frames * stereo_samples);
        let mut frame_out = vec![0.0f32; stereo_samples];

        for i in 0..num_opus_frames {
            if opus_mask[i] {
                assert!(dec_plc.decode_plc_frames(frame_size, &mut frame_out));
            } else {
                dec_plc
                    .decode_frame(&encoded_opus[i], &mut frame_out)
                    .expect("decode Opus primary");
            }
            out_plc.extend_from_slice(&frame_out);

            if let Some(ref payload) = recovered_opus[i] {
                dec_red
                    .decode_frame(payload, &mut frame_out)
                    .expect("decode Opus RED/primary");
            } else {
                assert!(dec_red.decode_plc_frames(frame_size, &mut frame_out));
            }
            out_red.extend_from_slice(&frame_out);
        }

        let skip = 12 * stereo_samples;
        let cmp_len = opus_ref_f32.len() - skip - lookahead_samples;
        let snr_plc = compute_snr_db(
            &opus_ref_f32[skip..skip + cmp_len],
            &out_plc[skip + lookahead_samples..skip + lookahead_samples + cmp_len],
        );
        let snr_opus_red = compute_snr_db(
            &opus_ref_f32[skip..skip + cmp_len],
            &out_red[skip + lookahead_samples..skip + lookahead_samples + cmp_len],
        );

        let opus_heal_pct = (opus_red_healed as f64) * 100.0 / (opus_lost.max(1) as f64);
        let opus_plc_pct = (opus_resid_plc as f64) * 100.0 / (num_opus_frames as f64);
        let raw_plc_pct = (opus_lost as f64) * 100.0 / (num_opus_frames as f64);

        println!(
            "  {:<10} | {:<18} | {:>8.2} | {:>10} | {:>11.1}% | {:>9.2}%",
            tier_name, "Opus Raw PLC", snr_plc, opus_lost, 0.0, raw_plc_pct
        );
        println!(
            "  {:<10} | {:<18} | {:>8.2} | {:>10} | {:>11.1}% | {:>9.2}%",
            tier_name, "u16 TAG_OPUS_RED", snr_opus_red, opus_lost, opus_heal_pct, opus_plc_pct
        );

        // --- Hybrid Adaptive LPC + 9-bit LPC-RED (N-1 + N-2) ---
        let lpc_mask = gilbert_elliott_loss_mask(num_lpc_sf, loss_rate, p_bg, 8, seed ^ 0xA5A5);
        let lpc_lost = lpc_mask.iter().filter(|&&l| l).count();
        let mut lpc_ref = Vec::with_capacity(num_lpc_sf * SUBFRAME_STEREO_SAMPLES);
        let mut lpc_out = Vec::with_capacity(num_lpc_sf * SUBFRAME_STEREO_SAMPLES);
        let mut lpc_healed = 0usize;
        let mut lpc_unrecovered = 0usize;
        let mut prev_sf_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        for sf in 0..num_lpc_sf {
            for &s in &lpc_src[sf] {
                lpc_ref.push(s as f32 / 32_768.0);
            }
            let mut dec_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            if !lpc_mask[sf] {
                let mut dec_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
                decode_lossless_subframe(&lpc_prim[sf], &mut dec_i16)
                    .expect("decode LPC primary");
                for (dst, &s) in dec_f32.iter_mut().zip(dec_i16.iter()) {
                    *dst = s as f32 / 32_768.0;
                }
            } else {
                let healed_by_n1 = sf + 1 < num_lpc_sf && !lpc_mask[sf + 1];
                let healed_by_n2 = sf + 2 < num_lpc_sf && !lpc_mask[sf + 2];
                if healed_by_n1 || healed_by_n2 {
                    assert!(decode_lpc_red_to_f32(&lpc_red[sf], &mut dec_f32));
                    lpc_healed += 1;
                } else {
                    // Unrecovered burst > 2 packets: simple damped hold PLC fallback
                    for (dst, &p) in dec_f32.iter_mut().zip(prev_sf_f32.iter()) {
                        *dst = p * 0.5;
                    }
                    lpc_unrecovered += 1;
                }
            }
            prev_sf_f32 = dec_f32;
            lpc_out.extend_from_slice(&dec_f32);
        }

        let snr_lpc_red = compute_snr_db(&lpc_ref, &lpc_out);
        let lpc_heal_pct = (lpc_healed as f64) * 100.0 / (lpc_lost.max(1) as f64);
        let lpc_plc_pct = (lpc_unrecovered as f64) * 100.0 / (num_lpc_sf as f64);

        println!(
            "  {:<10} | {:<18} | {:>8.2} | {:>10} | {:>11.1}% | {:>9.2}%",
            tier_name, "Hybrid LPC-RED", snr_lpc_red, lpc_lost, lpc_heal_pct, lpc_plc_pct
        );

        assert!(
            snr_opus_red > snr_plc + 2.0,
            "{tier_name}: u16 TAG_OPUS_RED ({snr_opus_red:.2} dB) must beat raw PLC ({snr_plc:.2} dB) by >2 dB"
        );
        assert!(
            opus_heal_pct >= 50.0,
            "{tier_name}: u16 TAG_OPUS_RED heal rate too low ({opus_heal_pct:.1}%)"
        );
        assert!(
            lpc_heal_pct >= 50.0,
            "{tier_name}: Hybrid LPC-RED heal rate too low ({lpc_heal_pct:.1}%)"
        );
        assert!(
            snr_lpc_red > snr_plc,
            "{tier_name}: Hybrid LPC-RED ({snr_lpc_red:.2} dB) must beat raw Opus PLC ({snr_plc:.2} dB)"
        );
    }

    // Part B: Closed-loop full-engine telemetry at 15% and 28% bursty Wi-Fi loss.
    for (label, transport) in [
        ("edge_severe_bursty_wifi_15pct (closed-loop Opus160)", TransportMode::WifiSevere15),
        ("edge_severe_bursty_wifi_28pct (closed-loop Opus160)", TransportMode::WifiExtreme28),
    ] {
        let out = run_sim(&SimConfig {
            name: label.into(),
            signal: SignalKind::MusicLike,
            transport,
            codec: CodecChoice::OpusRld(160),
            duration_sec: 12.0,
            ..Default::default()
        });
        let switches = out
            .events
            .iter()
            .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
            .count();
        let resyncs = out
            .events
            .iter()
            .filter(|e| matches!(e.kind, SimEventKind::StreamResync { .. }))
            .count();
        print_telemetry(label, &out.report, switches, resyncs);

        assert!(
            out.report.red_healed_count > 0,
            "{label}: closed-loop severe bursty Wi-Fi must exercise RED healing"
        );
        assert!(out.report.tracked_snr_db.is_finite());
    }
}
