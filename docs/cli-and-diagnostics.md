# CLI & Diagnostics Reference

The `as-ultra` CLI provides headless host/client streaming, live latency diagnostics, and deterministic network-emulation benchmarks for AudioShare Ultra (`v1.1-dev`).

## Commands & Flags

```bash
# Start a desktop audio host
as-ultra host [--test-tone] [--usb] [--virtual-speaker] [--pin <PIN>] [--preset <balanced|gaming|audiophile>] [--vbr] [--latency-debug]

# Connect a desktop client to a host (defaults to 127.0.0.1:65530; port defaults to 65530)
as-ultra client <host-ip[:port]> [--pin <PIN>] [--preset <balanced|gaming|audiophile>] [--latency-debug]

# Run the built-in packet-loss and latency microbenchmark (add --opus to also benchmark Opus RLD)
as-ultra benchmark [--opus]

# Run a deterministic network-emulator soak test (defaults: --seconds 60 --drift-ppm -200 --loss-pct 3)
as-ultra soak [--seconds N] [--drift-ppm D] [--loss-pct P] [--opus]
```

### Copy-Paste Examples

```bash
# Low-latency gaming host over USB with PIN encryption and live latency HUD
as-ultra host --usb --preset gaming --pin 4829 --latency-debug

# Connect a client in audiophile preset with matching PIN
as-ultra client 192.168.1.42 --preset audiophile --pin 4829 --latency-debug

# Benchmark lossless LPC + ADPCM FEC alongside Opus RLD (256 kbps, 1,000 subframes)
as-ultra benchmark --opus

# 120-second Opus soak test at +150 ppm clock drift and 5% packet loss
as-ultra soak --seconds 120 --drift-ppm 150 --loss-pct 5 --opus
```

### Flag Summary

| Flag | Applies To | Default / Behavior |
| --- | --- | --- |
| `--preset <MODE>` / `--preset=<MODE>` | `host`, `client` | Selects the streaming preset: `balanced` (default), `gaming`, or `audiophile`. On `host`, `gaming` switches framing to 1 subframe/packet (`2.5 ms` pacing) and sets the preset's quality profile; on `client`, `gaming` enables `gaming_mode_hard_lock` and requests the matching mode from the host |
| `--pin <PIN>` / `--pin=<PIN>` | `host`, `client` | Encrypts the session with ChaCha20-Poly1305 using the specified PIN (strictly rejects empty, missing, or flag-like values to prevent silent downgrade) |
| `--usb` | `host` | Optimizes framing for wired USB (`1 sf` / `2.5 ms` packets) |
| `--virtual-speaker` | `host` | Automatically routes system audio through the virtual speaker sink while clients are connected |
| `--test-tone` | `host` | Generates a synthetic test tone instead of capturing system audio |
| `--vbr` | `host` | Forces the zero-lookahead pure-Rust VBR fallback instead of the default bundled Opus RLD codec |
| `--latency-debug` / `--debug` | `host`, `client` | Enables live component-level latency breakdown (also enabled via `AUDIOSHARE_LATENCY_DEBUG=1` or `true`) |
| `--opus` | `benchmark`, `soak` | In `benchmark`, adds an Opus RLD (256 kbps) encode/decode CPU time and size-reduction pass; in `soak`, runs the soak emulator with Opus RLD instead of lossless LPC |
| `--seconds <N>` / `--seconds=<N>` | `soak` | Duration of the network-emulator soak test in seconds (`>= 1`, default `60`) |
| `--drift-ppm <D>` / `--drift-ppm=<D>` | `soak` | Simulated host/client clock drift in ppm (default `-200`) |
| `--loss-pct <P>` / `--loss-pct=<P>` | `soak` | Simulated packet loss percentage (`0..=100`, default `3`) |

## Reading the Client Diagnostics Snapshot

Both the desktop GUI and Android app (**Copy Diag**) export the multi-line output of `ClientTelemetry::diagnostics_summary()` for debugging Wi-Fi, Bluetooth, or HAL issues:

```text
Client Latency: packet_interval_ms=5.00 network_jitter_ms=1.14 adaptive_buffer_ms=15.00 target_buffer_ms=15.00 buffered_audio_ms=23.71 group_sync_extra_ms=0.00 hardware_delay_ms=5 bluetooth_delay_ms=0 output_buffer_ms=5.00 codec_lookahead_ms=2.50 prebuffer_ready=true codec_mode=4 (Opus RLD) estimated_one_way_ms=27.5
Client Stream: late_subframes_dropped=0 stream_resyncs=0 trims=12 max_consecutive_plc=4 subframes (10.0ms) aaudio_xrun_count=0 scan_shield_active=false scan_shield_ms=0.0
Client Recovery: fec_healed_frames=727 plc_extrapolated_frames=14 plc_live=10 plc_gap=4 clock_drift_ppm=12 auth_failures=0
```

| Metric | Healthy Target | What It Measures / What Abnormal Values Indicate |
| --- | --- | --- |
| `packet_interval_ms` | `2.50` (USB/Gaming), `5.00` (Wi-Fi), `10.00` (BT coex) | Sender packet bundling interval (`subframe_count * 2.5 ms`) |
| `network_jitter_ms` | `< 5.0` ms on clean 5 GHz Wi-Fi | RFC 3550 inter-arrival jitter estimate |
| `adaptive_buffer_ms` / `target_buffer_ms` | `5.0–25.0` ms on clean Wi-Fi | Adaptive jitter cushion before group sync (`adaptive_buffer_ms`) and final clamped FIFO target (`target_buffer_ms`) |
| `buffered_audio_ms` | Tracks near `target_buffer_ms` | Live combined sequencer + output FIFO depth |
| `group_sync_extra_ms` | `0.00` ms (single client) | Effective extra FIFO delay added for multi-device group-sync alignment after FIFO clamping |
| `hardware_delay_ms` / `bluetooth_delay_ms` | `4–6` ms wired / `145–185` ms A2DP | Physical DAC latency (`AAudioStream_getTimestamp`) or Bluetooth A2DP codec delay (separate from Wi-Fi latency) |
| `output_buffer_ms` | `5.00` ms desktop CPAL / `0.00` ms Android | Platform output-stage buffer contribution included in `estimated_one_way_ms` |
| `codec_lookahead_ms` | `0.00` ms (Lossless/VBR) / `2.50` ms (Opus RLD) | Algorithmic encoder lookahead of the active `codec_mode` |
| `prebuffer_ready` | `true` during playback | Whether the client prebuffer has filled enough to start playback; `false` indicates initial fill or post-resync refill |
| `aaudio_xrun_count` | `0` | Audio HAL buffer underrun (often caused by background CPU starvation or OEM power throttling) |
| `stream_resyncs` | `0` | Severe blackout (> 100–200 ms) or host restart forcing playhead resynchronization (DTX wakes excluded) |
| `late_subframes_dropped` | `0` | Subframes arriving after their playhead slot already passed (indicates jitter/clumping exceeding the FIFO target) |
| `trims` | Low / occasional | Post-stall AP-backlog trims that fast-forwarded `next_play_seq` to shed accumulated Wi-Fi delay |
| `scan_shield_active` / `scan_shield_ms` | `false` / `0.0` ms at steady state | Wi-Fi background-scan shield hold timer state and active ceiling in ms (arms automatically on scan-induced burst spikes) |
| `fec_healed_frames` | `>= 0` (healed cleanly) | Dropped Wi-Fi packets recovered transparently via Opus RED, LPC-RED, or ADPCM FEC with zero artifacts |
| `plc_extrapolated_frames` | Near `0` on clean Wi-Fi | Total unrecovered drops synthesized via PLC (`plc_live` + `plc_gap`) |
| `plc_live` | `0` on steady links | Subset of `plc_extrapolated_frames` caused by live-edge FIFO dips (buffer ran dry ahead of incoming packets) |
| `plc_gap` | `0` on clean Wi-Fi | Subset of `plc_extrapolated_frames` caused by missing-sequence network gaps behind `latest_rx_seq` (burst drops exceeding FEC/RED depth) |
| `clock_drift_ppm` | `±20` to `±200` ppm | Normal crystal offset between PC and client; values pinned near `±600` ppm suggest sustained burst stalls |
| `auth_failures` | `0` | Wrong PIN or unencrypted client attempting to connect to a PIN-protected host |

## Host Diagnostics Summary

The desktop host exports a single-line sender snapshot via `HostTelemetry::diagnostics_summary()` for diagnosing capture stalls, adaptive bitrate/codec decisions, and client-reported link health:

```text
Host: profile=SmartAuto codec=Opus RLD opus=true bitrate=256kbps pkt_interval=5.00ms subframes=2 dtx=false smart_dtx=true packets_sent=12480 bytes_sent=1996800 send_err=0 cap_buf=2.50ms cap_max_gap=5ms cap_gaps_gt20ms=0 cap_overflows=0 rebinds=0 rej_hs=0 true_loss=0pm late_drop=0pm jitter_p95=1140us owd_grad=0 v2_mismatch=0 bt_10ms_gate=false
```

| Field | Healthy Target | Description |
| --- | --- | --- |
| `profile` | Configured `QualityProfile` (e.g. `SmartAuto`) | Active host quality profile governing lossless vs. compressed switching and bitrate bounds |
| `codec` | Active wire codec name (e.g. `Opus RLD`, `Lossless 16-bit`) | Current wire codec mode being transmitted |
| `opus` | `true` (default) / `false` (`--vbr`) | Whether Opus RLD is preferred over the pure-Rust VBR fallback when compressing |
| `bitrate` | `96kbps`–`510kbps` (effective TX rate) | Actual compressed bitrate used by the TX loop after profile clamping/flooring |
| `pkt_interval` / `subframes` | `2.50ms`/`1`, `5.00ms`/`2`, or `10.00ms`/`4` | TX packet pacing interval and bundled 2.5 ms subframes per datagram |
| `dtx` / `smart_dtx` | `smart_dtx=true`; `dtx=true` only during silence | Whether Smart DTX silence suppression is enabled (`smart_dtx`) and currently suppressing silent audio (`dtx`) |
| `packets_sent` / `bytes_sent` / `send_err` | `send_err=0` | Total UDP packets/bytes transmitted and non-zero socket send errors |
| `cap_buf` | `~2.5–10.0ms` | Current OS audio capture buffer depth |
| `cap_max_gap` / `cap_gaps_gt20ms` | `cap_max_gap <= 20ms`, `cap_gaps_gt20ms=0` | Longest capture-callback gap and count of gaps strictly exceeding 20 ms after warmup; high values indicate an OS audio-stack stall rather than Wi-Fi loss |
| `cap_overflows` / `rebinds` | `0` | Capture ring-buffer overflows and hot-plug capture device rebinds |
| `rej_hs` | `0` | Rejected client handshakes (wrong PIN or malformed auth) |
| `true_loss` | `0pm` (per-mille, `‰`) | Worst active client `true_loss_permille` reported in `ASULCTR3` feedback |
| `late_drop` | `0pm` (per-mille, `‰`) | Worst active client `late_drop_permille` reported in `ASULCTR3` feedback |
| `jitter_p95` | `< 5000us` on clean 5 GHz Wi-Fi | Worst active client 95th-percentile inter-arrival jitter in microseconds (`ASULCTR3`) |
| `owd_grad` | Near `0` (tenths of a ms) | Highest active client one-way delay gradient (`owd_gradient_ms_x10` from `ASULCTR3`); positive values signal growing queue buildup |
| `v2_mismatch` | `0` | Count of rejected legacy wire v2 (`0xA4` / `ASULCTR2`) packets; non-zero means an outdated `v1.0.x` client is trying to connect |
| `bt_10ms_gate` | `false` (or `true` during 2.4 GHz BT coex) | Whether the Bluetooth 2.4 GHz coexistence 10 ms (`sf=4`) hysteresis gate is currently active |

## Running Quality Gates & `sim_probe`

AudioShare Ultra includes a deterministic simulation harness in [`crates/sim-tests`](../crates/sim-tests/README.md):

```bash
# Full release workspace test suite (815 workspace tests: 795 default + 20 #[ignore], including 23 CI quality gates)
cargo test --release --workspace

# Run the 23-test CI quality gate with hot-path CPU timings
cargo test --release -p audioshare-sim-tests --test ci_quality_gate -- --nocapture

# Run long-duration Smart Auto & bimodal latency stress tests (2 #[ignore] tests)
cargo test --release -p audioshare-sim-tests -- --ignored

# Probe an individual network scenario
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_clean_music
cargo run --release -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_bt_a2dp_44k1_coex
```

## Related Documentation

- [Project Overview & Quick Start](../README.md)
- [Documentation Index](README.md)
- [System Architecture](architecture.md)
- [Troubleshooting Guide](troubleshooting.md)
- [Simulation Harness (`audioshare-sim-tests`)](../crates/sim-tests/README.md)
