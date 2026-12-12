# AudioShare Ultra Known Issues & Intentional Deferrals (`v1.1-dev`)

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

## Related Documentation

- **[Documentation Index](README.md)** — Full documentation hub.
- **[Troubleshooting & Tuning](troubleshooting.md)** — Firewall, Wi-Fi/BT coexistence, and audio recovery workflows.
- **[Roadmap (`v1.0.0` → `v2.0`)](ROADMAP.md)** — Shipped milestones and `v1.2`/`v2.0` trade-off evaluations.
