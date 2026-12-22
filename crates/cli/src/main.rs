use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use audioshare_client_engine::{ClientConfig, ClientEngine, ClientStartupOptions};
use audioshare_host_engine::bt_optimization::{
    apply_automatic_video_lipsync_offset_ms, LipsyncSessionTracker,
};
use audioshare_host_engine::discovery_and_os::{
    AdbUsbWatcher, DiscoveredHost, DiscoveryBeacon, DiscoveryScanner,
    VirtualSpeakerAndRadioGuard, DISCOVERY_PORT,
};
use clap::{ArgAction, CommandFactory, Parser, Subcommand};
use serde::Serialize;
use audioshare_host_engine::{
    is_usb_subnet_ip, list_valid_host_interfaces, HostConfig, HostEngine, HostTelemetry,
    DEFAULT_PORT,
};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::dsp::{BurstDecouplerRing, ClockDriftResampler, TruePeakLimiter};
use audioshare_protocol::latency::{codec_mode_name, DESKTOP_OUTPUT_BUFFER_MS, SUBFRAME_MS};
use audioshare_protocol::lpc_lossless::{
    decode_fec_subframe_to_f32, decode_lossless_subframe, encode_fec_subframe,
    encode_lossless_subframe, ADPCM_FEC_BYTES, MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::opus_codec::{
    OpusStreamDecoder, OpusStreamEncoder, MAX_OPUS_SUBFRAME_BYTES,
};
use audioshare_protocol::sequencer::{
    ZeroJitterSequencer, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
};
use audioshare_protocol::sync_and_eq::{LatencySonar, SonarCalibrationSession};
use audioshare_protocol::wire::{
    pack_datagram_with_key, CodecMode, ParsedPacket, StreamPreset, WireHeader,
};
use audioshare_protocol::{SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

/// Set by the SIGINT/SIGTERM handler so the host/client HUD loops can unwind
/// cleanly and run all `Drop` guards (and reset the PipeWire lip-sync offset).
static CLI_STOP: AtomicBool = AtomicBool::new(false);

/// Install an async-signal-safe flag setter for Ctrl+C / `kill -TERM`.
///
/// `libc` is intentionally *not* a direct dependency of `audioshare-cli`, so on
/// Unix we declare `signal(2)` locally against `libc` (already linked by std)
/// instead of adding a crate. On Windows we use `kernel32`'s
/// `SetConsoleCtrlHandler`, which is also already linked by std.
fn install_shutdown_handler() {
    #[cfg(unix)]
    unsafe {
        #[link(name = "c")]
        extern "C" {
            fn signal(sig: i32, handler: usize) -> usize;
        }
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;

        extern "C" fn on_signal(_: i32) {
            // Atomic store is async-signal-safe; Release pairs with the
            // Acquire loads in the host/client loops.
            CLI_STOP.store(true, Ordering::Release);
        }

        signal(SIGINT, on_signal as *const () as usize);
        signal(SIGTERM, on_signal as *const () as usize);
    }
    #[cfg(windows)]
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        unsafe extern "system" fn on_ctrl(_: u32) -> i32 {
            CLI_STOP.store(true, Ordering::Release);
            1
        }
        SetConsoleCtrlHandler(Some(on_ctrl), 1);
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "as-ultra",
    about = "AudioShare Ultra — Hard Real-Time Lossless Audio Engine",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the AudioShare Ultra audio host
    Host(HostArgs),
    /// Connect to an AudioShare Ultra host
    Client(ClientArgs),
    /// Run Wi-Fi Loss & Latency Benchmark
    Benchmark(BenchmarkArgs),
    /// Run deterministic end-to-end clock-drift and packet-loss soak test
    Soak(SoakArgs),
    /// Discover AudioShare Ultra hosts advertising on the local network
    Discover(DiscoverArgs),
    /// Run deterministic acoustic LatencySonar chirp calibration self-test
    Sonar(SonarArgs),
}

#[derive(Debug, clap::Args, Clone, PartialEq, Eq)]
struct HostArgs {
    /// Emit a built-in test tone instead of live system audio capture
    #[arg(long, overrides_with = "test_tone")]
    test_tone: bool,
    /// Optimize host framing for wired USB ADB or USB Tethering (1 sf / 2.5 ms)
    #[arg(long, overrides_with = "usb")]
    usb: bool,
    /// Use the zero-lookahead pure-Rust VBR fallback instead of Opus RLD
    #[arg(long, overrides_with = "vbr")]
    vbr: bool,
    /// Route system audio through the virtual speaker
    #[arg(long, overrides_with = "virtual_speaker")]
    virtual_speaker: bool,
    /// Encrypt the session with the given pairing PIN
    #[arg(
        long = "pin",
        value_name = "PIN",
        action = ArgAction::Append,
        allow_hyphen_values = true,
        value_parser = parse_pin_value
    )]
    pins: Vec<String>,
    /// Select streaming preset: balanced (default), gaming, or audiophile
    #[arg(
        long = "preset",
        value_name = "MODE",
        default_value = "balanced",
        overrides_with = "preset",
        value_parser = parse_stream_preset
    )]
    preset: StreamPreset,
    /// Show the live component latency breakdown (alias: --debug)
    #[arg(long = "latency-debug", alias = "debug", overrides_with = "latency_debug")]
    latency_debug: bool,
    /// Start the zero-install browser WebAudio party listener on the given TCP port (0 = ephemeral)
    #[arg(long = "web-listener", value_name = "PORT")]
    web_listener: Option<u16>,
}

#[derive(Debug, clap::Args, Clone, PartialEq, Eq)]
struct ClientArgs {
    /// Host address (IP or IP:PORT; defaults to 127.0.0.1:65530)
    #[arg(
        value_name = "target",
        default_value = "127.0.0.1:65530",
        value_parser = parse_client_target
    )]
    target: SocketAddr,
    /// Encrypt the session with the given pairing PIN
    #[arg(
        long = "pin",
        value_name = "PIN",
        action = ArgAction::Append,
        allow_hyphen_values = true,
        value_parser = parse_pin_value
    )]
    pins: Vec<String>,
    /// Select streaming preset: balanced (default), gaming, or audiophile
    #[arg(
        long = "preset",
        value_name = "MODE",
        default_value = "balanced",
        overrides_with = "preset",
        value_parser = parse_stream_preset
    )]
    preset: StreamPreset,
    /// Show the live component latency breakdown (alias: --debug)
    #[arg(long = "latency-debug", alias = "debug", overrides_with = "latency_debug")]
    latency_debug: bool,
}

#[derive(Debug, clap::Args, Clone, Copy, PartialEq, Eq)]
struct BenchmarkArgs {
    /// Also benchmark Opus RLD codec
    #[arg(long = "opus", overrides_with = "include_opus")]
    include_opus: bool,
    /// Emit machine-readable JSON output on stdout
    #[arg(long = "json", overrides_with = "json")]
    json: bool,
}

#[derive(Debug, clap::Args, Clone, Copy, PartialEq, Eq)]
struct SoakArgs {
    /// Duration in seconds (>= 1, default 60)
    #[arg(long, default_value_t = 60, value_parser = parse_soak_seconds)]
    seconds: u32,
    /// Simulated clock drift in ppm (-500000..=500000, default -200)
    #[arg(
        long = "drift-ppm",
        default_value_t = -200,
        allow_hyphen_values = true,
        value_parser = clap::value_parser!(i32).range(-500_000..=500_000)
    )]
    drift_ppm: i32,
    /// Simulated packet loss % (0..=100, default 3)
    #[arg(long = "loss-pct", default_value_t = 3, value_parser = parse_soak_loss_pct)]
    loss_pct: u32,
    /// Use Opus RLD codec instead of LPC+FEC
    #[arg(long = "opus", overrides_with = "use_opus")]
    use_opus: bool,
    /// Emit machine-readable JSON output on stdout
    #[arg(long = "json", overrides_with = "json")]
    json: bool,
}

#[derive(Debug, clap::Args, Clone, Copy, PartialEq, Eq)]
struct DiscoverArgs {
    /// Discovery scan timeout in milliseconds (100..=300000, default 2000)
    #[arg(long = "timeout-ms", default_value_t = 2000, value_parser = parse_discover_timeout_ms)]
    timeout_ms: u64,
    /// Emit machine-readable JSON output on stdout
    #[arg(long = "json", overrides_with = "json")]
    json: bool,
}

#[derive(Debug, clap::Args, Clone, Copy, PartialEq)]
struct SonarArgs {
    /// Simulated acoustic delay in milliseconds (0.0..=200.0, default 25.0)
    #[arg(long = "delay-ms", default_value_t = 25.0, value_parser = parse_sonar_delay_ms)]
    delay_ms: f32,
    /// Number of calibration chirp pings (1..=32, default 5)
    #[arg(long = "pings", default_value_t = 5, value_parser = parse_sonar_pings)]
    pings: usize,
    /// Additive noise amplitude in [0.0, 0.5] (default 0.01)
    #[arg(long = "noise", default_value_t = 0.01, value_parser = parse_sonar_noise)]
    noise: f32,
    /// Emit machine-readable JSON output on stdout
    #[arg(long = "json", overrides_with = "json")]
    json: bool,
}

#[derive(Debug, Clone, Serialize)]
struct OpusBenchmarkJson {
    subframes: u16,
    cpu_time_us: f64,
    cpu_us_per_frame: f64,
    lookahead_ms: f64,
    raw_bytes: usize,
    encoded_bytes: usize,
    size_reduction_pct: f64,
    decoded_frames: u32,
    passed: bool,
}

#[derive(Debug, Clone, Serialize)]
struct BenchmarkJsonOutput {
    status: &'static str,
    subframes: u16,
    audio_ms: f64,
    cpu_time_us: f64,
    cpu_us_per_frame: f64,
    lookahead_ms: f64,
    raw_bytes: usize,
    compressed_bytes: usize,
    size_reduction_pct: f64,
    simulated_drops: u32,
    lossless_played: u32,
    fec_healed: u32,
    unrecovered_drops: u32,
    recovery_summary: String,
    opus: Option<OpusBenchmarkJson>,
}

#[derive(Debug, Clone, Serialize)]
struct SoakJsonOutput {
    status: &'static str,
    seconds: u32,
    drift_ppm: i32,
    loss_pct: u32,
    codec: &'static str,
    played_real: u64,
    plc_frames: u64,
    resync_stops: u64,
    dac_underruns: u64,
    locked_ppm: i32,
    failure_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct DiscoveredHostJson {
    hostname: String,
    addr: String,
    is_usb: bool,
    encrypted: bool,
    mac: Option<String>,
}

impl DiscoveredHostJson {
    fn from_host(host: &DiscoveredHost, mac: Option<String>) -> Self {
        Self {
            hostname: host.hostname.clone(),
            addr: host.addr.to_string(),
            is_usb: host.is_usb,
            encrypted: host.encrypted,
            mac,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct DiscoverJsonOutput {
    port: u16,
    timeout_ms: u64,
    hosts: Vec<DiscoveredHostJson>,
}

#[derive(Debug, Clone, Serialize)]
struct SonarJsonOutput {
    status: &'static str,
    target_delay_ms: f32,
    pings_requested: usize,
    pings_accepted: usize,
    noise_amp: f32,
    calibrated_lag_ms: Option<f32>,
    error_ms: Option<f32>,
    delay_trim_ms: Option<i32>,
    ping_estimates_ms: Vec<f32>,
}

fn parse_pin_value(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("--") || trimmed == "-h" {
        return Err("`--pin` requires a non-empty PIN value.".into());
    }
    Ok(trimmed.to_string())
}

fn parse_soak_seconds(raw: &str) -> Result<u32, String> {
    let secs = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("Invalid value for --seconds: '{}'", raw))?;
    if secs == 0 {
        return Err("--seconds must be >= 1".to_string());
    }
    Ok(secs)
}

fn parse_soak_loss_pct(raw: &str) -> Result<u32, String> {
    let pct = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("Invalid value for --loss-pct: '{}'", raw))?;
    if pct > 100 {
        return Err(format!("--loss-pct must be between 0 and 100, got {}", pct));
    }
    Ok(pct)
}

fn parse_discover_timeout_ms(raw: &str) -> Result<u64, String> {
    let ms = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("Invalid value for --timeout-ms: '{}'", raw))?;
    if !(100..=300_000).contains(&ms) {
        return Err(format!(
            "--timeout-ms must be between 100 and 300000, got {}",
            ms
        ));
    }
    Ok(ms)
}

fn parse_sonar_delay_ms(raw: &str) -> Result<f32, String> {
    let ms = raw
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("Invalid value for --delay-ms: '{}'", raw))?;
    if !ms.is_finite() || !(0.0..=200.0).contains(&ms) {
        return Err(format!("--delay-ms must be between 0.0 and 200.0, got {}", raw));
    }
    Ok(ms)
}

fn parse_sonar_pings(raw: &str) -> Result<usize, String> {
    let pings = raw
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("Invalid value for --pings: '{}'", raw))?;
    if !(1..=32).contains(&pings) {
        return Err(format!("--pings must be between 1 and 32, got {}", pings));
    }
    Ok(pings)
}

fn parse_sonar_noise(raw: &str) -> Result<f32, String> {
    let amp = raw
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("Invalid value for --noise: '{}'", raw))?;
    if !amp.is_finite() || !(0.0..=0.5).contains(&amp) {
        return Err(format!("--noise must be between 0.0 and 0.5, got {}", raw));
    }
    Ok(amp)
}

fn latency_debug_from_flag_or_env(flag: bool) -> bool {
    flag || std::env::var("AUDIOSHARE_LATENCY_DEBUG")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

fn main() {
    install_shutdown_handler();
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.len() >= 2
        && matches!(
            raw_args[1].as_str(),
            "host" | "client" | "benchmark" | "soak" | "discover" | "sonar"
        )
        && has_help_flag(&raw_args[2..])
    {
        print_subcommand_usage(&raw_args[1]);
        return;
    }
    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(cli) => cli,
        Err(err) => {
            let code = err.exit_code();
            let _ = err.print();
            std::process::exit(code);
        }
    };

    match cli.command {
        None => {
            print_usage();
        }
        Some(Commands::Host(args)) => run_host_cmd(&args),
        Some(Commands::Client(args)) => run_client_cmd(&args),
        Some(Commands::Benchmark(args)) => {
            let code = execute_benchmark_cmd(args, &CLI_STOP);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some(Commands::Soak(args)) => {
            let code = execute_soak_cmd(args, &CLI_STOP);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some(Commands::Discover(args)) => {
            let code = execute_discover_cmd(args, &CLI_STOP);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some(Commands::Sonar(args)) => {
            let code = execute_sonar_cmd(args);
            if code != 0 {
                std::process::exit(code);
            }
        }
    }
}

fn print_usage() {
    let mut cmd = Cli::command();
    let _ = cmd.print_help();
    println!();
}

fn print_subcommand_usage(subcmd: &str) {
    let mut cmd = Cli::command();
    if let Some(sub) = cmd.find_subcommand_mut(subcmd) {
        let _ = sub.print_help();
        println!();
    } else {
        let _ = cmd.print_help();
        println!();
    }
}

#[cfg(test)]
fn has_latency_debug_flag(args: &[String]) -> bool {
    args.iter()
        .any(|a| a == "--latency-debug" || a == "--debug")
}

#[cfg(test)]
fn latency_debug_enabled(args: &[String]) -> bool {
    has_latency_debug_flag(args)
        || std::env::var("AUDIOSHARE_LATENCY_DEBUG")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
}

/// Returns the value immediately following `flag` (e.g. `--pin 4829` -> "4829")
/// or attached via `=` (e.g. `--pin=4829` -> "4829").
/// Trims whitespace and rejects empty or flag-like (`--...`) values so a
/// missing PIN such as `--pin --test-tone` cannot become a bogus secret.
#[cfg(test)]
fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let eq_prefix = format!("{flag}=");
    let mut found: Option<&'a str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(rest) = a.strip_prefix(&eq_prefix) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("--") && trimmed != "-h" {
                found = Some(trimmed);
            }
        } else if a == flag {
            if let Some(next) = args.get(i + 1) {
                let trimmed = next.trim();
                if !trimmed.is_empty() && !trimmed.starts_with("--") && trimmed != "-h" {
                    found = Some(trimmed);
                    i += 1;
                }
            }
        }
        i += 1;
    }
    found
}

/// True if any `--pin` or `--pin=` occurrence on the command line lacks a valid
/// non-empty value (prevents a silent security downgrade to unencrypted).
#[cfg(test)]
fn has_missing_pin_value(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(rest) = a.strip_prefix("--pin=") {
            let trimmed = rest.trim();
            if trimmed.is_empty() || trimmed.starts_with("--") || trimmed == "-h" {
                return true;
            }
        } else if a == "--pin" {
            match args.get(i + 1).map(|s| s.trim()) {
                Some(v) if !v.is_empty() && !v.starts_with("--") && v != "-h" => {
                    i += 1;
                }
                _ => return true,
            }
        }
        i += 1;
    }
    false
}

/// Parse a CLI `--preset` value (`balanced`, `gaming`, or `audiophile`).
fn parse_stream_preset(raw: &str) -> Result<StreamPreset, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "balanced" => Ok(StreamPreset::Balanced),
        "gaming" => Ok(StreamPreset::Gaming),
        "audiophile" => Ok(StreamPreset::Audiophile),
        other => Err(format!(
            "Invalid `--preset` value '{}' (expected balanced, gaming, or audiophile).",
            other
        )),
    }
}

/// Extract and validate `--preset <MODE>` or `--preset=<MODE>` across all
/// occurrences in `args`, defaulting to [`StreamPreset::Balanced`].
#[cfg(test)]
fn extract_preset_arg(args: &[String]) -> Result<StreamPreset, String> {
    let mut preset = StreamPreset::Balanced;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some(rest) = a.strip_prefix("--preset=") {
            preset = parse_stream_preset(rest)?;
        } else if a == "--preset" {
            let val = args.get(i + 1).map(|s| s.as_str()).unwrap_or("");
            if val.is_empty() || val.starts_with('-') {
                return Err(
                    "`--preset` requires a value (balanced, gaming, or audiophile).".into(),
                );
            }
            preset = parse_stream_preset(val)?;
            i += 1;
        }
        i += 1;
    }
    Ok(preset)
}

/// Strictly validate `host` CLI arguments so misspelled flags (e.g. `--pni 4829`)
/// never silently downgrade a session to unencrypted.
#[cfg(test)]
fn validate_session_args(
    args: &[String],
    pin_err: &str,
    allowed_flags: &[&str],
    allow_one_positional: bool,
) -> Result<(), String> {
    if has_missing_pin_value(args) {
        return Err(pin_err.into());
    }
    extract_preset_arg(args)?;
    let (mut i, mut positional_count) = (0usize, 0usize);
    while i < args.len() {
        let a = args[i].as_str();
        if allowed_flags.contains(&a) || a.starts_with("--pin=") || a.starts_with("--preset=") {
        } else if a == "--pin" || a == "--preset" {
            i += 1;
        } else if allow_one_positional && !a.starts_with('-') {
            positional_count += 1;
            if positional_count > 1 {
                return Err(format!("Unexpected extra client argument: '{}'", a));
            }
        } else if allow_one_positional {
            return Err(format!("Unknown client flag: '{}'", a));
        } else {
            return Err(format!("Unknown or unexpected host argument: '{}'", a));
        }
        i += 1;
    }
    Ok(())
}

#[cfg(test)]
fn validate_host_args(args: &[String]) -> Result<(), String> {
    validate_session_args(
        args,
        "`--pin` requires a non-empty PIN value (refusing to start unencrypted).",
        &["--test-tone", "--usb", "--vbr", "--virtual-speaker", "--latency-debug", "--debug"],
        false,
    )
}

/// Strictly validate `client` CLI arguments so misspelled flags or stray
/// positional tokens never silently downgrade a session to unencrypted.
#[cfg(test)]
fn validate_client_args(args: &[String]) -> Result<(), String> {
    validate_session_args(
        args,
        "`--pin` requires a non-empty PIN value (refusing to connect unencrypted).",
        &["--latency-debug", "--debug"],
        true,
    )?;
    parse_client_target(client_target(args)).map(|_| ())
}

fn has_help_flag(args: &[String]) -> bool {
    let mut skip_next = false;
    for a in args {
        if a == "--help"
            || a == "-h"
            || a == "help"
            || a == "--pin=help"
            || a == "--pin=-h"
            || a == "--pin=--help"
            || a == "--preset=help"
            || a == "--preset=-h"
            || a == "--preset=--help"
        {
            return true;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--pin" || a == "--preset" {
            skip_next = true;
            continue;
        }
    }
    false
}

#[cfg(test)]
fn client_target(args: &[String]) -> &str {
    // Skip values consumed by `--pin <PIN>` / `--preset <MODE>` so they are
    // never mistaken for the host address (e.g. `client --preset gaming 192.168.1.5`).
    let mut skip_next = false;
    for a in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--pin" || a == "--preset" {
            skip_next = true;
            continue;
        }
        if !a.starts_with("--") {
            return a.as_str();
        }
    }
    "127.0.0.1:65530"
}

/// Parse `IP` or `IP:PORT` without mistaking a bare IPv6 address for an
/// `address:port` pair. `fe80::1` is an address, `[fe80::1]:5000` is a pair.
fn parse_client_target(raw: &str) -> Result<SocketAddr, String> {
    let raw = raw.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        if addr.port() == 0 {
            return Err(format!(
                "Invalid host address '{}' (port must be in 1..=65535)",
                raw
            ));
        }
        return Ok(addr);
    }
    raw.parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        .map_err(|_| format!("Invalid host address '{}' (expected IP or IP:PORT)", raw))
}

/// Validate and resolve the `client` target address, returning CLI usage exit
/// code `2` on invalid host addresses.
#[cfg(test)]
fn resolve_client_target_for_cli(args: &[String]) -> Result<SocketAddr, (i32, String)> {
    validate_client_args(args).map_err(|e| (2, e))?;
    parse_client_target(client_target(args)).map_err(|e| (2, e))
}

/// Apply a CLI `--preset` selection to host telemetry so `ASULHST3` broadcasts
/// and the TX loop's `effective_raw_gaming_lock` reflect the selected preset.
fn apply_host_preset_telemetry(telemetry: &HostTelemetry, preset: StreamPreset) {
    telemetry
        .quality_profile
        .store(preset.default_quality_profile() as u8, Ordering::Relaxed);
    telemetry
        .stream_preset
        .store(preset.as_u8(), Ordering::Relaxed);
    telemetry
        .host_gaming_lock
        .store(preset.enables_gaming_lock(), Ordering::Relaxed);
}

fn run_host_cmd(args: &HostArgs) {
    let use_test_tone = args.test_tone;
    let usb_mode = args.usb;
    // Opus RLD is the default; `--vbr` opts out to the pure-Rust VBR fallback.
    let use_opus = !args.vbr;
    let virtual_speaker = args.virtual_speaker;
    let pin = args.pins.last().map(|s| s.as_str());
    let preset = args.preset;
    let latency_debug = latency_debug_from_flag_or_env(args.latency_debug);

    println!("================================================================");
    println!("  AudioShare Ultra Host — Starting Real-Time Engine");
    println!("================================================================");

    let interfaces = list_valid_host_interfaces();
    if interfaces.is_empty() {
        println!(
            "[!] No external LAN/USB interfaces detected (listening on 0.0.0.0:{})",
            DEFAULT_PORT
        );
    } else {
        println!("Available Endpoints (Docker/WSL virtual bridges filtered out):");
        for iface in &interfaces {
            let badge = if iface.is_usb_tethering {
                "[USB TETHERING - PRIORITY 1]"
            } else {
                "[WIFI / LAN]"
            };
            println!(
                "  • {:<18} -> {}:{} {}",
                iface.name, iface.ip, DEFAULT_PORT, badge
            );
        }
    }

    let cfg = HostConfig {
        bind_port: DEFAULT_PORT,
        subframes_per_packet: if usb_mode || preset == StreamPreset::Gaming {
            1
        } else {
            2
        },
        use_test_tone,
        enable_smart_dtx: true,
    };

    let mut os_guard = VirtualSpeakerAndRadioGuard::acquire(virtual_speaker);
    if virtual_speaker && !os_guard.is_virtual_speaker_available() {
        eprintln!("[!] Warning: --virtual-speaker requested, but no virtual speaker endpoint (e.g. VB-Cable / Pulse null-sink) was available.");
    }
    let host = match HostEngine::start_with_pin(cfg, vec![], pin) {
        Ok(engine) => engine,
        Err(e) => {
            // Startup failures are operator errors (missing capture device,
            // port already bound, ...). Print a clean diagnostic and exit
            // non-zero instead of unwinding through the OS guard with a panic.
            eprintln!("Failed to start HostEngine: {}", e);
            // `exit` skips destructors, so restore the OS audio state by hand.
            drop(os_guard);
            std::process::exit(1);
        }
    };
    host.telemetry.prefer_opus.store(use_opus, Ordering::Relaxed);
    apply_host_preset_telemetry(&host.telemetry, preset);
    let beacon_encrypted = Arc::new(AtomicBool::new(pin.is_some()));
    let _beacon = DiscoveryBeacon::start_with_telemetry(
        DEFAULT_PORT,
        "CLI-AudioShare-Ultra".into(),
        Arc::clone(&beacon_encrypted),
        Arc::clone(&host.telemetry),
    );
    let _adb = AdbUsbWatcher::start(DEFAULT_PORT);
    if let Some(port) = args.web_listener {
        match host.start_web_listener(port) {
            Ok(bound_port) => {
                let display_ip = interfaces
                    .first()
                    .map(|i| i.ip.to_string())
                    .unwrap_or_else(|| "127.0.0.1".to_string());
                if let Some(url) = host.web_listener_url(&display_ip) {
                    println!("[+] WebAudio Browser Listener: {url} (port {bound_port})");
                } else {
                    eprintln!("[!] Warning: WebAudio Browser Listener bound port {bound_port} but URL/token is unavailable");
                }
            }
            Err(e) => {
                eprintln!("[!] Warning: failed to start --web-listener on port {port}: {e}");
            }
        }
    }
    println!(
        "\n[+] Preset: {} | Pacing: {:.1} ms ({} subframe/pkt) | QoS: 802.11e WMM AC_VI (0xA0) | Smart DTX: ON",
        preset.label(),
        (cfg.subframes_per_packet as f32) * 2.5,
        cfg.subframes_per_packet
    );
    println!(
        "[+] Compressed codec: {}",
        if use_opus {
            "Opus RLD (default, pure Rust, 2.5 ms lookahead)"
        } else {
            "Pure-Rust VBR (--vbr fallback, zero lookahead)"
        }
    );
    println!(
        "[+] Waiting for clients (or run `as-ultra client 127.0.0.1` in another terminal)...\n"
    );

    let mut lipsync_tracker = LipsyncSessionTracker::default();
    while !CLI_STOP.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(250));
        if CLI_STOP.load(Ordering::Acquire) {
            break;
        }
        let pkts = host.telemetry.packets_sent.load(Ordering::Relaxed);
        let bytes = host.telemetry.bytes_sent.load(Ordering::Relaxed);
        let clients = host.telemetry.active_clients_count.load(Ordering::Relaxed);
        if clients > 0 {
            os_guard.activate();
        } else {
            os_guard.deactivate();
        }
        let lipsync_ms = host.telemetry.video_lipsync_offset_ms();
        if lipsync_tracker.should_apply(lipsync_ms) {
            apply_automatic_video_lipsync_offset_ms(lipsync_ms);
        }
        let dtx = host.telemetry.dtx_silent_mode.load(Ordering::Relaxed);
        let codec = codec_mode_name(host.telemetry.active_codec_mode.load(Ordering::Relaxed));

        if latency_debug {
            let pacing_ms =
                host.telemetry.tx_packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let capture_ms =
                host.telemetry.capture_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let subframes = host
                .telemetry
                .tx_subframes_per_packet
                .load(Ordering::Relaxed);
            let bt_max = host
                .telemetry
                .max_client_bt_delay_ms
                .load(Ordering::Relaxed);
            let downstream_max = host
                .telemetry
                .max_client_downstream_delay_ms
                .load(Ordering::Relaxed);
            let room_trim = host
                .telemetry
                .manual_group_sync_trim_ms
                .load(Ordering::Relaxed);
            print!(
                "\r[HOST LATENCY] Pacing: {:.1} ms ({} × {:.1} ms) | Capture: {:.1} ms | Pipeline: {:.1} ms | Downstream max: {} ms (BT {}) | Trim: +{} ms | Clients: {} | Mode: {}   ",
                pacing_ms,
                subframes,
                SUBFRAME_MS,
                capture_ms,
                capture_ms + pacing_ms,
                downstream_max,
                bt_max,
                room_trim,
                clients,
                if dtx { "SMART-DTX" } else { codec }
            );
        } else {
            let rejected = host.telemetry.rejected_handshakes.load(Ordering::Relaxed);
            print!(
                "\r[HOST HUD] Clients: {} | TX Packets: {:<8} | Total KB: {:<8} | Mode: {:<18} | Auth Rejects: {}",
                clients,
                pkts,
                bytes / 1024,
                if dtx { "SMART-DTX (0.6kbps)" } else { codec },
                rejected
            );
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    println!("\n[*] Shutting down host cleanly...");
    if lipsync_tracker.needs_shutdown_reset() {
        audioshare_host_engine::bt_optimization::reset_video_lipsync_offset_blocking();
    }
    // Stop and drop the HostEngine, beacon, and ADB watcher BEFORE dropping
    // `os_guard` so capture never races the OS virtual sink teardown / default
    // speaker restoration.
    drop(host);
    drop(_beacon);
    drop(_adb);
    drop(os_guard);
}

fn run_client_cmd(args: &ClientArgs) {
    let latency_debug = latency_debug_from_flag_or_env(args.latency_debug);
    let pin = args.pins.last().map(|s| s.as_str());
    let preset = args.preset;
    let server_addr = args.target;

    // Loopback + legacy and randomized Android USB-tethering subnets.
    let is_usb_or_local = is_usb_subnet_ip(server_addr.ip());

    let cfg = ClientConfig {
        server_addr,
        target_buffer_subframes: if is_usb_or_local { 2.0 } else { 3.5 },
        preamp_gain_db: 0.0,
        dolby_effects: false,
    };
    let startup_opts = ClientStartupOptions {
        latency_preset: preset,
        gaming_mode_hard_lock: preset.enables_gaming_lock(),
        ..ClientStartupOptions::default()
    };

    println!("================================================================");
    println!(
        "  AudioShare Ultra Client — Connecting to {} [Preset: {}]",
        server_addr,
        preset.label()
    );
    println!("================================================================");

    let client = match ClientEngine::connect_with_options(cfg, pin, 0, startup_opts) {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("Failed to start ClientEngine: {}", e);
            std::process::exit(1);
        }
    };

    while !CLI_STOP.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(250));
        if CLI_STOP.load(Ordering::Acquire) {
            break;
        }
        let pkts = client.telemetry.packets_received.load(Ordering::Relaxed);
        let prim = client
            .telemetry
            .primary_frames_played
            .load(Ordering::Relaxed);
        let fec = client.telemetry.fec_healed_frames.load(Ordering::Relaxed);
        let plc = client
            .telemetry
            .plc_extrapolated_frames
            .load(Ordering::Relaxed);
        let drift = client.telemetry.clock_drift_ppm.load(Ordering::Relaxed);
        let dtx = client.telemetry.server_dtx_silent.load(Ordering::Relaxed);

        if latency_debug {
            let snap = client.telemetry.latency_snapshot(DESKTOP_OUTPUT_BUFFER_MS);
            print!(
                "\r[CLIENT LATENCY] Est: {:.1} ms = pkt {:.1} + FIFO {:.1} (fill {:.1}, group +{:.1}) + out {:.1} + codec {:.1} [DAC {} ms, BT {} ms] | Jitter {:.1} ms | {} | {} | RX {} | FEC {} | PLC {} | Drift {:+} ppm   ",
                snap.estimated_one_way_ms(),
                snap.packet_interval_ms,
                snap.target_buffer_ms,
                snap.buffered_audio_ms,
                snap.group_sync_extra_ms,
                snap.downstream_stage_ms(),
                snap.codec_lookahead_ms,
                snap.hardware_delay_ms,
                snap.bluetooth_delay_ms,
                snap.network_jitter_ms,
                snap.codec_name(),
                if snap.prebuffer_ready { "READY" } else { "FILLING" },
                pkts,
                fec,
                plc,
                drift
            );
        } else {
            let auth_err = client.telemetry.auth_failures.load(Ordering::Relaxed);
            print!(
                "\r[CLIENT HUD] RX Pkts: {:<7} | Primary Frames: {:<7} | FEC Healed: {:<4} | PLC: {:<4} | Drift: {:+4} ppm | Auth Err: {} | DTX: {}",
                pkts, prim, fec, plc, drift, auth_err, if dtx { "SLEEP" } else { "LIVE " }
            );
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    println!("\n[*] Shutting down client cleanly...");
}

#[cfg(test)]
fn parse_benchmark_args(args: &[String]) -> Result<BenchmarkArgs, String> {
    let mut argv = Vec::with_capacity(args.len() + 2);
    argv.push("as-ultra".to_string());
    argv.push("benchmark".to_string());
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv) {
        Ok(Cli {
            command: Some(Commands::Benchmark(parsed)),
        }) => Ok(parsed),
        Ok(_) => Err("Expected benchmark subcommand".to_string()),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Debug, Clone, Copy)]
struct OpusBenchStats {
    subframes: u16,
    elapsed: Duration,
    raw_bytes: usize,
    encoded_bytes: usize,
    decoded_frames: u32,
}

fn format_fec_recovery_summary(fec_healed: u32, unrecovered_drops: u32) -> String {
    let total = fec_healed.saturating_add(unrecovered_drops);
    if unrecovered_drops == 0 || total == 0 {
        "100% seamless recovery".to_string()
    } else {
        let pct = (f64::from(fec_healed) / f64::from(total)) * 100.0;
        format!("{pct:.1}% recovery")
    }
}

/// Pre-synthesize stereo harmonic test subframes outside the timed benchmark loop
/// so CPU timing measures pure codec + FEC overhead without `sin`/`cos` synthesis.
fn synthesize_benchmark_subframes(total_subframes: u16) -> Vec<[i16; SUBFRAME_STEREO_SAMPLES]> {
    let mut frames = Vec::with_capacity(usize::from(total_subframes));
    for seq in 0..total_subframes {
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((seq as usize * SUBFRAME_FRAMES + i) as f32) / 48_000.0;
            let l = ((t * 440.0 * 2.0 * std::f32::consts::PI).sin() * 24_000.0) as i16;
            let r = ((t * 880.0 * 2.0 * std::f32::consts::PI).cos() * 24_000.0) as i16;
            pcm_i16[i * 2] = l;
            pcm_i16[i * 2 + 1] = r;
        }
        frames.push(pcm_i16);
    }
    frames
}

fn run_opus_benchmark_pass(
    total_subframes: u16,
    stop: &AtomicBool,
) -> Result<Option<OpusBenchStats>, String> {
    if stop.load(Ordering::Acquire) {
        return Ok(None);
    }
    let mut encoder = OpusStreamEncoder::new(256)
        .ok_or_else(|| "Failed to initialize Opus RLD encoder".to_string())?;
    let mut decoder = OpusStreamDecoder::new()
        .ok_or_else(|| "Failed to initialize Opus RLD decoder".to_string())?;

    let prebuilt_subframes = synthesize_benchmark_subframes(total_subframes);

    let mut raw_bytes = 0usize;
    let mut encoded_bytes = 0usize;
    let mut decoded_frames = 0u32;
    let mut enc_buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
    let mut out_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    let start = Instant::now();
    for (seq, pcm_i16) in prebuilt_subframes.iter().enumerate() {
        if stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        let enc_len = encoder
            .encode_subframe(pcm_i16, 256, &mut enc_buf)
            .ok_or_else(|| format!("Opus RLD encode failed at subframe {seq}"))?;
        raw_bytes += SUBFRAME_STEREO_SAMPLES * 2;
        encoded_bytes += enc_len;
        if decoder.decode_subframe(&enc_buf[..enc_len], &mut out_f32) {
            decoded_frames += 1;
        }
    }
    Ok(Some(OpusBenchStats {
        subframes: total_subframes,
        elapsed: start.elapsed(),
        raw_bytes,
        encoded_bytes,
        decoded_frames,
    }))
}

/// Automated Torture Benchmark: Simulates 1,000 subframes (2.5 seconds of 48kHz stereo audio)
/// over a harsh Wi-Fi link with 10.7% random & burst packet drops and measures codec speed + recovery rate.
struct BenchmarkRunOutcome {
    exit_code: i32,
    elapsed: Duration,
    opus_elapsed: Option<Duration>,
    output: BenchmarkJsonOutput,
}

fn execute_benchmark_cmd(bench_args: BenchmarkArgs, stop: &AtomicBool) -> i32 {
    if !bench_args.json {
        println!("================================================================");
        println!("  AudioShare Ultra — Hardware & Wi-Fi Torture Benchmark");
        println!("================================================================");
    }

    let outcome = match run_benchmark_core(bench_args, stop) {
        Ok(res) => res,
        Err((err_code, msg)) => {
            eprintln!("{}", msg);
            return err_code;
        }
    };
    let (code, elapsed, opus_elapsed, out) = (
        outcome.exit_code,
        outcome.elapsed,
        outcome.opus_elapsed,
        outcome.output,
    );

    if bench_args.json {
        match serde_json::to_string_pretty(&out) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("Failed to serialize benchmark JSON: {}", e);
                return 1;
            }
        }
        return code;
    }

    println!("  • Total Audio Processed     : 2,500 ms (1,000 x 2.5ms subframes)");
    println!(
        "  • Total CPU Time (Enc+Dec)  : {:.2?} ({:.2?} per 2.5ms frame!)",
        elapsed,
        elapsed / out.subframes as u32
    );
    println!("  • Codec Lookahead Delay     : 0.00 ms (Causal 2nd-Order LPC)");
    println!(
        "  • Lossless Size Reduction   : {:.1}% smaller than Raw PCM16 ({} KB -> {} KB)",
        out.size_reduction_pct,
        out.raw_bytes / 1024,
        out.compressed_bytes / 1024
    );
    println!(
        "  • Simulated Wi-Fi Drops     : {} dropped packets",
        out.simulated_drops
    );
    println!(
        "  • Lossless Frames Played    : {} frames (bit-exact)",
        out.lossless_played
    );
    println!(
        "  • Healed by [N-1]/[N-2] FEC : {} frames ({})",
        out.fec_healed, out.recovery_summary
    );
    println!(
        "  • Audible Dropouts/Clicks   : {} dropouts",
        out.unrecovered_drops
    );
    if let Some(ref opus) = out.opus {
        println!("----------------------------------------------------------------");
        println!("  Opus RLD Codec Benchmark (256 kbps, 2.5 ms CELT Restricted-Low-Delay)");
        println!(
            "  • Opus CPU Time (Enc+Dec)   : {:.2?} ({:.1} µs per 2.5ms frame)",
            opus_elapsed.unwrap_or_default(),
            opus.cpu_us_per_frame
        );
        println!("  • Opus Codec Lookahead      : 2.50 ms (CELT RLD)");
        println!(
            "  • Opus Size Reduction       : {:.1}% smaller than Raw PCM16 ({} KB -> {} KB)",
            opus.size_reduction_pct,
            opus.raw_bytes / 1024,
            opus.encoded_bytes / 1024
        );
        println!(
            "  • Opus Decoded Frames       : {}/{}",
            opus.decoded_frames, opus.subframes
        );
        if !opus.passed {
            eprintln!(
                "Benchmark failed: Opus decoded only {}/{} frames",
                opus.decoded_frames, opus.subframes
            );
        }
    }
    println!("================================================================");
    if out.unrecovered_drops != 0 {
        eprintln!(
            "  [FAIL] Zero audible dropouts SLA violated: {} unrecovered dropouts.",
            out.unrecovered_drops
        );
    } else if code == 0 {
        println!("  [PASS] All Hard Real-Time & Zero-Jitter SLAs Verified!");
    }
    code
}

fn run_benchmark_core(
    bench_args: BenchmarkArgs,
    stop: &AtomicBool,
) -> Result<BenchmarkRunOutcome, (i32, String)> {
    if stop.load(Ordering::Acquire) {
        return Err((130, "\n[*] Benchmark interrupted.".to_string()));
    }

    let total_subframes = 1_000u16;
    let prebuilt_subframes = synthesize_benchmark_subframes(total_subframes);
    let mut sequencer = ZeroJitterSequencer::new();

    let mut total_raw_bytes = 0usize;
    let mut total_compressed_bytes = 0usize;
    let mut fec_n1_buf = [0u8; ADPCM_FEC_BYTES];
    let mut fec_n2_buf = [0u8; ADPCM_FEC_BYTES];

    let mut simulated_network_drops = 0u32;
    let start_time = Instant::now();

    let mut lossless_played = 0u32;
    let mut fec_healed = 0u32;
    let mut unrecovered_drops = 0u32;
    let mut out_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut next_play_seq: u16 = 0;

    for (seq_idx, pcm_i16) in prebuilt_subframes.iter().enumerate() {
        let seq = seq_idx as u16;
        if stop.load(Ordering::Acquire) {
            return Err((130, "\n[*] Benchmark interrupted.".to_string()));
        }

        let mut enc_lossless = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let enc_len = encode_lossless_subframe(pcm_i16, &mut enc_lossless);
        total_raw_bytes += SUBFRAME_STEREO_SAMPLES * 2;
        total_compressed_bytes += enc_len;

        // Simulate a 10.7% bursty Wi-Fi drop rate (drops 1 or 2 consecutive packets every 15 packets)
        let is_dropped = (seq % 15 == 7) || (seq % 23 == 11);
        if is_dropped {
            simulated_network_drops += 1;
        } else {
            // Packet arrived! First heal [N-1] and [N-2] if they were dropped
            if seq >= 1 {
                let mut f1 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                decode_fec_subframe_to_f32(&fec_n1_buf, &mut f1);
                sequencer.try_heal_with_fec(seq - 1, &f1);
            }
            if seq >= 2 {
                let mut f2 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                decode_fec_subframe_to_f32(&fec_n2_buf, &mut f2);
                sequencer.try_heal_with_fec(seq - 2, &f2);
            }

            // Decode primary lossless subframe
            let mut dec_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
            decode_lossless_subframe(&enc_lossless[..enc_len], &mut dec_i16).unwrap();
            let mut dec_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for (dst, &s) in dec_f32.iter_mut().zip(dec_i16.iter()) {
                *dst = (s as f32) / 32768.0;
            }
            sequencer.push_primary(seq, &dec_f32);
        }

        // Update sliding FEC history for next packet
        fec_n2_buf = fec_n1_buf;
        encode_fec_subframe(pcm_i16, &mut fec_n1_buf);

        // Real-time playback: consume frames once they are two subframes behind
        // the newest arrival, giving [N-1]/[N-2] FEC a chance to heal losses.
        while next_play_seq + 2 <= seq {
            match sequencer.pop_next(next_play_seq, &mut out_f32) {
                STATUS_PRIMARY_LOSSLESS => lossless_played += 1,
                STATUS_HEALED_BY_FEC => fec_healed += 1,
                _ => unrecovered_drops += 1,
            }
            next_play_seq = next_play_seq.wrapping_add(1);
        }
    }

    // Drain the final two subframes after the FEC window has closed.
    while next_play_seq < total_subframes {
        match sequencer.pop_next(next_play_seq, &mut out_f32) {
            STATUS_PRIMARY_LOSSLESS => lossless_played += 1,
            STATUS_HEALED_BY_FEC => fec_healed += 1,
            _ => unrecovered_drops += 1,
        }
        next_play_seq = next_play_seq.wrapping_add(1);
    }

    let elapsed = start_time.elapsed();
    let cpu_time_us = elapsed.as_secs_f64() * 1_000_000.0;
    let cpu_us_per_frame = cpu_time_us / f64::from(total_subframes);
    let ratio = 100.0 * (1.0 - (total_compressed_bytes as f64) / (total_raw_bytes as f64));
    let recovery_summary = format_fec_recovery_summary(fec_healed, unrecovered_drops);

    let mut opus_elapsed = None;
    let mut opus_json = None;
    let mut opus_ok = true;
    if bench_args.include_opus {
        match run_opus_benchmark_pass(total_subframes, stop) {
            Ok(None) => {
                return Err((130, "\n[*] Benchmark interrupted.".to_string()));
            }
            Ok(Some(stats)) => {
                let opus_ratio =
                    100.0 * (1.0 - (stats.encoded_bytes as f64) / (stats.raw_bytes as f64));
                let opus_cpu_us = stats.elapsed.as_secs_f64() * 1_000_000.0;
                let us_per_frame = opus_cpu_us / f64::from(stats.subframes.max(1));
                let passed = stats.decoded_frames == u32::from(stats.subframes);
                opus_ok = passed;
                opus_elapsed = Some(stats.elapsed);
                opus_json = Some(OpusBenchmarkJson {
                    subframes: stats.subframes,
                    cpu_time_us: opus_cpu_us,
                    cpu_us_per_frame: us_per_frame,
                    lookahead_ms: 2.5,
                    raw_bytes: stats.raw_bytes,
                    encoded_bytes: stats.encoded_bytes,
                    size_reduction_pct: opus_ratio,
                    decoded_frames: stats.decoded_frames,
                    passed,
                });
            }
            Err(e) => {
                return Err((1, format!("Opus benchmark failed: {}", e)));
            }
        }
    }

    let passed = unrecovered_drops == 0 && opus_ok;
    let out = BenchmarkJsonOutput {
        status: if passed { "pass" } else { "fail" },
        subframes: total_subframes,
        audio_ms: f64::from(total_subframes) * f64::from(SUBFRAME_MS),
        cpu_time_us,
        cpu_us_per_frame,
        lookahead_ms: 0.0,
        raw_bytes: total_raw_bytes,
        compressed_bytes: total_compressed_bytes,
        size_reduction_pct: ratio,
        simulated_drops: simulated_network_drops,
        lossless_played,
        fec_healed,
        unrecovered_drops,
        recovery_summary,
        opus: opus_json,
    };
    Ok(BenchmarkRunOutcome {
        exit_code: if passed { 0 } else { 1 },
        elapsed,
        opus_elapsed,
        output: out,
    })
}

#[cfg(test)]
fn run_wifi_torture_benchmark_with_stop(args: &[String], stop: &AtomicBool) -> i32 {
    if has_help_flag(args) {
        print_usage();
        return 0;
    }
    let bench_args = match parse_benchmark_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("Error: {}", e);
            print_usage();
            return 2;
        }
    };
    execute_benchmark_cmd(bench_args, stop)
}

struct SoakReport {
    dac_underruns: u64,
    resync_stops: u64,
    plc_frames: u64,
    locked_ppm: i32,
    played_real: u64,
}

/// Deterministic end-to-end soak simulator exercising real ChaCha20 wire packing,
/// LPC/Opus codec, ZeroJitterSequencer, bidirectional ClockDriftResampler,
/// BurstDecouplerRing (192-frame Android HAL pulls), and TruePeakLimiter under
/// crystal drift + bursty Wi-Fi jitter + packet drops.
#[cfg(test)]
fn execute_network_soak(
    duration_secs: u32,
    drift_ppm: i32,
    loss_pct: u32,
    use_opus: bool,
) -> SoakReport {
    execute_network_soak_with_stop(duration_secs, drift_ppm, loss_pct, use_opus, &CLI_STOP)
}

fn execute_network_soak_with_stop(
    duration_secs: u32,
    drift_ppm: i32,
    loss_pct: u32,
    use_opus: bool,
    stop: &AtomicBool,
) -> SoakReport {
    let key = SessionKey::from_pin("4829");
    let mut sequencer = ZeroJitterSequencer::new();
    let mut resampler = ClockDriftResampler::new();
    let ring = BurstDecouplerRing::new();
    let mut limiter = TruePeakLimiter::new(0.0);
    let mut opus_enc = use_opus.then(|| OpusStreamEncoder::new(256).expect("opus enc"));
    let mut opus_dec = use_opus.then(|| OpusStreamDecoder::new().expect("opus dec"));

    let pkt_subframes = 2usize; // 5 ms Wi-Fi packets
    let hal_burst_frames = 192usize; // 4.0 ms Android AAudio burst
    let hal_burst_samples = hal_burst_frames * 2;
    let target_subframes = 8.0f32; // 20 ms 2.4 GHz cushion
    let fifo_wm = resampler.subframes_to_samples(target_subframes as usize);
    let plc_wm = hal_burst_samples;
    let clock_setpoint =
        (resampler.samples_to_subframes(fifo_wm) - 0.5 * resampler.samples_to_subframes(hal_burst_samples))
            .max(1.0);

    let clamped_drift = drift_ppm.clamp(-500_000, 500_000);
    let host_pkt_period_ms = (pkt_subframes as f64 * 2.5) / (1.0 + (clamped_drift as f64) * 1e-6);
    let hal_period_ms = 4.0f64;

    let mut t = 0.0f64;
    let mut next_tx = host_pkt_period_ms;
    let mut next_hal = hal_period_ms;
    let mut next_clock_tick = 2.5f64;
    let mut rng = 0xDEAD_BEEFu32;
    let mut next_rand = || -> u32 {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng
    };

    let mut in_flight: Vec<(f64, Vec<u8>)> = Vec::new();
    let mut tx_seq = 0u16;
    let mut fec_n1 = [0u8; ADPCM_FEC_BYTES];
    let mut fec_n2 = [0u8; ADPCM_FEC_BYTES];
    let mut has_fec = 0u8;
    let mut prebuffer_ready = false;
    let mut next_play_seq = 0u16;
    let mut latest_rx_seq = 0u16;
    let mut initialized = false;
    let mut dither_rng = 1u32;
    let mut resampled = [0.0f32; 512];

    let mut report = SoakReport {
        dac_underruns: 0,
        resync_stops: 0,
        plc_frames: 0,
        locked_ppm: 0,
        played_real: 0,
    };

    let end_ms = (duration_secs as f64) * 1000.0;
    while t < end_ms && !stop.load(Ordering::Acquire) {
        let next_arr = in_flight.iter().map(|(at, _)| *at).fold(f64::MAX, f64::min);
        t = next_tx.min(next_hal).min(next_clock_tick).min(next_arr);

        if (t - next_tx).abs() < 1e-9 {
            let mut bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 2 + 4];
            let mut cursor = 0usize;
            let base_seq = tx_seq;
            let prev_n1 = fec_n1;
            let prev_n2 = fec_n2;
            let prev_has = has_fec;
            for _ in 0..pkt_subframes {
                let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
                for i in 0..SUBFRAME_FRAMES {
                    let ph = ((tx_seq as usize * SUBFRAME_FRAMES + i) as f32) * std::f32::consts::TAU * 440.0 / 48_000.0;
                    pcm[i * 2] = (ph.sin() * 18_000.0) as i16;
                    pcm[i * 2 + 1] = ((ph + 0.3).sin() * 18_000.0) as i16;
                }
                let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len = if let Some(ref mut op) = opus_enc {
                    op.encode_subframe(&pcm, 256, &mut enc[..MAX_OPUS_SUBFRAME_BYTES]).unwrap()
                } else {
                    fec_n2 = fec_n1;
                    encode_fec_subframe(&pcm, &mut fec_n1);
                    has_fec = (has_fec + 1).min(2);
                    encode_lossless_subframe(&pcm, &mut enc)
                };
                bundle[cursor..cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
                cursor += 2;
                bundle[cursor..cursor + len].copy_from_slice(&enc[..len]);
                cursor += len;
                tx_seq = tx_seq.wrapping_add(1);
            }
            let hdr = WireHeader {
                mode: if use_opus { CodecMode::OpusRld } else { CodecMode::StudioLosslessLpc },
                subframe_count: pkt_subframes as u8,
                encrypted: true,
                sequence: base_seq,
                tx_timestamp_us: (t * 1000.0) as u32,
                primary_len: 0,
                fec_n1_len: 0,
                fec_n2_len: 0,
                host_volume: 100,
                stream_id: 0,
                header_crc16: 0,
            };
            let mut dgram = [0u8; audioshare_protocol::MAX_SAFE_UDP_PAYLOAD];
            let f1 = if !use_opus && prev_has >= 1 { &prev_n1[..] } else { &[] };
            let f2 = if !use_opus && prev_has >= 2 { &prev_n2[..] } else { &[] };
            let pkt_len = pack_datagram_with_key(hdr, &bundle[..cursor], f1, f2, Some(&key), &mut dgram).unwrap();
            if (next_rand() % 100) >= loss_pct {
                // 92% normal Wi-Fi (0.5-3.5 ms), 8% jitter burst (4-14 ms)
                let r = next_rand() % 100;
                let delay = if r < 92 { 0.5 + ((next_rand() % 30) as f64) * 0.1 } else { 4.0 + ((next_rand() % 100) as f64) * 0.1 };
                in_flight.push((t + delay, dgram[..pkt_len].to_vec()));
            }
            next_tx += host_pkt_period_ms;
        }

        let mut arrived = Vec::new();
        in_flight.retain(|item| {
            if item.0 <= t + 1e-9 {
                arrived.push(item.1.clone());
                false
            } else {
                true
            }
        });
        for mut raw in arrived {
            if let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut raw, Some(&key)) {
                let base = parsed.header.sequence;
                if !initialized {
                    next_play_seq = base;
                    latest_rx_seq = base;
                    initialized = true;
                }
                let delta = base.wrapping_sub(next_play_seq) as i16;
                if !(-32..=48).contains(&delta) {
                    report.resync_stops += 1;
                    sequencer.reset();
                    if use_opus {
                        opus_dec = OpusStreamDecoder::new();
                    }
                    next_play_seq = base;
                    latest_rx_seq = base;
                    prebuffer_ready = false;
                }
                if !use_opus {
                    if !parsed.fec_n1_payload.is_empty() && sequencer.is_slot_missing(base.wrapping_sub(1)) {
                        let mut f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                        if decode_fec_subframe_to_f32(parsed.fec_n1_payload, &mut f) {
                            sequencer.try_heal_with_fec(base.wrapping_sub(1), &f);
                        }
                    }
                    if !parsed.fec_n2_payload.is_empty() && sequencer.is_slot_missing(base.wrapping_sub(2)) {
                        let mut f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                        if decode_fec_subframe_to_f32(parsed.fec_n2_payload, &mut f) {
                            sequencer.try_heal_with_fec(base.wrapping_sub(2), &f);
                        }
                    }
                }
                let mut c = 0usize;
                for idx in 0..parsed.header.subframe_count as u16 {
                    let sub_len = u16::from_be_bytes([parsed.primary_payload[c], parsed.primary_payload[c + 1]]) as usize;
                    c += 2;
                    let s = base.wrapping_add(idx);
                    if (s.wrapping_sub(next_play_seq) as i16) >= 0 && !sequencer.has_primary(s) {
                        let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                        let ok = if let Some(ref mut dec) = opus_dec {
                            dec.decode_subframe_with_plc(s, &parsed.primary_payload[c..c + sub_len], &mut pcm_f32, |ms, plc| {
                                if (ms.wrapping_sub(next_play_seq) as i16) >= 0 && sequencer.is_slot_missing(ms) {
                                    sequencer.try_heal_with_fec(ms, plc);
                                }
                            })
                        } else {
                            let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
                            if decode_lossless_subframe(&parsed.primary_payload[c..c + sub_len], &mut pcm_i16).is_ok() {
                                for (d, &v) in pcm_f32.iter_mut().zip(pcm_i16.iter()) {
                                    *d = (v as f32) * (1.0 / 32768.0);
                                }
                                true
                            } else {
                                false
                            }
                        };
                        if ok {
                            sequencer.push_primary(s, &pcm_f32);
                            if (s.wrapping_sub(latest_rx_seq) as i16) > 0 {
                                latest_rx_seq = s;
                            }
                        }
                    }
                    c += sub_len;
                }
            }
        }

        if (t - next_hal).abs() < 1e-9 {
            if prebuffer_ready {
                let mut hal_out = [0.0f32; 384];
                if !ring.pop_exact_or_dither(&mut hal_out, &mut dither_rng) {
                    report.dac_underruns += 1;
                }
            }
            next_hal += hal_period_ms;
        }

        if initialized && !prebuffer_ready {
            let net = (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16).max(0) as f32;
            if net + resampler.samples_to_subframes(ring.available_samples()) >= target_subframes {
                prebuffer_ready = true;
            }
        }

        while initialized && prebuffer_ready && ring.available_samples() < fifo_wm {
            let missing = sequencer.is_slot_missing(next_play_seq);
            let md = latest_rx_seq.wrapping_sub(next_play_seq) as i16;
            if missing && md < 4 && ring.available_samples() >= plc_wm {
                break;
            }
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let st = sequencer.pop_next(next_play_seq, &mut frame);
            next_play_seq = next_play_seq.wrapping_add(1);
            if st == STATUS_PRIMARY_LOSSLESS || st == STATUS_HEALED_BY_FEC {
                report.played_real += 1;
            } else {
                report.plc_frames += 1;
            }
            limiter.process_in_place(&mut frame);
            let n = resampler.process(&frame, &mut resampled);
            ring.push_samples(&resampled[..n * 2]);
            if st != STATUS_PRIMARY_LOSSLESS && st != STATUS_HEALED_BY_FEC {
                break;
            }
        }

        if (t - next_clock_tick).abs() < 1e-9 {
            if initialized && prebuffer_ready {
                let net = (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16).max(0) as f32;
                let fifo = resampler.samples_to_subframes(ring.available_samples());
                resampler.update_clock_loop(net + fifo, clock_setpoint);
                report.locked_ppm = (((resampler.ratio / resampler.base_ratio) - 1.0) * 1_000_000.0) as i32;
            }
            next_clock_tick += 2.5;
        }
    }
    report
}

#[cfg(test)]
fn parse_soak_args(args: &[String]) -> Result<SoakArgs, String> {
    let mut argv = Vec::with_capacity(args.len() + 2);
    argv.push("as-ultra".to_string());
    argv.push("soak".to_string());
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv) {
        Ok(Cli {
            command: Some(Commands::Soak(parsed)),
        }) => Ok(parsed),
        Ok(_) => Err("Expected soak subcommand".to_string()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
fn parse_discover_args(args: &[String]) -> Result<DiscoverArgs, String> {
    let mut argv = Vec::with_capacity(args.len() + 2);
    argv.push("as-ultra".to_string());
    argv.push("discover".to_string());
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv) {
        Ok(Cli {
            command: Some(Commands::Discover(parsed)),
        }) => Ok(parsed),
        Ok(_) => Err("Expected discover subcommand".to_string()),
        Err(e) => Err(e.to_string()),
    }
}

fn execute_soak_cmd(soak: SoakArgs, stop: &AtomicBool) -> i32 {
    let (code, json_out) = run_soak_core(soak, stop);
    if code == 130 {
        eprintln!("\n[*] Soak test interrupted.");
        return 130;
    }
    if let Some(out) = json_out {
        if soak.json {
            match serde_json::to_string_pretty(&out) {
                Ok(text) => println!("{text}"),
                Err(e) => {
                    eprintln!("Failed to serialize soak JSON: {}", e);
                    return 1;
                }
            }
        } else {
            println!(
                "[SOAK {}s | drift {:+}ppm | loss {}% | {}] played={} | PLC={} | resync_stops={} | dac_underruns={} | locked={:+}ppm",
                out.seconds,
                out.drift_ppm,
                out.loss_pct,
                out.codec,
                out.played_real,
                out.plc_frames,
                out.resync_stops,
                out.dac_underruns,
                out.locked_ppm
            );
            if let Some(ref reason) = out.failure_reason {
                eprintln!("[FAIL] Soak SLA violated: {}", reason);
            }
        }
    }
    code
}

fn run_soak_core(soak: SoakArgs, stop: &AtomicBool) -> (i32, Option<SoakJsonOutput>) {
    let r = execute_network_soak_with_stop(
        soak.seconds,
        soak.drift_ppm,
        soak.loss_pct,
        soak.use_opus,
        stop,
    );
    if stop.load(Ordering::Acquire) {
        return (130, None);
    }
    let failure_reason = soak_sla_failure(&r);
    let passed = failure_reason.is_none();
    let out = SoakJsonOutput {
        status: if passed { "pass" } else { "fail" },
        seconds: soak.seconds,
        drift_ppm: soak.drift_ppm,
        loss_pct: soak.loss_pct,
        codec: if soak.use_opus { "Opus" } else { "LPC+FEC" },
        played_real: r.played_real,
        plc_frames: r.plc_frames,
        resync_stops: r.resync_stops,
        dac_underruns: r.dac_underruns,
        locked_ppm: r.locked_ppm,
        failure_reason,
    };
    (if passed { 0 } else { 1 }, Some(out))
}

#[cfg(test)]
fn run_soak_cli_with_stop(args: &[String], stop: &AtomicBool) -> i32 {
    if has_help_flag(args) {
        print_usage();
        return 0;
    }
    let soak = match parse_soak_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("Error: {}", e);
            print_usage();
            return 2;
        }
    };
    execute_soak_cmd(soak, stop)
}

fn execute_discover_cmd(args: DiscoverArgs, stop: &AtomicBool) -> i32 {
    if stop.load(Ordering::Acquire) {
        eprintln!("\n[*] Discovery interrupted.");
        return 130;
    }
    let scanner = DiscoveryScanner::start();
    let deadline = Instant::now() + Duration::from_millis(args.timeout_ms);
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) {
            drop(scanner);
            eprintln!("\n[*] Discovery interrupted.");
            return 130;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
    let hosts: Vec<DiscoveredHostJson> = scanner
        .discovered_hosts()
        .into_iter()
        .map(|h| {
            let mac = scanner.discovered_host_mac(h.addr);
            DiscoveredHostJson::from_host(&h, mac)
        })
        .collect();
    drop(scanner);

    let out = DiscoverJsonOutput {
        port: DISCOVERY_PORT,
        timeout_ms: args.timeout_ms,
        hosts,
    };
    if args.json {
        match serde_json::to_string_pretty(&out) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("Failed to serialize discover JSON: {}", e);
                return 1;
            }
        }
    } else if out.hosts.is_empty() {
        println!(
            "No AudioShare Ultra hosts discovered on UDP port {} ({} ms).",
            out.port, out.timeout_ms
        );
    } else {
        println!(
            "Discovered {} AudioShare Ultra host(s) on UDP port {} ({} ms):",
            out.hosts.len(),
            out.port,
            out.timeout_ms
        );
        for h in &out.hosts {
            let link = if h.is_usb { "USB" } else { "LAN" };
            let enc = if h.encrypted { "PIN" } else { "OPEN" };
            let mac = h.mac.as_deref().unwrap_or("-");
            println!(
                "  • {} ({}) [{} | {} | MAC: {}]",
                h.hostname, h.addr, link, enc, mac
            );
        }
    }
    0
}

fn run_sonar_core(args: SonarArgs) -> (i32, SonarJsonOutput) {
    const SAMPLE_RATE: u32 = 48_000;
    const MIN_CONFIDENCE: f32 = 0.35;

    let mut chirp_stereo = [0.0f32; 240];
    LatencySonar::inject_chirp(&mut chirp_stereo);

    let delay_samples = (args.delay_ms * SAMPLE_RATE as f32 / 1000.0).round() as usize;
    let total_len = (((args.delay_ms + 50.0) * SAMPLE_RATE as f32 / 1000.0).ceil() as usize)
        .max(12_000)
        .max(delay_samples + 240);

    let mut session = SonarCalibrationSession::new(MIN_CONFIDENCE);
    let mut ping_estimates_ms = Vec::with_capacity(args.pings);
    let mut buf = vec![0.0f32; total_len];

    for ping in 0..args.pings {
        let mut rng = 0xA513_0001u32.wrapping_add((ping as u32).wrapping_mul(0x9E37_79B9));
        for s in &mut buf {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let noise_unit = (rng as f32 / u32::MAX as f32) * 2.0 - 1.0;
            *s = noise_unit * args.noise;
        }
        for i in 0..120 {
            let idx = delay_samples + i;
            if idx < total_len {
                buf[idx] += chirp_stereo[i * 2];
            }
        }
        if let Some(est) = LatencySonar::estimate_chirp_lag_mono(&buf, SAMPLE_RATE, MIN_CONFIDENCE)
        {
            if session.record_estimate(est) {
                ping_estimates_ms.push(est.lag_ms);
            }
        }
    }

    let calibrated_lag_ms = session.calibrated_lag_ms();
    let error_ms = calibrated_lag_ms.map(|c| (c - args.delay_ms).abs());
    let delay_trim_ms = session.recommended_delay_trim_ms(0.0);
    let pings_accepted = session.sample_count();
    let passed = pings_accepted > 0 && error_ms.map(|e| e < 0.5).unwrap_or(false);

    let out = SonarJsonOutput {
        status: if passed { "pass" } else { "fail" },
        target_delay_ms: args.delay_ms,
        pings_requested: args.pings,
        pings_accepted,
        noise_amp: args.noise,
        calibrated_lag_ms,
        error_ms,
        delay_trim_ms,
        ping_estimates_ms,
    };
    (if passed { 0 } else { 1 }, out)
}

fn execute_sonar_cmd(args: SonarArgs) -> i32 {
    let (code, out) = run_sonar_core(args);
    if args.json {
        match serde_json::to_string_pretty(&out) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("Failed to serialize sonar JSON: {}", e);
                return 1;
            }
        }
        return code;
    }

    match (out.calibrated_lag_ms, out.error_ms, out.delay_trim_ms) {
        (Some(cal), Some(err), Some(trim)) => {
            println!(
                "[SONAR {}] target={:.2} ms | calibrated={:.2} ms | error={:.3} ms | trim={:+} ms | pings={}/{} | noise={:.4}",
                out.status.to_uppercase(),
                out.target_delay_ms,
                cal,
                err,
                trim,
                out.pings_accepted,
                out.pings_requested,
                out.noise_amp
            );
        }
        _ => {
            eprintln!(
                "[SONAR FAIL] target={:.2} ms | pings={}/{} | noise={:.4} — insufficient chirp lock",
                out.target_delay_ms, out.pings_accepted, out.pings_requested, out.noise_amp
            );
        }
    }
    code
}

fn soak_sla_failure(r: &SoakReport) -> Option<String> {
    if r.played_real == 0 || r.dac_underruns != 0 || r.resync_stops != 0 {
        Some(format!(
            "played_real={}, dac_underruns={}, resync_stops={}",
            r.played_real, r.dac_underruns, r.resync_stops
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn test_latency_debug_flag_aliases() {
        assert!(has_latency_debug_flag(&args(&["--latency-debug"])));
        assert!(has_latency_debug_flag(&args(&["--debug"])));
        assert!(!has_latency_debug_flag(&args(&["192.168.1.5"])));
    }

    #[test]
    fn test_client_target_skips_flags() {
        assert_eq!(
            client_target(&args(&["--latency-debug", "192.168.1.5"])),
            "192.168.1.5"
        );
        assert_eq!(
            client_target(&args(&["192.168.1.5", "--debug"])),
            "192.168.1.5"
        );
        assert_eq!(client_target(&[]), "127.0.0.1:65530");
    }

    #[test]
    fn test_client_target_port_formatting() {
        assert_eq!(
            parse_client_target("192.168.1.5"),
            Ok(SocketAddr::from(([192, 168, 1, 5], DEFAULT_PORT)))
        );
        assert_eq!(
            parse_client_target("192.168.1.5:5000"),
            Ok(SocketAddr::from(([192, 168, 1, 5], 5000)))
        );
    }

    #[test]
    fn test_client_target_accepts_bare_and_bracketed_ipv6() {
        // A bare IPv6 address contains ':' but is not an address:port pair.
        assert_eq!(
            parse_client_target("fe80::1"),
            Ok(SocketAddr::new("fe80::1".parse().unwrap(), DEFAULT_PORT))
        );
        assert_eq!(
            parse_client_target("[fe80::1]:5000"),
            Ok(SocketAddr::new("fe80::1".parse().unwrap(), 5000))
        );
        assert_eq!(
            parse_client_target("::1"),
            Ok(SocketAddr::new("::1".parse().unwrap(), DEFAULT_PORT))
        );
        assert!(parse_client_target("not-an-ip").is_err());
    }

    #[test]
    fn test_client_target_rejects_port_zero() {
        assert!(parse_client_target("192.168.1.5:0").is_err());
        assert!(parse_client_target("127.0.0.1:0").is_err());
        assert!(parse_client_target("[::1]:0").is_err());
        assert!(parse_client_target("[fe80::1]:0").is_err());

        let err_v4 = resolve_client_target_for_cli(&args(&["192.168.1.5:0"]))
            .expect_err("IPv4 :0 must be rejected with CLI usage exit code 2");
        assert_eq!(err_v4.0, 2);

        let err_v6 = resolve_client_target_for_cli(&args(&["[::1]:0"]))
            .expect_err("IPv6 [::1]:0 must be rejected with CLI usage exit code 2");
        assert_eq!(err_v6.0, 2);
    }

    #[test]
    fn test_host_flag_parsing() {
        let test_args = args(&["--test-tone", "--usb", "--vbr", "--virtual-speaker", "--latency-debug"]);
        assert!(test_args.iter().any(|a| a == "--test-tone"));
        assert!(test_args.iter().any(|a| a == "--usb"));
        assert!(test_args.iter().any(|a| a == "--vbr"));
        assert!(test_args.iter().any(|a| a == "--virtual-speaker"));
        assert!(latency_debug_enabled(&test_args));

        let plain_args = args(&[]);
        assert!(!plain_args.iter().any(|a| a == "--test-tone"));
        assert!(!plain_args.iter().any(|a| a == "--usb"));
        assert!(!plain_args.iter().any(|a| a == "--vbr"));
        assert!(!plain_args.iter().any(|a| a == "--virtual-speaker"));
        assert!(!has_latency_debug_flag(&plain_args));
    }

    #[test]
    fn test_pin_flag_parsing_and_client_target_skips_pin_value() {
        let pin_first = args(&["--pin", "4829", "192.168.1.5"]);
        assert_eq!(flag_value(&pin_first, "--pin"), Some("4829"));
        assert!(!has_missing_pin_value(&pin_first));
        assert_eq!(client_target(&pin_first), "192.168.1.5");

        let eq_pin = args(&["--pin=4829", "192.168.1.5"]);
        assert_eq!(flag_value(&eq_pin, "--pin"), Some("4829"));
        assert!(!has_missing_pin_value(&eq_pin));
        assert_eq!(client_target(&eq_pin), "192.168.1.5");

        let missing_pin = args(&["--pin", "--test-tone"]);
        assert!(has_missing_pin_value(&missing_pin));
        assert!(has_missing_pin_value(&args(&["--pin"])));
        assert!(has_missing_pin_value(&args(&["--pin="])));

        let addr_first = args(&["192.168.1.5", "--pin", "1234"]);
        assert_eq!(flag_value(&addr_first, "--pin"), Some("1234"));
        assert_eq!(client_target(&addr_first), "192.168.1.5");

        assert_eq!(flag_value(&args(&["--vbr"]), "--pin"), None);
        assert!(!has_missing_pin_value(&args(&["--vbr"])));
    }

    #[test]
    fn test_has_missing_pin_value_checks_every_occurrence() {
        assert!(has_missing_pin_value(&args(&["--pin", "4829", "--pin"])));
        assert!(has_missing_pin_value(&args(&["--pin=", "--pin", "4829"])));
        assert!(has_missing_pin_value(&args(&["--pin", "--test-tone", "--pin", "4829"])));
        assert!(!has_missing_pin_value(&args(&["--pin", "4829", "--pin=9999"])));
    }

    #[test]
    fn test_validate_host_args_rejects_unknown_flags() {
        assert!(validate_host_args(&args(&[
            "--test-tone",
            "--usb",
            "--vbr",
            "--virtual-speaker",
            "--latency-debug",
            "--pin",
            "4829"
        ]))
        .is_ok());
        assert!(validate_host_args(&args(&["--pin=4829"])).is_ok());
        assert!(validate_host_args(&args(&["--pni", "4829"])).is_err());
        assert!(validate_host_args(&args(&["--pin", "--usb"])).is_err());
        assert!(validate_host_args(&args(&["extra-positional"])).is_err());
    }

    #[test]
    fn test_validate_client_args_rejects_unknown_flags_and_extra_args() {
        assert!(validate_client_args(&args(&["192.168.1.5", "--pin", "4829"])).is_ok());
        assert!(validate_client_args(&args(&["--pin=4829", "192.168.1.5", "--debug"])).is_ok());
        assert!(validate_client_args(&args(&["192.168.1.5", "--pni", "4829"])).is_err());
        assert!(validate_client_args(&args(&["192.168.1.5", "4829"])).is_err());
        assert!(validate_client_args(&args(&["192.168.1.5", "--pin"])).is_err());
    }

    #[test]
    fn test_parse_soak_args_strict_validation() {
        assert_eq!(
            parse_soak_args(&args(&[])),
            Ok(SoakArgs {
                seconds: 60,
                drift_ppm: -200,
                loss_pct: 3,
                use_opus: false,
                json: false,
            })
        );
        assert_eq!(
            parse_soak_args(&args(&[
                "--seconds",
                "30",
                "--drift-ppm=-150",
                "--loss-pct",
                "5",
                "--opus"
            ])),
            Ok(SoakArgs {
                seconds: 30,
                drift_ppm: -150,
                loss_pct: 5,
                use_opus: true,
                json: false,
            })
        );
        assert!(parse_soak_args(&args(&["--unknown"])).is_err());
        assert!(parse_soak_args(&args(&["--seconds", "abc"])).is_err());
        assert!(parse_soak_args(&args(&["--seconds"])).is_err());
        assert!(parse_soak_args(&args(&["--loss-pct", "101"])).is_err());
    }

    #[test]
    fn test_has_help_flag_handles_pin_help() {
        assert!(has_help_flag(&args(&["--pin", "help"])));
        assert!(has_help_flag(&args(&["--pin", "-h"])));
        assert!(has_help_flag(&args(&["--pin", "--help"])));
        assert!(has_help_flag(&args(&["--pin=help"])));
        assert!(!has_help_flag(&args(&["--pin", "4829", "--usb"])));
    }

    #[test]
    fn test_network_soak_smoke() {
        for &(drift, use_opus) in &[(-200, false), (200, true)] {
            let r = execute_network_soak(20, drift, 2, use_opus);
            assert_eq!(r.dac_underruns, 0, "underrun at drift={drift} opus={use_opus}");
            assert_eq!(r.resync_stops, 0, "resync stop at drift={drift} opus={use_opus}");
            // The clock controller must move in the correct direction; the old
            // windowed-min implementation pinned negative drift at 0 ppm.
            assert_eq!(
                r.locked_ppm.signum(),
                drift.signum(),
                "clock tracked the wrong direction at drift={drift}: {}",
                r.locked_ppm
            );
            assert!(r.locked_ppm.abs() > 50, "clock did not engage: {}", r.locked_ppm);
        }
    }

    #[test]
    // 180 s x4 is simulated time in a deterministic event-driven harness;
    // the whole soak completes in ~7 s, so keep it in the normal CI suite.
    fn test_end_to_end_wifi_drift_and_loss_soak() {
        // 180 s of simulated time lets the 500 ms clock-loop windows fully
        // converge for both drift directions before the +/-60 ppm SLA is checked.
        for &(drift, use_opus) in &[(-200, false), (200, false), (-200, true), (200, true)] {
            let r = execute_network_soak(180, drift, 2, use_opus);
            assert_eq!(r.dac_underruns, 0, "underrun at drift={drift} opus={use_opus}");
            assert_eq!(r.resync_stops, 0, "resync stop at drift={drift} opus={use_opus}");
            assert!(
                (r.locked_ppm - drift).abs() < 60,
                "clock failed to track {drift} ppm (locked at {} ppm, opus={use_opus})",
                r.locked_ppm
            );
        }
    }

    #[test]
    fn test_lipsync_session_tracker_requires_shutdown_reset_after_nonzero_to_zero() {
        let mut tracker = LipsyncSessionTracker::default();
        assert!(!tracker.needs_shutdown_reset());
        assert!(!tracker.should_apply(0));
        assert!(!tracker.needs_shutdown_reset());

        // Apply 150 ms while BT client is connected, then transition to 0 ms on disconnect.
        assert!(tracker.should_apply(150));
        assert!(tracker.needs_shutdown_reset());
        assert!(!tracker.should_apply(155)); // within 10 ms hysteresis
        assert!(tracker.should_apply(0));
        // Even though last_applied is now 0, shutdown must still run a blocking reset
        // so an in-flight async reset cannot be killed on Ctrl+C / SIGTERM.
        assert!(tracker.needs_shutdown_reset());
    }

    #[test]
    fn test_soak_fails_sla_on_zero_played_frames_and_rejects_zero_seconds() {
        assert!(parse_soak_args(&args(&["--seconds", "0"])).is_err());
        assert!(parse_soak_args(&args(&["--seconds=0"])).is_err());

        // 100% packet loss yields 0 played_real, 0 underruns, 0 resync_stops -> MUST FAIL SLA.
        let r_loss = execute_network_soak(2, -200, 100, false);
        assert_eq!(r_loss.played_real, 0);
        assert!(
            soak_sla_failure(&r_loss).is_some(),
            "100% packet loss with 0 played frames must fail soak SLA"
        );

        // 0-second simulation also plays 0 frames -> MUST FAIL SLA.
        let r_zero = execute_network_soak(0, -200, 0, false);
        assert_eq!(r_zero.played_real, 0);
        assert!(
            soak_sla_failure(&r_zero).is_some(),
            "0-second soak with 0 played frames must fail soak SLA"
        );

        // Healthy simulation passes SLA.
        let r_ok = execute_network_soak(2, -200, 0, false);
        assert!(r_ok.played_real > 0);
        assert!(soak_sla_failure(&r_ok).is_none());
    }

    #[test]
    fn test_benchmark_arg_parsing_handles_help_opus_and_rejects_unknown_flags() {
        assert_eq!(
            parse_benchmark_args(&args(&[])),
            Ok(BenchmarkArgs {
                include_opus: false,
                json: false,
            })
        );
        assert_eq!(
            parse_benchmark_args(&args(&["--opus"])),
            Ok(BenchmarkArgs {
                include_opus: true,
                json: false,
            })
        );
        assert!(has_help_flag(&args(&["--help"])));
        assert!(has_help_flag(&args(&["-h"])));
        assert!(parse_benchmark_args(&args(&["--bogus"])).is_err());
        assert!(parse_benchmark_args(&args(&["unexpected-arg"])).is_err());
    }

    #[test]
    fn test_preset_flag_parsing_for_host_and_client() {
        assert_eq!(
            extract_preset_arg(&args(&[])),
            Ok(StreamPreset::Balanced)
        );
        assert_eq!(
            extract_preset_arg(&args(&["--preset", "gaming"])),
            Ok(StreamPreset::Gaming)
        );
        assert_eq!(
            extract_preset_arg(&args(&["--preset=Audiophile"])),
            Ok(StreamPreset::Audiophile)
        );
        assert!(extract_preset_arg(&args(&["--preset"])).is_err());
        assert!(extract_preset_arg(&args(&["--preset", "--usb"])).is_err());
        assert!(extract_preset_arg(&args(&["--preset=ultra"])).is_err());

        assert!(validate_host_args(&args(&["--preset", "gaming", "--usb"])).is_ok());
        assert!(validate_host_args(&args(&["--preset=audiophile"])).is_ok());
        assert!(validate_host_args(&args(&["--preset", "bogus"])).is_err());

        let cli_args = args(&["--preset", "gaming", "192.168.1.42"]);
        assert!(validate_client_args(&cli_args).is_ok());
        assert_eq!(client_target(&cli_args), "192.168.1.42");
        assert!(validate_client_args(&args(&["192.168.1.42", "--preset=audiophile"])).is_ok());
        assert!(validate_client_args(&args(&["192.168.1.42", "--preset"])).is_err());
        assert!(has_help_flag(&args(&["--preset=help"])));
    }

    #[test]
    fn test_run_opus_benchmark_pass_decodes_all_frames_with_compression() {
        let stop = AtomicBool::new(false);
        let stats = run_opus_benchmark_pass(40, &stop)
            .expect("opus benchmark pass")
            .expect("opus benchmark not interrupted");
        assert_eq!(stats.decoded_frames, 40);
        assert!(stats.encoded_bytes > 0);
        assert!(
            stats.encoded_bytes < stats.raw_bytes,
            "Opus RLD must compress below Raw PCM16 ({} >= {})",
            stats.encoded_bytes,
            stats.raw_bytes
        );
    }

    #[test]
    fn test_flag_value_uses_last_flag_wins_precedence() {
        assert_eq!(
            flag_value(&args(&["--pin=1111", "--pin", "2222"]), "--pin"),
            Some("2222")
        );
        assert_eq!(
            flag_value(&args(&["--pin", "1111", "--pin", "2222"]), "--pin"),
            Some("2222")
        );
        assert_eq!(
            flag_value(&args(&["--pin", "1111", "--pin=2222"]), "--pin"),
            Some("2222")
        );
    }


    #[test]
    fn test_apply_host_preset_telemetry_sets_profile_preset_and_gaming_lock() {
        for preset in [
            StreamPreset::Balanced,
            StreamPreset::Gaming,
            StreamPreset::Audiophile,
        ] {
            let telemetry = HostTelemetry::default();
            apply_host_preset_telemetry(&telemetry, preset);
            assert_eq!(
                telemetry.quality_profile.load(Ordering::Relaxed),
                preset.default_quality_profile() as u8,
                "quality_profile mismatch for {preset:?}"
            );
            assert_eq!(
                telemetry.stream_preset.load(Ordering::Relaxed),
                preset.as_u8(),
                "stream_preset mismatch for {preset:?}"
            );
            assert_eq!(
                telemetry.host_gaming_lock.load(Ordering::Relaxed),
                preset.enables_gaming_lock(),
                "host_gaming_lock mismatch for {preset:?}"
            );
        }
    }

    #[test]
    fn test_benchmark_and_soak_return_130_when_stop_flag_set() {
        let stop = AtomicBool::new(true);
        assert_eq!(run_wifi_torture_benchmark_with_stop(&[], &stop), 130);
        assert_eq!(
            run_soak_cli_with_stop(&args(&["--seconds", "60"]), &stop),
            130
        );
    }

    #[test]
    fn test_opus_benchmark_pass_respects_stop_flag() {
        let stop = AtomicBool::new(true);
        let res = run_opus_benchmark_pass(40, &stop).expect("stop is not an error");
        assert!(res.is_none(), "Opus benchmark pass must abort when stop flag is set");
    }

    #[test]
    fn test_format_fec_recovery_summary_dynamic() {
        assert_eq!(format_fec_recovery_summary(110, 0), "100% seamless recovery");
        assert_eq!(format_fec_recovery_summary(0, 0), "100% seamless recovery");
        assert_eq!(format_fec_recovery_summary(80, 20), "80.0% recovery");
        assert_eq!(format_fec_recovery_summary(0, 10), "0.0% recovery");
    }

    #[test]
    fn test_invalid_client_target_rejected_and_exits_with_code_2() {
        assert!(validate_client_args(&args(&["not-an-ip"])).is_err());
        let err = resolve_client_target_for_cli(&args(&["not-an-ip"]))
            .expect_err("invalid client target must fail");
        assert_eq!(err.0, 2, "invalid client target must map to CLI usage exit code 2");
        assert!(err.1.contains("not-an-ip"));
        assert!(resolve_client_target_for_cli(&args(&["192.168.1.5"])).is_ok());
    }

    #[test]
    fn test_clap_no_subcommand_and_unknown_command_exit_codes() {
        let cli = Cli::try_parse_from(["as-ultra"]).expect("no subcommand parses as None");
        assert!(cli.command.is_none());

        let err = Cli::try_parse_from(["as-ultra", "bogus"])
            .expect_err("unknown subcommand must fail");
        assert_eq!(err.exit_code(), 2);

        let help_err = Cli::try_parse_from(["as-ultra", "--help"])
            .expect_err("--help exits via clap DisplayHelp");
        assert_eq!(help_err.exit_code(), 0);
    }

    #[test]
    fn test_clap_host_and_client_parity() {
        let host = match Cli::try_parse_from([
            "as-ultra",
            "host",
            "--test-tone",
            "--usb",
            "--vbr",
            "--virtual-speaker",
            "--pin",
            "1111",
            "--pin=2222",
            "--preset",
            "Audiophile",
            "--debug",
        ])
        .expect("host parse")
        .command
        {
            Some(Commands::Host(h)) => h,
            other => panic!("expected Host, got {other:?}"),
        };
        assert!(host.test_tone);
        assert!(host.usb);
        assert!(host.vbr);
        assert!(host.virtual_speaker);
        assert_eq!(host.pins.last().map(|s| s.as_str()), Some("2222"));
        assert_eq!(host.preset, StreamPreset::Audiophile);
        assert!(host.latency_debug);

        assert!(Cli::try_parse_from(["as-ultra", "host", "--pin", ""]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "host", "--pin", "--usb"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "host", "--pin=", "--pin", "4829"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "host", "--pni", "4829"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "host", "extra"]).is_err());

        let client = match Cli::try_parse_from([
            "as-ultra",
            "client",
            "--preset",
            "gaming",
            "fe80::1",
            "--pin",
            "4829",
            "--debug",
        ])
        .expect("client parse")
        .command
        {
            Some(Commands::Client(c)) => c,
            other => panic!("expected Client, got {other:?}"),
        };
        assert_eq!(
            client.target,
            SocketAddr::new("fe80::1".parse().unwrap(), DEFAULT_PORT)
        );
        assert_eq!(client.pins.last().map(|s| s.as_str()), Some("4829"));
        assert_eq!(client.preset, StreamPreset::Gaming);
        assert!(client.latency_debug);

        let default_client = match Cli::try_parse_from(["as-ultra", "client"])
            .expect("default client")
            .command
        {
            Some(Commands::Client(c)) => c,
            other => panic!("expected Client, got {other:?}"),
        };
        assert_eq!(
            default_client.target,
            SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT))
        );
        assert!(Cli::try_parse_from(["as-ultra", "client", "127.0.0.1:0"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "client", "192.168.1.5", "extra"]).is_err());
    }

    #[test]
    fn test_clap_soak_negative_drift_and_discover_validation() {
        let soak = parse_soak_args(&args(&["--drift-ppm", "-350", "--json"]))
            .expect("soak negative drift without =");
        assert_eq!(soak.drift_ppm, -350);
        assert!(soak.json);
        assert_eq!(soak.seconds, 60);
        assert_eq!(soak.loss_pct, 3);

        assert_eq!(
            parse_soak_args(&args(&["--drift-ppm", "-500000"]))
                .expect("min drift_ppm")
                .drift_ppm,
            -500_000
        );
        assert_eq!(
            parse_soak_args(&args(&["--drift-ppm", "500000"]))
                .expect("max drift_ppm")
                .drift_ppm,
            500_000
        );
        assert!(parse_soak_args(&args(&["--drift-ppm", "500001"])).is_err());
        assert!(parse_soak_args(&args(&["--drift-ppm", "-500001"])).is_err());
        assert_eq!(
            run_soak_cli_with_stop(&args(&["--drift-ppm", "500001"]), &AtomicBool::new(false)),
            2
        );
        assert_eq!(
            run_soak_cli_with_stop(&args(&["--drift-ppm", "-500001"]), &AtomicBool::new(false)),
            2
        );

        let disc_default = parse_discover_args(&args(&[])).expect("discover defaults");
        assert_eq!(
            disc_default,
            DiscoverArgs {
                timeout_ms: 2000,
                json: false,
            }
        );
        let disc_custom = parse_discover_args(&args(&["--timeout-ms", "250", "--json"]))
            .expect("discover custom");
        assert_eq!(
            disc_custom,
            DiscoverArgs {
                timeout_ms: 250,
                json: true,
            }
        );
        assert!(parse_discover_args(&args(&["--timeout-ms", "99"])).is_err());
        assert!(parse_discover_args(&args(&["--bogus"])).is_err());
    }

    #[test]
    fn test_benchmark_json_schema_without_and_with_opus() {
        let stop = AtomicBool::new(false);
        let outcome = run_benchmark_core(
            BenchmarkArgs {
                include_opus: false,
                json: true,
            },
            &stop,
        )
        .expect("benchmark core");
        assert_eq!(outcome.exit_code, 0);
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&outcome.output).unwrap()).unwrap();
        for key in [
            "status",
            "subframes",
            "audio_ms",
            "cpu_time_us",
            "cpu_us_per_frame",
            "lookahead_ms",
            "raw_bytes",
            "compressed_bytes",
            "size_reduction_pct",
            "simulated_drops",
            "lossless_played",
            "fec_healed",
            "unrecovered_drops",
            "recovery_summary",
            "opus",
        ] {
            assert!(v.get(key).is_some(), "missing benchmark JSON key: {key}");
        }
        assert_eq!(v["status"], "pass");
        assert!(v["opus"].is_null());

        let outcome_opus = run_benchmark_core(
            BenchmarkArgs {
                include_opus: true,
                json: true,
            },
            &stop,
        )
        .expect("benchmark core opus");
        assert_eq!(outcome_opus.exit_code, 0);
        let vo: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&outcome_opus.output).unwrap())
                .unwrap();
        assert_eq!(vo["status"], "pass");
        let opus_obj = vo["opus"].as_object().expect("opus object present");
        for key in [
            "subframes",
            "cpu_time_us",
            "cpu_us_per_frame",
            "lookahead_ms",
            "raw_bytes",
            "encoded_bytes",
            "size_reduction_pct",
            "decoded_frames",
            "passed",
        ] {
            assert!(opus_obj.contains_key(key), "missing opus JSON key: {key}");
        }
        assert_eq!(vo["opus"]["passed"], true);
    }

    #[test]
    fn test_soak_and_discover_json_schemas() {
        let stop = AtomicBool::new(false);
        let (pass_code, pass_out) = run_soak_core(
            SoakArgs {
                seconds: 2,
                drift_ppm: -200,
                loss_pct: 0,
                use_opus: false,
                json: true,
            },
            &stop,
        );
        assert_eq!(pass_code, 0);
        let vp: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&pass_out.unwrap()).unwrap())
                .unwrap();
        for key in [
            "status",
            "seconds",
            "drift_ppm",
            "loss_pct",
            "codec",
            "played_real",
            "plc_frames",
            "resync_stops",
            "dac_underruns",
            "locked_ppm",
            "failure_reason",
        ] {
            assert!(vp.get(key).is_some(), "missing soak JSON key: {key}");
        }
        assert_eq!(vp["status"], "pass");
        assert_eq!(vp["codec"], "LPC+FEC");
        assert!(vp["failure_reason"].is_null());

        let (fail_code, fail_out) = run_soak_core(
            SoakArgs {
                seconds: 2,
                drift_ppm: -200,
                loss_pct: 100,
                use_opus: true,
                json: true,
            },
            &stop,
        );
        assert_eq!(fail_code, 1);
        let vf: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&fail_out.unwrap()).unwrap())
                .unwrap();
        assert_eq!(vf["status"], "fail");
        assert_eq!(vf["codec"], "Opus");
        assert!(vf["failure_reason"].is_string());

        let disc = DiscoverJsonOutput {
            port: DISCOVERY_PORT,
            timeout_ms: 500,
            hosts: vec![DiscoveredHostJson::from_host(
                &DiscoveredHost {
                    hostname: "studio-pc".to_string(),
                    addr: SocketAddr::from(([192, 168, 1, 10], DEFAULT_PORT)),
                    is_usb: false,
                    encrypted: true,
                    last_seen: Instant::now(),
                },
                Some("AA:BB:CC:DD:EE:FF".to_string()),
            )],
        };
        let vd: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&disc).unwrap()).unwrap();
        assert_eq!(vd["port"], DISCOVERY_PORT);
        assert_eq!(vd["timeout_ms"], 500);
        let host = &vd["hosts"][0];
        assert_eq!(host["hostname"], "studio-pc");
        assert_eq!(host["addr"], format!("192.168.1.10:{DEFAULT_PORT}"));
        assert_eq!(host["is_usb"], false);
        assert_eq!(host["encrypted"], true);
        assert_eq!(host["mac"], "AA:BB:CC:DD:EE:FF");
    }

    #[test]
    fn test_clap_host_web_listener_flag() {
        let default_host = match Cli::try_parse_from(["as-ultra", "host"])
            .expect("default host parse")
            .command
        {
            Some(Commands::Host(h)) => h,
            other => panic!("expected Host, got {other:?}"),
        };
        assert_eq!(default_host.web_listener, None);

        let web_host = match Cli::try_parse_from(["as-ultra", "host", "--web-listener", "8088"])
            .expect("host --web-listener 8088 parse")
            .command
        {
            Some(Commands::Host(h)) => h,
            other => panic!("expected Host, got {other:?}"),
        };
        assert_eq!(web_host.web_listener, Some(8088));

        let ephemeral_host =
            match Cli::try_parse_from(["as-ultra", "host", "--web-listener=0"])
                .expect("host --web-listener=0 parse")
                .command
            {
                Some(Commands::Host(h)) => h,
                other => panic!("expected Host, got {other:?}"),
            };
        assert_eq!(ephemeral_host.web_listener, Some(0));

        assert!(Cli::try_parse_from(["as-ultra", "host", "--web-listener", "99999"]).is_err());
    }

    #[test]
    fn test_clap_sonar_args_and_validation() {
        let default_sonar = match Cli::try_parse_from(["as-ultra", "sonar"])
            .expect("default sonar parse")
            .command
        {
            Some(Commands::Sonar(s)) => s,
            other => panic!("expected Sonar, got {other:?}"),
        };
        assert_eq!(default_sonar.delay_ms, 25.0);
        assert_eq!(default_sonar.pings, 5);
        assert!((default_sonar.noise - 0.01).abs() < 1e-6);
        assert!(!default_sonar.json);

        let custom_sonar = match Cli::try_parse_from([
            "as-ultra",
            "sonar",
            "--delay-ms",
            "23.5",
            "--pings",
            "5",
            "--noise",
            "0.005",
            "--json",
        ])
        .expect("custom sonar parse")
        .command
        {
            Some(Commands::Sonar(s)) => s,
            other => panic!("expected Sonar, got {other:?}"),
        };
        assert!((custom_sonar.delay_ms - 23.5).abs() < 1e-6);
        assert_eq!(custom_sonar.pings, 5);
        assert!((custom_sonar.noise - 0.005).abs() < 1e-6);
        assert!(custom_sonar.json);

        assert!(Cli::try_parse_from(["as-ultra", "sonar", "--pings", "0"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "sonar", "--pings", "33"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "sonar", "--delay-ms", "-1.0"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "sonar", "--noise", "1.0"]).is_err());
    }

    #[test]
    fn test_sonar_core_recovers_delay_and_json_schema() {
        let args = SonarArgs {
            delay_ms: 23.5,
            pings: 5,
            noise: 0.01,
            json: true,
        };
        let (code, out) = run_sonar_core(args);
        assert_eq!(code, 0);
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&out).unwrap()).unwrap();
        for key in [
            "status",
            "target_delay_ms",
            "pings_requested",
            "pings_accepted",
            "noise_amp",
            "calibrated_lag_ms",
            "error_ms",
            "delay_trim_ms",
            "ping_estimates_ms",
        ] {
            assert!(v.get(key).is_some(), "missing sonar JSON key: {key}");
        }
        assert_eq!(v["status"], "pass");
        assert_eq!(v["pings_requested"], 5);
        assert_eq!(v["pings_accepted"], 5);
        let err_ms = v["error_ms"].as_f64().expect("error_ms number");
        assert!(
            err_ms < 0.5,
            "expected sonar delay recovery error < 0.5 ms, got {err_ms}"
        );
        assert_eq!(v["delay_trim_ms"], 24);
    }

    #[test]
    fn discover_timeout_rejects_extreme_values() {
        assert!(parse_discover_timeout_ms("100").is_ok());
        assert!(parse_discover_timeout_ms("300000").is_ok());
        assert!(parse_discover_timeout_ms("300001").is_err());
        assert!(parse_discover_timeout_ms("18446744073709551615").is_err());
    }

    #[test]
    fn subcommand_help_resolves_specific_subcommand_flags() {
        let mut cmd = Cli::command();
        let sub = cmd.find_subcommand_mut("host").expect("host subcommand");
        let help = sub.render_help().to_string();
        assert!(help.contains("--pin"), "host --help must show host-specific flags");
    }

    #[test]
    fn test_clap_hyphen_pins_and_repeated_bool_flags_parity() {
        let host_pin = match Cli::try_parse_from(["as-ultra", "host", "--pin", "-1234"])
            .expect("host --pin -1234 should parse")
            .command
        {
            Some(Commands::Host(h)) => h,
            other => panic!("expected Host, got {other:?}"),
        };
        assert_eq!(host_pin.pins.last().map(|s| s.as_str()), Some("-1234"));

        let client_pin = match Cli::try_parse_from([
            "as-ultra",
            "client",
            "127.0.0.1:65530",
            "--pin",
            "-1234",
        ])
        .expect("client --pin -1234 should parse")
        .command
        {
            Some(Commands::Client(c)) => c,
            other => panic!("expected Client, got {other:?}"),
        };
        assert_eq!(client_pin.pins.last().map(|s| s.as_str()), Some("-1234"));

        assert!(Cli::try_parse_from(["as-ultra", "host", "--pin", "--usb"]).is_err());
        assert!(Cli::try_parse_from(["as-ultra", "host", "--pin", "-h"]).is_err());

        let host_dup = match Cli::try_parse_from([
            "as-ultra",
            "host",
            "--test-tone",
            "--test-tone",
            "--usb",
            "--usb",
            "--vbr",
            "--vbr",
            "--virtual-speaker",
            "--virtual-speaker",
            "--latency-debug",
            "--debug",
        ])
        .expect("host duplicate bool flags should parse")
        .command
        {
            Some(Commands::Host(h)) => h,
            other => panic!("expected Host, got {other:?}"),
        };
        assert!(host_dup.test_tone);
        assert!(host_dup.usb);
        assert!(host_dup.vbr);
        assert!(host_dup.virtual_speaker);
        assert!(host_dup.latency_debug);

        let client_dup = match Cli::try_parse_from([
            "as-ultra",
            "client",
            "--latency-debug",
            "--debug",
        ])
        .expect("client duplicate bool flags should parse")
        .command
        {
            Some(Commands::Client(c)) => c,
            other => panic!("expected Client, got {other:?}"),
        };
        assert!(client_dup.latency_debug);

        let bench_dup = match Cli::try_parse_from([
            "as-ultra",
            "benchmark",
            "--opus",
            "--opus",
            "--json",
            "--json",
        ])
        .expect("benchmark duplicate bool flags should parse")
        .command
        {
            Some(Commands::Benchmark(b)) => b,
            other => panic!("expected Benchmark, got {other:?}"),
        };
        assert!(bench_dup.include_opus);
        assert!(bench_dup.json);

        let soak_dup = match Cli::try_parse_from([
            "as-ultra",
            "soak",
            "--opus",
            "--opus",
            "--json",
            "--json",
        ])
        .expect("soak duplicate bool flags should parse")
        .command
        {
            Some(Commands::Soak(s)) => s,
            other => panic!("expected Soak, got {other:?}"),
        };
        assert!(soak_dup.use_opus);
        assert!(soak_dup.json);

        let discover_dup = match Cli::try_parse_from(["as-ultra", "discover", "--json", "--json"])
            .expect("discover duplicate bool flags should parse")
            .command
        {
            Some(Commands::Discover(d)) => d,
            other => panic!("expected Discover, got {other:?}"),
        };
        assert!(discover_dup.json);

        let sonar_dup = match Cli::try_parse_from(["as-ultra", "sonar", "--json", "--json"])
            .expect("sonar duplicate bool flags should parse")
            .command
        {
            Some(Commands::Sonar(s)) => s,
            other => panic!("expected Sonar, got {other:?}"),
        };
        assert!(sonar_dup.json);
    }
}
