# AudioShare Ultra Roadmap (`v1.0.0` → `v2.0`)

Consolidated engineering roadmap for **AudioShare Ultra** (`esconer/audioshare-ultra`), tracking shipped baselines (`v1.0.0` → `v1.2.0`), **stable `v1.3.0` (Android `versionCode 34` — released on `main`, incorporating `exp/audio-peak`, `v1.3.0-beta.1`/`beta.2`, Session 5, Cinema Mode RTT/2 + VLC HTTP bridge, wake-rebind gating, OnePlus AAudio/BT hardening, and `0` actionable CVEs)**, planned future backlog items, `v2.0`, and explicitly rejected designs.

---

## Shipped Baseline (`v1.0.0` → `v1.0.1`)

- **`v1.0.0` (`5529d04`):** Pure Rust 7-crate real-time audio engine (`48 kHz`, `65530`/`65531`/`65532`, Wi-Fi + USB ADB, `wire v2` `0xA4`), 3-band parametric EQ + Preamp, Night Mode DRC, 3D Crossfeed, Gaming Lock, Multi-Phone Speaker Roles, Phone Mic, Party Mode, `sim_probe` & 3-leg CI.
- **`v1.0.1` (`2d9db85`, `origin/main`):** Android 17 (`targetSdk=37`, AGP `9.5.1`, `ACCESS_LOCAL_NETWORK`, edge-to-edge `WindowInsets`), Per-App Audio Capture (`AppAudioSourcePicker.kt`), desktop GUI OS-call offload off UI thread, updated `docs/`.

---

## `v1.1` — `wire v3` Core, Resilient Transport & Flagship Studio UI (**Shipped on `main`**)

**Branch:** `main` (`v1.1.0` → `v1.1.1` `9569d9b`, merged from `v1.1-dev` through `93cce9a`: **815 workspace tests** — **795** default + **20** `#[ignore]` — including **23/23** release `ci_quality_gate`, **95/95** release `audioshare-sim-tests` across 12 integration suites + 12 lib tests, **281** default `audioshare-protocol` (+18 benches), **170** `audioshare-host-engine`, **121** `audioshare-client-engine`, **64** `audioshare-desktop-gui`, **45** `audioshare-android-jni`, **21** `audioshare-cli`, and **0** clippy warnings under `-D warnings`; real-world Linux → Android 17 hardware smoke-tested).

### Wave 0 — Hot-Path DSP, Studio Primitives & `wire v3` Protocol Freeze (`ff237e6`, `8fb93fd`, `7435c9c`, `ed32a01`, `0ad084b`)
- **[Done] 18 B `WireHeader v3` (`0xA5`):** `u16` RED lengths (up to `660 B` inside `1,380 B` MTU) + native `2.5` / `5.0` / `10.0 ms` Opus CELT (`RestrictedLowDelay`).
- **[Done] Lossless Wi-Fi Resilience:** Adaptive 0/1/2-order LPC (`TAG_LPC_ADAPTIVE` at `344.6 ns/sf`, 100% bit-exact) + **Stateless Hybrid Exact-LPC / 9-bit LPC-RED** (`TAG_LPC_RED = 0xF2`, `MAX_LPC_RED_BYTES = 483`) side-FEC + raised-cosine boundary blending (`+3.1` to `+5.0 dB` under 15–25% bursty loss).
- **[Done] 48 B `ASULCTR3` Feedback (`b"ASULCTR3-MAC"` HMAC-SHA256):** Splits `true_loss_permille` vs. `late_drop_permille`, adds `jitter_p95_us`, `owd_gradient_ms_x10`, `echo_tx_timestamp_us`, plus `0xA4` / `ASULCTR2` version-mismatch detection.
- **[Done — New] WSOLA PLC Pitch-Search Optimization:** Caching + coarse-to-fine refinement cutting hot-path CPU by **`-55.8%`** (`4,596.2 → 2,030.9 ns/sf`).
- **[Done — Pulled Forward from `v1.2`] Studio DSP Primitives:** Stereo L/R VU peak, lock-free **30s PCM16 WAV `AudioSnapshotRing`**, and **1 kHz `PingChimeGenerator`**.

### Wave 1A — Engine Wiring, Stability & Deep Telemetry Sims (`3c373a5`, `ebb95c4`, `ff2fbac`, `50e7c0c`, `d564a42`, `1ce7696`)
- **[Done] Host & Client Engine Stability:** Delayed uplink feedback queue in `engine_sim.rs`, warm Opus skip recovery (zero-alloc empty-gap guard), 2-window `HighLossWindowGate`, `190 ms` non-BT `ScanShield` cap, wrap-safe `OwdTracker` across `u32::MAX` rollover, widened 10 ms RED stride `(1,2) → (1,3)`, and `virtual_mic.rs` `sf=2/4` continuation-slot fix (with `i32` span overflow guard).
- **[Done — New] Edge-Case Sims & Deep Audio Stream Telemetry (`W1A-EDGE-SIMS`):** Added 9 `SimReport` diagnostic metrics (`lat_p95/p99/max`, `red_healed`, `late_drop`, `late_arrival_max_ms`, `cushion_headroom_min_ms`, `worst_click_dbfs`, `stereo_imbalance_db`, `bottleneck_summary()`) + 6 real-world edge-case sims (2.4 GHz BT coex torture, Mesh AP roam blackout, asymmetric uplink congestion, `±150 ppm` drift + `u32::MAX` wrap, rapid percussive mode switching, 15–25% Gilbert-Elliott bursty loss) alongside 7 `v1_1_wire_v3_sims`.

### Wave 1B & 1C — Modular Android Compose UI, JNI Bridge & Desktop GUI (`cb593a5`, `6d339f9`, `432ba5f`)
- **[Done] Modular Compose UI (9 Files):** Refactored monolithic `MainScreen.kt` into 9 modular screens/sheets matching the flagship prototype with **Studio Obsidian** default + **Material You Dynamic Color** toggle, Tablet/Foldable 2-pane adaptive layout (`>= 600.dp`), **Listen + Broadcast** live spaces (Camera slot cleanly omitted until `v2.0`), **2D Spatial Room** (`Stereo`, `Left`, `Right`, `Center Vocal`, `Rear Surround` + **1 kHz Ping Speaker**), Direct-Drag EQ, Telemetry Sheet, Pro Settings Sheet, Manual PIN Sheet, and zero unbacked `v1.2` controls.
- **[Done — Pulled Forward from `v1.2`] Wake-on-LAN:** Kotlin UDP magic-packet sender + MAC store (`WakeOnLanHelper.kt`).
- **[Done] Android JNI & Desktop GUI:** Appended JNI telemetry slots `25–27` (`vu_l`, `vu_r`, `protocol_mismatch`), exported `nativeTriggerPingChime` + `nativeExportSnapshotWav` into `AudioEngineService.kt`, and added Desktop dismissible `v2`/`v3` protocol mismatch banner + `ASULCTR3` rich telemetry.

### Wave 2 — Targeted Mesh Roam Fast-Relock + BT 2.4 GHz Coex (`b6c6625`)
- **[Done] Mesh AP Roam Fast-Relock:** Click-free medium-blackout (`>= 200 ms`) live-edge relock (`clear_skipped_playhead_slots` + `arm_declick` + `reset_clock_window`), slashing roam `tail_p50` from **`292.6 ms → 31.8 ms`** (`p99 32.5 ms`, `0/0/0` clicks).
- **[Done] BT 2.4 GHz Coex Guardrails:** BT-only cushion floor lift (`12.0 sf` / `30 ms`), auto 10 ms framing at `>= 2%` loss, and `(N-1, N-3)` burst-spread RED—improving BT torture SNR **`8.74 → 11.02 dB`** (`seg_min -4.53 → -3.01 dB`, `0/0/0` clicks) and `wifi_bt_a2dp_44k1_coex` (`rms_flickers 13 → 9`, `flux_spikes 1 → 0`) while keeping non-BT low-latency paths untouched.

### Waves 3–5 — Engine Hardening, Flagship UI Polish & Smooth Latency (`f514f40` → `85c8ba9`)
- **[Done] Engine Hardening (`W3`–`W5`):** Opus CELT PLC + blackout relock gating (`W4-EXTREME28`), BT 10 ms hysteresis gate + glitch-free `ScanShield` decay (`W5-SMOOTH-LATENCY`), and `400 ms` medium-blackout RX silence threshold (`W5-SCAN250`) eliminating hard skips during `250 ms` OS Wi-Fi scans (`jumps 3 → 0`).
- **[Done] Android Polish (`W4`):** MediaStore 30s WAV replay export, flagship prototype visual alignment across `MainScreen`, `LiveStageScreen`, and `ConnectStageScreen`, and network/UI stability polish.

### Wave 6 & Experimental Wave — Crash Hardening, Late-Drop Cushion & Proven DSP Wins
- **[Done — `W6-ANDROID`]:** Fixed 5 real bugs + 1-Tap Stream connect crash:
  - Restores live gain and exclusive MMAP when Exclusive Audio Focus is toggled OFF mid-call/duck (`AudioEngineService.kt`).
  - Hold PTT preserves an already-live mic on release (`LiveStageScreen.kt`).
  - Hold DJ Announce applies a true relative `-12 dB` duck (down to `-96 dB` floor) and disables when Phone Mic sharing is OFF (`MainScreen.kt`, `LiveStageScreen.kt`).
  - Aligned `Room 2D` dock label with `2D Spatial Room Stage`, wired JNI slot `27` into a dismissible legacy `v2` mismatch banner (`AudioShareViewModel.kt`, `LiveStageScreen.kt`), and hardened 1-Tap Stream connect against zero-radius `RadialGradient`/`Canvas` crashes, spring alpha overshoot, NaN preamp values, and uncaught FGS/`MediaSession`/BT-route exceptions.
- **[Done — `W6-DESKTOP`]:** Exposed **1 kHz Speaker Ping** and non-blocking **30s WAV Snapshot Replay** in Desktop Client mode (`crates/desktop-gui/src/main.rs`) with 3 unit tests.
- **[Done — `W6-ENGINE`]:** Added zero-allocation `LateDropCushionTracker` (32-slot missed-seq ring with overflow-safe `delta.unsigned_abs()` wraparound + bounded `[0.5, 1.0]` sf lift) and OWD-gradient-guarded Opus RED primary hold, plus `bt_10ms_gate` (`host-engine`) and `scan_shield_active`/`scan_shield_ms` (`client-engine`) diagnostic summary fields:
  - `drift_plus200_44k1_96k`: `late 280 → 28` (**-90%**), `fec 290 → 40`, `plc 8 → 0`, `clicks(maj/mic) 33/628 → 7/60`, `TrackedSNR 20.12 → 25.16 dB` (**+5.04 dB**).
  - `edge_asymmetric_uplink_congestion` (Moderate DL): `late_drop 601 → 224` (**-63%**), `plc 18 → 0`, `p50 42.2 → 34.5 ms`, `TrackedSNR 14.74 → 21.01 dB` (**+6.27 dB**).
  - `edge_bt_a2dp_2g4_coex_torture` / `wifi_bt_a2dp_44k1_coex`: `late_drop` cut **`-68%` / `-69%`** (`568 → 181`, `532 → 167`) with `wifi_clean_*` locked at `20.02 ms` (`0/0` clicks).
- **[Done — `W-EXP` Proven Winners]:**
  - **Consecutive Partial-Underrun Fade-In (`dsp.rs`):** 16-frame raised-cosine fade-in eliminates **100% of major clicks and `d1_spikes`** in `wifi_live_edge_60` (`clicks 3/6 → 0/4`, `OOB -80.3 → -108.9 dBFS`, `LSD 6.09 → 5.15 dB`) and `wifi_ap_clump_184` (`clicks 1/1 → 0/0`, `d1_spikes 1 → 0`) at `0.00 ms` latency cost.
  - **Studio DSP Vectorization (`dsp.rs`, `sync_and_eq.rs`):** `AudioSnapshotRing::push_subframe` **`500.4 → 70.5 ns/sf`** (**-85.9%**, well inside the `400 ns/sf` hot-path budget) and `PingChimeGenerator::mix_into_subframe` **`1,347.5 → 592.1 ns/sf`** (**-56.1%**).

### Post-`W-EXP` — Studio Console v4, `W3-BH-*` Hardening, Full-Stack `StreamPreset` & SmartAuto Damping (`ebbcc99` → `f74f476`)
- **[Done] Studio Console v4 & Cross-Platform UI Craft (`ebbcc99`, `ebd6d30`, `98ea899`, `a3f7de4`, `e1b7af1`, `f81806a`, `0376554`, `48e9cb2`, `f74f476`):**
  - Shipped **Studio Console v4** in `desktop-gui` with **Carbon-Obsidian Dark** and **Braun Warm Aluminum Light** themes, live PPM meters, machined fader **double-click reset**, and a separated Desktop rail **Quit** power button.
  - Completed Android UI overhaul, stable parity fixes, red-team FGS/state/firewall hardening, boosted **Android aura glow**, and **double-tap slider reset**.
- **[Done] Zero-Regression Optimization & `W3-BH-*` Bug-Hunting Wave (`0e48761`, `2f01f51`, `6b51a22`, `ba6fdc5`, `bb539b1`, `82e1086`, `74a56df`):**
  - Landed CPU/latency optimizations across Android/JNI, OS/desktop, and engine paths.
  - Resolved 14+ confirmed defects across `W3-BH-ANDROID` (FGS mic/listen checks, API 37 local-net, IPv6 & idle guards), `W3-BH-ROUTING-CLI-BT` (6 routing, lip-sync & CLI bugs), and `W3-BH-PROTOCOL` (8 sequencer, wire, DSP & channel-role bugs).
- **[Done] Full-Stack `StreamPreset`, `benchmark --opus` & Manual Lip-Sync Trim (`4f8cc49`, `bbbf2ac`, `ecb86b3`, `7ebc6d0`, `8cf6644`, `0497993`, `f5d3409`):**
  - Froze `StreamPreset` (`Balanced` = `42`, `Gaming` = `43`, `Audiophile` = `44`) in `crates/protocol` (plus smooth FEC boundary splice) and wired it end-to-end across `host-engine` (with lower WASAPI buffer & instant BYE), `client-engine`/`sim-tests` (recovery deadlock & AAudio downgrade fixes, expanding `ci_quality_gate` to **22 gates** and **649 tests**), `android`/`jni` (RT-thread leak & ADPF fixes, roam rebind, codec-aware BT), `desktop-gui`, and `cli`.
  - Added `as-ultra benchmark --opus`, manual video lip-sync trim, USB/AP hints, deferred null-sink cleanup on quit, and live override preservation across 2s refresh & socket rebinds.
- **[Done] SmartAuto Wi-Fi Scan Ping-Pong Damping (`221c746`, `0048e05`):**
  - Tuned `SMART_AUTO_SEVERE_ESCALATION_PERMILLE = 450` and `SMART_AUTO_RELEASE_REARM_WINDOW = 75 s` to eliminate SmartAuto oscillation under periodic OS Wi-Fi scans, fixed duplicate stop logs, and isolated CAS PID tests.

### Pre-Release Bug-Fix Swarm & `v1.1.1` Quick-Win Hardening (`f9ccbb7` → `612f819` + `v1.1.1`)
- **[Done] Pre-Release Full-Codebase Bug-Fix Swarm (`f9ccbb7`..`612f819`):** Fixed **35+ verified bugs & provable hypotheses** across Protocol, Host, Client/Sim, Desktop/CLI, Android JNI/Services, and Android Compose UI with zero regressions and **23/23** release CI quality gates passing.
- **[Done] `v1.1.1` Quick-Win Hardening Bundle:**
  - Pre-keyed non-`Copy` `SessionKey` for zero-clone hot-path packet auth and key-material hygiene.
  - Zero-allocation Android RT `OpusStreamEncoder::reset_state` to avoid heap churn on real-time capture/broadcast threads.
  - Real native p95 ADPF work-duration reporting (`nativeGetWorkDurationUs()`) in `AudioEngineService.kt` with PLC-delta heuristic fallback.
  - Mesh/BSSID Wi-Fi roam detection via `ConnectivityManager.NetworkCallback.onLinkPropertiesChanged` tracking non-loopback `LinkAddress` changes for `<50 ms` socket rebind.
  - Scoped 16 Hz Compose telemetry collection to tiny leaf composables in `WirelessMicCard` and `PartyBroadcastCard` (`LiveStageScreen.kt`), keeping card chrome, buttons, and toggles outside the 16 Hz recomposition scope.

### `v1.1-exp` Optimization & Verification Wave — Merged into `v1.1-dev` (Cycles 1–12, `9d9bf48` → `baba2fa`)
- **[Done — Pulled Forward from `v1.2`] `x86_64` AVX-512 / AVX2+FMA/BMI2 & Portable ARM64 DSP Acceleration:** Strict 1-to-1 feature-gated SIMD kernels plus zero-`unsafe` portable scalar fast paths across `ClockDriftResampler` (`2.00×` portable sinc, `2.16×` AVX2 drift, `4.77×` unity), WSOLA PLC (`19.57×` AVX-512, `4.86×–7.14×` AVX2, `1.82×` portable scalar), VBR/Lossless/FEC (`1.69×–6.64×` x86_64, `1.27×–3.96×` ARM64 GPR), `soft_limit_post_resample` (`12.8×` quiet / `3.8×` hot), `vu_peak_lr_packed`, `downmix_to_stereo` 5.1/7.1, `TruePeakLimiter`, `AudioSnapshotRing`, `PingChimeGenerator`, `crc16`, and scalar EQ/limiter/NSQ ILP.
- **[Done] Zero-Click PLC/FEC Splices & Extreme-Loss Burst-Adaptive Opus RED:** Armed boundary ramps on PLC paths, C1 cubic-Hermite smoothing on short CELT PLC and ADPCM FEC splices, raised-cosine CELT PLC fade-out, permanent 30% Wi-Fi bursty-loss resilience guard (`extreme_loss_tests`), and wire-compatible 6-slot `(2, 6)` Opus RED strides above 25% loss (`wifi_loss_30pct` `TrackedSNR 9.05 → 9.75 dB`, `gap_plc −24.4%`, `dropouts −30.1%`, `silence_gaps −32%`, `0/0` clicks).
- **[Done] Post-Storm Latency Recovery & Engine/JNI Polish:** Non-BT `scan_shield` decoupling + 6-window clean disarm, 12-window `sf=4 → sf=2` release, Gaming USB `10.0 ms` floor (`4.0 sf`), 32× batched `PacketTraceBatch` (`400 Hz → 12.5 Hz` mutex RMWs), zero-copy `android-jni` FEC history, AAudio I16 hoisted converters, and full `engine_sim.rs` parity + property-based invariant test suites. Full audit trail in [v1.1-exp Experiments Log](v1.1-exp-experiments.md).

### Pre-Merge Stabilization, `ASULHST3` Sync & Optimization Wave (`c737bd5` → `93cce9a`)
- **[Done] `ASULHST3` Host-to-Client Stream Feel Sync & Group Sync Defaults (`c737bd5`, `5db2df1`, `ff8425a`):** Added host-authoritative `ASULHST3` Stream Feel sync (stopping 2 s periodic `40`/`41` heartbeat overwrites), defaulted Group Sync off until 2+ receivers connect (with enable banner), and unified Studio Bridge branding.
- **[Done] Clumpy-AP Clock & Stability Hardening (`4b4f4f9`):** Fixed clumpy-AP `ClockSetpointAnchor` dead-zone windup, `wifi_jitter_p95_floor` snap-down, stale `scan_shield` sync, and `low_jitter_fast_acq` p95 gating.
- **[Done] Rounds 1–3 Bug-Hunt & Zero-Regression Perf Pass (`325b454` → `93cce9a`):** Resolved 22 confirmed bugs across all 7 crates and Android (including multi-subframe Opus late-drop accounting, RT startup version/generation counter ordering, AVX-512 NaN VU lane safety, Listen pill sync, and zero-lost-wakeup `CaptureWakeup`) alongside SIMD `NightModeCompressor`/`NoiseShapedQuantizer`, below-knee `TruePeakLimiter`, lazy WSOLA history, zero-alloc JNI telemetry, Compose state slicing, zero-copy USB bridge fast path, and desktop idle repaint.

### Release Cut (`v1.1.0` → `v1.1.1`)
- **[Done — `v1.1.0`]** Ran Android Gradle release build & full Rust workspace verification, hardware smoke-tested (Android + Linux), and merged `v1.1-dev → main` for `v1.1.0`.
- **[Done — `v1.1.1`]** Added minimalist Android PC companion card (`Get PC App` / `USB Setup` modal sheet), standardized `USB ADB` naming across Android & Desktop UI, updated CLI `--help` flags (`--usb`, `--opus`, `--debug`, `--seconds`, `--drift-ppm`, `--loss-pct`), and clarified USB Tethering vs USB ADB docs.

---

## `v1.2` — Studio Ecosystem, Pro Audio & Party 2.0 (**Released on `main` as `v1.2.0`**)

**Branch:** `main` (`v1.2.0`, `versionCode 31`, merge `87aa453`; originally built on `v1.2-dev` through `0c17fa6` and hardened through a 10-pass bug-hunt, optimization, and verification campaign `d13b413` → `0c17fa6`).

- **PC ↔ Phone Synergy:**
  - **[Done — Text Metadata + Lock-Screen Controls]** **SMTC / MPRIS2 Metadata Beacons & Android `MediaStyle` (`00c1ae8`, `22aee6f`, `26581e6`):** Host SMTC/MPRIS2 text metadata beacons (capped `<= 255 B` for `v1.1.1` compatibility) and Android `MediaStyle` lock-screen transport controls. *Scope note: album-art ambient aura in the Listen Halo and Android 16/17 Promoted Live Update pill remain planned for `v1.3`.*
  - **[Done]** **USB-C Instant-Attach Fast-Rebind Handoff (`26c23b4`, `9954cbb`, `c48f99a`, `160ce8e`, `c0bb351`):** Android USB-C handoff monitor, probe gate, ProSettings Auto USB-C toggle, and client endpoint planner to promote Wi-Fi → USB (`2.5 ms`) without tearing down `AAudio`.
  - **[Done — Partial]** **Desktop Companion Ergonomics (`e618ce6`, `fc5d292`, `26581e6`, `99b48b4`):** System tray controller (Windows/macOS-safe), Windows VB-Cable onboarding helper with Phone→PC status detection, automatic Wake-on-LAN MAC advertisement, opt-in Windows volume mirror, and initial `desktop-gui` submodule split (`os_worker`, `settings`, `state`, `tray`, `ui_widgets`, `vbcable`). *Scope note: native Linux tray, 1-click Defender Firewall check, Wi-Fi SSID auto-reconnect, Multi-PC Quick Switcher, and Glance Home Widgets remain planned for `v1.3`.*
- **Pro Audio & Calibration:**
  - **[Done — Channel Check]** **Zero-Alloc `ChannelCheckGenerator` (`ae29366`):** Per-role channel-check generator for multi-phone room verification *(1 kHz `Ping Speaker` chime shipped in `v1.1`; automated `LatencySonar` chirp alignment remains planned for `v1.3`)*.
  - **[Done — RNNoise + PTT]** **RNNoise PC Mic & Click-Free PTT (`abc1434`, `26581e6`):** Pure-Rust `nnnoiseless` (48 kHz / 10 ms) denoiser + click-free Push-to-Talk gate in `PhoneMicReceiver` (`65532/UDP`). *Scope note: `<10 ms` phone-side AAudio sidetone remains planned for `v1.3`.*
  - **[Done]** **Android UX Parity Follow-Ups (`160ce8e`):** Quick Settings Tile live latency subtitle and per-route audio profile memory (Wired DAC / BT / Speaker).
- **Party Mode 2.0:**
  - **[Done — Per-Peer Gain & Trim]** **Per-Peer Gain & `±50 ms` Delay Trim (`e35652a`, `3950013`, `c48f99a`, `c0bb351`):** Wired per-peer `gain_db` (with unique ChaCha20-Poly1305 nonces) and `±50 ms` delay trim in `PartyPeerState` and Android Party UI *(Hold-to-talk DJ Ducking `-12 dB` shipped in `v1.1`; QR-to-Browser WebAudio listener remains planned for `v1.3`)*.
- **Core Engine, Protocol & Platform Hardening:**
  - **[Done]** **Dual-Tier Per-Transport TX Fanout (`8c20448`, `1e8a56e`):** Separate Clean/USB Lossless and Adaptive Wi-Fi/BT Opus TX tiers with zero-copy paths and unique per-tier nonces so slow wireless peers never downgrade wired or 5 GHz peers.
  - **[Done]** **Protocol Security & MTU-Aware FEC (`a372e6c`, `763b72e`, `9954cbb`, `0c17fa6`):** `WIRE_FLAG_CAPABILITY_EXT` (`WireHeader.flags` bit 7 / `0x80`), MTU-aware `OpusRedHistory::fec_slices_for_mtu`, per-session handshake salt + zero-salt MAC rejection, and authenticated `BYE` under PIN encryption.
  - **[Done]** **Multi-Client Group Sync Sim & Trace Corpus (`93d58ba`, `34e88f0`):** Added Multi-Client Group Sync simulator, `PacketTraceRing` CSV regression corpus, and Audiophile/preset-switch + dynamic BT Group Sync join/leave sims.
  - **[Done]** **Android API 35/37 Service, Security & Accessibility Hardening (`d13b413`, `c48f99a`, `c0bb351`):** Consolidated `ServiceSessionState` `StateFlow`, Android 15 (API 35) `Service.onTimeout()`, Keystore-backed `HostPinStore` with key recovery, TalkBack accessibility semantics, and Android 17 USB handoff permission hardening.
  - **[Done]** **PR Rust + Android Kotlin CI Gate (`.github/workflows/ci.yml`):** Automated `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --exclude audioshare-sim-tests`, and `gradle :app:compileDebugKotlin` on PRs and `v1.2-dev`.
  - **[Done]** **10-Pass Bug-Hunt & Hot-Path Optimization (`f2b3ae2` → `0c17fa6`):** Wired AVX2 `i16_subframe_to_f32` into lossless RX decode, cached SIMD flags, lazily invalidated WSOLA `coarse_cache`, eliminated RT/JNI/UI/sim scratch allocations, and resolved 40+ defects across all 7 crates and Android.

---

## `v1.3` — Architectural Prep, Hardening & Deferred `v1.2` Polish *(Released on `main` in `v1.2.0`, `87aa453`, Android `versionCode 31`)*

Everything in this section (including the completed `v1.4` NEON SIMD & opt-in updater milestones, formal verification harnesses, ephemeral QR token guard, and closeable Windows UI cards) shipped together in stable **`v1.2.0`** on `main` (`87aa453`):

- [x] **Monolith Decomposition (`cff54b6`):** Split all 6 monoliths (4 Rust crates: `client-engine`, `host-engine`, `desktop-gui`, `android-jni` + 2 Android Kotlin files: `AudioEngineService.kt`, `LiveStageScreen.kt`) into cohesive feature modules, extracted inline Rust tests to `tests.rs`, and hardened across 3 bug-hunt passes.
- [x] **Wire Extension Negotiation (`0x80`, `7bb5e72`):** Added fixed 48 B `ASULCAP1` `CapabilityPacket` (`CAPABILITY_PROTOCOL_VERSION = 1`, `ASULHSK3-MAC` auth with non-zero `SessionHandshakeSalt`), host admitted-only/kick-cooldown negotiation with batch-level `0x80` gating (preventing mixed-fleet nonce reuse), and dual-site/keepalive-retry client negotiation with legacy `v1.1`/`v1.2` fallback.
- [x] **Unified `RxCore` State Machine (`dd96bdd`):** Extracted shared zero-allocation `RxCore` + `RxCoreConfig` (`production` / `simulation` presets) into `crates/client-engine/src/rx_core.rs`, consumed by both `crates/client-engine/src/lib.rs` and `crates/sim-tests/src/engine_sim.rs` with 0 `ci_quality_gate` regressions.
- [x] **`as-ultra` CLI `clap` + `--json` (`7be0d89`):** Migrated `crates/cli` to `clap` 4 derive with full flag/exit-code parity, added `discover` subcommand (`UDP 65531`), and added machine-readable `--json` output for `benchmark`, `soak`, and `discover`.
- [x] **`PacketTransport` & Audio/OS HAL Traits:** Extracted `PacketTransport` + `MockPacketTransport` (`crates/protocol/src/transport.rs`) and `EndpointChangeMonitor` / `AudioCaptureBackend` (`crates/host-engine/src/hal.rs`) with joinable event-driven Linux `pactl subscribe` monitoring (replacing the 2 s detached polling loop) and Windows `IAudioClient3` / `IMMNotificationClient` HAL boundary.
- [x] **Warm-Standby USB → Wi-Fi Cord-Pull Failover:** Caches host LAN Wi-Fi IP during USB playback in `ClientEngine` (`rebind.rs`, `lib.rs`) and Android (`UsbHandoffMonitor.kt`, `AudioEngineServiceHardware.kt`) with immediate ADB EOF link-loss signaling (`adb_bridge.rs`) for `<150 ms` Wi-Fi handshake recovery without active-active dual-transmit overhead.
- [x] **Automated `LatencySonar` Chirp Room Calibration:** Added zero-alloc mono/stereo normalized cross-correlation lag estimator + `SonarCalibrationSession` (MAD/median outlier rejection, `[-50, 50]` ms trim) in `crates/protocol/src/sync_and_eq.rs`, deterministic `sim-tests`, and `as-ultra sonar --json` CLI support.
- [x] **QR-to-Browser Zero-Install WebAudio Party Listener:** Added zero-extra-crate pure-Rust HTTP + RFC 6455 WebSocket PCM16 bridge (`crates/host-engine/src/web_listener.rs`, zero-alloc stack RT tap, pre-spawn `MAX_CLIENTS` cap) with embedded WebAudio player, Desktop GUI QR/URL card, and `as-ultra host --web-listener` CLI flag.
- [x] **Phone-Side `<10 ms` AAudio Mic Sidetone:** Added lock-free `<10 ms` drop-oldest sidetone ring + soft-clipper + lazy shared-mode AAudio playback drain + mandatory headset feedback lockout in `crates/android-jni/src/sidetone.rs` (eliminating `SharedSidetoneQueue` aliasing UB) wired through JNI to `AudioEngineService.kt`, `AudioShareViewModel.kt`, `LiveStagePhoneMicCard.kt`, and `LiveStageScreen.kt`.
- [x] **Desktop & Android Platform Polish:** Added panic-free Linux tray SNI/D-Bus capability detection + fallback (`tray.rs`), SMTC album-art dominant-color ambient aura (`media_metadata.rs` `|np_rgb=RRGGBB` strictly `<= 255 B` beacon-safe + Desktop/Android Listen Halo tinting), 1-click Windows Defender Firewall status pill + `"Check Firewall"` re-probe (`settings_views.rs`), and API 26–37 Android Home Screen Quick-Connect Widget (`QuickConnectWidgetProvider.kt`).
- [x] **Cross-Branch DSP Optimization (`BauerCrossfeedFilter`):** Eliminated `+14.6%` cross-branch regression (`398.1 ns/sf` → `~217 ns/sf`, **~37% faster than `main`**).
- [x] **Implemented for `v1.4` — Targeted `aarch64` NEON SIMD (`81bc137`, `af520b4`, `a350d93`):** Explicit NEON `vfmaq_f32` kernels for `ClockDriftResampler` sinc and `WSOLA PLC` plus optimized `x86_64` AVX2/AVX-512 sinc & WSOLA kernels (portable GPR VBR, `soft_limit_quiet`, and serial IIR filters kept portable); verified with `aarch64-unknown-linux-gnu` clippy (`-D warnings`) and 315 protocol tests.
- [x] **Implemented for `v1.4` — Opt-In Auto-Updates (Desktop + Android, Toggle-Gated, Stable Channel):**
  - **Strict Opt-In:** Controlled by a **`Check for updates automatically`** GUI toggle (`auto_check_updates`, default OFF, plus manual *Check Now*). Zero outbound network calls when OFF; when ON, checks at most once per 24h on startup while idle (never during active streaming).
  - **Zero-Backend Manifest (`latest.json`):** Emitted by `release.yml` alongside `SHA256SUMS.txt`, GPG/Cosign signatures, and SLSA provenance on GitHub Releases (avoids API rate limits), HTTPS-pinned to `github.com/esconer/audioshare-ultra/releases/...` with mandatory SHA-256 + exact byte-size verification on Desktop.
  - **Desktop Install:** Standalone Windows `.exe` (rename running binary to `.old`, swap verified `.exe`, relaunch) and Linux `.AppImage` (atomic `rename()` over `$APPIMAGE`, relaunch); `.deb`/`.rpm` installs link to the GitHub Release rather than fighting the package manager.
  - **Android Install (`DownloadManager` — Zero Extra Permissions):** Enqueues the release APK in Android's native `DownloadManager` (`DIRECTORY_DOWNLOADS`, `VISIBILITY_VISIBLE_NOTIFY_COMPLETED`)—no `REQUEST_INSTALL_PACKAGES` and no storage permission on API 29–37 (browser fallback on API 26–28). User taps the completed notification and Android's Package Installer upgrades while enforcing release-keystore signature parity.
- [x] **Safeguarded Non-BT Auto Lip-Sync & Closeable Windows UI Cards (`7f4676e`, `202a8ce`, `0662d2c`):** Added safeguarded non-BT high-latency auto lip-sync with hysteresis, a closeable Windows BT VLC sync guidance card on the Broadcast tab, and a gated/closeable VB-Cable onboarding card on the `Phone -> PC` tab.
- [x] **Formal Verification (`97293c4`):** Added `11` `#[cfg(kani)]` formal verification harnesses in `crates/protocol` (`7` in `wire.rs` + `4` in `lpc_lossless.rs`) covering wire parsing, replay/watermark invariants, DTX partitioning, and ADPCM/VBR/ZigZag bit-exactness.
- **Verification & Bug-Hunt Rollup (`5b1926c` → `0662d2c`):** Completed the 3-pass (30-shard) bug hunt (`34` confirmed fixes) plus Rounds 1–4 security/regression audits and adversarial patch reviews; verified **`1,106` default workspace tests + `20` `#[ignore]` (`1,126` total: `18` codec microbenches + `2` long stress sims)**, **`11` Kani harnesses**, `0` `clippy --workspace --all-targets -- -D warnings` warnings, bit-exact 20-scenario `sim_probe` parity across `main` / `v1.2-dev` / `v1.3-dev`, and `1.86x` faster LPC Lossless+FEC / `1.75x` faster `BauerCrossfeedFilter` vs `v1.1.1`.

## Future Audio, Performance & Hardening Backlog *(Planned — Post-`25fefa9`)*

Derived from the full 3-branch `--release` benchmark sweep and Round 4 security/regression audit on `v1.3-dev` (`25fefa9`).

### Harsh Wi-Fi & AP Clumping (Quality & Tail-Latency)
- [ ] **Faster `SmartAuto` Step-Down to Opus RLD + RED (`wifi_harsh`):** In `sim_probe`, manual `Opus 128k` outperformed `SmartAuto` by **47.5 ms** on p95 latency (`87.73 ms` vs `135.19 ms`), cut cumulative silence gaps **3.4×** (`20.0 ms` vs `67.5 ms`), and healed **338** vs **210** FEC frames. Tighten the joint burst-loss + jitter step-down trigger so `SmartAuto` matches or beats manual `Opus 128k` under harsh loss.
- [ ] **AP Clump Onset Handling (`wifi_ap_clump_184`):** Clumped APs delay packets in `184 ms` bursts rather than dropping them, yielding `fec_healed = 0`, `1,580 ms` silence gaps, and `302.52 ms` p95 latency. Expand the jitter cushion on the first `> 120 ms` clump arrival and pair it with smoother WSOLA time-scale catch-up.
- [ ] **3-Copy Adaptive Opus RED Tier (`wifi_loss_30pct`):** At 30% Gilbert-Elliott loss (`239.83 ms` p50, `732` PLC frames, `537.5 ms` silence gaps), evaluate a low-bitrate (`64–96 kbps`) primary + wider redundancy stride (`[N-2, N-4]` or `[N-3, N-6]`) tier to convert multi-packet bursts into FEC recoveries *(respecting the rejected `> 2–4` packet block RS / NACK boundaries below)*.

### CPU & Battery Hotpath Optimizations
- [x] **Hardware-Accelerated AEAD (`AES-128-GCM` Negotiation — Implemented on `exp/audio-peak`):** Negotiated via `ASULCAP1` (`CAP_CIPHER_AES128_GCM`) with automatic `ChaCha20-Poly1305` fallback. Measured `282.1 ns` enc / `298.3 ns` dec per `240 B` packet (`7.3×` / `6.8×` faster than ChaCha20).
- [x] **Opus RLD Battery / Multi-Peer Complexity Tier (Implemented on `exp/audio-peak`):** Added `OpusComplexity` (`LowPower(5)`, `Balanced(8)`, `HighQuality(10)`). Measured `25.1 µs` (`HighQuality(10)`) → `20.2 µs` (`LowPower(5)`, `-19.4%`) / `15.2 µs` (`c0`, `-39.6%`).
- [x] **Polyphase Sinc Resampler Table (Implemented on `exp/audio-peak`):** Pre-computed polyphase Kaiser-sinc tables with SIMD acceleration cut `sinc_resampler_simd` from `1,465.0 ns` (`v1.2.0`) to `938.9 ns` (`-35.9%`, `-47.0%` vs `v1.1.1`) and `resamp_48_44k1` from `1,699.6 ns` to `1,240.0 ns` (`-27.0%`).
- [ ] **Vectorized `NightModeCompressor` & Branchless Stereo `NSQ`:** Stereo `NSQ` improved (`1,808.3 → 1,308.0 ns` scalar `-27.7%`, `714.4 → 662.4 ns` SIMD `-7.3%`) on `exp/audio-peak`; further `NightModeCompressor` vectorization remains open.

### Protocol & Security Upgrades (Next Wire Revision)
- [ ] **Per-Connection Salt for `ASULBYE1`:** Bind `SessionKey::sign_bye` to a handshake-negotiated session nonce (complementing the Round 4 per-`SocketAddr` `consumed_byes` guard from `aaac816`) to close the residual cross-peer spoof window when two Party peers share the same `feedback_seq`.
- [x] **Collision-Free `stream_epoch` for Phone Mic (`virtual_mic.rs`, `party_tx.rs` — Implemented on `exp/audio-peak`):** Bijective `next_unique_stream_epoch` guarantees `0%` consecutive-restart collisions so restarted phone streams starting at `seq = 0` reconnect immediately without waiting for `1.5 s` idle `ReplayWindow` resets.
- **Verification Rollup (`exp/audio-peak`):** See [exp-audio-peak-experiments.md](exp-audio-peak-experiments.md) for the full wave-by-wave log: `1,287` default (`1,310` total) workspace tests, `62` Kani formal proofs, `0` clippy warnings, `29/29` `sim_probe` presets with `0` xruns / `0` major clicks / `0` clipped.
- [x] **Ephemeral QR Token for `WebListenerHub` (`ebf4fc6`, `0662d2c`):** Generates a 64-bit OS CSPRNG `?token=<16-hex-char>` per listener start validated via `subtle::ConstantTimeEq` (`ct_eq_bytes`) on `GET /`, `/index.html`, and `/ws`, with `Referrer-Policy: no-referrer`, `Connection: close` on errors, and no tokenless fallback URLs in GUI/CLI.

### Cross-Platform CI & Quality Gates
- [x] **Android JVM Unit Tests & Faster Windows Release CI (`6bebb8b`, `cc7ecc3`):** Wired `:app:testDebugUnitTest` into `android-kotlin-check` CI and switched Windows release tests to `--release --locked` (~`11–16 m` vs `~21 m`, full gates intact). *(ARM64/NEON hardware CI test execution remains open.)*
- [ ] **Automated Benchmark & `sim_probe` CI Thresholds:** Wire `as-ultra benchmark --json` and `sim_probe --csv` into CI to assert CPU `µs/frame`, `click_major == 0`, `xruns == 0`, and p95 latency ceilings against silent regressions.

---

## `v1.3.0` — Hardware Crypto, Cinema Sync RTT/2, OnePlus/BT Hardening & Zero CVEs (**Released on `main`, Android `versionCode 34`**)

Everything shipped across `exp/audio-peak`, `v1.3.0-beta.1` (`versionCode 32`), `v1.3.0-beta.2` (`versionCode 33`), Session 5 audits, Cinema Mode RTT/2 + coalesced VLC HTTP bridge, wake-rebind gating, and OnePlus AAudio/Bluetooth field hardening is released as stable **`v1.3.0`** on `main`:

- [x] **`AES-128-GCM` (`ASULCAP1`), Adaptive `0xB3` Bundling, `OpusComplexity` Tiers & Batched Sockets (`recvmmsg`/`SO_TIMESTAMPNS`, `sendmmsg`, `ADPF`, `10 ms` USB floor).**
- [x] **Issue #5 (`Muxamed241`) & Session 4 AP-Clump Fixes:** Bounded live-edge PLC anchor offset, in-place Opus trim reuse, `sf=2` deep-cushion clump absorption (`wifi_ap_clump_184` trims halved `4 → 2`, `session4_sf2_clump_regression` `trims=0, xruns=0`), jitter-gated Smart Auto probes, and `usb_coalesce_stall` / `wifi_track_switch_short_gap` cleanups (`0` xruns / `0` major clicks / `0` clips across all `29/29` `sim_probe` presets).
- [x] **Cinema Mode RTT/2 & VLC HTTP Bridge:** Live `RTT/2` estimation with dwell guard + 3 s freshness tracking, EMA capture smoothing, coalesced `VlcHttpBridge`, and `10 Hz` background ticker.
- [x] **OnePlus AAudio Stall Watchdog, BT Reopen Skip & Route Precedence:** Cooldown-preserving callback stall watchdog, one-shot `750 ms` BT route-change reopen skip, explicit **`A2DP > BLE > Hearing-Aid > SCO`** precedence (`selectPreferredBluetoothRoute`), and `1500 ms` DTX wake-rebind gating with drain deferral.
- [x] **Zero Actionable CVEs & Verification Gate:** Bumped `zbus 5.19.2` & `zvariant 5.15.2` (`0` actionable CVEs); verified **`1,381` default + `23` `#[ignore]` = `1,404` total Rust tests**, **`42/42` Bun tests**, **`86` Kani proofs** (`41` `protocol`, `20` `host-engine`, `23` `client-engine`, `2` `android-jni`), and **`21` sim integration suites**.

---

## `v2.0` — Virtual Camera (`ASULVID1`) + Audio-Video Fusion *(Planned)*

- **Isolated `crates/video-engine` + Camera Live Space:** Native Android `CameraX` + `MediaCodec` H.264 Baseline over `UDP 65531` / ADB `tcp:65531` (payloads strictly `<= 1,380 B` MTU) with a strict **`500 ms` audio-health circuit breaker** (audio always wins), unlocking the 3rd Live Space (**Camera**) in the Android UI.

### Architecture (Cert-Free, Zero Third-Party Camera Apps)

- **Strict Audio/Video Isolation:** `crates/video-engine` owns `ASULVID1` framing, ADB `tcp:65531` / UDP `65531` receive, H.264 → `NV12` decoding, and frame pacing. It never runs on `host-engine` / `client-engine` audio threads and reads only a lock-free audio-health snapshot (last good audio packet, XRuns, PLC rate) to trip/release the `500 ms` circuit breaker (auto-throttle or pause video when audio degrades).
- **Decoupled Output Trait (`VideoSink`):**
  - **M1 (`PreviewSink`):** Renders decoded frames directly inside `desktop-gui` — zero OS registration, zero drivers, zero certs on Windows and Linux.
  - **M2 (`PipeWireCameraSink` — Linux):** Publishes a native PipeWire `NV12` virtual camera node at runtime — zero certs, zero admin step, zero external apps.
  - **M3 (`SharedMemorySink` — Windows, No EV/WHQL Cert & No OBS):** Writes decoded `NV12` frames into a named Windows shared-memory ring buffer (`CreateFileMappingW`). Thin user-mode COM DLL shim(s) only read frames from shared memory so consumer-app crashes never affect the audio engine:
    - **Win11 (build 22000+):** User-mode `MFCreateVirtualCamera` (`IMFMediaSource` via `mfsensorgroup.dll`) — shows up across Windows Settings, Camera, Teams, Zoom, Chrome, Edge, Discord, and OBS without any kernel driver or WHQL signing.
    - **Win10 + Win11 fallback:** User-mode DirectShow virtual camera filter (`CLSID_VideoInputDeviceCategory`) for broad classic-app compatibility (Zoom, Discord, OBS, browsers; absent in MF-only/Windows Camera apps).
    - **Setup UX:** One-time UAC admin prompt when the installer or a 1-click *Enable Virtual Camera* button registers the bundled COM DLL (`regsvr32`). No third-party helper app required; standard SmartScreen warnings on an unsigned main `.exe`/installer remain separate from driver signing (Microsoft Store MSIX packaging is an optional free signing path later).
- **Quality Presets & Adaptive Control (`Auto / 480p / 720p / 1080p`, 30 fps H.264 Baseline, zero B-frames):**
  - `480p30` (854×480, `1–2 Mbps`), `720p30` (1280×720, `2–5 Mbps`), `1080p30` (1920×1080, `4–8 Mbps`).
  - **`Auto` (default):** Starts at `720p30` on Wi-Fi or `1080p30` on USB ADB. Adjusts **bitrate first** live (`PARAMETER_KEY_VIDEO_BITRATE`, zero blink); steps **resolution** (`1080p → 720p → 480p`) only under sustained congestion or when the `500 ms` audio-health circuit breaker trips, with `10–15 s` clean-link hysteresis before stepping back up. `480p` acts as the soft floor before pausing video to protect audio.
- **End-to-End Video Calling Audio Strategy:**
  - **Linux:** Native PipeWire exposes both **AudioShare Ultra Camera** and **AudioShare Ultra Mic** with zero extra installs.
  - **Windows + Phone Mic:** Select **AudioShare Ultra Camera** + **VB-Cable** (one-time free install, already Microsoft-signed, guided by `vbcable.rs`) — Windows Audio Engine only enumerates kernel-mode audio devices, so there is no user-mode equivalent of `MFCreateVirtualCamera` for microphones.
  - **Windows + PC/Headset Mic (Camera Only):** No VB-Cable needed.

### Milestones

- **M1:** `ASULVID1` wire spec + `crates/video-engine` + `VideoSink` (`PreviewSink`) + USB ADB `tcp:65531` + desktop preview + `500 ms` audio-health circuit breaker.
- **M2:** Linux PipeWire `NV12` virtual webcam (`PipeWireCameraSink`).
- **M3:** Windows `SharedMemorySink` + user-mode COM shim(s) (`MFCreateVirtualCamera` on Win11 and/or DirectShow for Win10+11) with 1-click registration — zero EV/WHQL certs, zero OBS dependency.
- **M4:** Wi-Fi video (`UDP 65531`) + **ON AIR / PREVIEW** tally light (when OBS/Zoom opens the node), **Ghost Teleprompter** overlay, **Dual-Cam PiP**, and **Clapless Shared-Clock Lip-Sync** (stamping `ASULVID1` to `ASULCTR3` + `PhoneMic`).

---

## Explicitly Rejected / Dropped (Do Not Revisit)

- `libpulse-simple` replacing `parec`
- Wi-Fi Selective NACK & block Reed-Solomon (`>2–4` packets)
- Stateful Opus/CELT side-FEC for Lossless (`oldBandE` gap blowups) & Opus Hybrid/Audio in-band FEC (`+4 ms` lookahead)
- `1.5 ms` aggressive / unpaced bursting PLC pacer & aggressive mid-ramp `delay_pressure` (confirmed regression in `sim_probe` during `v1.1` `EXP-OPT-02` verification)
- Weakening `SCAN_SHIELD_HOLD` (`25 s → 2 s`) or accelerating scan-shield decay during periodic `250 ms` OS Wi-Fi scans (`W-EXP` `EXP-2`: `225–390 ms` blackouts every `3.2–3.8 s` enforce a `~275–307 ms` physical buffering floor; faster decay kept `p95` flat at `307.5 ms` while regressing SNR `-1.64 dB`, trims `8 → 11`, and late drops `253 → 299`)
- `scrcpy` as core camera transport & UDP payloads `> 1,380 B` MTU
- **Custom Windows Kernel Virtual Audio Driver (Won't Do):** Bundling a custom SysVAD kernel driver requires a recurring EV code-signing certificate plus Microsoft WHQL/attestation signing to load without Test Signing Mode; keep the shipped zero-cost VB-Cable onboarding helper (`vbcable.rs`) instead.

---

## Related Documentation

- **[Changelog](../CHANGELOG.md)** — Verified release notes for **stable `v1.3.0` (`versionCode 34`)**, `v1.3.0-beta.1`/`beta.2`, `v1.2.0`, and `v1.1.1`.
- **[Architecture & Audio Engine](architecture.md)** — `wire v3`, Dual-Tier TX, resilience engines, Studio DSP, and security model.
- **[CLI & Diagnostics Reference](cli-and-diagnostics.md)** — `as-ultra` flags, telemetry summaries, and CI gates.
- **[v1.1-exp Experiments Log](v1.1-exp-experiments.md)** — Verified Cycles 1–12 benchmarks, sim gates, and reverted hypotheses.
- **[Documentation Index](README.md)** — Full documentation directory.
