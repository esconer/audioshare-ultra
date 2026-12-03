# AudioShare Ultra Documentation

Welcome to the official documentation for **AudioShare Ultra**—an open-source, ultra-low-latency PC-to-Android audio streaming and Phone-to-PC virtual microphone suite written in Rust.

## Guides

- **[Quick Start Guide](quick-start.md)** — Installing and pairing on Windows, Linux, and Android over Wi-Fi, USB ADB, or USB Tethering; setting up the Virtual Microphone, Per-App Audio Isolation, and Party Mode.
- **[Architecture & Audio Engine](architecture.md)** — Deep dive into the `wire v2` protocol, 16/24-bit LPC and Opus RLD (`opus-rs`) codecs, loss-adaptive `(1, 3)/(1, 4)` RED interleaving, sub-sample WSOLA PLC, the 20-tap Kaiser-windowed sinc resampler, and ChaCha20-Poly1305 security.
- **[CLI & Diagnostics Reference](cli-and-diagnostics.md)** — Full `as-ultra` command reference, environment variables, interpreting live latency/recovery telemetry, and running `sim_probe` and the `ci_quality_gate` suite.
- **[Troubleshooting & Tuning](troubleshooting.md)** — Practical fixes for 2.4 GHz Wi-Fi + Bluetooth coexistence, firewall rules (`65530–65532/UDP`), Windows VB-Cable, Linux PipeWire/PulseAudio, and Android Doze/audio focus.

## Release Compatibility

All `v1.0.x` releases (including `v1.0.0-rc.5`, `v1.0.0-rc.6`, and `v1.0.0` GA) share the frozen **`wire v2`** protocol (`WIRE_MAGIC = 0xA4`, `ASULCTR2`), so desktop hosts and Android clients across the `v1.0.x` line interoperate without wire breaks.
