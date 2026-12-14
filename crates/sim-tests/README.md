# `audioshare-sim-tests`

Deterministic closed-loop audio, network, wire v3 protocol, Smart Auto, and packet-trace replay tests exercising `audioshare-protocol`, `audioshare-host-engine::sim_internals`, and `audioshare-client-engine::sim_internals`.

## Running the Test Suites

Run all fast default suites (93 default tests across 12 integration suites + 12 crate-level lib/extreme-loss tests; `<15s` typical in release mode, while debug-mode Opus runs slower than lossless paths):

```bash
cargo test --release -p audioshare-sim-tests
```

Run the 2 long-duration dwell / lockout / bimodal sweep stress tests marked `#[ignore]`:

```bash
cargo test --release -p audioshare-sim-tests -- --ignored
```

Check lint cleanliness:

```bash
cargo clippy -p audioshare-sim-tests --all-targets -- -D warnings
```

### All 12 Integration Test Suites

| Suite | Tests | What It Verifies | Exact Invocation |
| --- | --- | --- | --- |
| `ci_quality_gate` | 23 | Automated CI regression gates for SNR, THD+N, clicks, PLC, resyncs, BT coex, mesh roaming, Gaming vs. Balanced preset, packet-trace CSV roundtrip, and hot-path CPU budgets | `cargo test --release -p audioshare-sim-tests --test ci_quality_gate -- --nocapture` |
| `v1_1_wire_v3_sims` | 7 | Wire v3 (`0xA5`) / `ASULCTR3` HMAC-SHA256 & mismatch detection, 1380 B MTU & `u16` `TAG_OPUS_RED`, native 5 ms / 10 ms Opus CELT RED vs. PLC, adaptive LPC + hybrid LPC-RED, Studio DSP (`vu_peak_lr_packed`, `AudioSnapshotRing`, `PingChimeGenerator`), and delayed uplink feedback | `cargo test --release -p audioshare-sim-tests --test v1_1_wire_v3_sims` |
| `v1_1_edge_case_sims` | 6 | Real-world v1.1 edge cases: 2.4 GHz BT A2DP coex torture, 420 ms mesh AP roaming blackout, asymmetric uplink congestion, ±150 ppm drift + `u32` timestamp wrap, percussive rapid mode switching, and 15–25% Gilbert-Elliott bursty Wi-Fi loss | `cargo test --release -p audioshare-sim-tests --test v1_1_edge_case_sims` |
| `protocol_security` | 9 | Multi-client PIN isolation, feedback HMAC binding, forged/wrong-PIN rejection, replay guard, malformed-packet fuzz safety, `u16` sequence wrap, AEAD AAD/salt tamper rejection, salt rotation, and key zeroization | `cargo test --release -p audioshare-sim-tests --test protocol_security` |
| `wifi_and_audio_quality` | 6 (1 `#[ignore]`) | Clean Wi-Fi SNR/THD+N, USB coalescing stall (Lossless 24-bit), 44.1→96 kHz ±200 ppm drift, 190 ms ramp / 180 ms step smoothness, 26.67 ms Dolby HAL, and long bimodal stress (`-- --ignored`) | `cargo test --release -p audioshare-sim-tests --test wifi_and_audio_quality` |
| `smart_auto_and_clumps` | 5 (1 `#[ignore]`) | Smart Auto host-restart resync, heavy 60 ms live-edge clump handling, severe-loss escalation + DTX recovery, 2-collapse probe-gate lockout, and long marginal ping-pong stress (`-- --ignored`) | `cargo test --release -p audioshare-sim-tests --test smart_auto_and_clumps` |
| `network_sim` | 5 | End-to-end deterministic network SLAs for bursty loss, jitter/reordering, mid-stream drift sign flips, varying HAL burst sizes, and sample-rate mismatch | `cargo test --release -p audioshare-sim-tests --test network_sim` |
| `dsp_robustness` | 4 | NaN input poisoning resilience across Studio DSP, true-peak limiter continuity across preamp sweeps, decoupler underrun keepalive dither, and QR URI escaping / IPv6 formatting | `cargo test --release -p audioshare-sim-tests --test dsp_robustness` |
| `property_engine_invariants` | 8 | Property-based invariants for OWD tracking, WSOLA, clock drift loop, LossGovernor, and wire v3 codecs | `cargo test --release -p audioshare-sim-tests --test property_engine_invariants` |
| `trace_replay_tests` | 5 | Synthetic Samsung RC3 clump trace roundtrip, clumpy-AP clock-anchor anti-windup, FEC healing on custom loss/clump traces, DTX heartbeat + wake replay, and WAV dump header validation | `cargo test --release -p audioshare-sim-tests --test trace_replay_tests` |
| `host_lifecycle` | 3 | Repeated `HostEngine` start/stop port hygiene, kicked-peer reconnection at `feedback_seq=1`, and stale rejection-counter reset on PIN change | `cargo test --release -p audioshare-sim-tests --test host_lifecycle` |
| `platform_glue` | 2 | Windows PowerShell UAC `-EncodedCommand` quoting for spaced/Unicode paths plus compile-time source guard on `discovery_and_os.rs` | `cargo test --release -p audioshare-sim-tests --test platform_glue` |

Plus **12** crate-level library tests (`cargo test --release -p audioshare-sim-tests --lib`, including `extreme_loss_tests` 30% bursty-loss guards), totaling **95** `audioshare-sim-tests` tests (**93** default + **2** `#[ignore]`).

## Using `sim_probe` for Debugging and Regressions

List all built-in scenarios, transport models, codecs, and continuous test signals:

```bash
cargo run -p audioshare-sim-tests --bin sim_probe -- --list
```

### `sim_probe` CLI Flags

| Flag | Description |
| --- | --- |
| `--list` | List all built-in scenarios, transport models, codecs, and continuous test signals |
| `--scenario <id>` / `--preset <id>` | Load a built-in scenario preset before applying explicit flag overrides |
| `--codec <name>` | Override codec: `smart_auto`, `lossless_16`, `lossless_24`, `raw_pcm16`, `vbr_<kbps>k`, `opus_<kbps>k`, or `max_stab_96k` |
| `--signal <name>` | Select test signal: `slow_melody`, `high_melody`, `slow_high_duo`, `music_like`, `melody_then_silence`, `track_fade_and_attack`, `hard_panned_stereo`, `hot_master_0dbfs`, `sine_1k`, `quiet_sine_1k`, `sine_sweep`, `transient`, or `silence` |
| `--transport <name>` | Select network model (e.g. `wifi_clean`, `wifi_moderate`, `wifi_harsh`, `wifi_ramp190`, `wifi_step180`, `wifi_bimodal170`, `wifi_dolby_session2`, `wifi_ap_clump_184`; run `--list` for all) |
| `--preset-mode <mode>` | Select stream latency preset: `balanced`, `gaming`, or `audiophile` |
| `--hal-ms <ms>` | Client output HAL callback period in ms (e.g. `5`, `10`, `20`, `26.67`) |
| `--rate <hz>` | Client output sample rate in Hz (e.g. `44100`, `48000`, `96000`) |
| `--cap-rate <hz>` | Host capture sample rate in Hz (default `48000`) |
| `--drift <ppm>` | Host capture clock drift in ppm (e.g. `-200`, `0`, `+200`) |
| `--secs <sec>` | Simulation duration in seconds |
| `--sf <1..4>` | Subframes per TX packet (clamped to `1..=4`) |
| `--bt-coex` | Enable 2.4 GHz Bluetooth A2DP coexistence simulation on Wi-Fi |
| `--smart-dtx` | Enable Smart DTX silence suppression |
| `--trace-in <path>` | Replay a recorded packet-arrival CSV trace instead of live TX + network |
| `--events` | Print chronological `SimEvent` timeline (codec switches, scan shield, trims, resyncs, DTX) |
| `--dump-wav <dir>` | Write aligned `ref.wav`, `out.wav`, and `diff.wav` (32-bit IEEE float) into `<dir>` |
| `--csv` | Emit a machine-readable single-row CSV quality summary |
| `-h`, `--help` | Show CLI usage help |

### Copy-Paste `sim_probe` Examples

Run a preset scenario with chronological protocol/buffering events:

```bash
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_dolby_session2 --events
```

Custom closed-loop run with Gaming preset, 2.4 GHz BT coexistence, Smart DTX, 44.1→48 kHz resampling, +150 ppm drift, and 1-subframe packets:

```bash
cargo run --release -p audioshare-sim-tests --bin sim_probe -- \
  --codec smart_auto \
  --signal music_like \
  --transport wifi_moderate \
  --preset-mode gaming \
  --bt-coex \
  --smart-dtx \
  --cap-rate 48000 \
  --rate 44100 \
  --drift 150 \
  --sf 1 \
  --secs 20 \
  --events
```

Custom closed-loop run with 190 ms Wi-Fi ramp, 26.67 ms HAL (Dolby 1280-frame burst), and WAV export (`ref.wav`, `out.wav`, `diff.wav`):

```bash
cargo run --release -p audioshare-sim-tests --bin sim_probe -- \
  --codec smart_auto \
  --signal slow_high_duo \
  --transport wifi_ramp190 \
  --hal-ms 26.67 \
  --secs 22 \
  --events \
  --dump-wav /tmp/audioshare_probe_wavs
```

Replay a recorded packet-arrival CSV trace (`seq,send_ms,arrival_ms,lost,subframes,codec_mode`):

```bash
cargo run --release -p audioshare-sim-tests --bin sim_probe -- \
  --trace-in path/to/trace.csv \
  --signal slow_high_duo \
  --hal-ms 26.67 \
  --events \
  --csv
```

## Trace CSV Format

```csv
seq,send_ms,arrival_ms,lost,subframes,codec_mode
0,0.000,2.300,0,4,opus_160k
4,10.000,12.100,0,4,opus_160k
8,20.000,0.000,1,4,opus_160k
```

Supported `codec_mode` values: `lossless_16`, `lossless_24`, `raw_pcm16`, `opus_<kbps>k` (for example `opus_160k`, `opus_256k`), and `silence_heartbeat`.

## Related Documentation

- [Project Overview & Quick Start](../../README.md)
- [System Architecture](../../docs/architecture.md)
- [CLI & Diagnostics Reference](../../docs/cli-and-diagnostics.md)
