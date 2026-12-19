# AudioShare Ultra Documentation

Complete user and developer documentation for **AudioShare Ultra** (`v1.3-refactor` / `wire v3` protocol).

## Guides

- **[Project Overview & Feature Matrix](../README.md)** — Highlights, downloads, feature comparison, and quick links.
- **[Quick Start Guide](quick-start.md)** — Setup for Wi-Fi, USB Tethering (zero-ADB), USB ADB, 1-click `StreamPreset` profiles, Browser WebAudio Party Listener, Android Phone Mic, Per-App Isolation, and Party Mode.
- **[Troubleshooting & Tuning](troubleshooting.md)** — Fixing `wire v2`/`v3` mismatches, Android 17 `ACCESS_LOCAL_NETWORK` (`EPERM`), Windows Defender Firewall per-executable `Block` rules, `Ping 1 kHz` / 30s WAV diagnostics, `scan_shield` / `bt_10ms_gate` tuning, USB setup, and VB-Cable detection.
- **[CLI Reference & Live Diagnostics](cli-and-diagnostics.md)** — `clap` 4 `as-ultra` commands (`host`, `client`, `benchmark`, `soak`, `discover`, `sonar`), `--web-listener`, `--json` output, `--latency-debug` telemetry, and workspace test commands.
- **[System Architecture & Wire v3 Protocol](architecture.md)** — Crate layout, `wire v3` (`0xA5` / `ASULCTR3`), `ASULCAP1` capability negotiation, unified `RxCore`, `PacketTransport` & Audio/OS HAL traits, `web_listener`, `LatencySonar`, Warm-Standby USB failover, `<10 ms` sidetone, and the 15-suite simulation harness.
- **[Known Issues & Intentional Deferrals](issue-tracker.md)** — Verified platform limitations (Windows WASAPI loopback volume mirroring, Android Party Mode host speaker offset) and workarounds.
- **[Roadmap](ROADMAP.md)** — Shipped `v1.0` → `v1.3` milestones, verification rollups, and `v2.0` evaluations.
- **[Changelog](../CHANGELOG.md)** — Full version history and `v1.3-refactor` changes.
- **[Simulation Harness](../crates/sim-tests/README.md)** — Offline deterministic simulator (`15` integration suites, `sim_probe` 20-scenario matrix).
- **[v1.1 Experimental Notes](v1.1-exp-experiments.md)** — Historical notes on experimental tuning passes.
