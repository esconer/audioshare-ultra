# System Architecture & Wire v3 Protocol

Architecture overview of **AudioShare Ultra** (`wire v3` / `0xA5` + `ASULCAP1` capability negotiation).

---

## 1. Workspace Layout (`7` Rust Crates + Android App)

| Crate / Module | Responsibility | Key Modules |
| --- | --- | --- |
| `crates/protocol` | Zero-allocation wire format, bundling, codecs, AEAD crypto, sequencer, DSP (`x86_64` AVX2/AVX-512 & `aarch64` NEON SIMD), QoS, transport, sonar & Kani formal proofs | `wire.rs` (`0xA5` / `ASULCTR3` / `ASULCAP1`), `bundle.rs` (`0xB3` adaptive 2–4 subframe bundling), `lpc_lossless.rs`, `opus_codec.rs` (`OpusComplexity` tiers), `crypto.rs` (`Aes128Gcm` + ChaCha20-Poly1305 & `ct_eq_bytes`), `net_qos.rs`, `sequencer.rs` (`ZeroJitterSequencer`), `dsp.rs` (`ClockDriftResampler` polyphase sinc, `BurstDecouplerRing`, `TruePeakLimiter`, `BauerCrossfeedFilter`, 3-band EQ, Night DRC), `sync_and_eq.rs` (`GroupSyncEstimator`, `LatencySonar`, `SonarCalibrationSession`), `transport.rs` (`PacketTransport`), `latency.rs`, `diagnostics.rs`, plus `41` `#[kani::proof]` harnesses |
| `crates/host-engine` | Desktop audio capture, Dual-Tier TX pacing, batched UDP TX, SmartAuto codec control, Cinema Mode lip-sync API, discovery, virtual mic & WebAudio bridge | `capture.rs` (WASAPI loopback / Process Loopback / PipeWire-PulseAudio), `control_plane.rs`, `dual_tier.rs`, `udp_batch_tx.rs` (`sendmmsg`), `lipsync_sync.rs` (`127.0.0.1:19847/v1/lipsync`), `bt_optimization.rs`, `app_routing.rs`, `discovery_and_os.rs` (`UsbTransportKind`, opt-in Virtual-Speaker-gated Windows volume mirror, Linux `pactl subscribe`), `hal.rs`, `media_metadata.rs` (`|np_rgb=RRGGBB`), `virtual_mic.rs` (`MicInputGainSmoother`, `SpeakerBleedDucker`, RNNoise, PTT, `stream_epoch`), `web_listener.rs`, `telemetry.rs`, `tests/zero_alloc_hotpath.rs`, plus `15` `#[kani::proof]` harnesses |
| `crates/client-engine` | Unified RX pipeline, batched kernel-timestamped UDP RX, clock sync, Android AAudio & USB/Wi-Fi failover | `rx_core.rs` (shared desktop + Android JNI receive core), `udp_batch.rs` (`recvmmsg` + `SO_TIMESTAMPNS` / `KernelRxClock`), `clock_sync.rs` (tier-upgrading `150/600 ms` PLL freeze & clean USB `10 ms` floor), `codec_dsp.rs`, `rebind.rs` & `adb_bridge.rs` (`TCP_QUICKACK`, roam rebind, Warm-Standby USB → Wi-Fi failover), `android_aaudio.rs`, `telemetry.rs`, `tests/zero_alloc_rx_hotpath.rs`, plus `19` `#[kani::proof]` harnesses |
| `crates/android-jni` | Rust ↔ Kotlin JNI bridge, ADPF performance hints, Party TX & low-latency sidetone | `lib.rs`, `adpf.rs` (Android Dynamic Performance Framework), `discovery_bridge.rs`, `party_tx.rs` (Phone-to-Phone Party broadcaster & `VOICE_RECOGNITION` mic TX with collision-free `stream_epoch`), `sidetone.rs` (`<10 ms` Android mic sidetone), plus `2` `#[kani::proof]` harnesses |
| `crates/desktop-gui` | Studio Console v4 (`egui` / `eframe`) | `main.rs`, `host_views.rs` (Cinema Mode sync, closeable Windows BT VLC sync card, gated VB-Cable card, `Advanced Mic Processing` drawer with Input Boost & Speaker-Bleed Ducking, `USB · ADB` / `USB · Tether` badges), `cinema_sync.rs`, `client_views.rs`, `settings_views.rs`, `ui_widgets.rs`, `state.rs`, `settings.rs`, `os_worker.rs`, `tray.rs`, `updater.rs`, `vbcable.rs` |
| `crates/cli` | Headless `clap` 4 CLI (`as-ultra`) | `main.rs` (`host`, `client`, `benchmark`, `soak`, `discover`, `sonar`, `--web-listener`, `--json`) |
| `crates/sim-tests` | Offline deterministic simulation & CI quality gate harness | `engine_sim.rs`, `metrics.rs`, `signals.rs`, `trace_replay.rs`, `bin/sim_probe.rs` (29 presets), and `20` integration suites |
| `android/` | Native Android app (Kotlin + Jetpack Compose, API `26–37`) | `AudioEngineService*` (`Hardware`, `Models`, `Notification`, `PartyCast`), `UsbHandoffMonitor.kt`, `PhoneAudioCaster.kt`, `QuickConnectTileService.kt`, `QuickConnectWidgetProvider.kt`, `LiveStage*` cards, `HostPinStore.kt`, `UpdateChecker.kt`, `WakeOnLanHelper.kt` |

---

## 2. Wire v3 Protocol (`0xA5` / `ASULCTR3`) & `ASULCAP1` Negotiation

- **Ports:**
  - `65530/UDP` (or `127.0.0.1:65530` via `adb reverse` TCP): PC → Client audio & control (`wire v3`).
  - `65531/UDP`: LAN host discovery beacons (`DiscoveryBeacon` / `DiscoveryScanner`).
  - `65532/UDP` (or `127.0.0.1:65532` via `adb reverse` TCP): Phone → PC inbound microphone stream (`PhoneMicReceiver` with replay window, RNNoise, and click-free PTT).
  - `19847/TCP` (loopback `127.0.0.1` only): Cinema Mode local lip-sync JSON endpoint (`GET /v1/lipsync`) consumed by `scripts/` `mpv` / `VLC` helpers.
  - Ephemeral or user-selected TCP port (`--web-listener <PORT>`, `0` = ephemeral): Optional zero-install Browser WebAudio Party Listener (`GET /?token=<hex>` + `GET /ws?token=<hex>`).
- **Audio Framing:** `48 kHz` stereo, `2.5 ms` base subframe (`120` stereo frames = `240` samples).
  - **Lossless Path:** Zero-lookahead 16-bit (or 24-bit Studio Master) LPC with ADPCM/LPC-RED FEC (`ADPCM_FEC_BYTES` / `TAG_LPC_RED`) for single-packet healing.
  - **Adaptive Opus RLD Path:** `2.5 ms`, `5.0 ms`, or `10.0 ms` constrained VBR Opus RLD with adaptive RED interleaving (`(1,2)` / `(1,3)` / `(1,4)` / `(2,6)`).
- **Control & Capability Frames:**
  - `ASULCTR3` carries RTT pings, receiver telemetry (`true_loss`, `jitter_p95`, `scan_shield`, `bt_10ms_gate`), `StreamPreset` signaling (`ASULHST3`), `GroupSyncEstimator` group delay alignment, and SMTC/MPRIS2 now-playing metadata (`|np_rgb=RRGGBB` album-art aura).
  - `ASULCAP1` (`0x80` capability frame) negotiates optional extensions (`CAP_CIPHER_AES128_GCM`, `CAP_SUBFRAME_BUNDLE` / `0xB3` adaptive 2–4 subframe bundling, and `OpusComplexity` hints) cleanly while remaining wire-compatible with `v1.1`/`v1.2` `wire v3` peers. Legacy `v1.0.x` (`wire v2` / `0xA4` / `ASULCTR2`) peers are rejected with a clear mismatch banner.
- **Security:**
  - Optional Pairing PIN derives an AEAD `SessionKey` using negotiated **AES-128-GCM** (hardware AES-NI / ARMv8-CE) or **ChaCha20-Poly1305** fallback, protecting audio, control, `ASULBYE1` (per-peer replay-guarded), and Phone Mic datagrams with replay-window validation and collision-free `stream_epoch` restart handling.
  - `WebListenerHub` generates a 64-bit OS CSPRNG `?token=<16-hex-char>` per listener start (validated in constant time via `audioshare_protocol::crypto::ct_eq_bytes` before WebSocket upgrade), serves `200 OK` HTML with `Referrer-Policy: no-referrer` and `Cache-Control: no-store`, and closes error responses with `Connection: close`.

---

## 3. Core Real-Time Pipelines

### Host TX Pipeline (`crates/host-engine`)
1. **Capture (`capture.rs` & `hal.rs`):** Captures 48 kHz stereo PCM via Windows WASAPI Loopback (or Process Loopback for per-app isolation) or Linux PipeWire/PulseAudio (`pactl subscribe` event-driven routing and virtual speaker guards).
2. **SmartAuto & Dual-Tier Engine (`dual_tier.rs`, `bt_optimization.rs`):** Maintains separate Clean/USB Lossless and Adaptive Wi-Fi/BT Opus TX tiers so lossy wireless peers never force wired USB or clean 5 GHz peers to downgrade, evaluating receiver feedback (`true_loss`, `jitter_p95`, `bt_10ms_gate`, `scan_shield`) with 15 s dwell and anti-flap hysteresis.
3. **Transport (`transport.rs` & `web_listener.rs`):** Sends paced packets over `PacketTransport` (UDP LAN/USB-Tether or `TCP_NODELAY` `adb reverse`) and optionally fans out interleaved `i16` 48 kHz stereo PCM over pure-Rust RFC 6455 WebSockets (`web_listener.rs`, up to 16 browser clients with bounded 100-frame ~250 ms queues so slow browsers never backpressure the RT TX thread).

### Unified Client RX Pipeline (`crates/client-engine/src/rx_core.rs`)
Both the Desktop RX client and Android JNI engine share `RxCore`:
1. **Transport & Failover (`rebind.rs`, `adb_bridge.rs`, `UsbHandoffMonitor.kt`):** Handles AP roam socket rebinds, USB-C fast-rebind handoff, and **Warm-Standby USB → Wi-Fi cord-pull failover** so unplugging a USB cable transitions seamlessly back to Wi-Fi without dropping playback.
2. **Jitter & Loss Healing (`ZeroJitterSequencer`):** RFC 1982 wraparound-safe packet ordering, LPC-FEC and Opus RED healing, `scan_shield` arming/smooth decay for Android background Wi-Fi scans, and `GroupSyncEstimator` multi-room delay padding.
3. **Drift & Studio DSP (`ClockDriftResampler`, `codec_dsp.rs`, `dsp.rs`):** Lock-free fractional resampling (`x86_64` AVX2/AVX-512 and `aarch64` NEON `vfmaq_f32` kernels for sinc & WSOLA PLC), 3-band parametric EQ (`90 Hz`, `2.5 kHz`, `10 kHz`), Night Mode DRC, `BauerCrossfeedFilter`, channel-role routing, `TruePeakLimiter`, 1 kHz speaker ping, and 30-second atomic WAV snapshot ring.
4. **Output (`android_aaudio.rs` / desktop audio backend):** AAudio Exclusive MMAP (`~5 ms` hardware path) on Android with automatic fallback to Shared Mixer for Dolby Atmos or Bluetooth A2DP, plus `<10 ms` local mic sidetone (`crates/android-jni/src/sidetone.rs`, lazy shared-mode AAudio playback drain with mandatory headset feedback lockout) during Phone Mic sessions.

### Acoustic `LatencySonar` Calibration (`crates/protocol/src/sync_and_eq.rs`)
`LatencySonar` generates band-limited chirp pulses and estimates acoustic round-trip lag via normalized cross-correlation; `SonarCalibrationSession` aggregates multi-ping measurements with outlier rejection to calibrate speaker/Bluetooth lip-sync delay (exercised via `as-ultra sonar` and `v1_3_sonar_and_transport`).

### Opt-In Auto-Update Architecture (`updater.rs`, `UpdateChecker.kt`)
- Strictly opt-in (`auto_check_updates` default `false`; zero outbound requests when off, max 1 idle check per 24 h when on).
- Reads `latest.json` pinned to `github.com/esconer/audioshare-ultra/releases/...` (strict `schema_version == 1`).
- Desktop (`updater.rs`) verifies SHA-256 and exact byte size before swapping standalone `.exe` / `.AppImage` binaries; Android (`UpdateChecker.kt`) delegates to native `DownloadManager` with zero extra install/storage permissions on API 29–37.

---

## 4. Verification, Formal Proofs & Simulation Architecture

- **Workspace Test Suite (`1,404` total: `1,381` default + `23` `#[ignore]`):**
  - `audioshare-protocol`: `360` default (`345` lib + `9` `property_bug_regressions` + `4` `swarm_w1_regression` + `2` `swarm_w2_regression`) + `20` `#[ignore]` microbenches (`380`)
  - `audioshare-host-engine`: `353` (`352` lib + `1` `zero_alloc_hotpath`)
  - `audioshare-client-engine`: `257` default (`256` lib + `1` `zero_alloc_rx_hotpath`) + `1` `#[ignore]` microbench (`258`)
  - `audioshare-desktop-gui`: `141`
  - `audioshare-android-jni`: `101`
  - `audioshare-cli`: `36`
  - `audioshare-sim-tests`: `133` default + `2` `#[ignore]` stress sims (`135`, including `21` integration suites, `23` release-blocking CI quality gates, property-based engine invariants, real-world Wi-Fi/BT trace replay, `session4_sf2_clump_regression`, and the `sim_probe` 29-scenario CSV regression harness).
- **Formal Verification (`86` `#[cfg(kani)]` Harnesses Across 4 Crates):**
  - `crates/protocol` (`41` proofs): `wire.rs` (replay, jump bitmap, watermark, DTX partition, `WireHeader` roundtrip, panic-free `ParsedPacket::parse`), `bundle.rs` (subframe bundle framing & loss-gate bounds), `lpc_lossless.rs` (ADPCM/VBR/ZigZag bit-exactness), `crypto.rs` (cipher & AEAD invariants), `sequencer.rs`, and `dsp.rs`.
  - `crates/host-engine` (`20` proofs): bundle loss-gate hysteresis, `LossGovernor` / `SmartAutoProbeGate`, Dual-Tier & virtual-mic / control-plane safety invariants.
  - `crates/client-engine` (`23` proofs): `clock_sync.rs` PLL freeze/bounds, live-edge PLC anchor bounds, Gaming Lock cushion clamp, USB floor recovery, rebind exponential backoff, and `ZeroJitterSequencer` / RX invariants.
  - `crates/android-jni` (`2` proofs): collision-free `next_unique_stream_epoch` bijection and sidetone/mic TX bounds.
- See [`crates/sim-tests/README.md`](../crates/sim-tests/README.md) for the full simulation suite inventory.
