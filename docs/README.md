# AudioShare Ultra Documentation

Complete user and developer documentation for **AudioShare Ultra** (`wire v3` protocol).

## Guides

- **[Project Overview & Feature Matrix](../README.md)** — Highlights, downloads, signature verification, feature comparison, and quick links.
- **[Quick Start Guide](quick-start.md)** — Setup for Wi-Fi, USB Tethering (zero-ADB), USB ADB, 1-click `StreamPreset` profiles, Cinema Mode lip-sync (`mpv`/`VLC`), Browser WebAudio Party Listener (with ephemeral `?token=` QR guard), Android Phone Mic (Input Boost, RNNoise, Speaker-Bleed Ducking, PTT, `<10 ms` sidetone), Per-App Isolation, Party Mode, and opt-in auto-updates.
- **[Troubleshooting & Tuning](troubleshooting.md)** — Fixing `wire v2`/`v3` mismatches, Android 17 `ACCESS_LOCAL_NETWORK` (`EPERM`), Windows Defender Firewall per-executable `Block` rules, Browser WebAudio `403` token refresh, quiet Android/OnePlus Phone Mic boost & echo ducking, `USB · ADB` vs `USB · Tether` diagnostics, Cinema Mode lip-sync, `Ping 1 kHz` / 30s WAV diagnostics, `scan_shield` / `bt_10ms_gate` tuning, and Windows VB-Cable / BT VLC sync cards.
- **[CLI Reference & Live Diagnostics](cli-and-diagnostics.md)** — `clap` 4 `as-ultra` commands (`host`, `client`, `benchmark`, `soak`, `discover`, `sonar`), `--web-listener`, `--json` output, `--latency-debug` & `AUDIOSHARE_LATENCY_DEBUG` telemetry, `sim_probe` flags, workspace test commands (`1,302` tests), and `56` Kani formal verification harnesses.
- **[System Architecture & Wire v3 Protocol](architecture.md)** — Crate layout, `wire v3` (`0xA5` / `ASULCTR3` / `0xB3` bundle), `ASULCAP1` capability negotiation (`AES-128-GCM`, `OpusComplexity`, bundling), unified `RxCore`, `recvmmsg`/`SO_TIMESTAMPNS` & `sendmmsg`, `PacketTransport` & Audio/OS HAL traits, `aarch64` NEON + `x86_64` AVX2/AVX-512 SIMD, Cinema Mode lip-sync (`19847/TCP`), `web_listener` ephemeral token guard, `LatencySonar`, Warm-Standby USB failover, `<10 ms` sidetone, opt-in updater, `56` Kani proofs, and the 18-suite simulation harness.
- **[Known Issues & Intentional Deferrals](issue-tracker.md)** — Verified platform limitations (opt-in Windows WASAPI volume mirroring gating, Android Party Mode host speaker offset) and workarounds.
- **[Roadmap](ROADMAP.md)** — Shipped `v1.0` → `v1.3` & `exp/audio-peak` milestones, verification rollups, post-audit backlog, and `v2.0` camera architecture.
- **[Changelog](../CHANGELOG.md)** — Full version history and release notes (including `exp/audio-peak` unreleased changes).
- **[Simulation Harness](../crates/sim-tests/README.md)** — Offline deterministic simulator (`18` integration suites, `126` crate tests, `sim_probe` 29-scenario matrix).
- **[`exp/audio-peak` Experiments & Benchmark Log](exp-audio-peak-experiments.md)** — Full wave-by-wave engineering log, formal verification audit, and `v1.1.1` / `v1.2.0` / `exp/audio-peak` benchmark results.
- **[v1.1 Experimental Notes](v1.1-exp-experiments.md)** — Historical notes on early experimental tuning passes.
