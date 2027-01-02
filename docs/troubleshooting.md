# Troubleshooting & Tuning

Diagnose and fix common Wi-Fi, USB, firewall, protocol, WebAudio listener, and audio routing issues in **AudioShare Ultra (`wire v3`)**. For live telemetry commands (`--latency-debug`, benchmark mode, and counters), see [CLI & Diagnostics](cli-and-diagnostics.md).

---

## 1. Protocol Version Mismatch (`wire v2` vs `wire v3`)

**Symptom:**
- Desktop displays: **`Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.1 (wire v3 / 0xA5).`** and the `legacy_v2_mismatch_packets` (`v2_mismatch`) counter increments.
- Android displays: **`Legacy Wire v2 Host Detected — Update PC app to v1.1 (Wire v3) for full compatibility.`**

**Why it happens:** Current builds (`v1.1+`) use **`wire v3`** (`0xA5` / `ASULCTR3`, with forward-compatible `ASULCAP1` capability negotiation) to support richer telemetry, `StreamPreset` signaling, and larger Opus RED frames. Legacy `v1.0.x` (`wire v2` / `0xA4` / `ASULCTR2`) peers are detected and blocked cleanly rather than silently dropping audio.

**Fix:**
1. Upgrade **both** Desktop (`audioshare-gui` / `as-ultra`) and Android (`.apk`) to matching **`wire v3` (`v1.1+`)** builds from [GitHub Releases](https://github.com/esconer/audioshare-ultra/releases).
2. Restart the host and reconnect—the mismatch banner clears automatically once `wire v3` (`0xA5`) packets are exchanged.

---

## 2. PC Not Discovered, Silent UDP Drops, or Connection Timeouts

**Symptom:** Android does not list your PC automatically, connects with zero audio, or logs `EPERM` on LAN UDP sockets.

### Android 17 (`targetSdk = 37`) Local Network Permission (`ACCESS_LOCAL_NETWORK` / `EPERM`)

On Android 17+, denying the **Local Network** (`ACCESS_LOCAL_NETWORK`) runtime permission causes LAN discovery (`65531/UDP`) and LAN audio/mic UDP sends (`65530/UDP`, `65532/UDP`) to fail with `EPERM` (`Operation not permitted`).

- Tap **Allow Local Network** on the in-app rationale card, or open **Android Settings → Apps → AudioShare Ultra → Permissions**, grant **Local Network**, and reconnect.
- Alternatively, switch to wired **USB ADB** mode (`127.0.0.1`), which does not require Local Network access.

### Windows Defender Firewall & Per-Executable Inbound `Block` Rules

If you previously clicked **Cancel** on the first Windows Security firewall popup, Windows Defender automatically creates an inbound per-executable **`Block`** rule bound to `audioshare-gui.exe`. Because Windows Firewall evaluates explicit **`Block`** rules **before** **`Allow`** rules, UDP packets are silently dropped even if ports `65530–65532` appear allowed.

- **Recommended fix:** Click **Open Firewall** in the Desktop GUI (uses direct `ShellExecuteExW` `netsh` UAC elevation) and accept the UAC prompt. AudioShare Ultra automatically **purges** any Windows auto-generated inbound `Block` rules for the current executable and installs the `AudioShare_Ultra_UDP` allow rule for UDP `65530–65532` across both Private and Public profiles. Use **Check Firewall** in Network settings to verify status in one click.
- **Manual check:** If UAC is unavailable, open **Windows Defender Firewall with Advanced Security → Inbound Rules**, delete any `Block` rules targeting `audioshare-gui.exe` or `as-ultra.exe`, and allow inbound UDP `65530–65532` (Private and Public).

### Linux Firewall, Network Isolation & Manual Connect

- **Linux firewall:** Allow UDP `65530–65532`:
  - `ufw`: `sudo ufw allow 65530:65532/udp`
  - `firewalld`: `sudo firewall-cmd --add-port=65530-65532/udp --permanent && sudo firewall-cmd --reload`
- **AP / Client Isolation:** Guest Wi-Fi networks and some enterprise routers block direct phone-to-PC UDP traffic. Switch to a standard LAN SSID, a PC 5 GHz hotspot, or wired USB mode.
- **Filtered Multicast Discovery:** If your router filters discovery beacons (`65531/UDP`), tap **Scan QR** on Android or enter `<pc-ip>:65530` manually.

---

## 3. Isolate Audio Routing, Clipping, or Dropouts (`Ping 1 kHz` & 30s WAV Export)

When you hear silence, wrong-channel audio, crackles, or distortion, use the built-in diagnostic tools to pinpoint whether the issue is in **host capture**, the **network**, or **local playback**:

### Step 1: Verify Local Output with the 1 kHz Speaker Ping

- **Desktop (`RX` / Listen tab):** Click **`Ping 1 kHz`** to play an `180 ms` 1 kHz chime on the active speaker role (`Stereo`, `Left`, `Right`, `Center`, `Surround`).
- **Android (`2D Spatial Room Stage`):** Tap **`Ping Speaker (1 kHz)`**.
- **How to read the result:**
  - **You hear the chime clearly:** The local audio output device, volume, and channel role are working. Check the host's capture source (**Per-App Isolation:** / system output), Pairing PIN, or Wi-Fi/USB link.
  - **You hear silence:** The issue is local to the playback device (muted output, wrong Windows/Linux sink, or disconnected Bluetooth headphones).

### Step 2: Capture a 30-Second WAV Audio Snapshot

- **Desktop (`RX` / Listen tab):** Click **`Save 30s WAV`** right after hearing a glitch or clipping to write the last 30 seconds of decoded audio to `audioshare-snapshot-<unix_secs>.wav` (atomic write, never overwrites same-second exports).
- **Android (Live Stage):** Tap the 30s WAV snapshot export action to save the last 30 seconds via Android MediaStore.
- **How to read the result:**
  - **Glitch or clipping appears in the WAV file:** The artifact occurred upstream (host capture, heavy Wi-Fi packet loss/PLC, or aggressive EQ/Pre-Amp). Check telemetry (`plc_extrapolated_frames`, `true_loss`) or toggle **DSP Bypass** to rule out EQ/Pre-Amp settings.
  - **WAV file sounds completely clean:** The network stream and DSP are clean; the glitch happened at the local OS audio mixer, DAC, or Bluetooth A2DP link.

---

## 4. Wi-Fi Packet Loss, Bluetooth Coexistence & SmartAuto Stability (`scan_shield`, `bt_10ms_gate`)

**Symptom:** Periodic bursts of packet loss (`plc_extrapolated_frames` rising), brief latency/buffer bumps, or temporary bitrate shifts while on Wi-Fi or using Bluetooth earbuds.

### Understanding `scan_shield`, `bt_10ms_gate`, and SmartAuto Behavior

- **`scan_shield` (`scan_shield_active=true`, `scan_shield_ms`):** Android periodically runs background Wi-Fi scans that stall packet delivery for ~100–250 ms. When a scan burst or stall hits, the client arms `scan_shield` to temporarily hold a higher jitter cushion and prevent repeated audio dropouts, then smoothly decays the cushion back down (`decay_expired_scan_shield`) without triggering audible hard-skip trims.
- **`bt_10ms_gate` (`bt_10ms_gate=true`):** When Bluetooth A2DP coexistence contention is detected on the link, the host engages a 10 ms hysteresis gate to keep 10 ms framing steady instead of oscillating between frame sizes.
- **SmartAuto (`Balanced` preset) Wi-Fi Scan Stability & Roam Rebind:** Brief transitions from 16-bit LPC to Opus RLD (with a 15 s dwell and Wi-Fi scan ping-pong damping) are intentional protection against background Wi-Fi scans—not a broken link. If your phone roams between mesh APs or changes subnets, AudioShare Ultra automatically rebinds sockets and re-locks the playhead.
- **Windows Bluetooth Video Lip-Sync:** When watching video on Windows with a Bluetooth receiver (`> 40 ms` BT hardware delay), the Broadcast tab shows a closeable VLC audio-track sync card with the exact `-<offset> ms` adjustment to enter in VLC.

### Tuning Tips for Cleaner Wi-Fi Playback

- **Switch your phone to 5 GHz Wi-Fi:** Bluetooth A2DP shares the 2.4 GHz ISM band with 2.4 GHz Wi-Fi, causing periodic 100–250 ms packet clumps. Moving to a 5 GHz SSID eliminates radio contention immediately.
- **Use `Max Stability (2.4 GHz)` when stuck on 2.4 GHz:** Switches to 10 ms constrained VBR Opus RLD (`>= 96 kbps`) with `(1, 2)` / `(1, 3)` / `(1, 4)` / `(2, 6)` adaptive RED interleaving, healing up to 5–6 packet bursts under extreme loss (`> 25%`) before PLC engages.
- **Check Linux Wi-Fi power saving:** Some Linux Wi-Fi drivers sleep between AP beacons, batching UDP packets into 100–150 ms clumps. Check with:
  ```bash
  iw dev <your-wifi-iface> get power_save
  ```
  If `on`, test disabling it temporarily (`sudo iw dev <your-wifi-iface> set power_save off`).
- **Inspect live telemetry:** Run `as-ultra host --latency-debug` or `as-ultra client <ip> --latency-debug` (see [CLI & Diagnostics](cli-and-diagnostics.md)) to watch `scan_shield_active`, `bt_10ms_gate`, `true_loss`, and `jitter_p95` in real time.

---

## 5. USB ADB or USB Tethering Fails to Connect

### USB ADB Tunnel (`127.0.0.1`)

**Symptom:** **USB Mode** stays disconnected or Android cannot reach `127.0.0.1:65530`.

- Confirm **USB Debugging** is enabled in Android Developer Options and you tapped **Allow** on the PC's RSA fingerprint prompt.
- Verify the device is visible to ADB (`adb devices` should show `device`, not `unauthorized` or `offline`).
- AudioShare Ultra automatically configures `adb reverse tcp:65530 tcp:65530` (PC-to-Phone) and `adb reverse tcp:65532 tcp:65532` (Phone-to-PC Mic). If a stale tunnel is stuck, clear it manually:
  ```bash
  adb reverse --remove-all
  ```
  (If you use manual `adb forward` for custom CLI setups, clear with `adb forward --remove-all`.)
- Alternatively, switch to **USB Tethering** in Android Settings (zero ADB required).

### USB Tethering (RNDIS/NCM)

**Symptom:** USB Tethering is enabled on Android, but the PC is not discovered over USB, UDP packets time out, or Android still routes over Wi-Fi.

- **Public Network Firewall Block on RNDIS/NCM:** Windows and Linux often classify a newly created USB RNDIS/NCM network interface as a **Public** network and block inbound UDP `65530–65532`. On Windows, click **Open Firewall** in the Desktop GUI (allows UDP `65530–65532` on both Private and Public profiles and purges per-executable `Block` rules); on Linux, allow UDP `65530–65532` in `ufw` or `firewalld`.
- **Android 17 `ACCESS_LOCAL_NETWORK` Permission:** USB Tethering assigns an RFC1918 local subnet, so Android 17+ requires the **Local Network (`ACCESS_LOCAL_NETWORK`)** permission (unlike `127.0.0.1` USB ADB). Tap **Allow Local Network** in the app or grant it under **Android Settings → Apps → AudioShare Ultra → Permissions**.
- **Discovery Stays on Wi-Fi & Verifying `USB · ADB` vs `USB · Tether`:** Check the peer badge in the Desktop Broadcast view—it explicitly distinguishes **`USB · ADB`** (ADB TCP loopback) from **`USB · Tether`** (RNDIS/NCM UDP). If both Wi-Fi and USB Tethering are active and auto-discovery keeps picking the Wi-Fi address, open the Desktop **Network** tab, select the PC's USB tether IP address, and connect to that IP directly (or scan its updated QR code).

---

## 6. PIN Mismatch / Authentication Failures & Browser WebAudio `403 Forbidden`

- **UDP Pairing PIN Mismatch:** If `auth_failures` increments and a **PIN mismatch** banner appears, verify the **Pairing PIN** matches on both Desktop and Android, or re-scan the host QR code (which updates Android's per-host `HostPinStore` automatically). If you turned **Require Pairing PIN** off on the host, re-scan the updated QR code or clear the saved PIN for that host on Android so the client stops sending signed packets to an open host.
- **Browser WebAudio Listener `403 Forbidden`:** `WebListenerHub` guards `GET /`, `/index.html`, and `/ws` with an ephemeral 16-hex-char `?token=<hex>` query parameter that rotates every time the host or Web Listener restarts. If a bookmarked or previously opened browser tab shows `403 Forbidden`, re-scan the current QR code in the Desktop GUI or open the fresh URL printed by `as-ultra host --web-listener`.

---

## 7. Windows Virtual Mic (VB-Cable) Not Detected

**Symptom:** **Phone Mic (Calls)** (`VirtualMicForCalls`) reports that VB-Cable was not found.

- Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) and reboot if Windows has not registered the endpoint yet.
- Open Windows **Sound Settings** and ensure `CABLE Input` (playback) and `CABLE Output` (recording) are enabled. AudioShare Ultra automatically recognizes renamed Windows 11 endpoints (`Speakers (VB-Audio Virtual Cable)`, `CABLE In 16 Ch`) and reopens the sink if temporarily disabled.
- The VB-Cable onboarding/status card on `Phone -> PC` only appears when actively using `VirtualMicForCalls` or on a VB-Cable error (and can be closed with `×`; re-selecting `VirtualMicForCalls` resets dismissal).
- If you only want to hear phone audio on your PC speakers without installing VB-Cable, click **`Phone → Spk`** instead.

---

## 8. Linux Virtual Speaker or Virtual Mic Left Behind After a Crash

**Symptom:** After a forced `kill -9`, `AudioShare_Phone_Microphone` or the virtual capture sink remains in PipeWire/PulseAudio.

- Restarting and cleanly stopping AudioShare Ultra (using the sidebar **Quit AudioShare Ultra** button) restores your previous default sink/source automatically.
- To clean up manually:
  ```bash
  pactl list short modules | grep AudioShare
  pactl unload-module <module-id>
  ```

---

## 9. Android Screen-Off Dropouts, Audio Focus & Exclusive MMAP vs. Dolby Atmos

- **Disable Aggressive OEM Battery Optimization:** Set AudioShare Ultra to **Unrestricted** battery usage in Android App Info so OEM task killers do not throttle the foreground service during Doze.
- **Exclusive MMAP vs. Dolby Atmos / Audio Focus:** When **Dolby / Shared** is OFF and no Bluetooth device is connected, AudioShare Ultra uses AAudio Exclusive MMAP (`~5 ms` hardware delay) and automatically reclaims it after phone calls or notification audio-focus ducking. Enabling **Dolby / Shared** or connecting Bluetooth earbuds routes through Android's shared mixer by design (`~18–27 ms` + Bluetooth A2DP hardware delay).

---

## 10. Quiet Android Phone Mic (OnePlus / OEM AGC) or PC Speaker Echo

**Symptom:** Phone Mic input sounds too quiet on Android (especially OnePlus / OxygenOS devices), or people on calls hear echo from your PC speakers.

- **Use Desktop Input Boost (`0..+24 dB`):** Android captures with `AAUDIO_INPUT_PRESET_VOICE_RECOGNITION` (`preset = 6`) to avoid muffled OEM voice-call processing, which can produce lower raw RMS levels on some phones. Raise **Input Boost** (`0..+24 dB`) in the Desktop `Mic` workspace—the pre-RNNoise smoother and soft-knee limiter boost speech cleanly without digital clipping.
- **Enable Speaker-Bleed Ducking (`-15 dB / 5 ms`):** If you are using PC speakers instead of headphones during a call, expand **Advanced Mic Processing** in the Desktop `Mic` workspace (while `Phone Mic` / `VirtualMicForCalls` is active) and toggle **Speaker-Bleed Ducking** on to automatically duck the mic whenever PC playback is active.
- **Instant Reconnect After Mic Restart:** Phone Mic now assigns a collision-free `stream_epoch` on every start, so toggling Phone Mic off/on reconnects immediately without waiting for a `1.5 s` replay-window timeout.

---

## 11. Cinema Mode Lip-Sync (`mpv` / `VLC`) & Linux PipeWire Double-Sync

**Symptom:** Video and audio drift out of sync in `mpv` or `VLC`, or Linux PipeWire applies an audio delay twice.

- **Verify the Local Endpoint:** With **Cinema Mode** enabled on the Desktop host, check `curl -s http://127.0.0.1:19847/v1/lipsync` to confirm the host is publishing live latency JSON (loopback-only for security).
- **Avoid Double-Sync on Linux PipeWire:** When using the `scripts/` `mpv` Lua script or `VLC` HTTP bridge, AudioShare Ultra automatically suppresses duplicate PipeWire sink-delay offsets while Cinema Sync is active—do not manually add a second audio delay in both the player and PipeWire.

---

## 12. No Sound on PCs Without Speakers or Headphones Connected (Headless / Muted Output)

**Symptom:** Your phone connects cleanly, but no audio comes out until you plug an AUX cable, headphones, or speakers into the PC—or Windows shows a muted / red `×` speaker icon.

- **Why it happens (Windows):** When nothing is plugged into the 3.5 mm jack (and no HDMI/DisplayPort audio monitor is active), Realtek/motherboard jack-sense marks the analog output as **Not plugged in**, leaving Windows with **zero active playback endpoints**. Windows apps cannot render audio without an active playback device, and WASAPI loopback has nothing to capture. AudioShare Ultra shows a closeable (`×`) warning banner when this happens.
- **Best no-cable Windows fix (VB-Cable):** Install free, Microsoft-signed [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) and set **CABLE Input** as your Windows default playback device. AudioShare Ultra's WASAPI loopback captures `CABLE Input` with zero physical speakers attached and keeps the PC physically silent.
- **Quick Windows hardware workarounds:** Plug in any 3.5 mm AUX cable, headphones, or dummy plug; switch the Windows default playback device to an HDMI/DisplayPort monitor; or disable **Front Panel Jack Detection** in Realtek Audio Console if your motherboard supports it.
- **Check Windows master mute:** Some Realtek/OEM audio drivers mute WASAPI loopback together with the Windows master speaker mute. If AudioShare Ultra shows the closeable (`×`) **PC audio output is muted** banner while you hear silence, unmute Windows sound or route playback to **VB-Cable (`CABLE Input`)**.
- **Linux (PipeWire / PulseAudio):** Enable **Virtual Speaker** (`--virtual-speaker`) in AudioShare Ultra to create a native `AudioShare_Ultra` null-sink—no physical speakers or AUX cable required.

---

## 13. Android Per-App Audio Capture Outputs Silence

**Symptom:** **Phone Media & Party Mode** streams silence for a selected app on Android 10+ (API 29+).

- **DRM & App Capture Opt-Out:** Android's `AudioPlaybackCapture` respects each app's `android:allowAudioPlaybackCapture="false"` manifest attribute and blocks DRM-protected playback streams (such as Widevine-protected video apps). Those apps output silence by Android OS policy and cannot be overridden.
- **Check Multi-Select App Picker (`addMatchingUid`):** Confirm the playing app is selected in the multi-select launcher app picker, or clear all selections to capture all eligible system playback (AudioShare Ultra always excludes its own UID to prevent audio feedback).
- **Re-Authorize After Projection Revocation:** On Android 14+, stopping the cast notification from the status bar revokes `MediaProjection` immediately; restart Party Mode / Cast to grant a fresh projection session.

---

## Related Documentation

- [Quick Start Guide](quick-start.md)
- [CLI Reference & Live Diagnostics](cli-and-diagnostics.md)
- [System Architecture & Wire v3 Protocol](architecture.md)
- [Documentation Hub](README.md)
- [Project Overview](../README.md)
