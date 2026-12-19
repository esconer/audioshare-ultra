<p align="center">
  <img src="assets/icons/app-icon-studio-bridge.svg" width="88" height="88" alt="AudioShare Ultra Studio Bridge icon" />
</p>

# AudioShare Ultra

**Stream PC audio to Android and use your Android phone as a PC speaker or wireless/USB PC microphone — ultra-low-latency, bit-perfect lossless Wi-Fi audio streaming, and 100% open source for Windows, Linux, and Android.**

[![Release](https://img.shields.io/github/v/release/esconer/audioshare-ultra?include_prereleases)](https://github.com/esconer/audioshare-ultra/releases)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Core-Pure%20Rust-orange)](Cargo.toml)
[![Wire Protocol](https://img.shields.io/badge/Protocol-Wire%20v3%20(0xA5)-6f42c1)](docs/architecture.md)
[![Android](https://img.shields.io/badge/Android-8.0%E2%80%9317%20(API%2026%E2%80%9337)-3ddc84)](docs/quick-start.md)
[![Platforms](https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux%20%7C%20Android-2ea44f)](docs/quick-start.md)
[![Tests](https://img.shields.io/badge/Tests-1%2C033%20Passing%20%7C%2023%20CI%20Gates-brightgreen)](crates/sim-tests/README.md)

AudioShare Ultra (`v1.1.1`) is a real-time wireless and wired audio bridge written in pure Rust. Turn any Android phone (or secondary PC) into a **low-latency wireless PC speaker** or a **wireless/USB PC microphone** over Wi-Fi, USB ADB, or USB Tethering—an open-source alternative to SoundWire, AudioRelay, and WO Mic with **no accounts, no ads, no cloud servers, and no kernel drivers**.

> Inspired by the original [audio-share](https://github.com/mkckr0/audio-share) project, AudioShare Ultra is an independent Rust implementation engineered for deterministic low latency, congested 2.4 GHz Wi-Fi & Bluetooth coexistence, studio 16/24-bit lossless audio, Studio DSP, and cross-platform reliability.

## Download & Quick Start

1. **Install the free PC host app + Android app:** The Android app requires the free **Windows** or **Linux** PC companion (`AudioShare Ultra`) to stream PC audio or receive Phone Mic audio. Download matching `v1.1.1` desktop and Android `.apk` builds from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases).
2. Launch **AudioShare Ultra** on your PC, choose a 1-click preset (**Balanced**, **Gaming**, or **Audiophile**), and click **Start Host** (allow UDP ports `65530–65532` when prompted by your firewall).
3. Open the Android app and connect using any of the 3 transport paths:
   - **Wi-Fi:** Join the same Wi-Fi network (grant Local Network access on Android 17 if prompted), then tap your discovered PC or scan the **QR code**.
   - **USB Tethering (easiest wired, zero ADB / Developer Options):** Plug in a USB cable, enable **USB Tethering** in Android Settings (grant Local Network access on Android 17 if prompted), and tap your discovered PC or enter the PC's USB tether IP from the Desktop **Network** tab.
   - **USB ADB (`127.0.0.1`):** Enable **USB Debugging** on Android, plug in over USB, and enable **USB Mode** on the PC host (works without Android 17 Local Network access).

> **Protocol Compatibility (`v1.1.1`):** `v1.1.1` uses **`wire v3`** (`0xA5` / `ASULCTR3`). Keep Desktop and Android on matching `v1.1` builds—mixing with legacy `v1.0.x` (`wire v2`, `0xA4` / `ASULCTR2`) peers triggers an automatic protocol-mismatch banner.

Need step-by-step setup for **Windows VB-Cable**, **Linux PipeWire**, **USB ADB / Tethering**, or **Per-App Audio Isolation**? Read the [Quick Start Guide](docs/quick-start.md) or browse the [Documentation Hub](docs/README.md).

### Which File Should I Download?

Every release on [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases) uses explicit **GUI**, **CLI**, and **Bundle** naming so you can grab exactly what you need:

| Platform | File | What's Inside | Best For |
| --- | --- | --- | --- |
| **Windows (x64)** | `audioshare-ultra-gui-windows-x86_64.exe` | Standalone **GUI** (`audioshare-gui`) | Most Windows users (double-click to run, no unzip needed) |
| **Windows (x64)** | `audioshare-ultra-cli-windows-x86_64.exe` | Standalone **CLI** (`as-ultra`) | Scripting, headless hosts, benchmarks, or terminal users |
| **Windows (x64)** | `audioshare-ultra-windows-x86_64-bundle.zip` | **GUI + CLI** bundle (`audioshare-gui.exe` + `as-ultra.exe`) | Portable archive with both apps together |
| **Linux (Debian / Ubuntu)** | `audioshare-ultra_<ver>_amd64.deb` | **GUI + CLI** + desktop launcher & icon | Ubuntu, Debian, Mint, Pop!\_OS (`sudo apt install ./audioshare-ultra_*.deb`) |
| **Linux (Fedora / RHEL / openSUSE)** | `audioshare-ultra-<ver>-1.x86_64.rpm` | **GUI + CLI** + desktop launcher & icon | Fedora, RHEL, openSUSE (`sudo dnf install ./audioshare-ultra-*.rpm`) |
| **Linux (Any Distro — Portable GUI)** | `audioshare-ultra-gui-<ver>-x86_64.AppImage` | **GUI** by default (also dispatches CLI subcommands) | Universal portable Linux app (`chmod +x` and run; pass `cli` / `host` / `client` for CLI mode) |
| **Linux (x64 — CLI Only)** | `audioshare-ultra-cli-linux-x86_64` | Standalone **CLI** binary (`as-ultra`) | Headless Linux servers, scripts, or terminal-only setups |
| **Linux (x64 — Portable Archive)** | `audioshare-ultra-linux-x86_64-bundle.tar.gz` | **GUI + CLI** binaries (`audioshare-gui` + `as-ultra`) | Manual extraction on any Linux distribution |
| **Android (8.0–17)** | `audioshare-ultra-android.apk` | Signed release **APK** | Android phones & tablets (speaker receiver, Phone Mic & Party Mode) |

### Verifying Release Downloads

Every release artifact (Linux, Windows, Android, and `SHA256SUMS.txt`) is cryptographically signed in GitHub Actions via **Sigstore Cosign** (`.sigstore.json` keyless OIDC bundles) and **GitHub SLSA Build Provenance**. `audioshare-ultra-android.apk` is additionally signed with the project's Android release keystore (verified automatically by Android on install and update).

1. **Verify SHA-256 checksums:**
   ```bash
   # Linux / macOS
   sha256sum -c --ignore-missing SHA256SUMS.txt
   ```
   ```powershell
   # Windows (PowerShell)
   Get-FileHash .\audioshare-ultra-gui-windows-x86_64.exe -Algorithm SHA256
   # Compare the Hash output with the matching line in SHA256SUMS.txt
   ```

2. **Verify a Sigstore Cosign signature bundle (`.sigstore.json`):**
   Download both the file and its matching `<file>.sigstore.json` sidecar from the release page, then run:
   ```bash
   cosign verify-blob      --bundle audioshare-ultra-gui-windows-x86_64.exe.sigstore.json      --certificate-identity-regexp "https://github.com/esconer/audioshare-ultra/.github/workflows/release.yml@.*"      --certificate-oidc-issuer "https://token.actions.githubusercontent.com"      audioshare-ultra-gui-windows-x86_64.exe
   ```
   *(Replace the filename with any release asset or `SHA256SUMS.txt`.)*

3. **Verify GitHub SLSA Build Provenance (using the [GitHub CLI](https://cli.github.com/)):**
   ```bash
   gh attestation verify audioshare-ultra-gui-windows-x86_64.exe      --repo esconer/audioshare-ultra
   ```

4. **Optional GPG verification** *(when `RELEASE-SIGNING-KEY.asc` and `.asc` files are present on a release)*:
   ```bash
   gpg --import RELEASE-SIGNING-KEY.asc
   gpg --verify SHA256SUMS.txt.asc SHA256SUMS.txt
   ```

## Screenshots

### Desktop (`Studio Console v4` — Windows & Linux)

<table>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-1.webp" alt="Desktop Broadcast TX Workspace" width="440" /><br />
      <sub><b>Broadcast (TX)</b> — 1-click presets, Smart Auto & live PPM/VU</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-2.webp" alt="Desktop Listen RX and Studio DSP Workspace" width="440" /><br />
      <sub><b>Listen &amp; Studio DSP (RX)</b> — 3-band EQ, 2D role &amp; ASRC drift scope</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-3.webp" alt="Desktop Phone Mic and Acoustic Sonar Workspace" width="440" /><br />
      <sub><b>Phone Mic (Mic)</b> — Phone-to-PC mic routing &amp; 1 kHz acoustic sonar</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-4.webp" alt="Desktop Network and ChaCha20-Poly1305 Encryption Workspace" width="440" /><br />
      <sub><b>Network &amp; Security (Net)</b> — ChaCha20-Poly1305 PIN, hotspot &amp; firewall</sub>
    </td>
  </tr>
</table>

### Android (`v1.1` Jetpack Compose UI)

<table>
  <tr>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-1.webp" alt="Android Studio Radar Discovery" width="205" /><br />
      <sub><b>Studio Radar</b> — Auto-discovery, WoL, USB ADB &amp; Tethering &amp; QR</sub>
    </td>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-2.webp" alt="Android Live Stage Listen Mode" width="205" /><br />
      <sub><b>Live Stage</b> — Hero Halo VU, latency &amp; Stream Feel</sub>
    </td>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-3.webp" alt="Android Wireless PC Mic and Party Mode" width="205" /><br />
      <sub><b>Broadcast</b> — Wireless PC Mic &amp; Party Mode</sub>
    </td>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-7.webp" alt="Android 2D Spatial Room Stage" width="205" /><br />
      <sub><b>2D Room Stage</b> — Speaker role &amp; 1 kHz ping chime</sub>
    </td>
  </tr>
</table>

<table>
  <tr>
    <td align="center" width="33%">
      <img src="assets/screenshots/phone-5.webp" alt="Android Direct-Drag 3-Band EQ" width="205" /><br />
      <sub><b>Direct-Drag EQ</b> — 3-band parametric curve &amp; presets</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/screenshots/phone-6.webp" alt="Android Telemetry and BT Lip-Sync" width="205" /><br />
      <sub><b>Telemetry &amp; Lip-Sync</b> — OWD jitter graph &amp; CSV trace</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/screenshots/phone-4.webp" alt="Android Pro Engine and Safeguards" width="205" /><br />
      <sub><b>Pro Engine</b> — Codec, bitrate, audio focus &amp; Wire v3</sub>
    </td>
  </tr>
</table>

## Key Features (`v1.1.1`)

- **1-Click `StreamPreset` Modes & `ASULHST3` Sync** — Unified **Balanced** (adaptive Wi-Fi / Smart Auto), **Gaming** (ultra-low latency with 5 ms lock and USB low-latency pacing), and **Audiophile** (bit-exact 16/24-bit Studio Lossless) presets synchronized host-to-client via **`ASULHST3`** across Host, Client, Android JNI, Desktop GUI, and CLI (`--preset`).
- **Bit-Perfect Lossless + Native 2.5 / 5.0 / 10.0 ms Opus RLD** — Zero-lookahead reversible Mid-Side + adaptive `0/1/2`-order causal LPC (16-bit and true 24-bit studio master) with stateless **LPC-RED** lossless packet recovery, plus bundled pure-Rust **Opus RLD** (`opus-rs` `0.1.42`, native `2.5 ms`, `5.0 ms`, and `10.0 ms` stereo frames preserving 2.5 ms CELT lookahead, up to **510 kbps**, with wire v3 RED payload support above the legacy 255 B cap) and automatic zero-lookahead VBR fallback.
- **SmartAuto Coexistence for 2.4 GHz Wi-Fi, Mesh Roaming & Bluetooth** — Loss-adaptive `(1, 2)` / `(1, 3)` / `(1, 4)` / `(2, 6)` Opus RED interleaving, sub-sample pitch-interpolated WSOLA/CELT PLC with raised-cosine crossfades, `LossGovernor` + `HighLossWindowGate` + `SmartAutoProbeGate` + `CleanLinkPromoter`, Wi-Fi scan ping-pong damping, glitch-free `scan_shield` decay, BT 10 ms hysteresis gate, Windows 60-second background Wi-Fi scan suppression (`WlanOpenHandle`), and automatic socket rebind on mesh AP roaming.
- **Studio Clock-Drift Immunity** — Error-relative PI clock controller and a **20-tap Kaiser-windowed sinc fractional resampler** (`44.1 / 48 / 96 kHz`) built for multi-hour sessions without pitch drift or audio XRuns.
- **Bidirectional Phone-to-PC Microphone (`Phone -> PC` / `Phone -> Spk`)** — Use your Android phone as a low-latency PC microphone for Discord, Zoom, OBS, or Teams over Wi-Fi UDP, **USB Tethering**, or USB ADB (`port 65532`), with split Desktop routing controls, automatic Windows 11 **VB-Cable** detection, 4 KiB low-latency Linux PipeWire/PulseAudio pipe streaming, and automatic sink recovery.
- **Studio DSP Suite** — Real-time **EQ**, **Compressor**, **Limiter**, and **Spatial / Room 2D** processing built into the Rust audio engine and accessible from Desktop and Android.
- **Per-App Audio Isolation** — Stream a single game, browser, or media player instead of full system audio using Windows CoreAudio Process Loopback or Linux PipeWire/PulseAudio sink-input routing.
- **Multi-Device Sync & Party Mode** — Stream from one PC to multiple phones simultaneously (with Group Sync defaulting off until 2+ receivers connect), or broadcast internal Android audio directly from one phone to nearby phones with user-locked codecs.
- **Dual Wired USB Low-Latency Paths** — Zero-touch **USB ADB** (`TCP_NODELAY` tunnel with auto-reconnect) and zero-ADB **USB Tethering** (RNDIS/NCM) delivering `< 17 ms` lossless streaming alongside Wi-Fi.
- **Studio Console v4 Desktop UI & Android 17 Flagship Compose UI** — Desktop `egui` interface featuring **Carbon-Obsidian Dark** and **Braun Warm Aluminum Light** themes, live PPM/VU meters, **double-click slider reset**, separated bottom-left rail **Quit** power button with confirmation modal, **1 kHz speaker ping** chime, and **30s WAV snapshot export**. Android (`minSdk = 26`, `targetSdk = 37`, Android 8.0–17) features Material You dynamic color + 4 M3 seeds, 52-bar Hero Halo VU ring, **double-tap `StudioSlider` reset**, **Android 17 Local Network Permission (`ACCESS_LOCAL_NETWORK`)**, AAudio Exclusive MMAP, MediaStore 30s WAV export, and subnet Wake-on-LAN (WoL).
- **Authenticated Encryption & Per-Host PINs** — Optional PIN/QR pairing with RFC 8439 **ChaCha20-Poly1305** AEAD (`wire v3` 16-byte AAD header + 65,536-round PBKDF2-SHA256, 30-minute session salt rotation, monotonic anti-replay `ASULCTR3` feedback with `ASULCTR3-MAC` HMAC-SHA256, and automatic session-key zeroization) plus per-host PIN memory on Android.

## Streaming Presets & Comparison

### 1-Click Presets (`StreamPreset`)

| Preset | Best For | Primary Codec & Recovery | Latency & Pacing Focus |
| --- | --- | --- | --- |
| **Balanced** (default) | Everyday Wi-Fi listening, movies, calls | Smart Auto (16-bit LPC + Opus RLD `2.5 / 5.0 / 10.0 ms`, adaptive RED & LPC-RED) | Smooth Wi-Fi/BT coexistence with scan damping |
| **Gaming** | Competitive PC gaming over 5 GHz Wi-Fi or USB | Ultra-low-latency path (5 ms lock + USB low-latency pacing) | Minimum end-to-end delay (`< 17 ms` over USB) |
| **Audiophile** | Critical listening, studio monitoring, hi-res music | Bit-exact 16-bit / 24-bit Studio Lossless LPC + stateless LPC-RED | Zero-loss fidelity over clean 5 GHz Wi-Fi or USB |

### AudioShare Ultra vs. Typical Wireless Audio Apps

| Capability | AudioShare Ultra (`v1.1.1`) | Typical Closed-Source Wireless Audio Apps |
| --- | --- | --- |
| **License & Pricing** | 100% Open Source (`GPL-3.0-only`), no ads, no paywalls | Freemium tiers, ads, time/quality limits, or paid unlocks |
| **Privacy & Drivers** | Local-only LAN/USB, zero accounts, zero kernel drivers | Often require accounts, telemetry, or custom virtual drivers |
| **Audio Quality** | Bit-exact 16/24-bit lossless LPC + Opus RLD (`2.5 / 5 / 10 ms`, up to 510 kbps) | Usually compressed-only or fixed-bitrate PCM |
| **Bidirectional Mic** | Built-in `Phone -> PC` & `Phone -> Spk` mic (Wi-Fi & USB) | Often requires a separate microphone app |
| **USB Low-Latency** | Both USB ADB and zero-ADB USB Tethering (`< 17 ms`) | Frequently Wi-Fi-only or ADB-only |
| **Advanced Controls** | Per-App Isolation, Party Mode, Studio DSP, CLI & soak tools | Limited to basic system-wide streaming |

## Documentation

Browse the [Documentation Hub](docs/README.md) or jump straight to a guide:

| Guide | What It Covers |
| --- | --- |
| [Documentation Hub](docs/README.md) | Overview of all `v1.1.1` guides, `wire v3` highlights, and release compatibility |
| [Quick Start Guide](docs/quick-start.md) | Windows, Linux, and Android 8.0–17 setup, presets, QR/PIN pairing, Virtual Mic, Per-App Isolation, and USB modes |
| [Architecture & Audio Engine](docs/architecture.md) | `wire v3` (`0xA5` / `ASULCTR3`) protocol, 16/24-bit LPC + LPC-RED, 2.5/5/10 ms Opus RLD, SmartAuto, Studio DSP, and AEAD security |
| [CLI & Diagnostics Reference](docs/cli-and-diagnostics.md) | `as-ultra` commands (`--preset`, `benchmark --opus`, `soak`), telemetry counters, and `sim_probe` |
| [Troubleshooting & Tuning](docs/troubleshooting.md) | `wire v2`/`v3` mismatch, 2.4 GHz + Bluetooth coexistence, Windows Firewall block-rule purge, VB-Cable, PipeWire, and Android 17 permissions |
| [Roadmap (`v1.0.0` → `v2.0`)](docs/ROADMAP.md) | Shipped `v1.0.x` baseline, `v1.1.0` milestones, planned `v1.2` and `v2.0` features, and design decisions |
| [Network Simulation Suite](crates/sim-tests/README.md) | Deterministic network emulator, 23-test CI quality gate, and `sim_probe` diagnostic harness |

## Network Ports & Protocols

| Port | Protocol | Purpose |
| --- | --- | --- |
| `65530` | UDP (Wi-Fi / USB Tethering) / ADB TCP | PC-to-Phone primary audio stream (`wire v3`, `0xA5`) and authenticated `ASULCTR3` client feedback |
| `65531` | UDP | Local network auto-discovery beacon |
| `65532` | UDP (Wi-Fi / USB Tethering) / ADB TCP | Phone-to-PC Virtual Microphone (`Phone -> PC` / `Phone -> Spk`) and Party Mode receiver |

## Workspace Layout

```text
crates/
  protocol/       Wire v3 format (0xA5 / ASULCTR3), CRC16, ChaCha20-Poly1305, LPC + LPC-RED, Opus RLD (2.5/5/10 ms), Studio DSP
  host-engine/    Audio capture, per-app isolation, SmartAuto governor, discovery, SoftAP, virtual mic receiver
  client-engine/  UDP/ADB receive, adaptive jitter buffer, WSOLA/CELT PLC, Kaiser-sinc resampler, AAudio/CPAL output
  desktop-gui/    Studio Console v4 native egui app (Obsidian Dark & Braun Light, DSP, 1 kHz ping, 30s WAV export)
  cli/            `as-ultra` command-line host, client, `--preset`, `benchmark --opus`, and soak runner
  android-jni/    Android JNI bridge, AAudio Exclusive MMAP output, hardware mic & Party Mode transmitter
  sim-tests/      Deterministic network emulator, 23-test CI quality gate, v1.1 wire v3 sims, and `sim_probe`
android/          Self-contained Gradle project (Kotlin + Jetpack Compose, minSdk 26 / targetSdk 37)
docs/             Documentation hub, quick start, architecture, CLI reference, troubleshooting, and roadmap
.github/          Multi-platform CI and release workflow (Linux, Windows, Android)
```

## Building from Source

Requirements:

- Rust stable (edition 2021)
- **Linux:** ALSA and pkg-config development headers (`libasound2-dev` / `alsa-lib-devel`, `pkg-config`)
- **Windows:** no extra system dependencies
- **Android:** Android SDK (API 37), NDK, and `cargo-ndk`

```bash
# Desktop GUI (Studio Console v4)
cargo build --release -p audioshare-desktop-gui

# CLI (`as-ultra`)
cargo build --release -p audioshare-cli

# Full test suite (1,033 default workspace tests + 20 `#[ignore]` benchmarks/stress tests, including 23 CI quality gates)
cargo test --release --workspace
```

### Android Build

The `android/` directory is a self-contained Gradle project (`minSdk = 26`, `compileSdk = 37`, `targetSdk = 37`). Build the native Rust JNI library for all supported ABIs and assemble the release APK:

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
# Start a host with a 1-click preset (balanced | gaming | audiophile)
as-ultra host --preset gaming

# Connect a desktop client to a host
as-ultra client <host-ip> --preset balanced

# Encrypted session with automatic virtual speaker routing
as-ultra host --virtual-speaker --pin 4829
as-ultra client <host-ip> --pin 4829

# Wired USB / tethering mode + live component latency breakdown
as-ultra host --usb --preset gaming --latency-debug

# Run Wi-Fi loss & latency benchmark (including Opus RLD CPU time & size reduction)
as-ultra benchmark --opus

# Deterministic network-emulator soak test (+-200 ppm drift + jitter + loss)
as-ultra soak --seconds 60 --drift-ppm -200 --loss-pct 3
as-ultra host --web-listener 8088          # Zero-install Browser WebAudio listener (0 = ephemeral)
as-ultra discover --timeout-ms 2000 --json # Scan LAN hosts (65531/UDP)
as-ultra sonar --delay-ms 25.0 --json      # Acoustic LatencySonar chirp self-test --opus
```

See [docs/cli-and-diagnostics.md](docs/cli-and-diagnostics.md) for all flags, environment variables, and diagnostic counters.

## Compressed Codec Selection

Lossless profiles always use the zero-lookahead adaptive `0/1/2`-order LPC codec with stateless **LPC-RED** recovery. For compressed profiles (`Smart Auto` fallback, `Low-Latency Opus`, and `Max Stability`), the host supports two self-identifying backends:

| Backend | Wire Tag | Frame Sizes & Lookahead | Notes |
| --- | --- | --- | --- |
| Opus RLD (`opus-rs` `0.1.42`) | `0x7F` | `2.5 / 5.0 / 10.0 ms` frames, `2.5 ms` CELT lookahead | Default in Desktop GUI and Android app (pure Rust, BSD-3-Clause) |
| Pure-Rust VBR | `0x7E` | `0 ms` lookahead | Zero-lookahead fallback (`as-ultra host --vbr` or automatic fallback) |

Opus RLD runs at 48 kHz with native `2.5 ms`, `5.0 ms`, and `10.0 ms` stereo frames (`RestrictedLowDelay`); its `2.5 ms` lookahead is accounted for explicitly in the client latency estimate. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party licenses.

## Frequently Asked Questions

**How does AudioShare Ultra compare to SoundWire, AudioRelay, or WO Mic?**
AudioShare Ultra is a 100% open-source (`GPL-3.0-only`) Rust suite that combines both **PC-to-Android speaker streaming** and **Android-to-PC microphone streaming** in one local-only app—with no ads, no accounts, no paywalls, bit-exact 16/24-bit lossless + native `2.5 / 5 / 10 ms` Opus RLD, Per-App Isolation, Studio DSP, and `< 17 ms` USB ADB/Tethering support.

**Does AudioShare Ultra work on Android 17 (Local Network Permission)?**
Yes. The Android app targets **Android 17 (`targetSdk = 37`, supporting Android 8.0–17 / API 26–37)** and includes built-in support for Android 17's `ACCESS_LOCAL_NETWORK` permission so LAN discovery and UDP streaming work seamlessly once granted.

**Can I use my Android phone as a PC speaker without Wi-Fi (USB vs. Wi-Fi latency)?**
Yes. Plug in over **USB Debugging (ADB)** or zero-ADB **USB Tethering (RNDIS/NCM)** for `< 17 ms` lossless streaming with minimal jitter. Over 5 GHz Wi-Fi, latency stays low and adaptive; on congested 2.4 GHz Wi-Fi or alongside Bluetooth, SmartAuto automatically applies scan damping, BT hysteresis, and RED recovery.

**Can I use my Android phone as a PC microphone on Windows and Linux?**
Yes. Enable **Phone Mic** in the Android app (and choose `Phone -> PC` or `Phone -> Spk` on Desktop) to stream over Wi-Fi or USB (`port 65532`). Linux creates a native PipeWire/PulseAudio virtual microphone automatically; Windows routes directly into **VB-Cable** (`VB-Audio Virtual Cable`).

**Can I stream audio from just one app (like a game or browser)?**
Yes. Enable **Per-App Isolation** on Desktop to capture a single application via Windows CoreAudio Process Loopback or Linux PipeWire/PulseAudio sink-input routing without streaming notifications or voice chat.

**What is the difference between Balanced, Gaming, and Audiophile presets?**
**Balanced** uses Smart Auto to adapt smoothly between lossless LPC and Opus RLD (`2.5 / 5 / 10 ms`) on everyday Wi-Fi. **Gaming** locks ultra-low latency (`5 ms` lock and USB low-latency pacing) for responsive gameplay. **Audiophile** prioritizes bit-exact 16/24-bit Studio Lossless LPC with stateless LPC-RED recovery.

**Why is latency higher when using Bluetooth earbuds or Dolby Atmos?**
Bluetooth A2DP hardware adds roughly 145–185 ms of physical playback delay, and Android's Dolby Atmos / system EQ path routes through the shared audio mixer instead of AAudio Exclusive MMAP. AudioShare Ultra reports hardware and Bluetooth delay separately from network latency.

**Does AudioShare Ultra require an account, internet access, or kernel drivers?**
No. All audio streaming, LAN discovery, and optional **ChaCha20-Poly1305** PIN encryption run strictly over your local network or USB cable with zero cloud dependency and zero kernel drivers.

## License

This project is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full text and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party component licenses.

AudioShare Ultra was inspired by the original `audio-share` project (Apache License 2.0); all code in this repository is an independent implementation.
