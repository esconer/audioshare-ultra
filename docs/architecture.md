# System Architecture & Wire v3 Protocol

Architecture overview of **AudioShare Ultra** on `v1.3-refactor` (`wire v3` / `0xA5` + `ASULCAP1` capability negotiation).

---

## 1. Workspace Layout (`7` Rust Crates + Android App)

| Crate / Module | Responsibility | Key Modules (`v1.3-refactor`) |
| --- | --- | --- |
| `crates/protocol` | Zero-allocation wire format, codecs, crypto, sequencer, DSP, transport & sonar | `wire.rs` (`0xA5` / `ASULCTR3` / `ASULCAP1`), `lpc_lossless.rs`, `opus_codec.rs`, `crypto.rs` (ChaCha20-Poly1305), `sequencer.rs` (`ZeroJitterSequencer`), `dsp.rs` (`ClockDriftResampler`, `BurstDecouplerRing`, `TruePeakLimiter`, `BauerCrossfeedFilter`, 3-band EQ, Night DRC), `sync_and_eq.rs` (`GroupSyncEstimator`, `LatencySonar`, `SonarCalibrationSession`), `transport.rs` (`PacketTransport`), `latency.rs`, `diagnostics.rs` |
| `crates/host-engine` | Desktop audio capture, TX pacing, SmartAuto codec control, discovery, virtual mic & WebAudio bridge | `capture.rs` (WASAPI loopback / Process Loopback / PipeWire-PulseAudio), `control_plane.rs`, `dual_tier.rs`, `bt_optimization.rs`, `app_routing.rs`, `discovery_and_os.rs`, `hal.rs` (Audio/OS HAL traits + event-driven Linux `pactl subscribe`), `media_metadata.rs` (SMTC now-playing + `|np_rgb=RRGGBB`), `virtual_mic.rs`, `web_listener.rs` (pure-Rust HTTP + RFC 6455 WebSocket), `telemetry.rs` |
| `crates/client-engine` | Unified RX pipeline, clock sync, Android AAudio & USB/Wi-Fi failover | `rx_core.rs` (shared desktop + Android JNI receive core), `clock_sync.rs`, `codec_dsp.rs`, `rebind.rs` & `adb_bridge.rs` (roam rebind + Warm-Standby USB → Wi-Fi cord-pull failover), `android_aaudio.rs`, `telemetry.rs` |
| `crates/android-jni` | Rust ↔ Kotlin JNI bridge, Party TX & low-latency sidetone | `lib.rs`, `discovery_bridge.rs`, `party_tx.rs` (Phone-to-Phone Party broadcaster), `sidetone.rs` (`<10 ms` Android mic sidetone) |
| `crates/desktop-gui` | Studio Console v4 (`egui` / `eframe`) | `main.rs`, `host_views.rs`, `client_views.rs`, `settings_views.rs`, `ui_widgets.rs`, `state.rs`, `settings.rs`, `os_worker.rs`, `tray.rs`, `vbcable.rs` |
| `crates/cli` | Headless `clap` 4 CLI (`as-ultra`) | `main.rs` (`host`, `client`, `benchmark`, `soak`, `discover`, `sonar`, `--web-listener`, `--json`) |
| `crates/sim-tests` | Offline deterministic simulation & CI quality gate harness | `engine_sim.rs`, `metrics.rs`, `signals.rs`, `trace_replay.rs`, `bin/sim_probe.rs`, and `15` integration suites |
| `android/` | Native Android app (Kotlin + Jetpack Compose, API `26–37`) | `AudioEngineService*` (`Hardware`, `Models`, `Notification`, `PartyCast`), `UsbHandoffMonitor.kt`, `PhoneAudioCaster.kt`, `QuickConnectTileService.kt`, `QuickConnectWidgetProvider.kt`, `LiveStage*` cards, `HostPinStore.kt`, `WakeOnLanHelper.kt` |

---

## 2. Wire v3 Protocol (`0xA5` / `ASULCTR3`) & `ASULCAP1` Negotiation

- **Ports:**
  - `65530/UDP` (or `127.0.0.1:65530` via `adb reverse` TCP): PC → Client audio & control (`wire v3`).
  - `65531/UDP`: LAN host discovery beacons (`DiscoveryBeacon` / `DiscoveryScanner`).
  - `65532/UDP` (or `127.0.0.1:65532` via `adb reverse` TCP): Phone → PC inbound microphone stream.
  - Ephemeral or user-selected TCP port (`--web-listener <PORT>`, `0` = ephemeral): Optional zero-install Browser WebAudio Party Listener (`GET /` + `GET /ws`).
- **Audio Framing:** `48 kHz` stereo, `2.5 ms` base subframe (`120` stereo frames = `240` samples).
  - **Lossless Path:** Zero-lookahead 16-bit (or 24-bit Studio Master) LPC with ADPCM FEC (`ADPCM_FEC_BYTES`) for single-packet healing.
  - **Adaptive Opus RLD Path:** `2.5 ms`, `5.0 ms`, or `10.0 ms` constrained VBR Opus RLD with adaptive RED interleaving (`(1,2)` / `(1,3)` / `(1,4)` / `(2,6)`).
- **Control & Capability Frames:**
  - `ASULCTR3` carries RTT pings, receiver telemetry (`true_loss`, `jitter_p95`, `scan_shield`, `bt_10ms_gate`), `StreamPreset` signaling, `GroupSyncEstimator` group delay alignment, and SMTC now-playing metadata (`|np_rgb=RRGGBB` album-art aura).
  - `ASULCAP1` (`0x80` capability frame) negotiates `v1.3+` optional extensions cleanly while remaining wire-compatible with `v1.1`/`v1.2` `wire v3` peers. Legacy `v1.0.x` (`wire v2` / `0xA4` / `ASULCTR2`) peers are rejected with a clear mismatch banner.
- **Security:** Optional Pairing PIN derives a ChaCha20-Poly1305 AEAD `SessionKey` protecting audio, control, and Phone Mic datagrams with replay-window validation.

---

## 3. Core Real-Time Pipelines

### Host TX Pipeline (`crates/host-engine`)
1. **Capture (`capture.rs` & `hal.rs`):** Captures 48 kHz stereo PCM via Windows WASAPI Loopback (or Process Loopback for per-app isolation) or Linux PipeWire/PulseAudio (`pactl subscribe` event-driven routing and virtual speaker guards).
2. **SmartAuto & Dual-Tier Engine (`dual_tier.rs`, `bt_optimization.rs`):** Evaluates receiver feedback (`true_loss`, `jitter_p95`, `bt_10ms_gate`, `scan_shield`) with 15 s dwell and anti-flap hysteresis to switch smoothly between bit-perfect LPC and Opus RLD + adaptive RED.
3. **Transport (`transport.rs` & `web_listener.rs`):** Sends paced packets over `PacketTransport` (UDP LAN/USB-Tether or `TCP_NODELAY` `adb reverse`) and optionally fans out interleaved `i16` 48 kHz stereo PCM over pure-Rust RFC 6455 WebSockets (`web_listener.rs`, up to 16 browser clients with bounded 100-frame ~250 ms queues so slow browsers never backpressure the RT TX thread).

### Unified Client RX Pipeline (`crates/client-engine/src/rx_core.rs`)
Both the Desktop RX client and Android JNI engine share `RxCore`:
1. **Transport & Failover (`rebind.rs`, `adb_bridge.rs`, `UsbHandoffMonitor.kt`):** Handles AP roam socket rebinds and **Warm-Standby USB → Wi-Fi cord-pull failover** so unplugging a USB cable transitions seamlessly back to Wi-Fi without dropping playback.
2. **Jitter & Loss Healing (`ZeroJitterSequencer`):** RFC 1982 wraparound-safe packet ordering, LPC-FEC and Opus RED healing, `scan_shield` arming/smooth decay for Android background Wi-Fi scans, and `GroupSyncEstimator` multi-room delay padding.
3. **Drift & Studio DSP (`ClockDriftResampler`, `codec_dsp.rs`, `dsp.rs`):** Lock-free fractional resampling for host/client crystal drift, 3-band parametric EQ (`90 Hz`, `2.5 kHz`, `10 kHz`), Night Mode DRC, `BauerCrossfeedFilter`, channel-role routing, `TruePeakLimiter`, 1 kHz speaker ping, and 30-second atomic WAV snapshot ring.
4. **Output (`android_aaudio.rs` / desktop audio backend):** AAudio Exclusive MMAP (`~5 ms` hardware path) on Android with automatic fallback to Shared Mixer for Dolby Atmos or Bluetooth A2DP, plus `<10 ms` local mic sidetone (`crates/android-jni/src/sidetone.rs`) during Phone Mic sessions.

### Acoustic `LatencySonar` Calibration (`crates/protocol/src/sync_and_eq.rs`)
`LatencySonar` generates band-limited chirp pulses and estimates acoustic round-trip lag via normalized cross-correlation; `SonarCalibrationSession` aggregates multi-ping measurements with outlier rejection to calibrate speaker/Bluetooth lip-sync delay (exercised via `as-ultra sonar` and `v1_3_sonar_and_transport`).

---

## 4. Verification & Simulation Architecture

The workspace maintains **`1,053` tests** (`1,033` default + `20` `#[ignore]`) across all 7 crates, including **`15` integration suites** in `crates/sim-tests` (`23` release-blocking CI quality gates, property-based engine invariants, real-world Wi-Fi/BT trace replay, and the `sim_probe` 20-scenario CSV regression harness). See [`crates/sim-tests/README.md`](../crates/sim-tests/README.md) for the full suite inventory.
