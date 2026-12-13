use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use audioshare_sim_tests::engine_sim::SimEventKind;
use audioshare_sim_tests::metrics::{write_wav, WavFormat};
use audioshare_sim_tests::signals::SignalKind;
use audioshare_sim_tests::trace_replay::{
    format_trace_csv, parse_trace_file, parse_trace_str, replay_trace,
    synthetic_samsung_rc3_clump_trace, write_trace_file, ReplayConfig, TraceCodecMode,
    TracePacketRecord,
};

#[test]
fn synthetic_samsung_rc3_trace_roundtrip_and_replay() {
    let records = synthetic_samsung_rc3_clump_trace(11.5);
    let csv = format_trace_csv(&records);
    let reparsed = parse_trace_str(&csv).expect("parse synthetic CSV");
    assert_eq!(reparsed.len(), records.len());

    let out = replay_trace(
        &reparsed,
        &ReplayConfig {
            signal: SignalKind::SlowHighDuo,
            hal_period_ms: 26.67,
            ..Default::default()
        },
    );
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0, "unexpected full xruns");
    assert!(
        r.counters.resync_stops <= 1,
        "expected only the 1250ms blackout resync (AP clump must not false-resync), got {}",
        r.counters.resync_stops
    );
    assert!(
        r.counters.backlog_trims > 0,
        "expected post-stall AP clump BacklogTrim"
    );
    assert!(
        out.events
            .iter()
            .any(|e| matches!(e.kind, SimEventKind::ScanShieldArmed { .. })),
        "expected ScanShieldArmed event"
    );
    assert!(
        out.events
            .iter()
            .any(|e| matches!(e.kind, SimEventKind::BacklogTrim { .. })),
        "expected BacklogTrim event"
    );
}

#[test]
fn custom_loss_and_clump_trace_heals_via_fec_without_resync() {
    let mut records = Vec::new();
    let mut seq: u16 = 0;
    for pkt_idx in 0..1000usize {
        let send_ms = (pkt_idx as f64) * 5.0;
        // Occasional single-packet loss (healed by [P-1]/[P-2] ADPCM FEC) and one 110ms clump stall.
        let lost = matches!(pkt_idx, 350 | 450 | 550);
        let arrival_ms = if (700..722).contains(&pkt_idx) {
            722.0 * 5.0 + 1.5
        } else {
            send_ms + 2.0
        };
        records.push(TracePacketRecord {
            seq,
            send_ms,
            arrival_ms,
            lost,
            subframes: 2,
            codec_mode: TraceCodecMode::Lossless16,
        });
        seq = seq.wrapping_add(2);
    }

    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::SlowMelody,
            hal_period_ms: 5.0,
            ..Default::default()
        },
    );
    let r = &out.report;
    assert_eq!(r.counters.xruns, 0);
    assert_eq!(r.counters.resync_stops, 0);
    assert!(
        r.counters.fec_healed_frames >= 4,
        "expected ADPCM FEC healing of single packet losses, got {}",
        r.counters.fec_healed_frames
    );
    assert!(r.tracked_snr_db >= 15.0, "tracked SNR {:.2} dB", r.tracked_snr_db);
}

#[test]
fn trace_dtx_heartbeat_and_wake_recovers_cleanly() {
    let mut records = Vec::new();
    let mut seq: u16 = 0;
    for pkt_idx in 0..1100usize {
        let send_ms = (pkt_idx as f64) * 5.0;
        if (400..700).contains(&pkt_idx) {
            if pkt_idx == 400 || pkt_idx % 40 == 0 {
                records.push(TracePacketRecord {
                    seq,
                    send_ms,
                    arrival_ms: send_ms + 1.8,
                    lost: false,
                    subframes: 0,
                    codec_mode: TraceCodecMode::SilenceHeartbeat,
                });
            }
        } else {
            records.push(TracePacketRecord {
                seq,
                send_ms,
                arrival_ms: send_ms + 1.8,
                lost: false,
                subframes: 2,
                codec_mode: TraceCodecMode::Lossless16,
            });
        }
        seq = seq.wrapping_add(2);
    }

    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::MelodyThenSilence,
            ..Default::default()
        },
    );
    assert_eq!(out.report.counters.xruns, 0);
    assert_eq!(out.report.counters.resync_stops, 0);
    assert!(out.report.counters.dtx_heartbeats_tx > 0);
    assert!(
        out.events.iter().any(|e| matches!(e.kind, SimEventKind::DtxWake)),
        "expected DtxWake event after heartbeat silence"
    );
}

#[test]
fn trace_file_roundtrip_and_wav_dump_outputs_valid_headers() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("audioshare_sim_trace_test_{unique}"));
    fs::create_dir_all(&tmp_dir).expect("create temp test dir");

    let mut records = Vec::new();
    for i in 0..600usize {
        let send_ms = (i as f64) * 5.0;
        records.push(TracePacketRecord {
            seq: (i * 2) as u16,
            send_ms,
            arrival_ms: send_ms + 2.0,
            lost: false,
            subframes: 2,
            codec_mode: TraceCodecMode::Lossless16,
        });
    }
    let trace_path = tmp_dir.join("sample_trace.csv");
    write_trace_file(&trace_path, &records).expect("write trace CSV");
    let loaded = parse_trace_file(&trace_path).expect("parse trace CSV from disk");
    assert_eq!(loaded.len(), records.len());

    let out = replay_trace(
        &loaded,
        &ReplayConfig {
            signal: SignalKind::Sine1k,
            capture_wavs: true,
            ..Default::default()
        },
    );
    assert!(out.report.snr_db >= 45.0, "clean trace SNR {:.2} dB", out.report.snr_db);
    let bufs = out.wavs.expect("captured WAV buffers");
    assert!(!bufs.ref_stereo.is_empty());
    assert_eq!(bufs.ref_stereo.len(), bufs.out_stereo.len());
    assert_eq!(bufs.ref_stereo.len(), bufs.diff_stereo.len());

    for (name, samples) in [
        ("ref.wav", &bufs.ref_stereo),
        ("out.wav", &bufs.out_stereo),
        ("diff.wav", &bufs.diff_stereo),
    ] {
        let wav_path = tmp_dir.join(name);
        write_wav(&wav_path, 48_000, 2, WavFormat::Float32, samples).expect("write wav");
        let bytes = fs::read(&wav_path).expect("read wav");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + samples.len() * 4);
    }

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn real_wifi_clumpy_ap_and_scan_trace_avoids_starvation_and_ppm_runaway() {
    // Models the real v1.1.0-dev.3 Android Wi-Fi trace: 0% packet loss,
    // 5 ms Opus RLD (sf=2), 165 ms scan at t=4s, followed by alternating
    // 7 s calm stretches (6-13 ms micro-clumps, <18 ms spike threshold) and
    // 4 s active AP-clump waves (18-33 ms clumps, jitter_p95 ~17 ms) over 45 s.
    let mut records = Vec::with_capacity(9000);
    let mut seq: u16 = 0;
    let mut pkt_idx = 0usize;
    let clump_lens = [4usize, 5, 7, 4, 5, 4, 6];
    let mut clump_i = 0usize;
    while pkt_idx < 9000 {
        // 165 ms Wi-Fi background scan at t = 4.0 s (pkts 800..833)
        if pkt_idx == 800 {
            let release_ms = 833.0 * 5.0 + 1.5;
            for k in 0..33usize {
                let send_ms = ((pkt_idx + k) as f64) * 5.0;
                records.push(TracePacketRecord {
                    seq,
                    send_ms,
                    arrival_ms: release_ms + (k as f64) * 0.05,
                    lost: false,
                    subframes: 2,
                    codec_mode: TraceCodecMode::OpusRld(160),
                });
                seq = seq.wrapping_add(2);
            }
            pkt_idx += 33;
            continue;
        }
        // After t=4.2s, alternate 7.5s calm (1500 pkts) and 4s clumpy waves (800 pkts)
        let phase = pkt_idx.saturating_sub(833) % 2300;
        let in_clump_wave = pkt_idx > 833 && phase >= 1500;
        if in_clump_wave && phase.is_multiple_of(75) && pkt_idx + 8 < 9000 {
            let len = clump_lens[clump_i % clump_lens.len()];
            clump_i += 1;
            let release_ms = ((pkt_idx + len) as f64) * 5.0 + 1.2;
            for k in 0..len {
                let send_ms = ((pkt_idx + k) as f64) * 5.0;
                records.push(TracePacketRecord {
                    seq,
                    send_ms,
                    arrival_ms: release_ms + (k as f64) * 0.05,
                    lost: false,
                    subframes: 2,
                    codec_mode: TraceCodecMode::OpusRld(160),
                });
                seq = seq.wrapping_add(2);
            }
            pkt_idx += len;
            continue;
        }
        // Even in calm stretches, occasional 10-15 ms micro-clumps (2-3 pkts, <18ms)
        if !in_clump_wave && pkt_idx > 833 && (phase % 90 == 45) && pkt_idx + 4 < 9000 {
            let len = 3usize; // 15 ms micro-clump
            let release_ms = ((pkt_idx + len) as f64) * 5.0 + 1.0;
            for k in 0..len {
                let send_ms = ((pkt_idx + k) as f64) * 5.0;
                records.push(TracePacketRecord {
                    seq,
                    send_ms,
                    arrival_ms: release_ms + (k as f64) * 0.05,
                    lost: false,
                    subframes: 2,
                    codec_mode: TraceCodecMode::OpusRld(160),
                });
                seq = seq.wrapping_add(2);
            }
            pkt_idx += len;
            continue;
        }
        let send_ms = (pkt_idx as f64) * 5.0;
        let micro_jitter = ((pkt_idx * 37) % 16) as f64 * 0.1;
        records.push(TracePacketRecord {
            seq,
            send_ms,
            arrival_ms: send_ms + 1.0 + micro_jitter,
            lost: false,
            subframes: 2,
            codec_mode: TraceCodecMode::OpusRld(160),
        });
        seq = seq.wrapping_add(2);
        pkt_idx += 1;
    }

    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::SlowMelody,
            hal_period_ms: 5.0,
            ..Default::default()
        },
    );
    let r = &out.report;
    let c = &r.counters;
    eprintln!(
        "CLUMPY_AP_BENCH: plc_total={} plc_live={} plc_gap={} trims={} final_ppm={} final_target_ms={:.2} p95_target_ms={:.2} snr={:.2}dB major_clicks={} xruns={} resyncs={}",
        c.plc_frames,
        c.plc_live_frames,
        c.plc_gap_frames,
        c.backlog_trims,
        c.final_locked_ppm,
        c.final_target_buffer_ms,
        c.target_buf_p95_ms,
        r.tracked_snr_db,
        r.click_count_major,
        c.xruns,
        c.resync_stops,
    );
    assert_eq!(c.xruns, 0);
    assert_eq!(c.resync_stops, 0);
    assert!(
        c.final_locked_ppm.abs() <= 60,
        "clumpy AP must not wind up clock drift on a 0 ppm stream, got {} ppm",
        c.final_locked_ppm
    );
}
