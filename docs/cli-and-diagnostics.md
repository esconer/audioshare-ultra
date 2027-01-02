# CLI Reference & Live Diagnostics (`as-ultra`)

`as-ultra` is the headless Rust CLI (`clap` 4) for **AudioShare Ultra** (`wire v3`). It shares the exact same `audioshare-host-engine`, `audioshare-client-engine`, and `audioshare-protocol` crates as the Desktop GUI and Android JNI engine.

---

## 1. Command Overview

```bash
as-ultra <COMMAND> [OPTIONS]
```

| Subcommand | Purpose | Machine-Readable `--json` |
| --- | --- | --- |
| `host` | Start the audio broadcast host (system capture or test tone, optional Browser WebAudio listener) | — |
| `client` | Connect to an AudioShare Ultra host (`IP` or `IP:PORT`, default `127.0.0.1:65530`) | — |
| `benchmark` | Run the offline Wi-Fi loss & codec CPU benchmark (`LPC+FEC` and optional `--opus`) | Yes (`--json`) |
| `soak` | Run the deterministic end-to-end clock-drift and packet-loss soak test | Yes (`--json`) |
| `discover` | Scan the local network (`65531/UDP`) for advertising AudioShare Ultra hosts | Yes (`--json`) |
| `sonar` | Run the deterministic acoustic `LatencySonar` chirp calibration self-test | Yes (`--json`) |

---

## 2. `as-ultra host`

```bash
as-ultra host [OPTIONS]
```

| Flag | Value / Default | Description |
| --- | --- | --- |
| `--test-tone` | flag | Emit a built-in test tone instead of live system audio capture |
| `--usb` | flag | Optimize host framing for wired USB ADB or USB Tethering (`subframes_per_packet = 1` / `2.5 ms` fast path; also set automatically by `--preset gaming`) |
| `--vbr` | flag | Use the zero-lookahead pure-Rust VBR fallback instead of Opus RLD |
| `--virtual-speaker` | flag | Route system audio through the virtual speaker sink |
| `--pin <PIN>` | repeatable | Encrypt the session with ChaCha20-Poly1305 AEAD using the given pairing PIN |
| `--preset <MODE>` | `balanced` (default) | Select `StreamPreset`: `balanced`, `gaming`, or `audiophile` |
| `--latency-debug` (alias `--debug`) | flag | Display live per-component latency breakdown and Wi-Fi/BT telemetry |
| `--web-listener <PORT>` | `u16` (`0` = ephemeral) | Start the zero-install browser WebAudio Party Listener (`GET /?token=<hex>` player + `GET /ws?token=<hex>` 48 kHz PCM16 WebSocket, up to 16 clients). Prints the authenticated URL containing the ephemeral 16-hex-char CSPRNG token. |

### Examples

```bash
# Default Balanced Wi-Fi host with live latency diagnostics
as-ultra host --latency-debug

# Gaming preset over USB with PIN encryption
as-ultra host --usb --preset gaming --pin 123456

# Host with zero-install Browser WebAudio listener on TCP port 8088 (or 0 for ephemeral)
# Open the printed http://<host-ip>:8088/?token=<hex> URL in any LAN browser
as-ultra host --web-listener 8088
```

---

## 3. `as-ultra client`

```bash
as-ultra client [target] [OPTIONS]
```

| Argument / Flag | Value / Default | Description |
| --- | --- | --- |
| `[target]` | `127.0.0.1:65530` | Host address (`IP` or `IP:PORT`; omits port → `65530`) |
| `--pin <PIN>` | repeatable | Pairing PIN for ChaCha20-Poly1305 AEAD decryption |
| `--preset <MODE>` | `balanced` (default) | Select `StreamPreset`: `balanced`, `gaming`, or `audiophile` |
| `--latency-debug` (alias `--debug`) | flag | Show live component latency breakdown and sequencer counters |

### Examples

```bash
# Connect to a LAN host with live diagnostics
as-ultra client 192.168.1.42 --latency-debug

# Connect over USB ADB loopback with PIN and Audiophile preset
as-ultra client 127.0.0.1:65530 --pin 123456 --preset audiophile
```

---

## 4. Diagnostics & Calibration Subcommands

### `as-ultra benchmark`

Runs the deterministic codec & FEC throughput benchmark (`--opus` adds Opus RLD 2.5 ms framing):

```bash
as-ultra benchmark --opus
as-ultra benchmark --opus --json
```

| Flag | Description |
| --- | --- |
| `--opus` | Also benchmark the Opus RLD codec alongside LPC Lossless + FEC |
| `--json` | Emit machine-readable JSON on `stdout` |

### `as-ultra soak`

Runs a deterministic end-to-end clock-drift (`ClockDriftResampler`) and packet-loss soak test:

```bash
as-ultra soak --seconds 60 --drift-ppm -200 --loss-pct 3
as-ultra soak --seconds 30 --opus --json
```

| Flag | Default / Range | Description |
| --- | --- | --- |
| `--seconds <N>` | `60` (`>= 1`) | Simulated duration in seconds |
| `--drift-ppm <PPM>` | `-200` (`-500000..=500000`) | Simulated clock drift in parts per million (negative values allowed) |
| `--loss-pct <PCT>` | `3` (`0..=100`) | Simulated packet loss percentage |
| `--opus` | flag | Use Opus RLD codec instead of LPC+FEC |
| `--json` | flag | Emit machine-readable JSON on `stdout` |

### `as-ultra discover`

Listens for `65531/UDP` AudioShare Ultra host discovery beacons on the local network:

```bash
as-ultra discover --timeout-ms 2000
as-ultra discover --timeout-ms 3000 --json
```

| Flag | Default / Range | Description |
| --- | --- | --- |
| `--timeout-ms <MS>` | `2000` (`100..=300000`) | Discovery scan timeout in milliseconds |
| `--json` | flag | Emit machine-readable JSON object `{ "port", "timeout_ms", "hosts": [...] }` on `stdout` |

### `as-ultra sonar`

Runs a deterministic acoustic `LatencySonar` chirp calibration self-test (`SonarCalibrationSession`):

```bash
as-ultra sonar --delay-ms 25.0 --pings 5 --noise 0.01
as-ultra sonar --delay-ms 42.5 --pings 7 --json
```

| Flag | Default / Range | Description |
| --- | --- | --- |
| `--delay-ms <MS>` | `25.0` (`0.0..=200.0`) | Simulated acoustic round-trip delay in milliseconds |
| `--pings <N>` | `5` (`1..=32`) | Number of calibration chirp pings |
| `--noise <AMP>` | `0.01` (`0.0..=0.5`) | Additive noise amplitude |
| `--json` | flag | Emit machine-readable JSON calibration report on `stdout` |

---

## 5. Live Telemetry Counters (`--latency-debug` & `AUDIOSHARE_LATENCY_DEBUG`)

Pass `--latency-debug` (alias `--debug`) to `as-ultra host` or `as-ultra client`, or set `AUDIOSHARE_LATENCY_DEBUG=1` (or `true`) in the environment to print per-component latency and drift telemetry:

- **CLI `--latency-debug` output:** Prints live latency breakdown (`rtt_ms`, `jitter_ms`, `target_buffer_ms`, `codec_ms`, `hw_output_ms`, total estimated latency) and drift/loss counters directly to the terminal.
- **Desktop GUI & Android Telemetry counters** (also surfaced in `ASULCTR3` feedback and CSV traces):

- **`true_loss` (`true_loss_permille`) / `fec_healed` / `plc_extrapolated_frames`:** `true_loss` is measured in **2.5 ms subframe ticks** (`plc / (primary + fec)`), not raw wire-packet loss—so a single 100–140 ms radio blackout produces a much higher `true_loss` percentage than the wire-packet loss rate. `fec_healed` counts slots recovered by LPC-FEC / Opus RED; `plc_extrapolated_frames` counts slots requiring Packet Loss Concealment (PLC).
- **`jitter_p95` vs. `network_jitter_ms` / `target_buffer_ms`:** Host-side `jitter_p95` is the **95th-percentile** arrival jitter (captures burst spikes), whereas client-side `network_jitter_ms` is the smoothed **EWMA** arrival jitter. `target_buffer_ms` is the active `ZeroJitterSequencer` playhead cushion.
- **`scan_shield_active` / `scan_shield_ms`:** Indicates whether Android background Wi-Fi scan protection is armed and holding extra cushion before decaying cleanly.
- **`bt_10ms_gate`:** Indicates whether Bluetooth A2DP 2.4 GHz coexistence hysteresis is holding 10 ms framing steady.
- **`auth_failures` / `legacy_v2_mismatch_packets` (`v2_mismatch`):** Flags Pairing PIN mismatches or legacy `v1.0.x` (`wire v2` / `0xA4`) peers.

---

## 6. `sim_probe` Regression Harness Flags

`sim_probe` (`crates/sim-tests/src/bin/sim_probe.rs`) runs a 29-preset deterministic Wi-Fi / Bluetooth / USB impairment matrix:

```bash
# List all 29 built-in scenarios, valid transports, codecs, and signals
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --list

# Run a single scenario and emit a machine-readable CSV summary row
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_loss_30pct --csv

# Run a single scenario with custom codec, signal, transport, event log, and WAV dump directory
cargo run --release -p audioshare-sim-tests --bin sim_probe -- \
  --preset wifi_loss_30pct --codec smart_auto --signal music_like \
  --transport wifi_harsh --secs 20 --events --dump-wav /tmp/probe_wavs
```

Common flags: `--list`, `--preset <ID>` / `--scenario <ID>`, `--codec <MODE>`, `--signal <TYPE>`, `--transport <MODE>` (e.g. `wifi_clean`, `wifi_moderate`, `wifi_harsh`, `wifi_bt_a2dp_coex_torture`, `usb_clean`, `usb_coalesce_stall` — run `--list` for all 31 transports), `--bt-coex`, `--secs <N>`, `--events`, `--dump-wav <DIR>` (writes `ref.wav`, `out.wav`, `diff.wav` into `<DIR>`), `--csv` (single CSV summary row). Running `sim_probe` with no arguments prints help.

---

## 7. Workspace Test & Formal Verification Commands

The workspace contains **`1,404` tests** (`1,381` default + `23` `#[ignore]`: `20` microbenches in `audioshare-protocol`, `1` microbench in `audioshare-client-engine`, and `2` long stress simulations in `audioshare-sim-tests`) plus **`86` `#[cfg(kani)]` formal verification harnesses** (`41` in `protocol`, `20` in `host-engine`, `23` in `client-engine`, `2` in `android-jni`):

```bash
# Run all 1,381 default workspace tests
cargo test --workspace

# Run all 21 sim-test integration suites + unit tests + 2 long #[ignore] stress sims (135 crate tests)
cargo test -p audioshare-sim-tests -- --include-ignored

# Run the 23 release-blocking CI quality gates
cargo test -p audioshare-sim-tests --test ci_quality_gate

# Run strict clippy across all targets (0 warnings)
cargo clippy --workspace --all-targets -- -D warnings

# List all 29 sim_probe scenarios (use --scenario <ID> --csv to run a scenario)
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --list

# Run Kani formal verification harnesses (86 proofs total across 4 crates; requires cargo-kani)
cargo kani -Z stubbing -p audioshare-protocol      # 41 proofs
cargo kani -p audioshare-host-engine               # 20 proofs
cargo kani -Z stubbing -p audioshare-client-engine # 23 proofs
cargo kani -p audioshare-android-jni               #  2 proofs
```

---

## Related Documentation

- [Quick Start Guide](quick-start.md)
- [Troubleshooting & Tuning](troubleshooting.md)
- [System Architecture & Wire v3 Protocol](architecture.md)
- [Simulation Harness](../crates/sim-tests/README.md)
- [Documentation Hub](README.md)
