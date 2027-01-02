# Changelog

All notable changes to **AudioShare Ultra** are documented in this file.

## [1.3.0] — `2027-01-02` (Android `versionCode 34`)

Stable release consolidating all `v1.3.0-beta.1` and `v1.3.0-beta.2` upgrades alongside Session 5 hardening, Cinema Sync RTT/2 + VLC HTTP bridge, wake-rebind gating, OnePlus AAudio/Bluetooth resilience, dependency security bumps, and Windows release CI acceleration.

### Audio, Bluetooth & OnePlus Field Hardening
- **AAudio Callback Stall Watchdog (`client-engine`):** Detects stalled AAudio output callbacks and triggers a cooldown-guarded reopen while preserving unexpired cooldowns across non-stall reopens.
- **Bluetooth Route-Change Reopen Skip & Precedence:** Tightened the post-disconnect BT route-change reopen skip window to a one-shot `750 ms` guard (`last_disconnected_reopen = None` once consumed), gated `scan_shield` telemetry cleanly, and enforced explicit Android route precedence **`A2DP > BLE > Hearing-Aid > SCO`** via a top-level JVM-testable helper (`selectPreferredBluetoothRoute`).
- **Wake Rebind DTX Gating & Mixed-BT Scan-Shield:** Gated Android wake socket rebinds on RX staleness (`1500 ms` DTX threshold with drain deferral via `pending_wake_rebind_seq` to prevent double rebinds), fixed mixed-BT `scan_shield` behavior, and kept live telemetry/timestamps accurate across rebinds.
- **AP Clump Absorption & Jitter-Gated Smart Auto:** Absorbed low-loss `sf=2` AP clumps in deep-cushion trim slack (`wifi_ap_clump_184` trims halved `4 → 2`, `session4_sf2_clump_regression` passes with `trims=0, xruns=0`), calibrated 4-sf jitter thresholds for Smart Auto Lossless probes, and tightened WSOLA Cauchy-Schwarz early-exit threshold (`1/1.002`).

### Cinema Mode *(Experimental)*, Desktop GUI & Android Polish
- **Cinema Mode RTT/2 & Coalesced VLC HTTP Bridge *(Experimental)*:** Switched Cinema Mode delay estimation to live `RTT/2` (with `20 ms` / `2× packet_interval` echo dwell guard and 3 s freshness tracking cleared on `BYE`/silence), smoothed capture delay with an EMA, coalesced `VlcHttpBridge` updates with a shared `last_sent_ms` handle, early HTTP status validation + timeout handling, and a `10 Hz` background ticker (`VLC_SHUTDOWN_WAIT = 1300 ms`). *(Experimental feature — results vary with player and audio output path.)*
- **Session 5 Core, GUI, Android & Site Fixes:** Resolved Linux virtual speaker restart storms, UI stalls, config PIN/whitespace handling, Android teardown `NetworkCallback` leaks, deferred connect resets, package-scoped `shouldRelaxIdleDtxWifi` for JVM tests, and `site/` shell/UI hardening (`42/42` Bun tests passing).

### Security, CI & Verification
- **Zero Actionable CVEs:** Bumped `zbus` to `5.19.2` and `zvariant` to `5.15.2`, clearing all 3 actionable RustSec/OSV DoS advisories.
- **Faster Windows Release CI:** Updated `.github/workflows/release.yml` to run Windows workspace tests with `--release --locked` (cutting Windows release runtime from `~21 m` to `~11–16 m` with zero relaxed gates, enabling `gate_hotpath_cpu_budgets` on Windows).
- **86 Kani Proofs, 21 Sim Suites & 1,404 Rust Tests:** Expanded formal verification to **`86` `#[kani::proof]` harnesses** (`41` `protocol`, `20` `host-engine`, `23` `client-engine`, `2` `android-jni`), **`21` sim integration suites** (adding `session4_sf2_clump_regression`), **`1,381` default + `23` `#[ignore]` = `1,404` total workspace tests** (`0` failures, `0` `clippy -D warnings`), **`42/42` Bun tests**, and **`0` xruns / `0` major clicks / `0` clips / `0` switch clicks** across all `29/29` `sim_probe` presets (`partial_xruns` `287`, `click_micro` `4`, mean `tSNR` `19.70 dB`).

## [1.3.0-beta.2] — `2026-12-29` (Android `versionCode 33`, Pre-release)

### Bug Fixes & Stability
- **Live-Edge PLC Clock-Loop Windup & Opus Trim Continuity (Issue #5):** Bounded live-edge PLC anchor offset in `ClockSetpointAnchor`, completed reset hygiene across clock/resampler resets (`clock_drift_ppm` zeroed on all resampler resets), reused the `OpusStreamDecoder` in place on backlog trims, and preserved resampler continuity on PLC resyncs—eliminating the sustained latency drift and glitching reported in Issue #5 (`Muxamed241`) with zero `sim_probe` regressions across all 29 presets.
- **Windows USB Tethering Detection & Dongle Rejection:** Detected Windows USB tethering via adapter description on randomized subnets while rejecting USB Wi-Fi dongles, Bluetooth PAN, and cellular modems from the tethering check.
- **Gaming Lock, USB Floor, SmartAuto & Rebind Hardening:** Clamped the Gaming Lock cushion, recovered the clean USB floor after transient stalls, gated pure live-edge PLC loss windows in `LossWindow::close` / `SmartAuto`, eliminated single-FEC-heal amplification, fixed `LossWindow::reset()` leaking `live_edge_plc`, and added exponential backoff on blackout socket rebinds plus bounded ADB bridge retries.
- **Android Disconnect Telemetry & Host-Sync Hygiene:** Closed the 16 Hz poll disconnect race, stripped stale PC-client telemetry/VU/sparkline when Party Cast or Phone Mic stays active after disconnect, guarded Party Cast startup VU, and reset `HostSyncStateTracker` across disconnects/host switches.

### Performance, Android UI & Site
- **Android Telemetry Throttling & CI:** Throttled numeric telemetry readouts and sparkline recompositions to `~3 Hz` while keeping the `16 Hz` VU meter responsive (`TelemetryThrottle.kt`), and wired `:app:testDebugUnitTest` into Android CI.
- **Website Auto-Updating Downloads & Changelog (`site/`):** Added Stable/Beta/Archive release downloads with SemVer sorting, asset-driven archive selector, hardened `localStorage` cache + safe Markdown rendering, and automated Pages rebuilds gated to actual release publishes.

### Verification & Formal Proofs
- **77 Kani Proofs & New Regression Suites:** Expanded formal verification from `62` to **`77` `#[kani::proof]` harnesses** (`41` in `protocol`, `15` in `host-engine`, `19` in `client-engine`, `2` in `android-jni`), covering `LossGovernor`, `SmartAutoProbeGate`, rebind exponential backoff, Gaming Lock cushion clamping, USB floor recovery, and live-edge PLC anchor bounds. Added `v1_3_regression_bugfixes` and `muxamed241_trace_regression` to `audioshare-sim-tests` (`20` integration suites; **`1,322` default + `23` `#[ignore]` = `1,345` total workspace tests**).

## [1.3.0-beta.1] — `2026-12-27` (Android `versionCode 32`, Pre-release)

### Performance, Protocol & Transport
- **Hardware-Accelerated `AES-128-GCM` (`CAP_CIPHER_AES128_GCM`):** Negotiated via `ASULCAP1` with automatic `ChaCha20-Poly1305` fallback (`282.1 / 298.3 ns` enc/dec per `240 B` packet — `7.3×` / `6.8×` faster than ChaCha20).
- **Adaptive Subframe Bundling (`0xB3` / `CAP_SUBFRAME_BUNDLE`):** Bundles 2–4 subframes per datagram on clean Wi-Fi (`3.52×` ChaCha / `1.63×` AES-128-GCM throughput gain, `-104 B/quad` overhead) with lock-free loss-gated hysteresis (`>= 45‰` fallback to 1 subframe, `<= 15‰` re-enable).
- **`OpusComplexity` Tiers & Polyphase Sinc / SIMD Speedups:** Added `LowPower(5)` / `Balanced(8)` / `HighQuality(10)` Opus complexity tiers (`-19.4%` CPU at `LowPower(5)`), polyphase Kaiser-sinc tables (`sinc_resampler_simd` `-35.9%` vs `v1.2.0`, `-47.0%` vs `v1.1.1`; `resamp_48_44k1` `-27.0%`), early-break AVX2/AVX-512 `soft_limit_quiet` (`-41.0%`), and faster scalar/SIMD stereo `NSQ` (`-27.7%` / `-7.3%`).
- **Linux/Android Batched Sockets & Clean USB `10 ms` Floor:** Added `recvmmsg` + `SO_TIMESTAMPNS` (`udp_batch.rs`), `sendmmsg` (`udp_batch_tx.rs`), `TCP_QUICKACK` on ADB tunnels, Android ADPF (`adpf.rs`), `USB · ADB` vs `USB · Tether` peer transport badges, and tightened the clean USB floor to `10.02 ms` (`0` xruns, `0` clicks).

### Features & Audio Quality
- **Cinema Mode Lip-Sync (`127.0.0.1:19847/v1/lipsync`):** Added loopback HTTP lip-sync endpoint, Desktop `cinema_sync.rs` integration, Linux PipeWire double-sync suppression, and `scripts/` `mpv` / `VLC` player sync helpers.
- **Phone Mic Uplink Overhaul:** Switched Android mic capture to `AAUDIO_INPUT_PRESET_VOICE_RECOGNITION` (`preset = 6`), added `0..+24 dB` pre-RNNoise `MicInputGainSmoother` + soft-knee limiter, opt-in `-15 dB / 5 ms` `SpeakerBleedDucker` in `Advanced Mic Processing`, and collision-free bijective `stream_epoch` restart handling.
- **RX Hardening & PLL Freeze:** Added tier-upgrading `150/600 ms` PLL freeze, deep-cushion backlog trim tightening (`wifi_loss_30pct` p50/p99 `239.5/249.1 → 207.5/207.5 ms`), and `rx_silence`-gated `scan_shield` escalation, achieving **`0` xruns, `0` major clicks, `0` clipped** across all `29/29` `sim_probe` scenarios (fixing `usb_coalesce_stall` xrun and `wifi_track_switch_short_gap` major click from `v1.2.0`).

### Formal Verification & Bug Hunts
- **62 Kani Formal Proofs & Multi-Wave Bug Hunts:** Expanded formal verification from `11` to **`62` `#[kani::proof]` harnesses** (`41` in `protocol`, `11` in `host-engine`, `8` in `client-engine`, `2` in `android-jni`), replaced runtime `powf` in `mic_input_gain_db_to_linear` with a bit-exact `const` LUT (`0..=24 dB`), fixed all adversarial audit findings across Waves 1–2 and final RX/hotpath audits, and expanded the workspace suite to **`1,287` default + `23` `#[ignore]` = `1,310` total tests** (`18` sim integration suites, `23` CI quality gates, `29` `sim_probe` presets, `0` clippy warnings).

## [1.2.0] — `2026-12-22` (Android `versionCode 31`)

### Architecture, Protocol & SIMD
- **Capability Negotiation (`ASULCAP1` / `0x80`):** Added forward-compatible capability handshake on `wire v3` (`0xA5` / `ASULCTR3`) while preserving full backward compatibility with `v1.1`/`v1.2` peers.
- **Unified `RxCore` Pipeline:** Consolidated desktop and Android JNI receive pipelines into `crates/client-engine/src/rx_core.rs` (`ZeroJitterSequencer`, `ClockDriftResampler`, codec decode, Studio DSP, WAV snapshot ring).
- **`PacketTransport` & Audio/OS HAL Traits:** Introduced `PacketTransport` (`crates/protocol/src/transport.rs`) and host Audio/OS HAL abstractions (`crates/host-engine/src/hal.rs`) with event-driven Linux `pactl subscribe` monitoring.
- **Targeted `aarch64` NEON & `x86_64` AVX2/AVX-512 SIMD:** Added explicit ARM64 NEON `vfmaq_f32` kernels for `ClockDriftResampler` sinc and `WSOLA PLC`, optimized `x86_64` AVX2/AVX-512 sinc & WSOLA kernels, and added NaN scrubbing on AVX2/AVX-512 WSOLA coarse-scan seed blocks.
- **Monolith Decomposition:** Split `desktop-gui` (`host_views.rs`, `client_views.rs`, `settings_views.rs`, `os_worker.rs`, `ui_widgets.rs`, `state.rs`, `updater.rs`), `host-engine` (`capture.rs`, `control_plane.rs`, `dual_tier.rs`, `telemetry.rs`, `web_listener.rs`), `android-jni` (`discovery_bridge.rs`, `party_tx.rs`, `sidetone.rs`), and Android Kotlin UI/Service modules (`AudioEngineServiceHardware.kt`, `AudioEngineServiceModels.kt`, `AudioEngineServiceNotification.kt`, `AudioEngineServicePartyCast.kt`, `LiveStageHeroCard.kt`, `LiveStagePartyCard.kt`, `LiveStagePhoneMicCard.kt`, `LiveStageTransportCards.kt`, `UpdateChecker.kt`).

### New Features
- **Zero-Install Browser WebAudio Party Listener (`web_listener.rs`) with Ephemeral QR Token Guard:** Pure-Rust HTTP + RFC 6455 WebSocket bridge (`GET /?token=<hex>` embedded HTML5 + WebAudio player, `GET /ws?token=<hex>` 48 kHz interleaved `i16` stereo PCM, up to 16 concurrent browser clients with bounded ~250 ms queues) via Desktop GUI toggle or `as-ultra host --web-listener <PORT>`. Generates a per-start 64-bit OS CSPRNG `?token=<16-hex-char>` validated via `subtle::ConstantTimeEq` (`ct_eq_bytes`), serves `200 OK` HTML with `Referrer-Policy: no-referrer` + `Cache-Control: no-store`, closes error responses with `Connection: close`, and omits tokenless fallback URLs in GUI/CLI.
- **Opt-In Auto-Updates (Desktop + Android):** Controlled by a strict default-OFF **`Check for updates automatically`** toggle (`auto_check_updates`) plus manual *Check Now*. Reads `latest.json` (`schema_version == 1`) from GitHub Releases; Desktop (`updater.rs`) enforces HTTPS allowlist + SHA-256 + exact byte-size verification before swapping standalone `.exe`/`.AppImage` binaries, while Android (`UpdateChecker.kt`) uses zero-permission `DownloadManager` handoff on API 29–37.
- **Safeguarded Non-BT Auto Lip-Sync & Closeable Windows UI Cards:** Added safeguarded non-BT high-latency auto lip-sync with hysteresis, a closeable Windows Bluetooth VLC sync guidance card on the Broadcast tab (`host_views.rs`), and a gated/closeable Windows VB-Cable onboarding card on the `Phone -> PC` tab (shown only when actively running `VirtualMicForCalls` or on a VB-Cable error).
- **Acoustic `LatencySonar` Calibration:** Deterministic chirp lag estimator (`LatencySonar` & `SonarCalibrationSession` in `crates/protocol/src/sync_and_eq.rs`) plus `as-ultra sonar [--delay-ms] [--pings] [--noise] [--json]`.
- **Warm-Standby USB → Wi-Fi Cord-Pull Failover:** Seamless transport handoff across `crates/client-engine/src/rebind.rs`, `adb_bridge.rs`, and Android `UsbHandoffMonitor.kt` without dropping audio playback.
- **`<10 ms` Android Mic Sidetone:** Zero-allocation local voice monitoring (`crates/android-jni/src/sidetone.rs`) with lazy shared-mode AAudio playback drain and mandatory headset feedback lockout during Phone Mic streaming.
- **SMTC Album-Art Aura & Quick-Connect Home Widget:** Host now-playing RGB accent propagation (`|np_rgb=RRGGBB`) and an API 26–37 Android Home Screen Quick-Connect Widget (`QuickConnectWidgetProvider.kt`).
- **`clap` 4 CLI & Machine-Readable JSON:** Migrated `as-ultra` to `clap` 4 with `discover`, `sonar`, `host --web-listener <PORT>`, and `--json` output on `benchmark`, `soak`, `discover`, and `sonar`.

### Hardening, Formal Proofs & Verification
- **Formal Verification & UB Elimination:** Added `11` `#[cfg(kani)]` formal verification harnesses in `crates/protocol` (`7` in `wire.rs` + `4` in `lpc_lossless.rs`), eliminated `SharedSidetoneQueue` aliasing UB in `crates/android-jni`, and hardened `AdbMicTxQueue::clear_stale`.
- **Multi-Round Security & Regression Audits:** Completed the 3-pass bug hunt (`34` confirmed fixes) plus Rounds 1–4 security/regression audits (`ASULBYE1` per-peer replay guard, PhoneMic replay window, QR/deep-link host/PIN validation, widget broadcast authentication, updater URL/JSON/relaunch hardening, `sim_probe` numeric flag bounds, and Windows `ShellExecuteExW` `netsh` firewall UAC).
- **Verified Test & Benchmark Suite:** `1,106` default workspace tests + `20` `#[ignore]` (`1,126` total: `18` codec microbenches + `2` long stress sims), `11` Kani harnesses, `0` `clippy --workspace --all-targets -- -D warnings` warnings, bit-exact 20-scenario `sim_probe` cross-branch parity, and `1.86x` faster LPC Lossless+FEC / `1.75x` faster `BauerCrossfeedFilter` vs `v1.1.1`.

## [1.2.0-beta.1] — `v1.2-dev` (Pre-Release Stabilization)

Workspace and Android version bumped to `1.2.0` (`versionCode 29`; later `v1.2.0-beta.2` used `versionCode 30`, and stable `1.2.0` ships with `versionCode 31`).

### Added
- **Dual-Tier Per-Transport TX Fanout (`host-engine`):** Separate Clean/USB Lossless and Adaptive Wi-Fi/BT Opus TX tiers so lossy wireless peers no longer force wired USB or clean 5 GHz peers to downgrade.
- **Wire Capability Flag, Session Salt & MTU-Aware RED (`protocol`, `android-jni`):** Added `WIRE_FLAG_CAPABILITY_EXT` (`WireHeader.flags` bit 7 / `0x80`, authenticated in AEAD AAD), per-session handshake salt support, and `OpusRedHistory::fec_slices_for_mtu` wired into Host and Android Party TX.
- **Phone Mic RNNoise & PTT (`host-engine`, `desktop-gui`):** Added pure-Rust `nnnoiseless` denoising and a click-free Push-to-Talk gate to `PhoneMicReceiver` (`65532/UDP`), wired into the desktop UI.
- **SMTC / MPRIS2 Text Metadata & Lock-Screen Controls (`host-engine`, `android`, `desktop-gui`):** Added host SMTC/MPRIS2 text metadata beacons (capped `<= 255 B` for `v1.1.1` compatibility) and Android `MediaStyle` lock-screen transport controls.
- **USB-C Fast-Rebind Handoff (`android`, `client-engine`):** Added Android USB-C hot-handoff monitor, probe gate, ProSettings Auto USB-C toggle, and client endpoint planner to promote Wi-Fi sessions to USB without tearing down audio playback.
- **Party Mode Per-Peer Gain & Delay Trim (`protocol`, `android`, `android-jni`):** Added per-peer `gain_db` wire volume and `±50 ms` delay trim to `PartyPeerState` and Android Party controls.
- **Room Calibration `ChannelCheckGenerator` (`protocol`, `client-engine`, `desktop-gui`):** Added zero-allocation per-role channel check tone generator for multi-phone surround speaker verification.
- **Desktop Companion Ergonomics (`desktop-gui`, `host-engine`):** Added system tray controller (Windows/macOS-safe), Windows VB-Cable onboarding helper with Phone→PC status detection, automatic Wake-on-LAN MAC advertisement, opt-in Virtual-Speaker-gated Windows volume mirror, and initial `desktop-gui` submodule split (`os_worker`, `settings`, `state`, `tray`, `ui_widgets`, `vbcable`).
- **Android UX & Accessibility (`android`):** Added Quick Settings Tile live latency subtitle, per-route audio profile memory (Wired DAC / BT / Speaker), and TalkBack accessibility semantics.
- **Simulation & CI Coverage (`sim-tests`, `.github/workflows/ci.yml`):** Added Multi-Client Group Sync simulator, `PacketTraceRing` CSV regression corpus, Audiophile/preset-switch & dynamic BT Group Sync join/leave sims, and PR Rust + Android Kotlin CI gate.

### Security & Stability
- **Android API 35/37 Hardening:** Implemented `Service.onTimeout()` for foreground services, consolidated service state into `ServiceSessionState` `StateFlow`, migrated `HostPinStore` to Android Keystore encryption with automatic key recovery, and fixed Android 17 USB handoff permission checks.
- **Cryptographic & Protocol Hardening:** Authenticated `BYE` control packets under PIN encryption, guaranteed unique ChaCha20-Poly1305 nonces across Dual-Tier TX and per-peer encrypted Party `gain_db` packets, rejected zero-salt MACs, fixed `seq=0` anti-replay edge cases, sanitized discovery/metadata labels against beacon CSV injection, and preserved `v1.1.1` beacon length compatibility (`<= 255 B`).
- **Engine, Routing & Platform Bug Fixes:** Fixed Group Sync exit storms, USB rebind BYE/feedback/rollback races, `ASULHST3` sync overwrites, Party per-peer delay trim `stream_id` routing, unity resampler history flush in `process_pull`, hidden-gap double splices, virtual-mic reopen/DTX/leak issues, clock anchor clamp/gaming bias, BT SCO/BLE route detection, host-switch telemetry races, tray close & PTT latch bugs, CLI exit/port-0 handling, and macOS build/capture compatibility.

### Performance
- **Hot-Path SIMD & DSP Acceleration:** Wired AVX2 `i16_subframe_to_f32` into lossless RX decode, cached AVX2/FMA CPU feature flags, lazily invalidated WSOLA `coarse_cache`, and optimized resampler, sanitizer, RAW PCM16 bulk copy, and PCM24 loops.
- **Allocation & Overhead Elimination:** Moved Dual-Tier TX to zero-copy packet paths, fused `sync_targets_and_telemetry` passes, removed periodic watchdog clones and RT/JNI/UI/sim scratch allocations, deferred desktop hotspot config disk writes, and deduplicated startup icon rasterization.

## [1.1.1] — `9569d9b`

- **Android PC Companion & USB Copy:** Added minimalist Android PC companion card (`Get PC App` / `USB Setup` modal sheet), standardized `USB ADB` naming across Android and Desktop UI, and clarified USB Tethering vs. USB ADB documentation.
- **CLI Help Alignment:** Updated `as-ultra` CLI `--help` flags (`--usb`, `--opus`, `--debug`, `--seconds`, `--drift-ppm`, `--loss-pct`).
- **Security & Real-Time Hardening:** Introduced pre-keyed non-`Copy` `SessionKey`, zero-allocation Android RT `OpusStreamEncoder::reset_state`, native p95 ADPF work-duration reporting (`nativeGetWorkDurationUs()`), `ConnectivityManager.NetworkCallback.onLinkPropertiesChanged` `<50 ms` mesh/BSSID roam socket rebind, and leaf-scoped 16 Hz Compose telemetry collection.
