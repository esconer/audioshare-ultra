# CLI & Diagnostics Reference

The `as-ultra` CLI provides headless host/client streaming, latency diagnostics, and deterministic network-emulation benchmarks.

## Commands & Flags

```bash
# Start a desktop audio host
as-ultra host [--test-tone] [--usb] [--virtual-speaker] [--pin <PIN>] [--vbr] [--latency-debug]

# Connect a desktop client to a host
as-ultra client <host-ip[:port]> [--pin <PIN>] [--latency-debug]

# Run the built-in packet-loss and latency microbenchmark
as-ultra benchmark

# Run a deterministic network-emulator soak test
as-ultra soak [--seconds N] [--drift-ppm D] [--loss-pct P] [--opus]
```

### Flag Summary

| Flag | Applies To | Description |
| --- | --- | --- |
| `--pin <PIN>` / `--pin=<PIN>` | `host`, `client` | Encrypts the session with ChaCha20-Poly1305 using the specified PIN (rejects empty or missing values) |
| `--usb` | `host` | Optimizes framing for wired USB (`1 sf` / `2.5 ms` packets) |
| `--virtual-speaker` | `host` | Automatically routes system audio through the virtual speaker sink while streaming |
| `--test-tone` | `host` | Generates a synthetic test tone instead of capturing system audio |
| `--vbr` | `host` | Forces the zero-lookahead pure-Rust VBR fallback instead of Opus RLD |
| `--latency-debug` / `--debug` | `host`, `client` | Enables live component-level latency breakdown (also controlled via `AUDIOSHARE_LATENCY_DEBUG=1`) |

## Reading the Diagnostics Snapshot

Both the desktop GUI and Android app (**Copy Diag**) export a structured diagnostics block for debugging Wi-Fi, Bluetooth, or HAL issues:

```text
Client Latency: packet_interval_ms=5.00 network_jitter_ms=1.14 adaptive_buffer_ms=15.00
                target_buffer_ms=15.00 buffered_audio_ms=23.71 hardware_delay_ms=5
                bluetooth_delay_ms=0 codec_lookahead_ms=2.50 codec_mode=4 (Opus RLD)
                estimated_one_way_ms=27.5
Client Stream:  late_subframes_dropped=0 stream_resyncs=0 trims=12
                max_consecutive_plc=4 subframes (10.0ms) aaudio_xrun_count=0
Client Recovery: fec_healed_frames=727 plc_extrapolated_frames=14 clock_drift_ppm=12 auth_failures=0
```

| Metric | Healthy Target | What High Values Indicate |
| --- | --- | --- |
| `aaudio_xrun_count` | `0` | Audio HAL buffer underrun (often caused by background CPU starvation or OEM power throttling) |
| `stream_resyncs` | `0` | Severe blackout (> 100–200 ms) or host restart forcing playhead resynchronization |
| `fec_healed_frames` | `>= 0` (healed cleanly) | Dropped Wi-Fi packets recovered transparently via Opus RED or ADPCM FEC with zero artifacts |
| `plc_extrapolated_frames` | Near `0` on clean Wi-Fi | Unrecovered burst drops exceeding RED depth (check 2.4 GHz congestion or AP power-save clumping) |
| `clock_drift_ppm` | `±20` to `±200 ppm` | Normal crystal offset between PC and phone; values pinned near `±600 ppm` suggest sustained burst stalls |
| `auth_failures` | `0` | Wrong PIN or unencrypted client attempting to connect to a PIN-protected host |
| `hardware_delay_ms` / `bluetooth_delay_ms` | `4–6 ms` wired / `145–185 ms` A2DP | Physical DAC or Bluetooth codec delay (separate from Wi-Fi network latency) |

## Running Quality Gates & `sim_probe`

AudioShare Ultra includes a deterministic simulation harness in `crates/sim-tests`:

```bash
# Full release workspace test suite (500+ tests including 18 CI quality gates)
cargo test --release --workspace

# Run the 18-test CI quality gate with hot-path CPU timings
cargo test --release -p audioshare-sim-tests --test ci_quality_gate -- --nocapture

# Run long-duration Smart Auto & bimodal latency stress tests
cargo test --release -p audioshare-sim-tests -- --ignored

# Probe an individual network scenario
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_clean_music
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_bt_a2dp_44k1_coex
```
