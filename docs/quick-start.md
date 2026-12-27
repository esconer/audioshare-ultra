# Quick Start Guide

Set up **AudioShare Ultra** (`wire v3`) to stream PC audio to Android, use your Android phone as a wireless or USB PC microphone, and sync multi-device Party Mode across **Windows**, **Linux**, and **Android**.

> **Version Compatibility (`wire v2` vs `wire v3`):** All `v1.1+` and `v1.2+` builds share the **`wire v3`** protocol (`0xA5` / `ASULCTR3`, with forward-compatible `ASULCAP1` capability negotiation), which is not wire-compatible with legacy `v1.0.x` (`wire v2`, `0xA4` / `ASULCTR2`). Mixing with `v1.0.x` triggers an automatic protocol mismatch banner. See [Troubleshooting](troubleshooting.md#1-protocol-version-mismatch-wire-v2-vs-wire-v3) if you see that warning.

---

## 1. Install the Matching Binaries

Download matching desktop and Android release artifacts from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases):

- **Windows (x64):** Run standalone `audioshare-ultra-gui-windows-x86_64.exe` directly (or extract `audioshare-ultra-windows-x86_64-bundle.zip` for both GUI and `as-ultra.exe` CLI). No extra runtime dependencies are needed.
- **Linux (x64):** Install the `.deb` or `.rpm` package, run the portable `.AppImage` (`chmod +x`), or extract the `.tar.gz` bundle. Requires PipeWire (with `pipewire-pulse`) or PulseAudio.
- **Android 8.0–17 (API 26–37):** Install the signed `audioshare-ultra-android.apk` (`minSdk = 26`, `targetSdk = 37`). Streaming PC audio or using Phone Mic requires the free Windows/Linux PC host app above (you can also open the **Get PC App** or **USB Setup** bottom sheets inside the Android app for quick download links and wired setup steps).
- **Opt-In Auto-Updates (Default OFF):** Both Desktop (Preferences → **`Check for updates automatically`**) and Android (Pro Settings) support optional release update checks against `latest.json`. When OFF, zero outbound update requests are made; when ON, checks run at most once per 24 hours while idle (never during active streaming).

---

## 2. Stream PC Audio to Android (Wi-Fi)

1. Open **AudioShare Ultra** on your PC and click **Start Host** in the **TX** (`Broadcast Host`, `Ctrl+1`) workspace.
2. Allow **UDP ports `65530–65532`** in your firewall if prompted:
   - **Windows Defender Firewall:** Click **Open Firewall** in the desktop GUI (adds the `AudioShare_Ultra_UDP` inbound allow rule for Private and Public profiles and purges any Windows auto-generated per-executable inbound `Block` rules) or use the 1-click **Check Firewall** status pill in Network settings.
   - **Linux (`ufw`):** `sudo ufw allow 65530:65532/udp`
   - **Linux (`firewalld`):** `sudo firewall-cmd --add-port=65530-65532/udp --permanent && sudo firewall-cmd --reload`
3. Open **AudioShare Ultra** on Android (on the same Wi-Fi network).
   - **Android 17 (`targetSdk = 37`) Local Network Permission:** When prompted, tap **Allow Local Network** to grant the **`ACCESS_LOCAL_NETWORK`** runtime permission so the app can discover PCs (`65531/UDP`) and exchange UDP audio/mic packets (`65530/UDP`, `65532/UDP`) with **LAN Wi-Fi** and **USB Tethering** RFC1918 peers. If you previously denied it, enable **Local Network** under **Android Settings → Apps → AudioShare Ultra → Permissions**. (Wired **USB ADB** loopback mode on `127.0.0.1` works without Local Network access.)
4. Tap your auto-discovered PC in the host list, or tap **Scan QR** and scan the QR code from the desktop GUI. You can also save sleeping PCs in Android's **Wake-on-LAN (WoL)** list (MACs are advertised automatically by the host) to wake them over your subnet.

### Optional Pairing PIN Encryption

Enable **Require Pairing PIN** on the desktop host to encrypt all audio, control, and phone-mic UDP traffic with **ChaCha20-Poly1305** AEAD. Scanning the host QR code embeds both the host address and PIN (`asultra://connect?host=<ip>:65530&pin=<pin>`), and Android's Keystore-backed `HostPinStore` remembers each host's PIN independently.

---

## 3. Wired USB Audio Streaming (Lowest Latency)

Use either wired USB transport for `< 17 ms` lossless playback on the 1-subframe (`2.5 ms`) USB fast path with zero Wi-Fi interference. You can also tap **USB Setup** in the Android app at any time for an in-app quick-reference sheet.

- **USB-C Fast-Rebind & Warm-Standby Cord-Pull Failover:** Plugging in USB can promote an active Wi-Fi session to USB without tearing down audio playback, and unplugging a wired USB cable seamlessly fails back over to Wi-Fi without dropping playback.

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

Three synchronized 1-click presets work identically across the Desktop Studio Console, Android Live Stage, and CLI (`as-ultra host --preset <balanced|gaming|audiophile>` / `as-ultra client --preset ...`):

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

> **PC with no speakers or headphones plugged in?** Windows requires at least one active playback endpoint to render audio. On a headless Windows PC (or one with nothing plugged into the 3.5 mm jack), either plug in an AUX/headphone/HDMI output or install free [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) and set **CABLE Input** as Windows' default playback device. On Linux, simply enable **Virtual Speaker** (`--virtual-speaker`). See [Troubleshooting](troubleshooting.md) for details.

---

## 5. Use Android Phone as a PC Microphone (Phone → PC)

Use your Android phone as a wireless or USB PC microphone in Discord, Zoom, OBS, Google Meet, or Teams over UDP port `65532`, with built-in **RNNoise** (`nnnoiseless`) denoising, click-free **Push-to-Talk (PTT)**, and **`<10 ms` Android mic sidetone** (local voice monitoring with mandatory headset feedback lockout).

The Desktop Studio Console top bar provides split 1-click inbound controls—**`Phone Mic`** (routes to a PC Virtual Mic for calls) and **`Phone → Spk`** (plays inbound phone audio on your PC speakers)—alongside the dedicated **Mic** (`Phone → PC Inbound`, `Ctrl+3`) workspace.

### Tuning Phone Mic Gain & Echo (Input Boost & Speaker-Bleed Ducking)

- **Android `VOICE_RECOGNITION` Capture + `0..+24 dB` Input Boost:** Android uses `AAUDIO_INPUT_PRESET_VOICE_RECOGNITION` (bypassing OEM voice-call AGC) with a smooth pre-RNNoise **Input Boost** (`0..+24 dB`) and soft-knee limiter on Desktop (`Mic` workspace) so quiet phones stay loud and clean without clipping.
- **Opt-In Speaker-Bleed Ducking (`-15 dB / 5 ms`):** When using your phone mic near PC speakers instead of headphones, expand **Advanced Mic Processing** in the Desktop `Mic` workspace (active in `Phone Mic` / `VirtualMicForCalls` mode) and enable **Speaker-Bleed Ducking** to attenuate speaker bleed by `-15 dB` within `5 ms` whenever PC playback is active.
- **USB Transport Badges:** Connected wired devices are labeled **`USB · ADB`** (ADB TCP tunnel) or **`USB · Tether`** (RNDIS/NCM USB tethering) in the Desktop host view so you can verify which wired transport is active at a glance.

### Linux (Zero-Config PipeWire / PulseAudio Virtual Mic)

1. Click **`Phone Mic`** in the desktop top bar (or start **Phone Mic (Calls)** in the **Mic** workspace).
2. AudioShare Ultra creates a native PipeWire/PulseAudio virtual microphone (`AudioShare_Phone_Microphone`) backed by a 4 KiB low-latency `pacat` pipe (~10.7 ms ceiling).
3. On Android, enable **Wireless PC Mic** and choose `AudioShare_Phone_Microphone` as your input device in your call or recording app.

### Windows (VB-Cable Virtual Mic)

1. Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) once.
2. Click **`Phone Mic`** in the desktop top bar (or **Phone Mic (Calls)** in the **Mic** workspace). AudioShare Ultra automatically detects renamed Windows 11 endpoints (`Speakers (VB-Audio Virtual Cable)`, `CABLE Input`, `CABLE In 16 Ch`) and reopens the sink if it is temporarily disabled. The VB-Cable onboarding/status card appears on the `Phone -> PC` workspace only when actively running `VirtualMicForCalls` or on a VB-Cable error and can be dismissed with `×`.
3. On Android, enable **Wireless PC Mic**, then select **CABLE Output** as your microphone in Discord, Zoom, or OBS.

> **Play Phone Audio on PC Speakers:** Click **`Phone → Spk`** in the desktop top bar to monitor inbound phone audio directly on your PC speakers instead of routing it to a virtual call microphone.

---

## 6. Studio Console v4 UI, Studio DSP & Built-In Diagnostics

### Desktop Studio Console v4 (`audioshare-gui`)

- **Themes (`Ctrl+,` Preferences):** Toggle **Carbon-Obsidian Dark Theme** (default) on or off (off switches to the **Braun Warm Aluminum** daylight console).
- **Double-Click Slider Reset:** **Double-click** any slider, machined fader, or parametric EQ node to reset it to its default value (`0.0 dB` / default). Hold **Shift + drag** on machined faders for `0.1` fine trim.
- **Separated Quit Button & System Tray:** The bottom-left sidebar rail places a dedicated **Quit AudioShare Ultra** power button below **Preferences** (with a **Stop Streams & Quit** confirmation modal when streaming), and native system tray controls keep the host tucked away cleanly.
- **Cinema Mode Lip-Sync (`127.0.0.1:19847/v1/lipsync` + `mpv` / `VLC`):** Enable **Cinema Mode** in the Broadcast workspace to expose the host's live end-to-end audio delay on `http://127.0.0.1:19847/v1/lipsync`. Pair it with the bundled `mpv` Lua script or `VLC` sync bridge in `scripts/` to keep local movie playback automatically lip-synced (on Linux PipeWire, Cinema Mode suppresses duplicate system-wide offset adjustments when a player bridge is active).
- **Windows Bluetooth VLC Sync Card:** When a Windows host detects a connected Bluetooth receiver (`> 40 ms` BT hardware delay), the Broadcast tab shows a closeable VLC audio-track sync hint (`-<offset> ms`) so video playback stays lip-synced.
- **Studio DSP (`RX` / Listen workspace, `Ctrl+2`):**
  - **3-Band Parametric EQ** (`Sub-Bass 90 Hz`, `Vocal Presence 2.5 kHz`, `Treble Air 10 kHz`) with **DSP Bypass**, **Reset Flat**, and 1-click **Sound Profiles** (`Flat (Studio)`, `Bass Boost`, `Vocal / Podcast`, `FPS Footsteps`, `Harman Target`).
  - **Pre-Amp Gain** with an automatic **True-Peak Limiter** (engages above `+6 dB` to prevent digital clipping).
  - **Night Mode DRC** (dynamic range compressor to tame loud peaks while keeping quiet dialogue clear).
  - **Binaural Crossfeed** (natural speaker-like stereo imaging on headphones) and **Channel Role** routing (`Stereo`, `Left`, `Right`, `Center`, `Surround`).
- **1 kHz Speaker Ping (`Ping 1 kHz`):** Click **Ping 1 kHz** in the **RX** workspace to play an `180 ms` 1 kHz test chime on the active speaker role.
- **30-Second WAV Audio Snapshot (`Save 30s WAV`):** Click **Save 30s WAV** in the **RX** workspace to atomically export the last 30 seconds of received audio as a timestamped RIFF/WAVE file (`audioshare-snapshot-<unix_secs>.wav`).

### Android Flagship Compose UI

- **Themes & Ambient Aura:** Runs **Studio Obsidian** by default (or enable **Material You Dynamic Color** in Pro Settings) and tints the Listen Halo from the host's SMTC/MPRIS2 album-art color (`|np_rgb=RRGGBB`), alongside lock-screen `MediaStyle` transport controls, Quick Settings Tile live latency subtitle, and a **Home Screen Quick-Connect Widget** (`API 26–37`).
- **Hero Halo VU Ring:** Live stereo VU ring around the main transport button (double-tap to mute).
- **Double-Tap Slider Reset:** **Double-tap** any `StudioSlider` (volume, Pre-Amp, EQ bands, or Bluetooth lip-sync offset) to snap it back to its default value.
- **Tune & Direct-Drag EQ:** Direct-drag 3-band EQ (`90 Hz`, `2.5 kHz`, `10 kHz`), **Studio Pre-Amp (True-Peak Limited)**, **Night Mode DRC** compressor, **3D Crossfeed**, per-route audio profile memory (Wired DAC / BT / Speaker), and **Dolby / Shared** mixer toggle.
- **2D Spatial Room Stage & Ping:** Tap or drag your phone's role (`Stereo`, `Left Speaker`, `Right Speaker`, `Center Vocal`, `Rear Surround`) and tap **Ping Speaker (1 kHz)** to verify channel placement.
- **30-Second WAV Snapshot Export:** Export the last 30 seconds of received audio directly to Android MediaStore for offline inspection.

---

## 7. Per-App Audio Isolation

Stream audio from a single game, browser, or media player instead of all system audio:

- **Windows 10/11:** Use the **Per-App Isolation:** picker in the desktop **TX** workspace (powered by Windows CoreAudio Process Loopback / `IAudioSessionManager2`) and choose a running app. If that app exits, AudioShare Ultra automatically falls back to Full System Audio.
- **Linux:** Pick any active PipeWire/PulseAudio stream in **Per-App Isolation:**; AudioShare Ultra isolates that sink-input into a virtual capture sink and restores all streams to your default output when stopped.
- **Android 10+ (API 29+):** In **Phone Media & Party Mode**, open the multi-select launcher app picker (backed by `AudioPlaybackCaptureConfiguration.Builder.addMatchingUid`) to isolate one or more apps, or leave it empty to capture all eligible playback audio. Apps that set `android:allowAudioPlaybackCapture="false"` or play DRM-protected content output silence by Android OS policy.

---

## 8. Party Mode, Multi-Device Sync & Browser WebAudio Listener

- **PC to Multiple Phones (Dual-Tier TX + Group Sync):** Connect multiple Android devices to the same PC host at once; Dual-Tier TX keeps wired USB / clean 5 GHz peers on lossless while lossy wireless peers use Opus RLD, and `GroupSyncEstimator` aligns heterogeneous device latencies for synchronized multi-room playback.
- **Phone-to-Phone Party Mode:** Enable **Phone Media & Party Mode** on Android to broadcast internal Android playback audio to nearby phones (via **Share Party Join QR**) with per-peer gain and `±50 ms` delay trim, or forward it to a PC (**Forward → PC**) without needing a desktop host.
- **Zero-Install Browser WebAudio Party Listener:** Enable the **Web Listener** card in the Desktop GUI (or pass `as-ultra host --web-listener <PORT>`, `0` for an ephemeral port) so friends on any phone or laptop browser can join by scanning the QR code or opening the printed authenticated URL (`http://<host-ip>:<port>/?token=<hex>`) over 48 kHz stereo WebSockets without installing an app (up to 16 concurrent browser listeners). The 16-hex-char CSPRNG token rotates every time the listener restarts.

---

## Related Documentation

- [Project Overview & Feature Matrix](../README.md)
- [Documentation Hub](README.md)
- [Troubleshooting & Tuning](troubleshooting.md)
- [CLI Reference & Live Diagnostics](cli-and-diagnostics.md)
- [System Architecture & Wire v3 Protocol](architecture.md)
