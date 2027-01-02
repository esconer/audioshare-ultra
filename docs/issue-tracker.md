# AudioShare Ultra Known Issues & Platform Constraints (`wire v3`)

This tracker logs verified user-reported issues, platform limitations, and intentional design constraints—including the technical root cause, current behavior or workaround, and status.

For immediate setup or network fixes, see [Troubleshooting & Tuning](troubleshooting.md). For planned releases, see the [Roadmap](ROADMAP.md).

---

## Tracked Issues & Platform Constraints

### `ISS-001` — Windows OS Volume Mirroring Is Opt-In & Gated on Virtual Speaker

- **Status:** Resolved via Opt-In Gate (Disabled by Default on Windows)
- **Affected Platforms:** Windows Host → Android Client (Linux hosts mirror OS volume automatically via `pactl subscribe`)
- **Reported Symptom:** By default on Windows, changing the Windows taskbar volume slider or pressing PC keyboard volume keys keeps the Android `Vol 100%` readout pinned at `100%`.

#### Root Cause & Safety Gate
- **Prevents WASAPI Loopback Double-Attenuation:** On many Windows playback drivers, WASAPI Loopback captures audio *after* system mixer/endpoint scaling has already attenuated the PCM samples. Mirroring Windows OS volume unconditionally into `wire v3` (`header.host_volume`) causes the Android client's `apply_host_volume()` to scale the audio a *second* time (for example, `50%` Windows volume becomes `25%` / `-12 dB` on the phone).
- **Hardware/Software Driver Variance:** Whether a Windows audio endpoint applies master volume in hardware (post-loopback) or software (pre-loopback) varies across Realtek, USB DAC, HDMI, and virtual cable drivers.

#### Current Behavior
- In `crates/host-engine/src/discovery_and_os.rs`, `HostVolumeMonitor` mirrors Windows master volume into `HostTelemetry::host_volume` only when **`should_mirror_windows_volume(opt_in, virtual_speaker_active)`** is `true` (on health-only ticks when mirroring is off, `run_windows_volume_monitor` checks endpoint presence and mute status without mirroring the volume scalar):
  1. Enable **Virtual Speaker** on the Windows host, **and**
  2. Enable the opt-in toggle in the Desktop **TX** (Broadcast) workspace: **`Opt-in: mirror Windows master volume slider to receivers while Virtual Speaker is active`** (`enable_volume_mirror`, default `false`).
- Disabling the toggle or turning off Virtual Speaker immediately restores `HostTelemetry::host_volume` to unity (`100%`) so manual volume control never double-attenuates.
- Without Virtual Speaker active, use the **Master Volume** slider inside the **AudioShare Ultra Desktop app** or adjust volume directly on the Android device.

---

### `ISS-002` — Party Mode Host Phone Plays Ahead of Synced Listener Phones

- **Status:** Platform Limitation (Android OS Constraint)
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
- **[Roadmap (`v1.0.0` → `v2.0`)](ROADMAP.md)** — Shipped milestones and `v2.0` trade-off evaluations.
