# `audioshare-sim-tests` — Offline Simulation & Regression Harness

`audioshare-sim-tests` runs deterministic, wall-clock-independent simulations of the full AudioShare Ultra audio pipeline (`HostEngine` → Wire v3 / FEC / Opus RED / AEAD → impairment channel → `ZeroJitterSequencer` → `ClockDriftResampler` → `BauerCrossfeed` / `StudioEq` / `TruePeakLimiter`) without needing real audio hardware, Wi-Fi cards, or Android devices.

## Inventory (`21` Integration Suites — `133` Default + `2` `#[ignore]` = `135` Crate Tests)

The crate contains `14` library unit tests (`engine_sim`, `lib`, `metrics`, `trace_replay`), `5` `sim_probe` CLI validation unit tests (`src/bin/sim_probe.rs`), and `21` integration test suites (`114` default + `2` `#[ignore]` long stress sims = `116` integration tests):

| Suite | Tests | What It Verifies |
| --- | --- | --- |
| `ci_quality_gate` | 23 | Release-blocking latency, loss-healing, SNR, clipping, and SmartAuto quality gates |
| `dsp_robustness` | 4 | EQ, crossfeed, DRC, and true-peak limiter stability under hot/stepped inputs |
| `exp_bundled_loss_sims` | 1 | Adaptive `0xB3` subframe bundling under burst loss and loss-gate hysteresis fallback |
| `exp_lipsync_drift_sims` | 1 | Cinema Mode lip-sync delay reporting and clock-drift stability |
| `exp_phone_mic_uplink_sims` | 4 | Phone Mic uplink Input Boost, soft-knee limiting, RNNoise, Speaker-Bleed Ducking, and `stream_epoch` restarts |
| `host_lifecycle` | 3 | Host start/stop, virtual speaker/mic lifecycle, and clean teardown invariants |
| `muxamed241_trace_regression` | 3 | Issue #5 (`Muxamed241`) real-world trace replay verifying bounded live-edge PLC anchor offset and Opus trim continuity |
| `network_sim` | 5 | Loss, jitter, reordering, and MTU fragmentation recovery |
| `platform_glue` | 2 | Cross-platform control-plane and OS integration glue invariants |
| `property_engine_invariants` | 8 | Deterministic property tests for RFC 1982 wraparound, clump resync, loss window bounds, BT coex 10 ms gate, group-sync FIFO padding, preset roundtrip, and randomized Wi-Fi impairment |
| `protocol_security` | 9 | ChaCha20-Poly1305 AEAD, replay window, nonce binding, and PIN mismatch rejection |
| `session4_sf2_clump_regression` | 1 | Session 4 `sf=2` deep-cushion AP-clump regression guard (`trims=0`, `xruns=0`, bounded tail latency) |
| `smart_auto_and_clumps` | 4 + 1 `#[ignore]` | SmartAuto dwell/anti-flap, scan-shield arming/decay, BT 10 ms gate, and long stress sim |
| `trace_replay_tests` | 6 | Deterministic replay of real-world Wi-Fi/BT/roam packet-delay traces and trace-schema guards |
| `v1_1_edge_case_sims` | 6 | `v1.1` edge cases: roam rebind, DTX silence transitions, and burst recovery |
| `v1_1_wire_v3_sims` | 7 | `wire v3` (`0xA5` / `ASULCTR3`) header, telemetry, `StreamPreset`, and legacy `v2` mismatch handling |
| `v1_2_preset_and_sync_sims` | 2 | `v1.2` `StreamPreset` switching and `GroupSyncEstimator` multi-room latency alignment |
| `v1_2_wave3_group_and_trace` | 10 | `v1.2` Wave-3 group-sync convergence, asymmetric peer delays, and trace-driven multi-peer sims |
| `v1_3_regression_bugfixes` | 3 | `v1.3` end-to-end regressions for Gaming Lock cushion clamp, USB floor recovery, and clump-stall SmartAuto gating |
| `v1_3_sonar_and_transport` | 7 | `v1.3` `LatencySonar` chirp lag estimation, `SonarCalibrationSession`, `ASULCAP1` negotiation, and `PacketTransport` abstraction |
| `wifi_and_audio_quality` | 5 + 1 `#[ignore]` | Clean 5 GHz, 2.4 GHz + BT coex, burst-loss audio quality, SNR/THD checks, and long soak sim |

## Running the Harness

```bash
# Run all default simulation & unit tests in this crate (133 tests)
cargo test -p audioshare-sim-tests

# Include the 2 long-running #[ignore] stress simulations (135 tests)
cargo test -p audioshare-sim-tests -- --include-ignored

# Run only the 23 release-blocking CI quality gates
cargo test -p audioshare-sim-tests --test ci_quality_gate

# Run the standalone 29-scenario Wi-Fi / BT / USB probe binary (CSV output)
cargo run --release -p audioshare-sim-tests --bin sim_probe
```

## Key Modules

- `src/engine_sim.rs` — Deterministic end-to-end TX/RX simulator with configurable packet loss, jitter, Wi-Fi scan clumps, clock drift, and codec/preset selection.
- `src/metrics.rs` — SNR, THD, peak amplitude, glitch/discontinuity detection, and latency percentile calculators.
- `src/signals.rs` — Deterministic test signal generators (multi-tone, swept sine, impulse, speech-like envelopes).
- `src/trace_replay.rs` — Packet-arrival trace loader and deterministic replayer for captured Wi-Fi/BT jitter logs.
- `src/bin/sim_probe.rs` — 29-scenario benchmark & impairment matrix runner emitting CSV metrics for cross-branch regression comparison (plus 5 CLI flag-validation unit tests).
