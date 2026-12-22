# AudioShare Ultra Documentation

Complete user and developer documentation for **AudioShare Ultra** (`v1.3-dev` / `1.2.0-beta.2` · `wire v3` protocol).

## Guides

- **[Project Overview & Feature Matrix](../README.md)** — Highlights, downloads, signature verification, feature comparison, and quick links.
- **[Quick Start Guide](quick-start.md)** — Setup for Wi-Fi, USB Tethering (zero-ADB), USB ADB, 1-click `StreamPreset` profiles, Browser WebAudio Party Listener (with ephemeral `?token=` QR guard), Android Phone Mic (RNNoise, PTT, `<10 ms` sidetone), Per-App Isolation, Party Mode, and opt-in auto-updates.
- **[Troubleshooting & Tuning](troubleshooting.md)** — Fixing `wire v2`/`v3` mismatches, Android 17 `ACCESS_LOCAL_NETWORK` (`EPERM`), Windows Defender Firewall per-executable `Block` rules, Browser WebAudio `403` token refresh, `Ping 1 kHz` / 30s WAV diagnostics, `scan_shield` / `bt_10ms_gate` tuning, USB setup, and Windows VB-Cable / BT VLC sync cards.
- **[CLI Reference & Live Diagnostics](cli-and-diagnostics.md)** — `clap` 4 `as-ultra` commands (`host`, `client`, `benchmark`, `soak`, `discover`, `sonar`), `--web-listener`, `--json` output, `--latency-debug` telemetry, workspace test commands (`1,126` tests), and Kani formal verification harnesses.
- **[System Architecture & Wire v3 Protocol](architecture.md)** — Crate layout, `wire v3` (`0xA5` / `ASULCTR3`), `ASULCAP1` capability negotiation, unified `RxCore`, `PacketTransport` & Audio/OS HAL traits, `aarch64` NEON + `x86_64` AVX2/AVX-512 SIMD, `web_listener` ephemeral token guard, `LatencySonar`, Warm-Standby USB failover, `<10 ms` sidetone, opt-in updater, `11` Kani proofs, and the 15-suite simulation harness.
- **[Known Issues & Intentional Deferrals](issue-tracker.md)** — Verified platform limitations (opt-in Windows WASAPI volume mirroring gating, Android Party Mode host speaker offset) and workarounds.
- **[Roadmap](ROADMAP.md)** — Shipped `v1.0` → `v1.3` milestones, verification rollups, post-audit backlog, and `v2.0` camera architecture.
- **[Changelog](../CHANGELOG.md)** — Full version history and `v1.3-dev` (`1.2.0-beta.2`) changes.
- **[Simulation Harness](../crates/sim-tests/README.md)** — Offline deterministic simulator (`15` integration suites, `120` crate tests, `sim_probe` 20-scenario matrix).
- **[v1.1 Experimental Notes](v1.1-exp-experiments.md)** — Historical notes on experimental tuning passes.
