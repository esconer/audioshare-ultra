# AudioShare Ultra

**Stream PC audio to Android and use your phone as a wireless or USB PC microphone — ultra-low-latency, bit-perfect lossless, and open source for Windows, Linux, and Android.**

[![Release](https://img.shields.io/github/v/release/esconer/audioshare-ultra?include_prereleases)](https://github.com/esconer/audioshare-ultra/releases)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux%20%7C%20Android-2ea44f)
![Built with Rust](https://img.shields.io/badge/Core-Pure%20Rust-orange)

AudioShare Ultra is a real-time wireless and wired audio bridge written in Rust. Turn any Android phone (or secondary PC) into a **low-latency wireless PC speaker** or **wireless/USB PC microphone** over Wi-Fi, USB ADB, or USB tethering—with no accounts, no ads, no cloud servers, and no kernel drivers required.

> Inspired by the original [audio-share](https://github.com/mkckr0/audio-share) project, AudioShare Ultra is an independent Rust implementation engineered for deterministic low latency, 2.4 GHz Wi-Fi & Bluetooth coexistence, studio 16/24-bit lossless audio, and cross-platform reliability.

<!-- Add a side-by-side screenshot of Desktop GUI + Android App here -->
<!-- ![AudioShare Ultra Desktop and Android](docs/screenshots/hero.png) -->

## Download & Quick Start

1. Download the latest **Windows**, **Linux**, and **Android APK** binaries from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases).
2. Launch **AudioShare Ultra** on your PC and click **Start Host** (allow UDP ports `65530–65532` when prompted by your firewall).
3. Open the Android app on the same Wi-Fi network—or plug in via USB—tap your discovered PC or scan the **QR code**, and start streaming.

Need step-by-step setup for **Windows VB-Cable**, **Linux PipeWire**, **USB ADB / Tethering**, or **Per-App Capture**? See the full [Quick Start Guide](docs/quick-start.md).

## Key Features

- **Bit-Perfect Lossless & High-Bitrate Opus RLD** — Zero-lookahead causal 2nd-order LPC (16-bit and true 24-bit studio master) plus bundled pure-Rust **Opus RLD** (`RestrictedLowDelay`, 2.5 ms stereo frames up to **510 kbps**, `Smart Auto` floored at 160 kbps under high loss, `Max Stability` at 96 kbps) with seamless per-packet switching and automatic internal VBR fallback.
- **Built for Congested 2.4 GHz Wi-Fi & Bluetooth** — Loss-adaptive `(1, 3)` / `(1, 4)` Opus RED interleaving with 4-subframe constrained VBR (healing up to 4 consecutive dropped packets), `[N-1]`/`[N-2]` ADPCM FEC for lossless mode, sub-sample pitch-interpolated WSOLA/CELT packet-loss concealment with raised-cosine crossfades, and Windows 60-second background Wi-Fi scan suppression (`WlanOpenHandle`).
- **Studio Clock-Drift Immunity** — Error-relative PI clock controller and a **20-tap Kaiser-windowed sinc fractional resampler** (`44.1 / 48 / 96 kHz`) built for multi-hour sessions without pitch drift or audio XRuns.
- **Phone-to-PC Virtual Microphone (Wi-Fi & USB)** — Use your Android phone as a low-latency PC microphone for Discord, Zoom, OBS, or Teams over Wi-Fi UDP or USB ADB (`port 65532`), with automatic Windows 11 **VB-Cable** detection, 4 KiB low-latency Linux PipeWire/PulseAudio pipe streaming, and automatic sink recovery.
- **Per-App Audio Isolation** — Stream a single game, browser, or media player instead of full system audio using Windows CoreAudio Process Loopback or Linux PipeWire/PulseAudio sink-input routing.
- **Multi-Device Sync & Party Mode** — Stream from one PC to multiple phones simultaneously, or broadcast internal Android audio directly from one phone to nearby phones with user-locked codecs.
- **Dual Wired USB Paths** — Zero-touch USB ADB (`TCP_NODELAY` tunnel with auto-reconnect) and zero-ADB USB Tethering (RNDIS/NCM) alongside Wi-Fi.
- **Authenticated Encryption & Per-Host PINs** — Optional PIN/QR pairing with RFC 8439 **ChaCha20-Poly1305** AEAD (65,536-round PBKDF2-SHA256, 30-minute session salt rotation, monotonic anti-replay feedback, and automatic session-key memory zeroization) plus automatic per-host PIN memory on Android.
- **Native Low-Latency Clients** — Android Jetpack Compose app with AAudio Exclusive MMAP (plus Dolby shared-mixer and `PCM_I16`/mono fallbacks), Linux Bluetooth video lip-sync compensation (`pw-cli` / `pactl`), native `egui` desktop GUI, and `as-ultra` CLI.

## Documentation

| Guide | What It Covers |
| --- | --- |
| [Quick Start Guide](docs/quick-start.md) | Windows, Linux, and Android setup, QR/PIN pairing, Virtual Mic, Per-App Isolation, and USB modes |
| [Architecture & Audio Engine](docs/architecture.md) | `wire v2` protocol, LPC/Opus RLD codecs, adaptive RED, WSOLA PLC, Kaiser-sinc resampler, and AEAD security |
| [CLI & Diagnostics Reference](docs/cli-and-diagnostics.md) | `as-ultra` commands, flags, reading live latency/FEC telemetry, and running `sim_probe` & soak tests |
| [Troubleshooting & Tuning](docs/troubleshooting.md) | Fixing 2.4 GHz + Bluetooth clumping, firewall ports, Windows VB-Cable, PipeWire sinks, and Android Doze |

## Network Ports & Protocols

| Port | Protocol | Purpose |
| --- | --- | --- |
| `65530` | UDP / ADB TCP | PC-to-Phone primary audio stream and signed client feedback |
| `65531` | UDP | Local network auto-discovery beacon |
| `65532` | UDP / ADB TCP | Phone-to-PC Virtual Microphone and Party Mode receiver |

## Workspace Layout

```text
crates/
  protocol/       Wire v2 format, CRC16, ChaCha20-Poly1305, LPC, Opus RLD, FEC, DSP, sequencer
  host-engine/    Audio capture, downmix, limiter, discovery, SoftAP, virtual mic receiver
  client-engine/  UDP/ADB receive, adaptive jitter buffer, WSOLA/CELT PLC, AAudio/CPAL output
  desktop-gui/    Native egui desktop application (Windows & Linux)
  cli/            `as-ultra` command-line host, client, benchmark, and soak runner
  android-jni/    Android JNI bridge, AAudio output, hardware mic & Party Mode transmitter
  sim-tests/      Deterministic network emulator, 18-test CI quality gate, and `sim_probe`
android/          Self-contained Gradle project (Kotlin + Jetpack Compose)
docs/             Setup guides, architecture reference, CLI docs, and troubleshooting
.github/          Multi-platform CI and release workflow (Linux, Windows, Android)
```

## Building from Source

Requirements:

- Rust stable (edition 2021)
- **Linux:** ALSA and pkg-config development headers (`libasound2-dev` / `alsa-lib-devel`, `pkg-config`)
- **Windows:** no extra system dependencies
- **Android:** Android SDK, NDK, and `cargo-ndk`

```bash
# Desktop GUI
cargo build --release -p audioshare-desktop-gui

# CLI (`as-ultra`)
cargo build --release -p audioshare-cli

# Full test suite (500+ unit, protocol, DSP, and network-simulation tests)
cargo test --release --workspace
```

### Android Build

The `android/` directory is a self-contained Gradle project. Build the native Rust JNI library for all supported ABIs and assemble the release APK:

```bash
cargo ndk --platform 26 -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o android/app/src/main/jniLibs \
  build --release -p audioshare-android-jni

cd android
gradle assembleRelease
```

Release builds enable R8 minification and resource shrinking, with JNI entry points preserved by `proguard-rules.pro`. Signing uses environment-injected keystore secrets (`AUDIOSHARE_KEYSTORE_PATH`, `AUDIOSHARE_KEYSTORE_PASSWORD`, `AUDIOSHARE_KEY_ALIAS`, `AUDIOSHARE_KEY_PASSWORD`) in CI and falls back to the debug key for local installs.

## CLI Quick Reference

```bash
# Start a host (PC audio -> Android / desktop clients)
as-ultra host

# Connect a desktop client to a host
as-ultra client <host-ip>

# Encrypted session with automatic virtual speaker routing
as-ultra host --virtual-speaker --pin 4829
as-ultra client <host-ip> --pin 4829

# Wired USB / tethering mode + live component latency breakdown
as-ultra host --usb --latency-debug

# Deterministic network-emulator soak test (+-200 ppm drift + jitter + loss)
as-ultra soak --seconds 60 --drift-ppm -200 --loss-pct 3 --opus
```

See [docs/cli-and-diagnostics.md](docs/cli-and-diagnostics.md) for all flags, environment variables, and diagnostic counters.

## Compressed Codec Selection

Lossless profiles always use the zero-lookahead LPC codec. For compressed profiles (`Smart Auto` fallback, `Low-Latency Compressed`, and `Max Stability`), the host supports two self-identifying backends:

| Backend | Wire tag | Lookahead | Notes |
| --- | --- | --- | --- |
| Opus RLD (`opus-rs` 0.1.42) | `0x7F` | 2.5 ms | Default in Desktop GUI and Android app (pure Rust, BSD-3-Clause) |
| Pure-Rust VBR | `0x7E` | 0 ms | Zero-lookahead fallback (`as-ultra host --vbr` or automatic fallback) |

Opus RLD runs at 48 kHz with 2.5 ms stereo frames (`RestrictedLowDelay`); its 2.5 ms lookahead is accounted for explicitly in the client latency estimate. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party licenses.

## Frequently Asked Questions

**Can I use my Android phone as a PC speaker without Wi-Fi?**
Yes. Connect over USB using either USB Debugging (ADB) or standard USB Tethering (RNDIS/NCM, no ADB needed) for `< 17 ms` lossless streaming.

**Can I use my Android phone as a PC microphone on Windows and Linux?**
Yes. Enable **Phone Mic** in the Android app to stream to your PC over Wi-Fi or USB (`port 65532`). Linux creates a native PipeWire/PulseAudio virtual microphone automatically; Windows routes directly into VB-Cable (`VB-Audio Virtual Cable`).

**Why is latency higher when using Bluetooth earbuds or Dolby Atmos?**
Bluetooth A2DP hardware adds ~145–185 ms of physical playback delay and Android's Dolby Atmos / system EQ path routes through the shared audio mixer rather than Exclusive MMAP. AudioShare Ultra reports hardware and Bluetooth delay separately from network latency.

**Does AudioShare Ultra require an account, internet access, or kernel drivers?**
No. All streaming, discovery, and optional ChaCha20-Poly1305 PIN encryption happen strictly over your local network or USB cable with zero kernel drivers.

## License

This project is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full text and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party component licenses.

AudioShare Ultra was inspired by the original `audio-share` project (Apache License 2.0); all code in this repository is an independent implementation.
