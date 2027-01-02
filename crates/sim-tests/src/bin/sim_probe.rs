//! Deterministic audio, Wi-Fi/USB network, and packet-trace contributor
//! debug CLI for `audioshare-sim-tests`.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;

use audioshare_sim_tests::engine_sim::{
    run_sim, CodecChoice, SimConfig, SimEvent, SimEventKind, TransportMode,
};
use audioshare_sim_tests::{all_scenario_presets, resolve_scenario_preset};
use audioshare_sim_tests::metrics::{write_wav, QualityReport, WavFormat};
use audioshare_protocol::wire::StreamPreset;
use audioshare_sim_tests::signals::SignalKind;
use audioshare_sim_tests::trace_replay::{parse_trace_file, replay_trace, ReplayConfig};

fn print_help() {
    println!(
        "\
sim_probe - Deterministic audio & network diagnostics probe for audioshare-ultra

USAGE:
  cargo run -p audioshare-sim-tests --bin sim_probe -- [OPTIONS]

OPTIONS:
  --list                     List built-in scenarios, transports, codecs, and signals
  --preset <id>              Load a preset scenario (alias: --scenario <id>)
  --scenario <id>            Load a preset scenario before applying explicit overrides
  --codec <name>             smart_auto | lossless_16 | lossless_24 | raw_pcm16 | vbr_<kbps>k | opus_<kbps>k | max_stab_96k
  --signal <name>            slow_melody | high_melody | slow_high_duo | music_like | melody_then_silence | track_fade_and_attack | hard_panned_stereo | hot_master_0dbfs | sine_1k | quiet_sine_1k | sine_sweep | transient | silence
  --transport <name>         wifi_clean | wifi_moderate | wifi_harsh | wifi_ramp190 | wifi_step180 | wifi_bimodal170 | wifi_dolby_session2 | wifi_ap_clump_184 | ...
  --hal-ms <ms>              Client output HAL callback period in ms (e.g. 5, 10, 20, 26.67)
  --rate <hz>                Client output sample rate in Hz (e.g. 44100, 48000, 96000)
  --cap-rate <hz>            Host capture sample rate in Hz (default 48000)
  --drift <ppm>              Host capture clock drift in ppm (e.g. -200, 0, +200)
  --secs <sec>               Simulation duration in seconds
  --sf <1..4>                Subframes per TX packet
  --bt-coex                  Simulate BT A2DP coexistence on Wi-Fi
  --smart-dtx                Enable Smart DTX silence suppression
  --preset-mode <mode>       Stream latency preset: balanced | gaming | audiophile
  --trace-in <path>          Replay a packet arrival CSV trace instead of live TX+network
  --events                   Print chronological SimEvent timeline
  --dump-wav <dir>           Write aligned ref.wav, out.wav, and diff.wav (32-bit float) into <dir>
  --csv                      Emit machine-readable CSV summary row
  -h, --help                 Show this help message"
    );
}

fn print_list() {
    println!("Presets (--scenario <id>):");
    for p in all_scenario_presets() {
        println!("  {:<30} {}", p.id, p.description);
    }
    println!("\nTransports (--transport <name>):");
    for t in TransportMode::all() {
        println!("  {}", t.name());
    }
    println!("\nCodecs (--codec <name>):");
    for c in [
        "smart_auto",
        "lossless_16",
        "lossless_24",
        "raw_pcm16",
        "vbr_160k",
        "vbr_256k",
        "vbr_320k",
        "opus_160k",
        "opus_256k",
        "opus_510k",
        "max_stab_96k",
    ] {
        println!("  {c}");
    }
    println!("\nSignals (--signal <name>):");
    for s in [
        "slow_melody",
        "high_melody",
        "slow_high_duo",
        "music_like",
        "melody_then_silence",
        "track_fade_and_attack",
        "hard_panned_stereo",
        "hot_master_0dbfs",
        "sine_1k",
        "quiet_sine_1k",
        "sine_sweep",
        "transient",
        "silence",
    ] {
        println!("  {s}");
    }
}

fn format_event(ev: &SimEvent) -> String {
    match &ev.kind {
        SimEventKind::CodecSwitch {
            from,
            to,
            subframes,
            raw_loss_permille,
            governed_loss_permille,
        } => format!(
            "CodecSwitch {from} -> {to} sf={subframes} raw={raw_loss_permille}‰ gov={governed_loss_permille}‰"
        ),
        SimEventKind::SmartAutoLockout {
            fast_collapses,
            lockout_secs,
        } => format!("SmartAutoLockout collapses={fast_collapses} lockout={lockout_secs}s"),
        SimEventKind::DtxEnter => "DtxEnter".to_string(),
        SimEventKind::DtxWake => "DtxWake".to_string(),
        SimEventKind::PlcBurstResync { consecutive_plc } => {
            format!("PlcBurstResync consecutive_plc={consecutive_plc}")
        }
        SimEventKind::StreamResync { seq_delta } => {
            format!("StreamResync seq_delta={seq_delta}")
        }
        SimEventKind::LiveJump { skipped_subframes } => {
            format!("LiveJump skipped_sf={skipped_subframes}")
        }
        SimEventKind::ScanShieldArmed { shield_subframes } => {
            format!("ScanShieldArmed shield_sf={shield_subframes:.1}")
        }
        SimEventKind::BacklogTrim {
            skipped_subframes,
            fifo_sf,
        } => format!("BacklogTrim skipped_sf={skipped_subframes} fifo_sf={fifo_sf:.1}"),
    }
}

fn print_report(name: &str, r: &QualityReport, csv: bool) {
    if csv {
        println!(
            "scenario,snr_db,tracked_snr_db,seg_min_snr_db,thdn_pct,hf_err_db,spectral_lsd_db,oob_dbfs,rms_flickers,d1_spikes,flux_spikes,click_major,click_micro,silence_gaps,silence_gap_ms,burst_events,cadence_burst_pct,max_skip_ms,dropout_samples,xruns,partial_xruns,plc_frames,fec_healed,late_dropped,resync_stops,backlog_trims,live_jumps,codec_switches,fast_collapses,lat_p50_ms,lat_p95_ms,lat_p99_ms,target_buf_max_ms,locked_ppm,lat_tail_p50_ms,lat_jitter_span_ms,true_peak_dbfs,clipped_samples,switch_clicks,stereo_crosstalk_db"
        );
        println!(
            "{},{:.2},{:.2},{:.2},{:.4},{:.2},{:.3},{:.2},{},{},{},{},{},{},{:.2},{},{:.2},{:.2},{},{},{},{},{},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.1},{},{:.2},{:.2},{:.2},{},{},{:.2}",
            name,
            r.snr_db,
            r.tracked_snr_db,
            r.seg_min_snr_db,
            r.thdn_pct,
            r.hf_err_db,
            r.spectral_lsd_db,
            r.out_of_band_noise_dbfs,
            r.rms_flickers,
            r.d1_spikes,
            r.flux_spikes,
            r.click_count_major,
            r.click_count_micro,
            r.silence_gaps,
            r.silence_gap_ms,
            r.burst_events,
            r.cadence_burst_pct,
            r.max_skip_ms,
            r.dropout_samples,
            r.counters.xruns,
            r.counters.partial_xruns,
            r.counters.plc_frames,
            r.counters.fec_healed_frames,
            r.counters.late_dropped_subframes,
            r.counters.resync_stops,
            r.counters.backlog_trims,
            r.counters.live_jumps,
            r.counters.codec_switches,
            r.counters.fast_collapses,
            r.latency.p50_ms,
            r.latency.p95_ms,
            r.latency.p99_ms,
            r.counters.target_buf_max_ms,
            r.counters.final_locked_ppm,
            r.lat_tail_p50_ms,
            r.lat_jitter_span_ms,
            r.true_peak_dbfs,
            r.clipped_samples,
            r.switch_clicks,
            r.stereo_crosstalk_db,
        );
        return;
    }

    println!("=== sim_probe: {name} ===");
    println!(
        "Audio Quality:   SNR={:.2} dB  TrackedSNR={:.2} dB  SegMinSNR={:.2} dB  THD+N={:.4}% ({:.1} dB)",
        r.snr_db, r.tracked_snr_db, r.seg_min_snr_db, r.thdn_pct, r.thdn_db
    );
    println!(
        "Spectral/Idle:   LSD={:.3} dB  HF_Err={:.2} dB  OOB={:.1} dBFS  IdleNoise={:.1} dBFS",
        r.spectral_lsd_db, r.hf_err_db, r.out_of_band_noise_dbfs, r.idle_noise_dbfs
    );
    println!(
        "Smooth/Flicker:  rms_flickers={}  d1_spikes={}  flux_spikes={}  clicks(maj/mic)={}/{}",
        r.rms_flickers, r.d1_spikes, r.flux_spikes, r.click_count_major, r.click_count_micro
    );
    println!(
        "Burst/Continuity: silence_gaps={} ({:.1} ms)  bursts={}  cadence_burst={:.2}%  max_skip={:.2} ms  dropouts={}",
        r.silence_gaps, r.silence_gap_ms, r.burst_events, r.cadence_burst_pct, r.max_skip_ms, r.dropout_samples
    );
    println!(
        "RX Counters:     xruns={} partial={} plc={}(live={},gap={}) fec={} late={} resyncs={} trims={} jumps={}",
        r.counters.xruns,
        r.counters.partial_xruns,
        r.counters.plc_frames,
        r.counters.plc_live_frames,
        r.counters.plc_gap_frames,
        r.counters.fec_healed_frames,
        r.counters.late_dropped_subframes,
        r.counters.resync_stops,
        r.counters.backlog_trims,
        r.counters.live_jumps
    );
    println!(
        "TX/SmartAuto:    switches={} fast_collapses={} pkts(L24={},L16={},Opus={},DTX_HB={}) tx={} lost={}",
        r.counters.codec_switches,
        r.counters.fast_collapses,
        r.counters.lossless24_pkts,
        r.counters.lossless16_pkts,
        r.counters.opus_pkts,
        r.counters.dtx_heartbeats_tx,
        r.counters.packets_tx,
        r.counters.packets_lost
    );
    println!(
        "Latency/Clock:   p50={:.2} ms  p95={:.2} ms  p99={:.2} ms  max={:.2} ms  tgt_max={:.1} ms  ppm={}",
        r.latency.p50_ms,
        r.latency.p95_ms,
        r.latency.p99_ms,
        r.latency.max_ms,
        r.counters.target_buf_max_ms,
        r.counters.final_locked_ppm
    );
    println!(
        "Edge Metrics:    tail_p50={:.2} ms  jitter_span={:.2} ms  true_peak={:.2} dBFS  clipped={}  sw_clicks={}  xtalk={:.1} dB",
        r.lat_tail_p50_ms,
        r.lat_jitter_span_ms,
        r.true_peak_dbfs,
        r.clipped_samples,
        r.switch_clicks,
        r.stereo_crosstalk_db
    );
}

#[derive(Debug)]
struct ParsedArgs {
    cfg: SimConfig,
    trace_in: Option<PathBuf>,
    dump_wav: Option<PathBuf>,
    show_events: bool,
    csv: bool,
}

#[derive(Debug)]
enum CliAction {
    Help,
    List,
    Run(Box<ParsedArgs>),
}

fn parse_positive_finite_f64(flag: &str, v: &str) -> Result<f64, String> {
    let val = v
        .parse::<f64>()
        .map_err(|_| format!("error: invalid {flag} '{v}'"))?;
    if !val.is_finite() || val <= 0.0 {
        return Err(format!("error: {flag} must be finite and > 0 (got '{v}')"));
    }
    Ok(val)
}

fn parse_positive_u32(flag: &str, v: &str) -> Result<u32, String> {
    let val = v
        .parse::<u32>()
        .map_err(|_| format!("error: invalid {flag} '{v}'"))?;
    if val == 0 {
        return Err(format!("error: {flag} must be > 0 (got '{v}')"));
    }
    Ok(val)
}

fn parse_bounded_f64(flag: &str, v: &str, min: f64, max: f64) -> Result<f64, String> {
    let val = parse_positive_finite_f64(flag, v)?;
    if val < min || val > max {
        return Err(format!("error: {flag} must be in {min}..={max} (got '{v}')"));
    }
    Ok(val)
}

fn parse_bounded_u32(flag: &str, v: &str, min: u32, max: u32) -> Result<u32, String> {
    let val = parse_positive_u32(flag, v)?;
    if !(min..=max).contains(&val) {
        return Err(format!("error: {flag} must be in {min}..={max} (got '{v}')"));
    }
    Ok(val)
}

fn parse_args(args: &[String]) -> Result<CliAction, String> {
    if args.is_empty() {
        return Ok(CliAction::Help);
    }

    let mut cfg = SimConfig::default();
    let mut trace_in: Option<PathBuf> = None;
    let mut dump_wav: Option<PathBuf> = None;
    let mut show_events = false;
    let mut csv = false;

    let mut i = 0usize;
    let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
        *idx += 1;
        if *idx >= args.len() {
            return Err(format!("error: missing value for {flag}"));
        }
        Ok(args[*idx].clone())
    };

    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(CliAction::Help),
            "--list" => return Ok(CliAction::List),
            "--preset" | "--scenario" => {
                let id = next_val(&mut i, arg)?;
                let Some(p) = resolve_scenario_preset(&id) else {
                    return Err(format!("error: unknown scenario '{id}' (use --list)"));
                };
                cfg = p.config;
            }
            "--codec" => {
                let v = next_val(&mut i, arg)?;
                cfg.codec =
                    CodecChoice::parse(&v).ok_or_else(|| format!("error: invalid codec '{v}'"))?;
            }
            "--signal" => {
                let v = next_val(&mut i, arg)?;
                cfg.signal =
                    SignalKind::parse(&v).ok_or_else(|| format!("error: invalid signal '{v}'"))?;
            }
            "--transport" => {
                let v = next_val(&mut i, arg)?;
                cfg.transport = TransportMode::parse(&v)
                    .ok_or_else(|| format!("error: invalid transport '{v}'"))?;
            }
            "--hal-ms" => {
                let v = next_val(&mut i, arg)?;
                cfg.hal_period_ms = parse_bounded_f64("--hal-ms", &v, 0.5, 250.0)?;
            }
            "--rate" => {
                let v = next_val(&mut i, arg)?;
                cfg.out_rate_hz = parse_bounded_u32("--rate", &v, 8_000, 384_000)?;
            }
            "--cap-rate" => {
                let v = next_val(&mut i, arg)?;
                cfg.cap_rate_hz = parse_bounded_u32("--cap-rate", &v, 8_000, 384_000)?;
            }
            "--drift" => {
                let v = next_val(&mut i, arg)?;
                let drift: i32 = v
                    .parse()
                    .map_err(|_| format!("error: invalid --drift '{v}'"))?;
                if !(-500_000..=500_000).contains(&drift) {
                    return Err(format!(
                        "error: --drift must be in -500000..=500000 (got '{v}')"
                    ));
                }
                cfg.drift_ppm = drift;
            }
            "--secs" => {
                let v = next_val(&mut i, arg)?;
                let secs = parse_positive_finite_f64("--secs", &v)?;
                if secs > 3600.0 {
                    return Err(format!(
                        "error: --secs must be in (0, 3600] (got '{v}')"
                    ));
                }
                cfg.duration_sec = secs;
            }
            "--sf" => {
                let v = next_val(&mut i, arg)?;
                let sf = v
                    .parse::<u8>()
                    .map_err(|_| format!("error: invalid --sf '{v}'"))?;
                if !(1..=4).contains(&sf) {
                    return Err(format!("error: --sf must be in 1..=4 (got '{v}')"));
                }
                cfg.subframes_per_pkt = sf;
            }
            "--bt-coex" => cfg.bt_coex = true,
            "--smart-dtx" => cfg.smart_dtx = true,
            "--preset-mode" => {
                let v = next_val(&mut i, arg)?;
                cfg.stream_preset = match v.to_ascii_lowercase().as_str() {
                    "balanced" => StreamPreset::Balanced,
                    "gaming" => StreamPreset::Gaming,
                    "audiophile" => StreamPreset::Audiophile,
                    _ => {
                        return Err(format!(
                            "error: unknown --preset-mode '{v}' (expected balanced|gaming|audiophile)"
                        ));
                    }
                };
            }
            "--trace-in" => trace_in = Some(PathBuf::from(next_val(&mut i, arg)?)),
            "--dump-wav" => {
                dump_wav = Some(PathBuf::from(next_val(&mut i, arg)?));
                cfg.capture_wavs = true;
            }
            "--events" => show_events = true,
            "--csv" => csv = true,
            other => {
                return Err(format!("error: unknown option '{other}' (try --help)"));
            }
        }
        i += 1;
    }

    Ok(CliAction::Run(Box::new(ParsedArgs {
        cfg,
        trace_in,
        dump_wav,
        show_events,
        csv,
    })))
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let parsed = match parse_args(&args) {
        Ok(CliAction::Help) => {
            print_help();
            return;
        }
        Ok(CliAction::List) => {
            print_list();
            return;
        }
        Ok(CliAction::Run(p)) => *p,
        Err(msg) => {
            eprintln!("{msg}");
            process::exit(2);
        }
    };

    let ParsedArgs {
        mut cfg,
        trace_in,
        dump_wav,
        show_events,
        csv,
    } = parsed;

    let (label, report, events, wavs) = if let Some(path) = trace_in {
        let recs = parse_trace_file(&path).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            process::exit(1);
        });
        let outcome = replay_trace(
            &recs,
            &ReplayConfig {
                signal: cfg.signal,
                out_rate_hz: cfg.out_rate_hz,
                hal_period_ms: cfg.hal_period_ms,
                is_usb: cfg.transport.is_usb(),
                bt_coex: cfg.bt_coex,
                encrypted: cfg.encrypted,
                capture_wavs: cfg.capture_wavs,
                gaming: cfg.stream_preset.enables_gaming_lock(),
            },
        );
        (
            format!("trace:{}", path.display()),
            outcome.report,
            outcome.events,
            outcome.wavs,
        )
    } else {
        if cfg.name == "default" {
            cfg.name = format!(
                "{}_{}_{}",
                cfg.transport.name(),
                cfg.codec.name(),
                cfg.signal.name()
            );
        }
        let outcome = run_sim(&cfg);
        (cfg.name, outcome.report, outcome.events, outcome.wavs)
    };

    print_report(&label, &report, csv);

    if show_events {
        println!("\nEvents ({}):", events.len());
        for ev in &events {
            println!("  {:8.2} ms  seq={:<5} {}", ev.time_ms, ev.seq, format_event(ev));
        }
    }

    if let Some(dir) = dump_wav {
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("error creating {}: {e}", dir.display());
            process::exit(1);
        }
        if let Some(bufs) = wavs {
            for (fname, data) in [
                ("ref.wav", &bufs.ref_stereo),
                ("out.wav", &bufs.out_stereo),
                ("diff.wav", &bufs.diff_stereo),
            ] {
                let p = dir.join(fname);
                if let Err(e) = write_wav(&p, cfg.out_rate_hz, 2, WavFormat::Float32, data) {
                    eprintln!("error writing {}: {e}", p.display());
                    process::exit(1);
                }
            }
            println!("\nWrote WAVs to {}", dir.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svec(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_t04_rejects_invalid_numeric_flags() {
        for bad in ["0", "-1", "-0.01", "NaN", "inf", "-inf", "abc"] {
            let err = parse_args(&svec(&["--hal-ms", bad])).unwrap_err();
            assert!(err.contains("--hal-ms"), "expected --hal-ms error for '{bad}', got: {err}");

            let err = parse_args(&svec(&["--secs", bad])).unwrap_err();
            assert!(err.contains("--secs"), "expected --secs error for '{bad}', got: {err}");
        }

        for bad in ["0", "-48000", "abc"] {
            let err = parse_args(&svec(&["--rate", bad])).unwrap_err();
            assert!(err.contains("--rate"), "expected --rate error for '{bad}', got: {err}");

            let err = parse_args(&svec(&["--cap-rate", bad])).unwrap_err();
            assert!(err.contains("--cap-rate"), "expected --cap-rate error for '{bad}', got: {err}");
        }
    }

    #[test]
    fn test_t04_rejects_out_of_range_sf() {
        for bad in ["0", "5", "99", "255", "-1", "abc"] {
            let err = parse_args(&svec(&["--sf", bad])).unwrap_err();
            assert!(err.contains("--sf"), "expected --sf error for '{bad}', got: {err}");
        }
    }

    #[test]
    fn test_t04_accepts_valid_boundaries() {
        let parsed = match parse_args(&svec(&[
            "--hal-ms", "5.0", "--rate", "48000", "--cap-rate", "44100", "--secs", "1.5", "--sf",
            "1",
        ]))
        .expect("valid boundary args should succeed")
        {
            CliAction::Run(p) => *p,
            other => panic!("expected Run, got {other:?}"),
        };
        assert_eq!(parsed.cfg.hal_period_ms, 5.0);
        assert_eq!(parsed.cfg.out_rate_hz, 48_000);
        assert_eq!(parsed.cfg.cap_rate_hz, 44_100);
        assert_eq!(parsed.cfg.duration_sec, 1.5);
        assert_eq!(parsed.cfg.subframes_per_pkt, 1);

        let parsed_sf4 = match parse_args(&svec(&["--sf", "4"])).expect("--sf 4 should succeed") {
            CliAction::Run(p) => *p,
            other => panic!("expected Run, got {other:?}"),
        };
        assert_eq!(parsed_sf4.cfg.subframes_per_pkt, 4);
    }

    #[test]
    fn test_r2_t03_drift_bounds_and_help_parse_order() {
        for bad in ["-1000000", "-2000000", "500001"] {
            let err = parse_args(&svec(&["--drift", bad])).unwrap_err();
            assert!(
                err.contains("--drift"),
                "expected --drift error for '{bad}', got: {err}"
            );
        }

        for good in [-500_000i32, 500_000i32] {
            let parsed = match parse_args(&svec(&["--drift", &good.to_string()]))
                .unwrap_or_else(|e| panic!("--drift {good} should succeed, got: {e}"))
            {
                CliAction::Run(p) => *p,
                other => panic!("expected Run for --drift {good}, got {other:?}"),
            };
            assert_eq!(parsed.cfg.drift_ppm, good);
        }

        let parsed_help_path = match parse_args(&svec(&["--trace-in", "--help"]))
            .expect("--trace-in --help should treat --help as a path")
        {
            CliAction::Run(p) => *p,
            other => panic!("expected Run for --trace-in --help, got {other:?}"),
        };
        assert_eq!(parsed_help_path.trace_in, Some(PathBuf::from("--help")));
    }

    #[test]
    fn test_r3_t03_rejects_unbounded_numeric_flags() {
        for bad in ["0.1", "250.1", "1e9"] {
            let err = parse_args(&svec(&["--hal-ms", bad])).unwrap_err();
            assert!(
                err.contains("--hal-ms"),
                "expected --hal-ms error for '{bad}', got: {err}"
            );
        }

        for bad in ["3600.1", "1e9"] {
            let err = parse_args(&svec(&["--secs", bad])).unwrap_err();
            assert!(
                err.contains("--secs"),
                "expected --secs error for '{bad}', got: {err}"
            );
        }

        for bad in ["7999", "384001", "4294967295"] {
            let err = parse_args(&svec(&["--rate", bad])).unwrap_err();
            assert!(
                err.contains("--rate"),
                "expected --rate error for '{bad}', got: {err}"
            );

            let err = parse_args(&svec(&["--cap-rate", bad])).unwrap_err();
            assert!(
                err.contains("--cap-rate"),
                "expected --cap-rate error for '{bad}', got: {err}"
            );
        }

        // Valid bounds must still succeed.
        let parsed = match parse_args(&svec(&[
            "--hal-ms", "12.0", "--secs", "5.0", "--rate", "192000", "--cap-rate", "96000",
        ]))
        .expect("valid in-range args should succeed")
        {
            CliAction::Run(p) => *p,
            other => panic!("expected Run, got {other:?}"),
        };
        assert_eq!(parsed.cfg.hal_period_ms, 12.0);
        assert_eq!(parsed.cfg.duration_sec, 5.0);
        assert_eq!(parsed.cfg.out_rate_hz, 192_000);
        assert_eq!(parsed.cfg.cap_rate_hz, 96_000);

        for rate in ["8000", "48000", "96000", "192000", "384000"] {
            assert!(parse_args(&svec(&["--rate", rate])).is_ok());
            assert!(parse_args(&svec(&["--cap-rate", rate])).is_ok());
        }
        assert!(parse_args(&svec(&["--hal-ms", "0.5"])).is_ok());
        assert!(parse_args(&svec(&["--hal-ms", "250.0"])).is_ok());
        assert!(parse_args(&svec(&["--secs", "3600.0"])).is_ok());
    }
}
