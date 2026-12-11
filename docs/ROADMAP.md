# AudioShare Ultra Roadmap (`v1.0.0` → `v2.0`)

Consolidated engineering roadmap for **AudioShare Ultra** (`esconer/audioshare-ultra`), tracking shipped baselines, completed `v1.1-dev` milestones, planned `v1.2` and `v2.0` releases, and explicitly rejected designs.

---

## Shipped Baseline (`v1.0.0` → `v1.0.1`)

- **`v1.0.0` (`5529d04`):** Pure Rust 7-crate real-time audio engine (`48 kHz`, `65530`/`65531`/`65532`, Wi-Fi + USB ADB, `wire v2` `0xA4`), 3-band parametric EQ + Preamp, Night Mode DRC, 3D Crossfeed, Gaming Lock, Multi-Phone Speaker Roles, Phone Mic, Party Mode, `sim_probe` & 3-leg CI.
- **`v1.0.1` (`2d9db85`, `origin/main`):** Android 17 (`targetSdk=37`, AGP `9.5.1`, `ACCESS_LOCAL_NETWORK`, edge-to-edge `WindowInsets`), Per-App Audio Capture (`AppAudioSourcePicker.kt`), desktop GUI OS-call offload off UI thread, updated `docs/`.

---

## `v1.1` — `wire v3` Core, Resilient Transport & Flagship Studio UI (**Done on `v1.1-dev`**)

**Branch:** `v1.1-dev` (audited `v1.1` series from `2d9db85`; `543/543` workspace release tests, `18/18` CI quality gates, `0` clippy warnings; Android Gradle APK build pending CI).

### Wave 0 — Hot-Path DSP, Studio Primitives & `wire v3` Protocol Freeze (`ff237e6`, `8fb93fd`, `7435c9c`, `ed32a01`, `0ad084b`)
- **[Done] 18 B `WireHeader v3` (`0xA5`):** `u16` RED lengths (up to `660 B` inside `1,380 B` MTU) + native `2.5` / `5.0` / `10.0 ms` Opus CELT (`RestrictedLowDelay`).
- **[Done] Lossless Wi-Fi Resilience:** Adaptive 0/1/2-order LPC (`TAG_LPC_ADAPTIVE` at `344.6 ns/sf`, 100% bit-exact) + **Stateless Hybrid Exact-LPC / 9-bit LPC-RED** side-FEC + raised-cosine boundary blending (`+3.1` to `+5.0 dB` under 15–25% bursty loss).
- **[Done] 48 B `ASULCTR3` Feedback (`b"ASULCTR3-MAC"` HMAC-SHA256):** Splits `true_loss_permille` vs. `late_drop_permille`, adds `jitter_p95_us`, `owd_gradient_ms_x10`, `echo_tx_timestamp_us`, plus `0xA4` / `ASULCTR2` version-mismatch detection.
- **[Done — New] WSOLA PLC Pitch-Search Optimization:** Caching + coarse-to-fine refinement cutting hot-path CPU by **`-55.8%`** (`4,596.2 → 2,030.9 ns/sf`).
- **[Done — Pulled Forward from `v1.2`] Studio DSP Primitives:** Stereo L/R VU peak (`59.0 ns/sf`), lock-free **30s PCM16 WAV `AudioSnapshotRing`** (`233.2 ns/sf`), and **1 kHz `PingChimeGenerator`** (`357.8 ns/sf`).

### Wave 1A — Engine Wiring, Stability & Deep Telemetry Sims (`3c373a5`, `ebb95c4`, `ff2fbac`, `50e7c0c`, `d564a42`, `1ce7696`)
- **[Done] Host & Client Engine Stability:** Delayed uplink feedback queue in `engine_sim.rs`, warm Opus skip recovery (zero-alloc empty-gap guard), 2-window `HighLossWindowGate`, `190 ms` non-BT `ScanShield` cap, wrap-safe `OwdTracker` across `u32::MAX` rollover, widened 10 ms RED stride `(1,2) → (1,3)`, and `virtual_mic.rs` `sf=2/4` continuation-slot fix (with `i32` span overflow guard).
- **[Done — New] Edge-Case Sims & Deep Audio Stream Telemetry (`W1A-EDGE-SIMS`):** Added 9 `SimReport` diagnostic metrics (`lat_p95/p99/max`, `red_healed`, `late_drop`, `late_arrival_max_ms`, `cushion_headroom_min_ms`, `worst_click_dbfs`, `stereo_imbalance_db`, `bottleneck_summary()`) + 6 real-world edge-case sims (2.4 GHz BT coex torture, Mesh AP roam blackout, asymmetric uplink congestion, `±150 ppm` drift + `u32::MAX` wrap, rapid percussive mode switching, 15–25% Gilbert-Elliott bursty loss) alongside 7 `v1_1_wire_v3_sims`.

### Wave 1B & 1C — Modular Android Compose UI, JNI Bridge & Desktop GUI (`cb593a5`, `6d339f9`, `432ba5f`)
- **[Done] Modular Compose UI (9 Files):** Refactored monolithic `MainScreen.kt` into 9 modular screens/sheets matching the flagship prototype with **Studio Obsidian** default + **Material You Dynamic Color** toggle, Tablet/Foldable 2-pane adaptive layout (`>= 600.dp`), **Listen + Broadcast** live spaces (Camera slot cleanly omitted until `v2.0`), **2D Spatial Room** (`Stereo`, `Left`, `Right`, `Center Vocal`, `Rear Surround` + **1 kHz Ping Speaker**), Direct-Drag EQ, Telemetry Sheet, Pro Settings Sheet, Manual PIN Sheet, and zero unbacked `v1.2` controls.
- **[Done — Pulled Forward from `v1.2`] Wake-on-LAN:** Kotlin UDP magic-packet sender + MAC store (`WakeOnLanHelper.kt`).
- **[Done] Android JNI & Desktop GUI:** Appended JNI telemetry slots `25–27` (`vu_l`, `vu_r`, `protocol_mismatch`), exported `nativeTriggerPingChime` + `nativeExportSnapshotWav` into `AudioEngineService.kt`, and added Desktop dismissible `v2`/`v3` protocol mismatch banner + `ASULCTR3` rich telemetry.

### Wave 2 — Targeted Mesh Roam Fast-Relock + BT 2.4 GHz Coex (`b6c6625`, *New*)
- **[Done — New] Mesh AP Roam Fast-Relock:** Click-free medium-blackout (`>= 200 ms`) live-edge relock (`clear_skipped_playhead_slots` + `arm_declick` + `reset_clock_window`), slashing roam `tail_p50` from **`292.6 ms → 31.8 ms`** (`p99 32.5 ms`, `0/0/0` clicks).
- **[Done — New] BT 2.4 GHz Coex Guardrails:** BT-only cushion floor lift (`12.0 sf` / `30 ms`), auto 10 ms framing at `>= 2%` loss, and `(N-1, N-3)` burst-spread RED—improving BT torture SNR **`8.74 → 11.02 dB`** (`seg_min -4.53 → -3.01 dB`, `0/0/0` clicks) and `wifi_bt_a2dp_44k1_coex` (`rms_flickers 13 → 9`, `flux_spikes 1 → 0`) while keeping non-BT low-latency paths untouched.

### Remaining to Cut `v1.1.0` Release
- Run Android Gradle CI build & APK verification on `v1.1-dev`, hardware smoke-test (Android + Windows/Linux), and merge `v1.1-dev → main`.

---

## `v1.2` — Studio Ecosystem, Pro Audio & Party 2.0

- **PC ↔ Phone Synergy:**
  - **SMTC / MPRIS2 Now-Playing Aura + Bidirectional Bridge:** Track/album-art ambient aura in the Listen Halo, lock-screen `MediaStyle` + Android 16/17 Promoted Live Update latency pill, and bidirectional volume/transport sync (`wire.rs` `10/11/12`).
  - **USB-C Instant-Attach Hot-Handoff:** Auto-run `adb reverse` on plug-in and promote Wi-Fi → USB (`2.5 ms`) without tearing down `AAudio`.
  - **Desktop Companion Ergonomics (`desktop-gui`):** `tray-icon` mini-mixer popover, 1-click Windows Defender Firewall port check (`65530/65531/65532`), Wi-Fi SSID auto-reconnect + automatic Wake-on-LAN MAC capture on first pairing *(WoL sender already shipped in `v1.1`)*, Multi-PC Quick Switcher, and `1×1` / `4×1` Glance Home Widgets.
- **Pro Audio & Calibration:**
  - **Multi-Phone Room Auto-Calibrate:** Wire `GroupSyncEstimator` + `LatencySonar` chirp to auto-align 2–5 surround phones + spoken Channel Check (`Left... Center... Rear`; *1 kHz `Ping Speaker` chime already shipped in `v1.1`*).
  - **RNNoise PC Mic + Sidetone + PTT:** Pure-Rust `nnnoiseless` (48 kHz / 10 ms) in `PhoneMicReceiver` (`65532`) + `<10 ms` phone-side AAudio sidetone + hardware Push-to-Talk.
  - **Per-App PC Routing & 30s Replay UI Polish:** Expose `WindowsProcessLoopbackStream` / PipeWire per-app picker in `desktop-gui` and add save/share UX polish around the `v1.1` 30s `AudioSnapshotRing` WAV exporter.
  - **Android UI Parity Follow-Ups:** Per-route auto-profiles (Wired DAC / BT / Speaker), Disconnect Guard / Exclusive Audio Focus safeguards, Quick Settings Tile live latency sub-label, and optional `Mono` 6th spatial role if needed.
- **Party Mode 2.0:**
  - Hold-to-talk **DJ Ducking** (`-12 dB`), per-peer gain & `±50 ms` delay trim (`PartyPeerState`), and **QR-to-Browser** zero-install WebAudio listener fallback.

---

## `v2.0` — Virtual Camera (`ASULVID1`) + Audio-Video Fusion

- **Isolated `crates/video-engine` + Camera Live Space:** Native Android `CameraX` + `MediaCodec` H.264 Baseline over `UDP 65531` / ADB `tcp:65531` with a strict **`500 ms` audio-health circuit breaker** (audio always wins), unlocking the 3rd Live Space (**Camera**) in the Android UI:
  - **M1:** USB ADB + desktop preview.
  - **M2:** Linux PipeWire `NV12` virtual webcam.
  - **M3:** Windows preview / OBS bridge + optional signed `MFCreateVirtualCamera` COM DLL.
  - **M4:** Wi-Fi video + **ON AIR / PREVIEW** tally light (when OBS/Zoom opens the node), **Ghost Teleprompter** overlay, **Dual-Cam PiP**, and **Clapless Shared-Clock Lip-Sync** (stamping `ASULVID1` to `ASULCTR3` + `PhoneMic`).

---

## Explicitly Rejected / Dropped (Do Not Revisit)

- `libpulse-simple` replacing `parec`
- Wi-Fi Selective NACK & block Reed-Solomon (`>2–4` packets)
- Stateful Opus/CELT side-FEC for Lossless (`oldBandE` gap blowups) & Opus Hybrid/Audio in-band FEC (`+4 ms` lookahead)
- `1.5 ms` aggressive / unpaced bursting PLC pacer & aggressive mid-ramp `delay_pressure` (confirmed regression in `sim_probe` during `v1.1` `EXP-OPT-02` verification)
- `scrcpy` as core camera transport & UDP payloads `> 1,380 B` MTU
