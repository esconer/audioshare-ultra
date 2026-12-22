# Changelog

All notable changes to **AudioShare Ultra** are documented in this file.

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
