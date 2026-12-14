# AudioShare Ultra Documentation

Welcome to the official documentation hub for **AudioShare Ultra (`v1.1-dev`)**—an open-source, ultra-low-latency PC-to-Android audio streaming and Phone-to-PC virtual microphone suite written in pure Rust for Windows, Linux, and Android (`8.0–17`, API `26–37`).

Looking for downloads, feature comparisons, or the quick overview? Return to the [Project README](../README.md).

## Guides

| Guide | When to Read | What It Covers |
| --- | --- | --- |
| **[Quick Start Guide](quick-start.md)** | Setting up for the first time on Windows, Linux, or Android | Installing builds, 1-click `StreamPreset` (`Balanced` / `Gaming` / `Audiophile`), QR/PIN pairing, Android 17 Local Network Permission, USB ADB & Tethering, Virtual Microphone (`Phone -> PC` / `Phone -> Spk`), Per-App Isolation, Studio Console controls, and Party Mode |
| **[Architecture & Audio Engine](architecture.md)** | Understanding how the audio pipeline and protocol work under the hood | `wire v3` (`0xA5` / `ASULCTR3`), 16/24-bit adaptive `0/1/2`-order LPC + stateless LPC-RED, native `2.5 / 5.0 / 10.0 ms` Opus RLD (`opus-rs`), SmartAuto Wi-Fi/BT coexistence, Studio DSP (EQ, Compressor, Limiter, Spatial), sub-sample WSOLA PLC, 20-tap Kaiser-sinc resampler, and ChaCha20-Poly1305 AEAD security |
| **[CLI & Diagnostics Reference](cli-and-diagnostics.md)** | Running headless hosts/clients, benchmarks, or diagnosing stream telemetry | Full `as-ultra` command reference (`--preset`, `benchmark --opus`, `soak`), environment variables, live latency/FEC telemetry counters, `scan_shield` & `bt_10ms_gate` signals, and `sim_probe` |
| **[Troubleshooting & Tuning](troubleshooting.md)** | Fixing audio dropouts, discovery issues, firewall blocks, or protocol mismatches | `wire v2` vs `wire v3` mismatch resolution, 2.4 GHz Wi-Fi + Bluetooth coexistence, Windows Firewall per-executable block-rule purge (`65530–65532/UDP`), Windows VB-Cable, Linux PipeWire/PulseAudio, 1 kHz speaker ping & 30s WAV export, and Android 17 permissions / Doze |
| **[Known Issues & Deferrals](issue-tracker.md)** | Checking verified platform caveats or intentional `v1.1` deferrals | Documented issues with root causes, workarounds, and trade-offs (e.g., Windows OS volume sync vs. WASAPI loopback double-attenuation) |
| **[Roadmap (`v1.0.0` → `v2.0`)](ROADMAP.md)** | Tracking shipped features, upcoming milestones, and architectural trade-offs | Shipped `v1.0.x` baseline, `v1.1-dev` milestones (`wire v3`, Studio DSP, SmartAuto Mesh Roam & BT Coex, Studio Console v4 & Android Compose UI), planned `v1.2` and `v2.0` (`ASULVID1`) work, and rejected designs |
| **[`v1.1-exp` Experiments & Trade-Offs](v1.1-exp-experiments.md)** | Reviewing `v1.1-exp` optimization cycles, benchmarks, and simulation results | Cycle-by-cycle AVX-512/PCLMULQDQ hot-path benchmarks, `sim_probe` & `wifi_harsh` results, formal invariant fixes, reverted dead ends, and latency/quality trade-offs |
| **[Network Simulation & CI Gate Suite](../crates/sim-tests/README.md)** | Running deterministic packet-loss/jitter tests or validating audio engine changes | Deterministic network emulator, the **23-test CI quality gate**, `v1.1` `wire v3` simulation suites, and the `sim_probe` harness |

## `v1.1-dev` Highlights

- **`wire v3` Protocol (`0xA5` / `ASULCTR3`):** Expanded authenticated header and feedback frames with automatic `wire v2` (`0xA4` / `ASULCTR2`) mismatch detection.
- **Unified `StreamPreset` & `ASULHST3` Sync:** 1-click **Balanced**, **Gaming**, and **Audiophile** modes synchronized host-to-client via **`ASULHST3`** across Desktop GUI, Android, and CLI (`--preset`).
- **Upgraded Lossless & Compressed Codecs:** Native **`2.5 / 5.0 / 10.0 ms`** Opus RLD framing (retaining 2.5 ms CELT lookahead) plus stateless **LPC-RED** for lossless packet recovery.
- **Studio DSP & Studio Console v4:** Real-time **EQ, Compressor, Limiter, and Spatial** DSP, Carbon-Obsidian Dark & Braun Light desktop themes, double-click / double-tap slider reset, 1 kHz speaker ping, and 30s WAV snapshot export.
- **Android 17 (`targetSdk = 37`) Ready:** Built-in `ACCESS_LOCAL_NETWORK` permission flow, Material You dynamic themes, 52-bar Hero Halo VU ring, MediaStore WAV export, and Wake-on-LAN (WoL).

## Release Compatibility

- All `v1.0.x` releases (including `v1.0.0-rc.5`, `v1.0.0-rc.6`, `v1.0.0` GA, and `v1.0.1`) share the frozen **`wire v2`** protocol (`WIRE_MAGIC = 0xA4`, `ASULCTR2`).
- `v1.1-dev` introduces **`wire v3`** (`WIRE_MAGIC = 0xA5`, `ASULCTR3`) with automatic `v2`/`v3` protocol mismatch detection across desktop and Android peers. Both endpoints must run matching `v1.1` builds to stream over `wire v3`.
