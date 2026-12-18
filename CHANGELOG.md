# Changelog

All notable changes to **AudioShare Ultra** are documented in this file.

## [1.2.0] — `v1.2-dev` (Pre-Release Stabilization)

Workspace and Android version bumped to `1.2.0` (`versionCode 29`).

### Added
- **Dual-Tier Per-Transport TX Fanout (`host-engine`):** Separate Clean/USB Lossless and Adaptive Wi-Fi/BT Opus TX tiers so lossy wireless peers no longer force wired USB or clean 5 GHz peers to downgrade.
- **Wire Capability Flag, Session Salt & MTU-Aware RED (`protocol`, `android-jni`):** Added `WIRE_FLAG_CAPABILITY_EXT` (`WireHeader.flags` bit 7 / `0x80`, authenticated in AEAD AAD), per-session handshake salt support, and `OpusRedHistory::fec_slices_for_mtu` wired into Host and Android Party TX.
- **Phone Mic RNNoise & PTT (`host-engine`, `desktop-gui`):** Added pure-Rust `nnnoiseless` denoising and a click-free Push-to-Talk gate to `PhoneMicReceiver` (`65532/UDP`), wired into the desktop UI.
- **SMTC / MPRIS2 Text Metadata & Lock-Screen Controls (`host-engine`, `android`, `desktop-gui`):** Added host SMTC/MPRIS2 text metadata beacons (capped `<= 255 B` for `v1.1.1` compatibility) and Android `MediaStyle` lock-screen transport controls.
- **USB-C Fast-Rebind Handoff (`android`, `client-engine`):** Added Android USB-C hot-handoff monitor, probe gate, ProSettings Auto USB-C toggle, and client endpoint planner to promote Wi-Fi sessions to USB without tearing down audio playback.
- **Party Mode Per-Peer Gain & Delay Trim (`protocol`, `android`, `android-jni`):** Added per-peer `gain_db` wire volume and `±50 ms` delay trim to `PartyPeerState` and Android Party controls.
- **Room Calibration `ChannelCheckGenerator` (`protocol`, `client-engine`, `desktop-gui`):** Added zero-allocation per-role channel check tone generator for multi-phone surround speaker verification.
- **Desktop Companion Ergonomics (`desktop-gui`, `host-engine`):** Added system tray controller (Windows/macOS-safe), Windows VB-Cable onboarding helper with Phone→PC status detection, automatic Wake-on-LAN MAC advertisement, opt-in Windows volume mirror, and initial `desktop-gui` submodule split (`os_worker`, `settings`, `state`, `tray`, `ui_widgets`, `vbcable`).
- **Android UX & Accessibility (`android`):** Added Quick Settings Tile live latency subtitle, per-route audio profile memory (Wired DAC / BT / Speaker), and TalkBack accessibility semantics.
- **Simulation & CI Coverage (`sim-tests`, `.github/workflows/ci.yml`):** Added Multi-Client Group Sync simulator, `PacketTraceRing` CSV regression corpus, Audiophile/preset-switch & dynamic BT Group Sync join/leave sims, and PR Rust + Android Kotlin CI gate.

### Security & Stability
- **Android API 35/37 Hardening:** Implemented `Service.onTimeout()` for foreground services, consolidated service state into `ServiceSessionState` `StateFlow`, migrated `HostPinStore` to Android Keystore encryption with automatic key recovery, and fixed Android 17 USB handoff permission checks.
- **Cryptographic & Protocol Hardening:** Authenticated `BYE` control packets under PIN encryption, guaranteed unique ChaCha20-Poly1305 nonces across Dual-Tier TX and per-peer encrypted Party `gain_db` packets, rejected zero-salt MACs, fixed `seq=0` anti-replay edge cases, sanitized discovery/metadata labels against beacon CSV injection, and preserved `v1.1.1` beacon length compatibility (`<= 255 B`).
- **Engine, Routing & Platform Bug Fixes:** Fixed Group Sync exit storms, USB rebind BYE/feedback/rollback races, `ASULHST3` sync overwrites, Party per-peer delay trim `stream_id` routing, unity resampler history flush in `process_pull`, hidden-gap double splices, virtual-mic reopen/DTX/leak issues, clock anchor clamp/gaming bias, BT SCO/BLE route detection, host-switch telemetry races, tray close & PTT latch bugs, CLI exit/port-0 handling, and macOS build/capture compatibility.

### Performance
- **Hot-Path SIMD & DSP Acceleration:** Wired AVX2 `i16_subframe_to_f32` into lossless RX decode, cached AVX2/FMA CPU feature flags, lazily invalidated WSOLA `coarse_cache`, and optimized resampler, sanitizer, RAW PCM16 bulk copy, and PCM24 loops.
- **Allocation & Overhead Elimination:** Moved Dual-Tier TX to zero-copy packet paths, fused `sync_targets_and_telemetry` passes, removed periodic watchdog clones and RT/JNI/UI/sim scratch allocations, deferred desktop hotspot config disk writes, and deduplicated startup icon rasterization.

### Known Remaining Roadmap Items
- **Deferred to `v1.3`:** Native Linux system tray (gated off on Linux for safety), SMTC/MPRIS2 album-art ambient aura (text metadata shipped), explicit `aarch64` NEON SIMD kernels, unified `RxCore` state machine across `client-engine` and `sim-tests`, `PacketTransport`/OS HAL trait boundaries, `clap --json` CLI migration, QR-to-Browser WebAudio listener, and remaining monolith splits (`client-engine/src/lib.rs`, `LiveStageScreen.kt`).
- **Planned for `v2.0`:** Virtual Camera (`ASULVID1`) and Audio-Video Fusion.

---

## [1.1.1] — `9569d9b`

- **Android PC Companion & USB Copy:** Added minimalist Android PC companion card (`Get PC App` / `USB Setup` modal sheet), standardized `USB ADB` naming across Android and Desktop UI, and clarified USB Tethering vs. USB ADB documentation.
- **CLI Help Alignment:** Updated `as-ultra` CLI `--help` flags (`--usb`, `--opus`, `--debug`, `--seconds`, `--drift-ppm`, `--loss-pct`).
- **Security & Real-Time Hardening:** Introduced pre-keyed non-`Copy` `SessionKey`, zero-allocation Android RT `OpusStreamEncoder::reset_state`, native p95 ADPF work-duration reporting (`nativeGetWorkDurationUs()`), `ConnectivityManager.NetworkCallback.onLinkPropertiesChanged` `<50 ms` mesh/BSSID roam socket rebind, and leaf-scoped 16 Hz Compose telemetry collection.
