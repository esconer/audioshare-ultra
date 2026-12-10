# Quick Start Guide

This guide covers setting up **AudioShare Ultra** on **Windows**, **Linux**, and **Android** over Wi-Fi or USB.

## 1. Install the Binaries

Download the matching release artifacts from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases):

- **Windows (x64):** Extract `audioshare-gui.exe` (and optional `as-ultra.exe` CLI). No extra runtime dependencies are needed.
- **Linux (x64):** Extract `audioshare-gui` (and `as-ultra`). Requires PipeWire (with `pipewire-pulse`) or PulseAudio.
- **Android (8.0+ / API 26+):** Install the signed `.apk` on your phone.

## 2. Stream PC Audio to Android (Wi-Fi)

1. Open **AudioShare Ultra** on your PC and click **Start Host**.
2. If your OS firewall blocks incoming packets, click the in-app firewall helper or allow **UDP ports `65530–65532`**:
   - **Linux (`ufw`):** `sudo ufw allow 65530:65532/udp`
   - **Linux (`firewalld`):** `sudo firewall-cmd --add-port=65530-65532/udp --permanent && sudo firewall-cmd --reload`
   - **Windows Defender Firewall:** Allow inbound UDP `65530–65532` on Private (and Public if using a mobile hotspot).
3. Open **AudioShare Ultra** on Android (connected to the same Wi-Fi network). On **Android 17+ (`targetSdk = 37`)**, grant the **Local Network** (`ACCESS_LOCAL_NETWORK`) runtime permission when prompted so the app can discover hosts and exchange LAN UDP packets (wired USB ADB mode does not require local network access).
4. Tap your auto-discovered PC from the list, or tap **Scan QR** and scan the QR code shown in the desktop GUI.

### Optional PIN Encryption

Enable **PIN Encryption** on the desktop host to encrypt all audio and control traffic with **ChaCha20-Poly1305** AEAD. Scanning the host QR code embeds both the host address and PIN (`asultra://connect?host=<ip>:65530&pin=<pin>`), and Android's `HostPinStore` remembers each host's PIN independently.

## 3. Wired USB Streaming (Lowest Latency)

AudioShare Ultra supports two wired USB paths for `< 17 ms` lossless playback with zero Wi-Fi interference:

- **USB ADB (Zero-IP Tunnel):** Enable **USB Debugging** on Android, plug in a USB cable, and toggle **USB Mode** on the host. AudioShare Ultra automatically sets up `adb reverse` (`TCP_NODELAY`) tunnels on ports `65530` (PC-to-Phone) and `65532` (Phone-to-PC Mic) with automatic reconnect.
- **USB Tethering (Zero-ADB):** Enable **USB Tethering** in Android Settings (RNDIS/NCM). No Developer Options or ADB are required—connect directly to your PC's USB tether IP.

## 4. Phone-to-PC Virtual Microphone

Use your Android phone's microphone in Discord, Zoom, OBS, Google Meet, or Teams over Wi-Fi or USB (`port 65532`):

### Linux (Zero-Config)

1. Enable **Phone Mic Receiver** in the desktop GUI (`Virtual Mic for Calls` mode).
2. AudioShare Ultra automatically creates a native PipeWire/PulseAudio virtual microphone (`AudioShare_Phone_Microphone`) backed by a 4 KiB low-latency `pacat` pipe (~10.7 ms ceiling).
3. On Android, tap **Share Phone Mic** and select `AudioShare_Phone_Microphone` as your input device in your call/recording app.

### Windows (VB-Cable)

1. Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) once.
2. Enable **Phone Mic Receiver** (`Virtual Mic for Calls`) in AudioShare Ultra—it automatically detects renamed Windows 11 endpoints (`Speakers (VB-Audio Virtual Cable)`, `CABLE Input`, `CABLE In 16 Ch`) and automatically reopens the sink if disabled/re-enabled.
3. Select **CABLE Output** as your microphone in Discord, Zoom, or OBS.

> To hear phone audio on your PC speakers instead of routing to a call microphone, switch the receiver mode to **Play on PC Speakers**.

## 5. Per-App Audio Isolation

Stream only a single game, browser, or media player instead of all system audio:

- **Windows 10/11:** Open the **App Isolation** picker in the desktop GUI (powered by Windows CoreAudio Process Loopback / `IAudioSessionManager2`) and pick the running application. If that app closes, AudioShare Ultra automatically falls back to Full System Audio.
- **Linux:** Select any active PipeWire/PulseAudio stream in the app picker; AudioShare Ultra routes only that sink-input into the virtual capture sink and restores all apps to your default speaker on stop.
- **Android 10+ (API 29+, `v1.0.1`):** In Party Mode / Phone Audio Cast, open the **multi-select launcher app picker** to isolate one or more installed apps (backed by `AudioPlaybackCaptureConfiguration.Builder.addMatchingUid`), or leave the selection empty to capture all eligible playback audio. Apps that opt out via `android:allowAudioPlaybackCapture="false"` or play DRM-protected content produce silence by Android OS policy.

## 6. Choosing a Quality Profile

| Profile | Best For | Behavior |
| --- | --- | --- |
| **Smart Auto** (default) | Daily Wi-Fi use | Bit-perfect 16-bit LPC on clean links; automatically shifts to Opus RLD (`>= 160 kbps` under high loss, adaptive RED) with 15 s dwell and anti-flap lockout |
| **Studio Lossless (16-bit)** | Clean 5 GHz Wi-Fi / USB | Zero-lookahead bit-perfect 48 kHz / 16-bit LPC |
| **Studio Master (24-bit)** | Wired USB / clean LAN | True 24-bit lossless PCM/LPC (automatically blocked on lossy Wi-Fi MTU edges) |
| **Low-Latency Opus** | Congested Wi-Fi | Opus RLD 2.5 ms frames (`96–510 kbps` selectable) |
| **Max Stability (2.4 GHz)** | 2.4 GHz Wi-Fi + Bluetooth | 4-subframe (10 ms) constrained VBR Opus RLD (`>= 96 kbps`) + `(1, 3)/(1, 4)` adaptive RED interleaving |

## 7. Multi-Device & Party Mode

- **PC to Multiple Phones:** Connect multiple Android devices to the same PC host simultaneously; `GroupSyncEstimator` aligns heterogeneous device latencies for multi-room playback.
- **Phone-to-Phone Party Mode:** Tap **Party Mode** on Android to broadcast internal Android playback audio (all eligible apps or specific apps selected via the multi-select picker using Android `AudioPlaybackCapture`) to nearby phones or a PC without needing a desktop host.
