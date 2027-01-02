<p align="center">
  <img src="assets/icons/app-icon-studio-bridge.svg" width="84" height="84" alt="AudioShare Ultra icon — open-source PC to Android audio bridge" />
</p>

<h1 align="center">AudioShare Ultra</h1>

<p align="center">
  <strong>Use your Android phone as a low-latency PC speaker or wireless/USB microphone for Windows and Linux.</strong><br />
  Free, open-source, local-only, and ad-free — no accounts, no cloud servers, and no kernel drivers.
</p>

<p align="center">
  <a href="https://github.com/esconer/audioshare-ultra/releases"><img src="https://img.shields.io/github/v/release/esconer/audioshare-ultra?include_prereleases&label=Release" alt="Latest release" /></a>
  <a href="https://github.com/esconer/audioshare-ultra/releases"><img src="https://img.shields.io/github/downloads/esconer/audioshare-ultra/total?label=Downloads" alt="Total downloads" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPLv3-blue.svg" alt="License GPL v3" /></a>
  <a href="docs/quick-start.md"><img src="https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux%20%7C%20Android%208–17-2ea44f" alt="Platforms Windows Linux Android" /></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Built%20with-Rust-orange" alt="Built with Rust" /></a>
</p>

<p align="center">
  <a href="https://github.com/esconer/audioshare-ultra/releases"><strong>Download Latest Release</strong></a> ·
  <a href="#3-step-quick-start">Quick Start</a> ·
  <a href="#compare-alternatives">Compare Alternatives</a> ·
  <a href="docs/README.md">Documentation</a> ·
  <a href="https://github.com/esconer/audioshare-ultra/issues">Report a Bug</a>
</p>

<table align="center">
  <tr>
    <td align="center" width="66%">
      <img src="assets/screenshots/pc-1.webp" alt="AudioShare Ultra desktop host app on Windows and Linux showing Broadcast controls and live audio meters" width="520" />
    </td>
    <td align="center" width="34%">
      <img src="assets/screenshots/phone-2.webp" alt="AudioShare Ultra Android app Live Stage screen showing live latency and audio visualizer" width="235" />
    </td>
  </tr>
</table>

<p align="center">
  <sub>An open-source alternative to <strong>SoundWire</strong>, <strong>AudioRelay</strong>, and <strong>WO Mic</strong> — built in pure Rust for gaming, movies, Discord, OBS Studio, Zoom, and lossless music.</sub>
</p>

---

## Why AudioShare Ultra?

- **Turn any phone into a PC speaker or mic:** Stream desktop audio **PC → Android** and use your phone as a **Wireless / USB PC microphone** for Discord, Zoom, OBS Studio, or Teams in one app.
- **Ultra-low latency over Wi-Fi or USB:** Clean USB delivers a **~10 ms floor (`< 17 ms` end-to-end)** via zero-ADB **USB Tethering** or **USB Debugging (ADB)**, with seamless **USB → Wi-Fi cord-pull failover** and smart anti-stutter handling for congested 2.4 GHz Wi-Fi and Bluetooth.
- **Studio-grade audio quality:** Choose bit-exact **16/24-bit lossless audio** on clean Wi-Fi or USB, or ultra-low-latency **Opus** (up to 510 kbps) on busy wireless networks, with built-in **3-band EQ**, Night Mode DRC, and True-Peak Limiter.
- **Better phone microphone audio:** Uses Android's `VOICE_RECOGNITION` capture preset with a **`0..+24 dB` pre-RNNoise Input Boost** slider, built-in **RNNoise** noise suppression, opt-in **Speaker-Bleed Ducking**, Push-to-Talk, and `< 10 ms` local headset sidetone.
- **Share with any device, even without the app:** Built-in **Browser WebAudio Listener** (scan a QR code to listen from any browser), **Multi-Device Party Mode** with per-speaker delay trim, and **Per-App Audio Isolation** (stream just one game or browser).
- **100% private & free forever:** Runs strictly over your local network or USB cable with optional **PIN/QR encryption (`AES-128-GCM` / `ChaCha20-Poly1305`)**, zero accounts, zero ads, zero telemetry, and no kernel drivers to install.

## Download

Grab matching **PC** and **Android** builds from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases).

| Platform | Recommended File | Quick Install |
| --- | --- | --- |
| **Windows 10 / 11 (x64)** | `audioshare-ultra-gui-windows-x86_64.exe` | Double-click to run (no unzip or installer needed) |
| **Linux (Ubuntu / Debian / Fedora / Any)** | `.deb`, `.rpm`, or `.AppImage` | `sudo apt install ./audioshare-ultra_*.deb` · `sudo dnf install ./audioshare-ultra-*.rpm` · `chmod +x` for AppImage |
| **Android (8.0–17 / API 26–37)** | `audioshare-ultra-android.apk` | Install the signed APK on your phone or tablet |

<details>
<summary><strong>All release files (CLI, portable bundles & cryptographic verification)</strong></summary>

| Platform | File | What's Inside | Best For |
| --- | --- | --- | --- |
| **Windows (x64)** | `audioshare-ultra-gui-windows-x86_64.exe` | Standalone **GUI** (`audioshare-gui`) | Most Windows users (double-click to run) |
| **Windows (x64)** | `audioshare-ultra-cli-windows-x86_64.exe` | Standalone **CLI** (`as-ultra`) | Scripting, headless hosts, benchmarks |
| **Windows (x64)** | `audioshare-ultra-windows-x86_64-bundle.zip` | **GUI + CLI** bundle | Portable archive with both apps |
| **Linux (Debian / Ubuntu)** | `audioshare-ultra_<ver>_amd64.deb` | **GUI + CLI** + launcher & icon | Ubuntu, Debian, Mint, Pop!\_OS |
| **Linux (Fedora / RHEL / openSUSE)** | `audioshare-ultra-<ver>-1.x86_64.rpm` | **GUI + CLI** + launcher & icon | Fedora, RHEL, openSUSE |
| **Linux (Any Distro — GUI)** | `audioshare-ultra-gui-<ver>-x86_64.AppImage` | **GUI** (also dispatches CLI subcommands) | Universal portable Linux binary |
| **Linux (x64 — CLI Only)** | `audioshare-ultra-cli-linux-x86_64` | Standalone **CLI** (`as-ultra`) | Headless Linux servers & scripts |
| **Linux (x64 — Portable)** | `audioshare-ultra-linux-x86_64-bundle.tar.gz` | **GUI + CLI** binaries | Manual extraction on any distro |
| **Android (8.0–17)** | `audioshare-ultra-android.apk` | Signed release **APK** | Speaker receiver, Phone Mic & Party Mode |

#### Verifying Release Downloads

Every release artifact is signed in GitHub Actions with **Sigstore Cosign** (`.sigstore.json`) and **GitHub SLSA Build Provenance**. The Android APK is also signed with the project's release keystore.

1. **SHA-256 checksums:**
   ```bash
   # Linux / macOS
   sha256sum -c --ignore-missing SHA256SUMS.txt
   ```
   ```powershell
   # Windows (PowerShell)
   Get-FileHash .\audioshare-ultra-gui-windows-x86_64.exe -Algorithm SHA256
   ```

2. **Sigstore Cosign bundle (`.sigstore.json`):**
   ```bash
   cosign verify-blob \
     --bundle audioshare-ultra-gui-windows-x86_64.exe.sigstore.json \
     --certificate-identity-regexp "https://github.com/esconer/audioshare-ultra/.github/workflows/release.yml@.*" \
     --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
     audioshare-ultra-gui-windows-x86_64.exe
   ```

3. **GitHub SLSA Build Provenance ([GitHub CLI](https://cli.github.com/)):**
   ```bash
   gh attestation verify audioshare-ultra-gui-windows-x86_64.exe \
     --repo esconer/audioshare-ultra
   ```

4. **Optional GPG signature** *(when `RELEASE-SIGNING-KEY.asc` and `.asc` files are attached)*:
   ```bash
   gpg --import RELEASE-SIGNING-KEY.asc
   gpg --verify SHA256SUMS.txt.asc SHA256SUMS.txt
   ```

</details>

## 3-Step Quick Start

1. **Install both apps:** Download and launch **AudioShare Ultra** on your **Windows** or **Linux** PC and install the `.apk` on your **Android** phone.
2. **Start hosting on PC:** Pick a 1-click preset (**Balanced**, **Gaming**, or **Audiophile**) and click **Start Host** (allow UDP ports `65530–65532` if your firewall prompts).
3. **Connect from Android:**
   - **Wi-Fi:** Join the same network, tap your discovered PC, or scan the **QR code**.
   - **USB Tethering (easiest wired, no ADB needed):** Plug in USB, enable **USB Tethering** in Android Settings, and tap your PC.
   - **USB ADB (`127.0.0.1`):** Enable **USB Debugging** on Android, plug in USB, and toggle **USB Mode** on PC (works even without Android 17 Local Network permission).

Need step-by-step setup for **Windows VB-Cable**, **Linux PipeWire**, **OBS/Discord Mic**, **Cinema Mode (`mpv`/`VLC`)**, or **Per-App Isolation**? See the [Quick Start Guide](docs/quick-start.md).

## Compare Alternatives

How **AudioShare Ultra** compares to **SoundWire**, **AudioRelay**, and **WO Mic**:

| Feature | AudioShare Ultra | SoundWire | AudioRelay | WO Mic |
| --- | --- | --- | --- | --- |
| **License & Pricing** | **100% Open Source (`GPL-3.0`)**, no ads, no paywalls | Closed-source (free w/ ads, paid upgrade) | Closed-source freemium | Closed-source freemium |
| **PC → Android Speaker** | Yes (Wi-Fi, USB ADB, USB Tethering) | Yes | Yes | No (mic only) |
| **Android → PC Mic** | Yes (RNNoise, Input Boost, PTT, `< 10 ms` sidetone) | No (speaker only) | Yes | Yes |
| **Audio Quality** | **16/24-bit bit-exact lossless** + Opus (up to 510 kbps) | Compressed / PCM | Compressed (Opus) | Speech-focused mic |
| **Browser Listener (No App)** | Yes (QR-code WebAudio, up to 16 peers) | No | No | No |
| **Per-App Audio Isolation** | Yes (Windows & Linux) | No | Limited | N/A |
| **Built-in Studio DSP & EQ** | 3-band EQ, DRC, Limiter, Crossfeed, 2D Room Stage | Basic | Limited | No |
| **Local-Only / Zero Accounts** | Yes (optional PIN/QR encryption, no kernel drivers) | Local | Local (account optional) | Custom driver on Windows |

*Comparison reflects general publicly documented capabilities; AudioShare Ultra currently supports Windows, Linux, and Android (no iOS/macOS app yet).*

## Streaming Presets

| Preset | Best For | Audio Mode | Latency Focus |
| --- | --- | --- | --- |
| **Balanced** *(default)* | Everyday Wi-Fi listening, movies, calls | Smart Auto (16-bit lossless + Opus fallback) | Smooth Wi-Fi & Bluetooth coexistence |
| **Gaming** | Competitive PC gaming over 5 GHz Wi-Fi or USB | Ultra-low-latency (`5 ms` lock + USB pacing) | `~10 ms` USB floor (`< 17 ms` end-to-end) |
| **Audiophile** | Critical listening, studio monitoring, hi-res music | Bit-exact 16/24-bit lossless + packet recovery | Zero-loss fidelity over clean 5 GHz Wi-Fi / USB |

## Screenshots

### Desktop (`Studio Console v4` — Windows & Linux)

<table>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-1.webp" alt="AudioShare Ultra Desktop Broadcast TX workspace with presets and VU meters" width="440" /><br />
      <sub><b>Broadcast (TX)</b> — 1-click presets, Smart Auto &amp; live PPM/VU</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-2.webp" alt="AudioShare Ultra Desktop Listen RX and 3-band Studio EQ DSP workspace" width="440" /><br />
      <sub><b>Listen &amp; Studio DSP (RX)</b> — 3-band EQ, 2D role &amp; drift scope</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-3.webp" alt="AudioShare Ultra Desktop Phone Mic routing and 1 kHz Acoustic Sonar workspace" width="440" /><br />
      <sub><b>Phone Mic (Mic)</b> — Phone-to-PC mic routing &amp; acoustic sonar</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/screenshots/pc-4.webp" alt="AudioShare Ultra Desktop Network security, PIN encryption, hotspot and firewall workspace" width="440" /><br />
      <sub><b>Network &amp; Security (Net)</b> — PIN/QR encryption, hotspot &amp; firewall</sub>
    </td>
  </tr>
</table>

### Android (Jetpack Compose UI)

<table>
  <tr>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-1.webp" alt="AudioShare Ultra Android Studio Radar discovery screen" width="205" /><br />
      <sub><b>Studio Radar</b> — Auto-discovery, WoL, USB ADB, Tethering &amp; QR</sub>
    </td>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-2.webp" alt="AudioShare Ultra Android Live Stage listening screen" width="205" /><br />
      <sub><b>Live Stage</b> — Hero Halo VU, latency &amp; Stream Feel</sub>
    </td>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-3.webp" alt="AudioShare Ultra Android Wireless PC Mic and Party Mode screen" width="205" /><br />
      <sub><b>Broadcast</b> — Wireless PC Mic &amp; Party Mode</sub>
    </td>
    <td align="center" width="25%">
      <img src="assets/screenshots/phone-7.webp" alt="AudioShare Ultra Android 2D spatial room stage speaker selector" width="205" /><br />
      <sub><b>2D Room Stage</b> — Speaker role &amp; 1 kHz ping chime</sub>
    </td>
  </tr>
</table>

<table>
  <tr>
    <td align="center" width="33%">
      <img src="assets/screenshots/phone-5.webp" alt="AudioShare Ultra Android direct-drag 3-band parametric equalizer" width="205" /><br />
      <sub><b>Direct-Drag EQ</b> — 3-band parametric curve &amp; presets</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/screenshots/phone-6.webp" alt="AudioShare Ultra Android latency telemetry and Bluetooth lip-sync screen" width="205" /><br />
      <sub><b>Telemetry &amp; Lip-Sync</b> — OWD jitter graph &amp; CSV trace</sub>
    </td>
    <td align="center" width="33%">
      <img src="assets/screenshots/phone-4.webp" alt="AudioShare Ultra Android Pro Engine codec and safeguard settings" width="205" /><br />
      <sub><b>Pro Engine</b> — Codec, bitrate, audio focus &amp; Wire v3</sub>
    </td>
  </tr>
</table>

## Frequently Asked Questions

### How does AudioShare Ultra compare to SoundWire, AudioRelay, or WO Mic?
AudioShare Ultra is a 100% open-source (`GPL-3.0-only`) Rust suite combining **PC-to-Android speaker streaming**, **Android-to-PC microphone streaming**, and a **zero-install Browser WebAudio listener** in one app—with no ads, no accounts, no paywalls, bit-exact 16/24-bit lossless audio, Per-App Isolation, Studio DSP, and `~10 ms` floor (`< 17 ms` end-to-end) USB ADB/Tethering support.

### Can I use my Android phone as a PC microphone for Discord, Zoom, or OBS?
Yes. Enable **Phone Mic** on Android (and choose `Phone -> PC` or `Phone -> Spk` on Desktop) to stream over Wi-Fi or USB (`port 65532`). AudioShare Ultra uses Android's `VOICE_RECOGNITION` preset, includes a **`0..+24 dB` pre-RNNoise Input Boost** slider and soft-knee limiter (so quiet voices aren't cut out), **RNNoise** denoising, opt-in **Speaker-Bleed Ducking**, Push-to-Talk, and `< 10 ms` local sidetone. Linux creates a native PipeWire/PulseAudio virtual microphone automatically; Windows routes directly into **VB-Cable**.

### Can I use my Android phone as a PC speaker over USB without Wi-Fi?
Yes. Use **USB Debugging (ADB)** or zero-ADB **USB Tethering (RNDIS/NCM)** for a `~10 ms` lossless USB floor (`< 17 ms` end-to-end) with Warm-Standby **USB → Wi-Fi cord-pull failover**. Over 5 GHz Wi-Fi, latency stays low and adaptive; on busy 2.4 GHz Wi-Fi or Bluetooth, SmartAuto automatically applies scan damping, BT hysteresis, and forward error correction (RED).

### Does AudioShare Ultra work on Android 17 (Local Network Permission)?
Yes. The Android app supports **Android 8.0–17 (`minSdk = 26`, `targetSdk = 37`)** including Android 17's `ACCESS_LOCAL_NETWORK` permission for seamless LAN discovery and UDP streaming once granted (USB ADB mode also works without it).

### Can I stream audio from just one app (like a game or browser)?
Yes. Enable **Per-App Isolation** on Desktop to capture a single application via Windows CoreAudio Process Loopback or Linux PipeWire/PulseAudio sink-input routing without streaming system notifications or voice chat.

### What is the difference between Balanced, Gaming, and Audiophile presets?
**Balanced** uses Smart Auto to adapt smoothly between lossless LPC and Opus (`2.5 / 5 / 10 ms`) on everyday Wi-Fi. **Gaming** locks ultra-low latency (`5 ms` lock and USB low-latency pacing) for responsive gameplay. **Audiophile** prioritizes bit-exact 16/24-bit Studio Lossless audio with stateless packet recovery.

### Why is latency higher when using Bluetooth earbuds or Dolby Atmos?
Bluetooth A2DP hardware adds roughly 145–185 ms of physical playback delay, and Android's Dolby Atmos / system EQ routes through the shared mixer instead of AAudio Exclusive MMAP. AudioShare Ultra measures and reports hardware/Bluetooth delay separately from network latency, and includes Cinema Mode lip-sync integration for `mpv` and `VLC`.

### Does AudioShare Ultra require an account, internet access, or kernel drivers?
No. All streaming, LAN discovery, and optional PIN/QR encryption (**`AES-128-GCM`** or **`ChaCha20-Poly1305`**) run strictly on your local network or USB cable with zero cloud dependency and zero kernel drivers. The optional update checker is strictly opt-in and OFF by default.

## Documentation

Browse the [Documentation Hub](docs/README.md) or jump straight to a guide:

| Guide | What It Covers |
| --- | --- |
| [Quick Start Guide](docs/quick-start.md) | Windows, Linux, and Android 8.0–17 setup, presets, QR/PIN pairing, WebAudio Listener, Virtual Mic, Per-App Isolation & USB modes |
| [Architecture & Audio Engine](docs/architecture.md) | `wire v3` (`0xA5` / `ASULCTR3` / `ASULCAP1`), `AES-128-GCM` / ChaCha20, bundling (`0xB3`), unified `RxCore`, Dual-Tier TX, NEON/AVX SIMD & `86` Kani proofs |
| [CLI & Diagnostics Reference](docs/cli-and-diagnostics.md) | `clap` 4 `as-ultra` commands (`--preset`, `--web-listener`, `benchmark --opus`, `soak`, `discover`, `sonar`, `--json`) & diagnostic counters |
| [Troubleshooting & Tuning](docs/troubleshooting.md) | `wire v2`/`v3` mismatch, 2.4 GHz + Bluetooth coexistence, Windows Firewall rules, WebAudio `403` tokens, VB-Cable, PipeWire & Android 17 |
| [Roadmap (`v1.0.0` → `v2.0`)](docs/ROADMAP.md) | Shipped `v1.0.x`–`v1.3` milestones, verification rollups, post-audit backlog & planned `v2.0` camera architecture |
| [Network Simulation Suite](crates/sim-tests/README.md) | Deterministic network emulator (`21` integration suites, `135` crate tests), 23-test CI quality gate & `sim_probe` 29-scenario matrix |

## Under the Hood (For Engineers)

> **Protocol Compatibility (`wire v3`):** All `v1.1+`, `v1.2+`, and `v1.3+` releases share **`wire v3`** (`0xA5` / `ASULCTR3`) with forward-compatible `ASULCAP1` capability negotiation (`v1.2+`). Mixing with legacy `v1.0.x` (`wire v2`, `0xA4` / `ASULCTR2`) peers triggers an automatic protocol-mismatch banner.

- **Audio & Transport Engine:** Zero-lookahead reversible Mid-Side + adaptive `0/1/2`-order causal LPC (16/24-bit lossless) with stateless **LPC-RED** recovery, pure-Rust **Opus RLD** (`opus-rs` `0.1.42`, native `2.5 / 5.0 / 10.0 ms` frames up to **510 kbps**, `LowPower(5)` / `Balanced(8)` / `HighQuality(10)` complexity tiers), adaptive 2–4 subframe bundling (`0xB3` / `CAP_SUBFRAME_BUNDLE`), **Dual-Tier Per-Transport TX**, Linux/Android `recvmmsg` + `SO_TIMESTAMPNS` / `sendmmsg`, and explicit `aarch64` NEON + `x86_64` AVX2/AVX-512 polyphase sinc / WSOLA / NSQ kernels.
- **Security & Formal Verification:** Negotiated **`AES-128-GCM`** (`CAP_CIPHER_AES128_GCM`, ~6.5× faster on AES-NI / ARMv8-CE) with **ChaCha20-Poly1305** fallback, 65,536-round PBKDF2-SHA256, 30-minute session salt rotation, monotonic anti-replay guards (`ASULCTR3` / `ASULBYE1` / PhoneMic), constant-time WebSocket `?token=<hex>` verification (`subtle::ConstantTimeEq`), **1,381 default (`1,404` total) workspace tests**, and **`86` Kani formal verification proofs** (`41` `protocol`, `20` `host-engine`, `23` `client-engine`, `2` `android-jni`).
- **Desktop & Android Architecture:** Pure-Rust `egui` (`Studio Console v4` with Carbon-Obsidian Dark & Braun Warm Aluminum Light themes, system tray, Cinema Mode `127.0.0.1:19847/v1/lipsync`, opt-in updater) and Jetpack Compose Android (`minSdk = 26`, `targetSdk = 37`, AAudio Exclusive MMAP + ADPF, Home Widget, Quick Settings Tile, `MediaStyle` lock-screen controls).

<details>
<summary><strong>Network ports, workspace layout, codec backends & CLI quick reference</strong></summary>

### Network Ports & Protocols

| Port | Protocol | Purpose |
| --- | --- | --- |
| `65530` | UDP (Wi-Fi / USB Tethering) / ADB TCP | PC-to-Phone primary audio stream (`wire v3`, `0xA5` / `ASULCAP1`) & `ASULCTR3` feedback |
| `65531` | UDP | Local network auto-discovery beacon |
| `65532` | UDP (Wi-Fi / USB Tethering) / ADB TCP | Phone-to-PC Virtual Microphone (`Phone -> PC` / `Phone -> Spk`) & Party Mode receiver |
| `19847` | TCP (Loopback HTTP) | Cinema Mode local lip-sync JSON endpoint (`127.0.0.1:19847/v1/lipsync` for `mpv` / `VLC`) |
| User-Selected / Ephemeral | TCP (HTTP + WebSocket) | Optional Browser WebAudio Party Listener (`--web-listener <PORT>`, `?token=<hex>`) |

### Workspace Layout

```text
crates/
  protocol/       Wire v3 (0xA5 / ASULCTR3 / ASULCAP1 / 0xB3 bundle), AES-128-GCM & ChaCha20, LPC + LPC-RED, Opus RLD, NEON/AVX SIMD, Studio DSP, LatencySonar, 41 Kani proofs
  host-engine/    Audio capture, Dual-Tier TX, sendmmsg batch TX, SmartAuto governor, HAL traits, Cinema Mode lipsync API, SMTC/MPRIS2, virtual mic (Input Boost/RNNoise/Bleed Ducking/PTT), WebListenerHub, 20 Kani proofs
  client-engine/  Unified RxCore, recvmmsg + SO_TIMESTAMPNS, adaptive jitter buffer, WSOLA/CELT PLC, polyphase sinc resampler, Warm-Standby USB/Wi-Fi failover, AAudio/CPAL, 23 Kani proofs
  desktop-gui/    Studio Console v4 native egui app (Obsidian Dark & Braun Light, DSP, Cinema Sync, tray, opt-in updater, VB-Cable & BT VLC sync helpers)
  cli/            `as-ultra` clap 4 CLI (`host`, `client`, `benchmark`, `soak`, `discover`, `sonar`, `--web-listener`, `--json`)
  android-jni/    Android JNI bridge, AAudio Exclusive MMAP + ADPF, `<10 ms` mic sidetone, VOICE_RECOGNITION mic & Party Mode TX, 2 Kani proofs
  sim-tests/      Deterministic network emulator (21 integration suites, 135 crate tests), 23-test CI quality gate, and 29-preset `sim_probe`
android/          Self-contained Gradle project (Kotlin + Jetpack Compose, minSdk 26 / targetSdk 37, Home Widget & opt-in UpdateChecker)
scripts/          Cinema Mode player lip-sync helpers (`mpv` Lua script, `VLC` sync bridge) and developer utilities
site/             Static project landing page and documentation showcase assets
docs/             Documentation hub, quick start, architecture, CLI reference, troubleshooting, issue tracker, experiments log, and roadmap
.github/          Multi-platform CI and release workflow (Linux, Windows, Android, `latest.json` manifest)
```

### Compressed Codec Selection

| Backend | Wire Tag | Frame Sizes & Lookahead | Notes |
| --- | --- | --- | --- |
| Opus RLD (`opus-rs` `0.1.42`) | `0x7F` | `2.5 / 5.0 / 10.0 ms` frames, `2.5 ms` CELT lookahead | Default in Desktop GUI and Android app (pure Rust, BSD-3-Clause) |
| Pure-Rust VBR | `0x7E` | `0 ms` lookahead | Zero-lookahead fallback (`as-ultra host --vbr` or automatic fallback) |

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party licenses.

### CLI Quick Reference

```bash
as-ultra host --preset gaming               # balanced | gaming | audiophile
as-ultra client <host-ip> --preset balanced # Connect a desktop client
as-ultra host --virtual-speaker --pin 4829  # Encrypted session + virtual speaker
as-ultra host --usb --preset gaming --latency-debug
as-ultra benchmark --opus                   # Wi-Fi loss & Opus RLD benchmark
as-ultra soak --seconds 60 --drift-ppm -200 --loss-pct 3
as-ultra host --web-listener 8088           # Browser WebAudio listener (0 = ephemeral)
as-ultra discover --timeout-ms 2000 --json  # Scan LAN hosts (65531/UDP)
as-ultra sonar --delay-ms 25.0 --json       # Acoustic LatencySonar chirp self-test
```

See [docs/cli-and-diagnostics.md](docs/cli-and-diagnostics.md) for all flags, environment variables, and diagnostic counters.

</details>

## Building from Source

Requirements:
- Rust stable (edition 2021)
- **Linux:** `libasound2-dev` / `alsa-lib-devel`, `pkg-config`
- **Windows:** no extra system dependencies
- **Android:** Android SDK (API 37), NDK, and `cargo-ndk`

```bash
# Desktop GUI & CLI
cargo build --release -p audioshare-desktop-gui
cargo build --release -p audioshare-cli

# Full test suite (1,381 default workspace tests + 23 #[ignore] = 1,404 total, including 23 CI quality gates)
cargo test --release --workspace

# Optional: Kani formal verification harnesses (86 proofs across 4 crates; requires cargo-kani)
cargo kani -Z stubbing -p audioshare-protocol      # 41 proofs
cargo kani -p audioshare-host-engine              # 20 proofs
cargo kani -Z stubbing -p audioshare-client-engine # 23 proofs
cargo kani -p audioshare-android-jni              #  2 proofs
```

### Android Build

```bash
cargo ndk --platform 26 -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o android/app/src/main/jniLibs \
  build --release -p audioshare-android-jni

cd android
gradle assembleRelease
```

Release builds enable R8 minification and resource shrinking, with JNI entry points preserved by `proguard-rules.pro`. CI signs with environment-injected keystore secrets (`AUDIOSHARE_KEYSTORE_PATH`, `AUDIOSHARE_KEYSTORE_PASSWORD`, `AUDIOSHARE_KEY_ALIAS`, `AUDIOSHARE_KEY_PASSWORD`) and falls back to the debug key locally.

## License

Licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Inspired by the original [audio-share](https://github.com/mkckr0/audio-share) project (Apache License 2.0); all code in this repository is an independent implementation.
