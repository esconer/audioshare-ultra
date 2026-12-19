# Quick Start Guide

Set up **AudioShare Ultra** (`wire v3` — `v1.1` / `v1.2` / `v1.3-refactor`) to stream PC audio to Android, use your Android phone as a wireless or USB PC microphone, and sync multi-device Party Mode across **Windows**, **Linux**, and **Android**.

> **Version Compatibility (`wire v2` vs `wire v3`):** `v1.1` uses the **`wire v3`** protocol (`0xA5` / `ASULCTR3`), which is not wire-compatible with `v1.0.x` (`wire v2`, `0xA4` / `ASULCTR2`). Install matching **`v1.1`** builds on both Desktop and Android—mixing versions triggers an automatic protocol mismatch banner. See [Troubleshooting](troubleshooting.md#1-protocol-version-mismatch-wire-v2-vs-wire-v3) if you see that warning.

---

## 1. Install the Matching Binaries

Download matching `v1.1` release artifacts from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases):

- **Windows (x64):** Extract `audioshare-gui.exe` (and optional `as-ultra.exe` CLI). No extra runtime dependencies are needed.
- **Linux (x64):** Extract `audioshare-gui` (and `as-ultra`). Requires PipeWire (with `pipewire-pulse`) or PulseAudio.
- **Android 8.0–17 (API 26–37):** Install the signed `.apk` (`minSdk = 26`, `targetSdk = 37`). Streaming PC audio or using Phone Mic requires the free Windows/Linux PC host app above (you can also open the **Get PC App** or **USB Setup** bottom sheets inside the Android app for quick download links and wired setup steps).

---

## 2. Stream PC Audio to Android (Wi-Fi)

1. Open **AudioShare Ultra** on your PC and click **Start Host** in the **TX** (`Broadcast Host`, `Ctrl+1`) workspace.
2. Allow **UDP ports `65530–65532`** in your firewall if prompted:
   - **Windows Defender Firewall:** Click **Open Firewall** in the desktop GUI (adds the `AudioShare_Ultra_UDP` inbound allow rule for Private and Public profiles and purges any Windows auto-generated per-executable inbound `Block` rules).
   - **Linux (`ufw`):** `sudo ufw allow 65530:65532/udp`
   - **Linux (`firewalld`):** `sudo firewall-cmd --add-port=65530-65532/udp --permanent && sudo firewall-cmd --reload`
3. Open **AudioShare Ultra** on Android (on the same Wi-Fi network).
   - **Android 17 (`targetSdk = 37`) Local Network Permission:** When prompted, tap **Allow Local Network** to grant the **`ACCESS_LOCAL_NETWORK`** runtime permission so the app can discover PCs (`65531/UDP`) and exchange UDP audio/mic packets (`65530/UDP`, `65532/UDP`) with **LAN Wi-Fi** and **USB Tethering** RFC1918 peers. If you previously denied it, enable **Local Network** under **Android Settings → Apps → AudioShare Ultra → Permissions**. (Wired **USB ADB** loopback mode on `127.0.0.1` works without Local Network access.)
4. Tap your auto-discovered PC in the host list, or tap **Scan QR** and scan the QR code from the desktop GUI. You can also save sleeping PCs in Android's **Wake-on-LAN (WoL)** list to wake them over your subnet.

### Optional Pairing PIN Encryption

Enable **Require Pairing PIN** on the desktop host to encrypt all audio, control, and phone-mic UDP traffic with **ChaCha20-Poly1305** AEAD. Scanning the host QR code embeds both the host address and PIN (`asultra://connect?host=<ip>:65530&pin=<pin>`), and Android's `HostPinStore` remembers each host's PIN independently.

---

## 3. Wired USB Audio Streaming (Lowest Latency)

Use either wired USB transport for `< 17 ms` lossless playback on the 1-subframe (`2.5 ms`) USB fast path with zero Wi-Fi interference. You can also tap **USB Setup** in the Android app at any time for an in-app quick-reference sheet.

### Option A: USB Tethering (Zero-ADB, `< 17 ms` 1-Subframe Fast Path)

Recommended for most users—requires **no Developer Options and no ADB**:

1. Connect your Android phone to your PC with a USB data cable.
2. On Android, open **Settings → Network & internet → Hotspot & tethering** (or **Connections → Mobile Hotspot and Tethering**) and enable **USB Tethering** (RNDIS/NCM).
3. On Android 17, ensure **Local Network (`ACCESS_LOCAL_NETWORK`)** is granted (USB Tethering uses an RFC1918 peer address).
4. Start the host on your PC (if your firewall classifies the new USB adapter as Public, click **Open Firewall** on Windows or allow UDP `65530–65532` on Linux).
5. In the Android app, tap your auto-discovered PC, or pick the PC's USB tether IP shown in the Desktop **Network** tab (or scan its QR code). AudioShare Ultra automatically engages the same `< 17 ms` 1-subframe USB fast path as USB ADB.

### Option B: USB ADB (Zero-IP Tunnel, `127.0.0.1`)

1. Enable **USB Debugging** in Android **Developer Options** and connect a USB data cable (accept the PC's RSA fingerprint prompt on Android).
2. Enable **USB Mode** on the desktop host. AudioShare Ultra automatically manages `adb reverse` (`TCP_NODELAY`) tunnels on ports `65530` (PC-to-Phone) and `65532` (Phone-to-PC Mic) with automatic reconnect.
3. Connect to `127.0.0.1` from Android. Because traffic stays on loopback (`127.0.0.1`), USB ADB works without Android 17 Local Network permission.

---

## 4. Choose a 1-Click `StreamPreset` or Custom Quality Profile

### 1-Click `StreamPreset` (Desktop, Android, and CLI)

`v1.1` provides three synchronized 1-click presets across the Desktop Studio Console, Android Live Stage, and CLI (`as-ultra host --preset <balanced|gaming|audiophile>` / `as-ultra client --preset ...`):

| Preset | Label / Goal | What It Configures |
| --- | --- | --- |
| **Balanced** (default) | Adaptive Wi-Fi · Smart Auto | Selects **Smart Auto** (`QualityProfile`) for bit-perfect 16-bit LPC on clean Wi-Fi and smooth Opus RLD + adaptive RED fallback during interference |
| **Gaming** | Ultra-Low Latency · 5 ms Lock | Selects **Low-Latency Opus**, enables **Gaming Hard Lock** (pins jitter cushion to minimum), and activates USB low-latency pacing |
| **Audiophile** | Bit-Exact Studio Lossless | Selects **Studio Lossless (16-bit)** zero-lookahead 48 kHz LPC with Gaming Hard Lock disabled |

### Fine-Grained `QualityProfile` & Bitrate Controls

Need manual control beyond the three presets? Select a specific `QualityProfile` and Opus bitrate (`96–510 kbps`) directly:

| Profile | Best For | Behavior |
| --- | --- | --- |
| **Smart Auto** (default) | Daily Wi-Fi use | Bit-perfect 16-bit LPC on clean links; shifts to Opus RLD (`>= 160 kbps` under high loss, native 2.5 / 5.0 / 10.0 ms framing, adaptive RED) with 15 s dwell and anti-flap lockout |
| **Studio Lossless (16-bit)** | Clean 5 GHz Wi-Fi / USB | Zero-lookahead bit-perfect 48 kHz / 16-bit LPC |
| **Studio Master (24-bit)** | Wired USB / clean LAN | True 24-bit lossless PCM/LPC (automatically blocked on lossy Wi-Fi MTU edges) |
| **Low-Latency Opus** | Congested Wi-Fi / Gaming | Opus RLD 2.5 ms / 5.0 ms frames (`96–510 kbps` selectable) |
| **Max Stability (2.4 GHz)** | 2.4 GHz Wi-Fi + Bluetooth | 10 ms constrained VBR Opus RLD (`>= 96 kbps`) + `(1, 2)` / `(1, 3)` / `(1, 4)` / `(2, 6)` adaptive RED interleaving |

---

## 5. Use Android Phone as a PC Microphone (Phone → PC)

Use your Android phone as a wireless or USB PC microphone in Discord, Zoom, OBS, Google Meet, or Teams over UDP port `65532`.

The Desktop Studio Console top bar provides split 1-click inbound controls—**`Phone Mic`** (routes to a PC Virtual Mic for calls) and **`Phone → Spk`** (plays inbound phone audio on your PC speakers)—alongside the dedicated **Mic** (`Phone → PC Inbound`, `Ctrl+3`) workspace.

### Linux (Zero-Config PipeWire / PulseAudio Virtual Mic)

1. Click **`Phone Mic`** in the desktop top bar (or start **Phone Mic (Calls)** in the **Mic** workspace).
2. AudioShare Ultra creates a native PipeWire/PulseAudio virtual microphone (`AudioShare_Phone_Microphone`) backed by a 4 KiB low-latency `pacat` pipe (~10.7 ms ceiling).
3. On Android, enable **Wireless PC Mic** and choose `AudioShare_Phone_Microphone` as your input device in your call or recording app.

### Windows (VB-Cable Virtual Mic)

1. Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) once.
2. Click **`Phone Mic`** in the desktop top bar (or **Phone Mic (Calls)** in the **Mic** workspace). AudioShare Ultra automatically detects renamed Windows 11 endpoints (`Speakers (VB-Audio Virtual Cable)`, `CABLE Input`, `CABLE In 16 Ch`) and reopens the sink if it is temporarily disabled.
3. On Android, enable **Wireless PC Mic**, then select **CABLE Output** as your microphone in Discord, Zoom, or OBS.

> **Play Phone Audio on PC Speakers:** Click **`Phone → Spk`** in the desktop top bar to monitor inbound phone audio directly on your PC speakers instead of routing it to a virtual call microphone.

---

## 6. Studio Console v4 UI, Studio DSP & Built-In Diagnostics

### Desktop Studio Console v4 (`audioshare-gui`)

- **Themes (`Ctrl+,` Preferences):** Toggle **Carbon-Obsidian Dark Theme** (default) on or off (off switches to the **Braun Warm Aluminum** daylight console).
- **Double-Click Slider Reset:** **Double-click** any slider, machined fader, or parametric EQ node to reset it to its default value (`0.0 dB` / default). Hold **Shift + drag** for `0.1` fine trim.
- **Separated Quit Button:** The bottom-left sidebar rail places a dedicated **Quit AudioShare Ultra** power button below **Preferences**. If any stream is active, it opens a confirmation modal (**Stop Streams & Quit**) so you never accidentally drop a live session.
- **Studio DSP (`RX` / Listen workspace, `Ctrl+2`):**
  - **3-Band Parametric EQ** (`Sub-Bass 90 Hz`, `Vocal Presence 2.5 kHz`, `Treble Air 10 kHz`) with **DSP Bypass**, **Reset Flat**, and 1-click **Sound Profiles** (`Flat (Studio)`, `Bass Boost`, `Vocal / Podcast`, `FPS Footsteps`, `Harman Target`).
  - **Pre-Amp Gain** with an automatic **True-Peak Limiter** (engages above `+6 dB` to prevent digital clipping).
  - **Night Mode DRC** (dynamic range compressor to tame loud peaks while keeping quiet dialogue clear).
  - **Binaural Crossfeed** (natural speaker-like stereo imaging on headphones) and **Channel Role** routing (`Stereo`, `Left`, `Right`, `Center`, `Surround`).
- **1 kHz Speaker Ping (`Ping 1 kHz`):** Click **Ping 1 kHz** in the **RX** workspace to play an `180 ms` 1 kHz test chime on the active speaker role.
- **30-Second WAV Audio Snapshot (`Save 30s WAV`):** Click **Save 30s WAV** in the **RX** workspace to atomically export the last 30 seconds of received audio as a timestamped RIFF/WAVE file (`audioshare-snapshot-<unix_secs>.wav`).

### Android Flagship Compose UI

- **Themes:** Runs **Studio Obsidian** by default, or enable **Material You Dynamic Color** in Pro Settings (supports Android 12+ System Wallpaper colors plus 4 curated M3 seeds).
- **Hero Halo VU Ring:** Live stereo VU ring around the main transport button (double-tap to mute).
- **Double-Tap Slider Reset:** **Double-tap** any `StudioSlider` (volume, Pre-Amp, EQ bands, or Bluetooth lip-sync offset) to snap it back to its default value.
- **Tune & Direct-Drag EQ:** Direct-drag 3-band EQ (`90 Hz`, `2.5 kHz`, `10 kHz`), **Studio Pre-Amp (True-Peak Limited)**, **Night Mode DRC** compressor, **3D Crossfeed**, and **Dolby / Shared** mixer toggle.
- **2D Spatial Room Stage & Ping:** Tap or drag your phone's role (`Stereo`, `Left Speaker`, `Right Speaker`, `Center Vocal`, `Rear Surround`) and tap **Ping Speaker (1 kHz)** to verify channel placement.
- **30-Second WAV Snapshot Export:** Export the last 30 seconds of received audio directly to Android MediaStore for offline inspection.

---

## 7. Per-App Audio Isolation

Stream audio from a single game, browser, or media player instead of all system audio:

- **Windows 10/11:** Use the **Per-App Isolation:** picker in the desktop **TX** workspace (powered by Windows CoreAudio Process Loopback / `IAudioSessionManager2`) and choose a running app. If that app exits, AudioShare Ultra automatically falls back to Full System Audio.
- **Linux:** Pick any active PipeWire/PulseAudio stream in **Per-App Isolation:**; AudioShare Ultra isolates that sink-input into a virtual capture sink and restores all streams to your default output when stopped.
- **Android 10+ (API 29+):** In **Phone Media & Party Mode**, open the multi-select launcher app picker (backed by `AudioPlaybackCaptureConfiguration.Builder.addMatchingUid`) to isolate one or more apps, or leave it empty to capture all eligible playback audio. Apps that set `android:allowAudioPlaybackCapture="false"` or play DRM-protected content output silence by Android OS policy.

---

## 8. Party Mode & Multi-Device Sync

- **PC to Multiple Phones:** Connect multiple Android devices to the same PC host at once; `GroupSyncEstimator` aligns heterogeneous device latencies for synchronized multi-room playback.
- **Phone-to-Phone Party Mode:** Enable **Phone Media & Party Mode** on Android to broadcast internal Android playback audio to nearby phones (via **Share Party Join QR**) or forward it to a PC (**Forward → PC**) without needing a desktop host.

---

- **Zero-Install Browser WebAudio Party Listener (`v1.3`):** Enable the **Web Listener** card in the Desktop GUI (or pass `as-ultra host --web-listener <PORT>`, `0` for an ephemeral port) so friends on any phone or laptop browser can join at `http://<host-ip>:<port>/` over 48 kHz stereo WebSockets without installing an app (up to 16 concurrent browser listeners).
- **Warm-Standby USB → Wi-Fi Failover & Quick-Connect Widget (`v1.3`):** Unplugging a wired USB cable seamlessly transitions playback back to Wi-Fi without dropping audio, and the Android Home Screen **Quick-Connect Widget** (`API 26–37`) lets you connect or disconnect in one tap.

---

## Related Documentation

- [Project Overview & Feature Matrix](../README.md)
- [Documentation Hub](README.md)
- [Troubleshooting & Tuning](troubleshooting.md)
- [CLI Reference & Live Diagnostics](cli-and-diagnostics.md)
- [System Architecture & Wire v3 Protocol](architecture.md)
