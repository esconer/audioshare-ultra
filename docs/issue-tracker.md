# AudioShare Ultra Known Issues & Intentional Deferrals (`wire v3` / `v1.3-refactor`)

This tracker logs verified user-reported issues, platform limitations, and intentional `v1.1` deferrals—including the technical root cause, current workaround, and what would be needed to revisit each item safely.

For immediate setup or network fixes, see [Troubleshooting & Tuning](troubleshooting.md). For planned releases, see the [Roadmap](ROADMAP.md).

---

## Active / Deferred Issues

### `ISS-001` — Windows OS Volume Changes Do Not Update `Vol XX%` on Android

- **Status:** Intentionally Deferred (`v1.1` — By Design on Windows)
- **Affected Platforms:** Windows Host → Android Client (Linux hosts *do* mirror OS volume via `pactl subscribe`)
- **Reported Symptom:** Changing the Windows taskbar volume slider or pressing PC keyboard volume keys does not change the `Vol 100%` readout shown on the Android Live Stage or Telemetry Sheet.

#### Root Cause
In `crates/host-engine/src/discovery_and_os.rs` (`HostVolumeMonitor::start`), the Windows branch intentionally returns early without spawning the OS volume monitor thread, keeping `HostTelemetry::host_volume` pinned at `100` (`0 dBFS` digital unity). The Windows COM `IAudioEndpointVolume` poller (`run_windows_volume_monitor`) is present in the same file (`#[allow(dead_code)]`) but is intentionally not started.

#### Why It Is Left As-Is for `v1.1`
- **Prevents WASAPI Loopback Double-Attenuation:** On many Windows playback drivers, WASAPI Loopback captures audio *after* system mixer/endpoint scaling has already attenuated the PCM samples. If `HostVolumeMonitor` also mirrored the Windows OS volume percentage into the `wire v3` header (`header.host_volume`), the Android client's `apply_host_volume()` (`crates/client-engine/src/lib.rs`) would scale the audio a *second* time—causing severe double-attenuation (for example, `50%` Windows volume becomes `25%` / `-12 dB` on the phone).
- **Avoids Hardware/Software Driver Variance:** Whether a Windows audio endpoint applies master volume in hardware (post-loopback) or software (pre-loopback) varies across Realtek, USB DAC, HDMI, and virtual cable drivers, making unconditional OS volume mirroring unreliable without per-driver heuristics.

#### Current Workaround
- Use the **Master Volume** slider inside the **AudioShare Ultra Desktop app** (`crates/desktop-gui/src/main.rs`) to adjust stream gain—this updates `telemetry.host_volume` directly and immediately reflects in the Android `Vol XX%` indicator without double-attenuation.
- Or adjust volume directly on the Android device.

#### Future Path (Post-`v1.1`)
- Consider exposing an opt-in **Mirror Windows System Volume** toggle in Desktop Preferences (or enabling `run_windows_volume_monitor` only when a dedicated Virtual Speaker endpoint is active and confirmed pre-attenuation), clearly warning users about potential double-attenuation on software-mixed playback devices.

---

### `ISS-002` — Party Mode Host Phone Plays Ahead of Synced Listener Phones

- **Status:** Platform Limitation (`v1.1` — Android OS Constraint)
- **Affected Platforms:** Android Party Mode Host → Multiple Connected Android Listener Phones
- **Reported Symptom:** When broadcasting Phone-to-Phones in Party Mode with the host phone's speaker unmuted, all connected listener phones play in tight sync with each other, but the host phone plays slightly ahead (creating an audible echo).

#### Root Cause
- All **connected listener phones** receive the Wi-Fi stream and align their playback buffers to the shared `max_group_delay_ms` (`GroupSyncEstimator`), keeping remote phones locked together—typically `~25–80 ms` behind live capture (more if any listener uses Bluetooth).
- On the **host phone**, the source media app (e.g., Spotify or YouTube) plays directly into Android's local mixer and speaker at `~0 ms` extra delay. Android's `AudioPlaybackCapture` (`MediaProjection`) only taps a copy of that audio stream and provides **no OS API to delay another app's local speaker output**.

#### Why Local Loopback Delay Is Not Enabled on the Host Phone
- Silencing the source app via `STREAM_MUSIC` mute also silences `STREAM_MUSIC` playback on the host, while attempting to play a delayed copy back out on an alternate audio stream risks feedback recapture or inconsistent OEM volume-routing behavior across Android vendors.

#### Current Workaround
- Keep **Mute Host Speaker** (`muteHostSpeakerInParty`, enabled by default) turned **ON** while hosting Party Mode so the host phone acts as the silent broadcaster while all connected listener phones play in tight sync.

---

## Related Documentation

- **[Documentation Index](README.md)** — Full documentation hub.
- **[Troubleshooting & Tuning](troubleshooting.md)** — Firewall, Wi-Fi/BT coexistence, and audio recovery workflows.
- **[Roadmap (`v1.0.0` → `v2.0`)](ROADMAP.md)** — Shipped milestones and `v1.2`/`v2.0` trade-off evaluations.
