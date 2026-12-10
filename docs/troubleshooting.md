# Troubleshooting & Tuning

## 1. Wi-Fi Packet Loss, Clumping, or Bluetooth Coexistence

**Symptom:** Periodic bursts of packet loss (`plc_extrapolated_frames` rising) or `trims` ticking up every few seconds while using Bluetooth earbuds.

- **Switch your phone to 5 GHz Wi-Fi:** Bluetooth A2DP shares the 2.4 GHz ISM band with 2.4 GHz Wi-Fi, causing periodic radio contention and 100–250 ms packet clumps. Moving the phone to a 5 GHz SSID eliminates radio contention immediately.
- **Use `Max Stability (2.4 GHz)` when stuck on 2.4 GHz:** Switches to 4-subframe (10 ms) constrained VBR Opus RLD with `(1, 3)` / `(1, 4)` adaptive RED interleaving, healing up to 4 consecutive dropped packets before PLC engages.
- **Check Linux Wi-Fi power saving:** Some Linux Wi-Fi drivers sleep between AP beacons, batching UDP packets into 100–150 ms clumps. Check with:
  ```bash
  iw dev <your-wifi-iface> get power_save
  ```
  If `on`, test disabling it temporarily (`sudo iw dev <your-wifi-iface> set power_save off`).

## 2. PC Not Discovered or Connection Times Out

**Symptom:** Android does not list your PC automatically, shows no audio after connecting, or logs `EPERM` on LAN UDP sockets.

- **Android 17+ (`targetSdk = 37`) `ACCESS_LOCAL_NETWORK` / `EPERM`:** On Android 17+, denying the **Local Network** (`ACCESS_LOCAL_NETWORK`) runtime permission causes LAN discovery (`65531/UDP`) and LAN audio/mic UDP sends (`65530/UDP`, `65532/UDP`) to fail with `EPERM` (`Operation not permitted`). Open **Android Settings → Apps → AudioShare Ultra → Permissions**, grant **Local Network** access, and reconnect—or switch to wired **USB ADB** mode (`127.0.0.1`), which does not require local network access.
- **Check UDP Firewall Ports `65530–65532`:**
  - **Windows:** Click the **Open Firewall** button in the desktop GUI (or allow inbound UDP `65530–65532` for Private and Public profiles in Windows Defender Firewall).
  - **Linux:** Allow `65530:65532/udp` in `ufw` or `firewalld`.
- **Check Network Isolation:** Guest Wi-Fi networks and some enterprise routers enable AP/Client Isolation, blocking direct phone-to-PC UDP traffic. Use a standard LAN SSID, a PC 5 GHz hotspot, or USB mode.
- **Manual IP / QR Connect:** If multicast discovery (`65531/UDP`) is filtered by your router, scan the host QR code or enter `<pc-ip>:65530` directly.

## 3. PIN Mismatch / Authentication Failures

**Symptom:** `auth_failures` increments and no audio plays.

- Verify the PIN matches on both devices, or re-scan the host QR code (which updates Android's per-host `HostPinStore` automatically).
- If you disabled PIN encryption on the host, re-scan the updated QR code or clear the saved PIN for that host on Android so the client stops sending signed packets to an open host.

## 4. Windows Virtual Mic (VB-Cable) Not Detected

**Symptom:** `VirtualMicForCalls` reports that VB-Cable was not found.

- Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) and reboot if Windows has not registered the endpoint yet.
- Open Windows **Sound Settings** and ensure `CABLE Input` (playback) and `CABLE Output` (recording) are enabled. AudioShare Ultra automatically recognizes renamed Windows 11 endpoints (`Speakers (VB-Audio Virtual Cable)`, `CABLE In 16 Ch`) and automatically reopens the sink if temporarily disabled.

## 5. Linux Virtual Speaker or Virtual Mic Left Behind After a Crash

**Symptom:** After a forced `kill -9`, `AudioShare_Phone_Microphone` or the virtual speaker sink remains in PipeWire/PulseAudio.

- Restarting and cleanly stopping AudioShare Ultra restores the previous default sink/source.
- To clean up manually:
  ```bash
  pactl list short modules | grep AudioShare
  pactl unload-module <module-id>
  ```

## 6. Android Screen-Off Dropouts or Higher Latency After Calls

- **Disable Aggressive OEM Battery Optimization:** Set AudioShare Ultra to **Unrestricted** battery usage in Android App Info so OEM task killers do not throttle the foreground service during Doze.
- **Exclusive MMAP vs. Dolby Atmos:** When **Dolby Atmos / System Effects** is OFF and no Bluetooth device is connected, AudioShare Ultra uses AAudio Exclusive MMAP (`~5 ms` hardware delay) and automatically reclaims it after phone calls or notification ducking. Enabling Dolby Atmos or connecting Bluetooth earbuds routes through Android's shared mixer by design (`~18–27 ms` + Bluetooth A2DP hardware delay).

## 7. Android Per-App Audio Capture Outputs Silence

**Symptom:** Party Mode / Phone Audio Cast streams silence for a selected app on Android 10+ (API 29+).

- **DRM & App Capture Opt-Out:** Android's `AudioPlaybackCapture` respects each app's `android:allowAudioPlaybackCapture="false"` manifest attribute and blocks DRM-protected playback streams (such as Widevine-protected video apps). Those apps output silence by Android OS policy and cannot be overridden.
- **Check Multi-Select App Picker (`addMatchingUid`):** Confirm the playing app is selected in the multi-select launcher app picker, or clear all selections to capture all eligible system playback (AudioShare Ultra always excludes its own UID to prevent audio feedback).
- **Re-Authorize After Projection Revocation:** On Android 14+, stopping the cast notification from the status bar revokes `MediaProjection` immediately; restart Party Mode / Cast to grant a fresh projection session.
