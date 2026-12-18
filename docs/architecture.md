# AudioShare Ultra Architecture & Real-Time Audio Engine (`v1.2.0`)

AudioShare Ultra is a seven-crate Rust workspace paired with a native Kotlin/Jetpack Compose Android client (`v1.2.0`, `versionCode 29`). All real-time audio capture, packetization, `wire v3` framing, ChaCha20-Poly1305 AEAD cryptography, adaptive codecs, packet-loss concealment (PLC), Kaiser-sinc resampling, and Studio DSP execute in Rust (`crates/protocol`, `crates/host-engine`, `crates/client-engine`).

```mermaid
flowchart LR
    Cap["OS Loopback / Per-App Capture\n(WASAPI / PipeWire parec)"] --> HostGov["Host Resilience Engine\nLossGovernor + HighLossWindowGate\nSmartAutoProbeGate + bt_10ms_gate"]
    HostGov --> Codec["Dual-Tier Adaptive Codec + RED\nClean/USB LPC + TAG_LPC_RED\nWi-Fi/BT Opus RLD + MTU-Aware RED"]
    Codec --> Wire["wire v3 (0xA5, 18 B hdr, 0x80 cap)\nChaCha20-Poly1305 AEAD\n<= 1380 B UDP / ADB TCP"]
    Wire --> Rx["Client Engine + Jitter Buffer\nLateDropCushionTracker + USB-C Handoff\nScanShield + PacketTraceRing"]
    Rx --> Dec["Decode + PLC\nWSOLA / CELT PLC"]
    Dec --> Dsp["Studio DSP + Clock Loop\n20-Tap Kaiser-Sinc + EQ/DRC\nSpatial + AudioSnapshotRing + Ping/ChannelCheck"]
    Dsp --> Out["Audio Output\nAAudio Exclusive MMAP / CPAL"]
    Rx -. "ASULCTR3 (48 B HMAC-SHA256)\ntrue_loss, late_drop, jitter_p95,\nowd_gradient, StreamPreset (42/43/44)" .-> HostGov
```

## Workspace Architecture (`v1.2.0`)

| Crate / Directory | Responsibility |
| --- | --- |
| `crates/protocol` | `wire v3` (`0xA5`, `WIRE_FLAG_CAPABILITY_EXT = 0x80`) packet format & `ASULCTR3` feedback, session handshake salt, CRC-16-CCITT LUT, ChaCha20-Poly1305 AEAD, adaptive 0/1/2-order 16/24-bit LPC + `TAG_LPC_RED`, Opus RLD (`opus-rs 0.1.42`) + MTU-aware `OpusRedHistory::fec_slices_for_mtu`, WSOLA sequencer, 20-tap Kaiser-sinc resampler, Studio DSP (`StudioEqualizer`, `NightModeCompressor`, `BauerCrossfeedFilter`, `ChannelRoleBlender`, `AudioSnapshotRing`, `PingChimeGenerator`, `ChannelCheckGenerator`) |
| `crates/host-engine` | OS loopback & per-app capture (WASAPI / PipeWire `parec`), Dual-Tier per-transport TX fanout, `LossGovernor`, `HighLossWindowGate`, `SmartAutoProbeGate`, `CleanLinkPromoter`, `bt_10ms_gate`, manual lip-sync trim, capture pacer, UDP (Wi-Fi / USB Tethering RNDIS/NCM) & ADB fan-out, LAN discovery + WoL MAC & SMTC/MPRIS2 metadata beacons, Windows SoftAP, and `PhoneMicReceiver` (with `nnnoiseless` RNNoise + PTT gate) |
| `crates/client-engine` | UDP (Wi-Fi / USB Tethering RNDIS/NCM) & ADB TCP receiver, USB-C fast-rebind endpoint planner, adaptive jitter buffer, `LateDropCushionTracker`, `ScanShield`, `PacketTraceRing` CSV export, Opus/LPC decode (with AVX2 `i16_subframe_to_f32`), WSOLA/CELT PLC, error-relative PI clock controller, and AAudio/CPAL output |
| `crates/android-jni` | JNI entry points, AAudio output lifecycle, L/R VU & `protocol_mismatch` telemetry slots, `nativeTriggerPingChime`, `nativeExportSnapshotWav`, Now Playing/MAC bridge, hardware mic & Party Mode (`AudioPlaybackCapture`) transmitter with MTU-aware RED and per-peer `gain_db` / `±50 ms` delay trim |
| `crates/desktop-gui` | Native `egui` Studio Console v4 desktop interface (Windows & Linux) with Carbon-Obsidian Dark & Braun Warm Aluminum Light themes, live PPM meters, machined faders, Speaker Ping, Channel Check, 30s WAV replay, system tray controller, Windows VB-Cable onboarding helper, and RNNoise/PTT controls |
| `crates/cli` | `as-ultra` headless host, client, `--preset` control, `benchmark [--opus]`, and `soak` CLI |
| `crates/sim-tests` | Deterministic network emulator (loss, clumps, drift, jitter, Dolby/BT HAL bursts, mesh roam, 30% bursty loss, multi-client Group Sync simulator, `PacketTraceRing` CSV regression corpus), `ci_quality_gate`, `extreme_loss_tests`, `property_engine_invariants`, and `sim_probe` |
| `android/` | Kotlin + Jetpack Compose Android app (`v1.2.0`, `versionCode 29`, `minSdk 26`, `compileSdk 37`, `targetSdk 37`), modular Studio Obsidian / Material You UI, AAudio Exclusive MMAP + shared Dolby/BT routing, per-app `AudioPlaybackCapture`, USB-C fast-rebind handoff, `MediaStyle` lock-screen transport, Quick Settings Tile latency subtitle, per-route profile memory, Wake-on-LAN, API 35 `onTimeout()` + `ServiceSessionState`, Keystore `HostPinStore`, and `ACCESS_LOCAL_NETWORK` permission flow |

## `wire v3` Transport & Control Protocol

AudioShare Ultra uses **`wire v3`**, keeping every datagram strictly within `MAX_SAFE_UDP_PAYLOAD = 1380` bytes to prevent IP fragmentation on Wi-Fi and VLAN links.

### Audio Datagram (`WIRE_MAGIC = 0xA5`, `HEADER_LEN = 18` bytes)

- **18-Byte Big-Endian `WireHeader`:** 16 bytes of AEAD Additional Authenticated Data (AAD) followed by a 2-byte CRC-16-CCITT (polynomial `0x1021`, L1-cache 256-entry lookup table). Upgrading `fec_n1_len` and `fec_n2_len` from `u8` to **`u16`** unlocks large Opus and LPC redundancy blobs up to `MAX_OPUS_RED_BYTES = 660` bytes inside the `1380`-byte MTU (`MAX_ENCRYPTED_PAYLOAD_LEN = 1342` bytes = `1380 - 18 - 20`).
- **Capability Extension Flag (`WIRE_FLAG_CAPABILITY_EXT = 0x80`):** Bit 7 of `WireHeader.flags` is reserved and authenticated inside the 16-byte AAD for forward-compatible `v1.2+` / `v2.0` capability negotiation without breaking legacy `wire v3` header decoding.
- **Audio Subframe Quantum:** `2.5 ms` (`120` stereo frames / `240` interleaved samples at `48 kHz`):
  - Both Wired USB ADB and USB Tethering (RNDIS/NCM) use `1 sf` (`2.5 ms`, `400 pps`).
  - Standard Wi-Fi uses `2 sf` (`5.0 ms`, `200 pps`).
  - `Max Stability (2.4 GHz)`, severe-loss `Smart Auto`, and BT coexistence (`bt_10ms_gate`) use `4 sf` (`10.0 ms`, `100 pps`).
- **Legacy `wire v2` Rejection (`v2_mismatch`):** Legacy `v1.0.x` peers (`WIRE_MAGIC_V2 = 0xA4`, `CONTROL_FEEDBACK_MAGIC_V2 = b"ASULCTR2"`) are detected via `is_legacy_v2_packet` and `is_legacy_v2_feedback` and cleanly rejected without corrupting state, incrementing `legacy_v2_mismatch_packets` (`v2_mismatch` in host diagnostics and JNI telemetry slot `27`) so Desktop and Android display a dismissible upgrade banner.

### Authenticated Client Feedback (`ASULCTR3`, 48 bytes)

`ClientFeedbackPacket` (`CONTROL_FEEDBACK_MAGIC = b"ASULCTR3"`) carries a 32-byte body plus a 16-byte truncated HMAC-SHA256 tag computed over the domain **`b"ASULCTR3-MAC"`** when encryption is active:

- **Separated Loss & Network Metrics:** `fec_rate_permille` alongside `true_loss_permille` (unrecovered loss), `late_drop_permille` (arrived past playhead), `jitter_p95_us`, signed `owd_gradient_ms_x10`, and `echo_tx_timestamp_us` for RTT estimation.
- **Downstream Latency Separation:** Distinct `bluetooth_delay_ms` (genuine A2DP route) and `hardware_delay_ms` (DAC/mixer path) fields so acoustic sync and BT lip-sync guardrails never conflate routes.
- **Anti-Replay & Remote Controls:** Strictly monotonic `feedback_seq` (64-packet sliding anti-replay window), `client_volume` sync, authenticated `BYE` under PIN encryption, transport commands (`10`/`11`/`12`), codec/bitrate overrides (`20`–`21`, `30`–`34`), legacy gaming lock (`40`/`41`), and **`StreamPreset`** control commands:
  - `42` (`REQUESTED_MODE_PRESET_BALANCED`): `StreamPreset::Balanced` (`QualityProfile::SmartAuto`).
  - `43` (`REQUESTED_MODE_PRESET_GAMING`): `StreamPreset::Gaming` (`QualityProfile::LowLatencyCompressed` + 5 ms gaming lock).
  - `44` (`REQUESTED_MODE_PRESET_AUDIOPHILE`): `StreamPreset::Audiophile` (`QualityProfile::StudioLossless`).
- **Host-to-Client Stream Feel Sync (`ASULHST3`):** The host broadcasts authoritative `StreamPreset`, `QualityProfile`, and `gaming_lock` state with a monotonic sequence number so Desktop Listen and Android receivers stay in sync across host-side toggles and reconnects, with a `2500 ms` suppression window (`LEGACY_GAMING_LOCK_SUPPRESS_WINDOW`) preventing stale 2 s periodic `40`/`41` heartbeats from overwriting active presets.
- **SMTC / MPRIS2 Metadata & WoL Beacons:** Host discovery beacons advertise text Now-Playing metadata (polled from Windows SMTC / Linux MPRIS2) and the host MAC address for Wake-on-LAN, capped at `<= 255` bytes with CSV/label sanitization to preserve backward compatibility with `v1.1.1` receivers and drive Android's `MediaStyle` lock-screen transport controls.

## Codec Pipeline & Adaptive Recovery

### 1. Adaptive Lossless LPC & Native Multi-Frame Opus RLD

- **Adaptive `0/1/2`-Order LPC (`TAG_LPC_ADAPTIVE = 0x02`):** Zero-lookahead bit-exact lossless compression selecting per-channel predictor order `0`, `1`, or `2` with nibble-packed block bit-widths, automatic raw PCM16 fallback (`TAG_RAW_PCM16 = 0x00`), and true 24-bit lossless (`TAG_LPC_PCM24 = 0x03`, upper-16-bit LPC + exact 8-bit LSB plane).
- **Stateless Hybrid Exact-LPC / 9-Bit LPC-RED (`TAG_LPC_RED = 0xF2`, `MAX_LPC_RED_BYTES = 483`):** Provides stateless side-FEC (`shift=0` exact or `shift=7` 9-bit quantized) with raised-cosine boundary blending for lossless Wi-Fi resilience without stateful decoder drift.
- **Native `2.5 / 5.0 / 10.0 ms` Opus RLD (`opus-rs 0.1.42`, pure Rust):** Runs in `RestrictedLowDelay` CELT mode at `48 kHz` across `OpusFrameSize::{Ms2_5, Ms5, Ms10}` (`MAX_OPUS_SUBFRAME_BYTES = 241`, `MAX_OPUS_5MS_FRAME_BYTES = 441`, `MAX_OPUS_10MS_FRAME_BYTES = 641`), preserving `2.5 ms` encoder lookahead across all frame sizes. Every compressed payload is self-tagged (`TAG_OPUS_RLD = 0x7F` or zero-lookahead pure-Rust fallback `TAG_VBR_BFP = 0x7E`), enabling seamless mid-stream codec switches with zero receiver restart.

### 2. MTU-Aware Loss-Adaptive Opus RED & WSOLA/CELT PLC

- **MTU-Aware Loss-Adaptive Opus RED (`TAG_OPUS_RED = 0xF1`, `MAX_OPUS_RED_BYTES = 660`):** `OpusRedHistory` maintains `RED_HISTORY_SLOTS = 6` encoded packets (`[P-1]..[P-6]`, 60 ms span at 10 ms framing) packed into `WireHeader::fec_n1_len` and `fec_n2_len`. `OpusRedHistory::fec_slices_for_mtu()` (wired into both Host TX and Android Party TX) dynamically trims or drops RED slices whenever the primary payload plus overhead would exceed the `1380`-byte UDP MTU. Low-latency `2.5 / 5.0 ms` (`sf < 4`) Opus links stay at `(1, 2)`. Once `10 ms` (`sf >= 4`) framing is active, `opus_red_strides_for_link_with_bt()` adapts across 4 tiers: `(1, 2)` at `<= 12%` clean loss, `(1, 3)` at `> 12%..=20%` loss (or proactively at `<= 12%` when BT is active, `jitter_p95 >= 25 ms`, or `owd_gradient >= +10 ms`), `(1, 4)` at `> 20%..=25%` loss, and `(2, 6)` above `25%` sustained loss to decorrelate both RED copies across 5–6 packet bursts before PLC engages.
- **Sub-Sample Pitch-Interpolated WSOLA PLC & CELT PLC:** When primary and RED/FEC slots are all missing on lossless/VBR paths, `ZeroJitterSequencer` estimates fundamental pitch using cached coarse-to-fine search (`f64` energy prefix sums + parabolic sub-sample refinement, with lazy `coarse_cache` invalidation), crossfading recovery boundaries with raised-cosine windows and ramping cleanly to silence past 40 ms. On Opus paths, libopus-parity CELT PLC conceals gaps natively.

## Host & Client Resilience Engines

AudioShare Ultra separates packet-loss governance on the host from jitter, late-drop, and Wi-Fi scan absorption on the client:

### Host Resilience & Dual-Tier Fanout (`crates/host-engine`)

- **Dual-Tier Per-Transport TX Fanout:** Mixed sessions split receivers into independent **Clean/USB Lossless** and **Adaptive Wi-Fi/BT Opus** transmit tiers with zero-copy packet paths and disjoint ChaCha20-Poly1305 nonces per tier, preventing a lossy wireless peer from forcing wired USB or clean 5 GHz peers into compressed/10 ms fallback.
- **`LossGovernor`:** Governs compression entry at `SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE = 45‰` with a `12 s` base hold (`SMART_AUTO_LOSS_HOLD`), stepping down `25‰` every `500 ms` once loss clears. If loss re-arms within **`SMART_AUTO_RELEASE_REARM_WINDOW = 75 s`**, hold duration backs off `3×` up to **`90 s`** (`SMART_AUTO_MAX_HOLD_SECS`) and resets after `90 s` (`SMART_AUTO_HOLD_RESET_AFTER`) of uninterrupted clean audio—eliminating SmartAuto codec ping-pong during periodic OS Wi-Fi scans.
- **`HighLossWindowGate`:** Requires **2 consecutive `350 ms` feedback windows** (`SMART_AUTO_FEEDBACK_WINDOW`) above `120‰` (`SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE`) before escalating to 10 ms framing, unless loss hits **`SMART_AUTO_SEVERE_ESCALATION_PERMILLE = 450‰`** (immediate escalation).
- **`SmartAutoProbeGate`:** Enforces a `15 s` dwell (`SMART_AUTO_PROBE_DWELL`) before promoting back to lossless, monitors a `5 s` fast-collapse window (`SMART_AUTO_FAST_COLLAPSE_WINDOW`), and applies a `300 s` lossless lockout (`SMART_AUTO_LOSSLESS_LOCKOUT`) after 2 fast collapses (`15 s` clean survival resets the collapse counter).
- **`CleanLinkPromoter`:** Gates automatic 24-bit Studio Master promotion to wired USB links (`SMART_AUTO_24B_BLOCK_DEFAULT = true` on Wi-Fi) and demotes immediately if raw loss exceeds `5‰` (`SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE`).
- **BT Coexistence (`bt_10ms_gate`):** When a client reports genuine A2DP routing (`bluetooth_delay_ms > 0`) under loss (`>= 2%`), the host activates `bt_10ms_gate` (`bt_10ms_gate_active`), switching to 10 ms framing with `(N-1, N-3)` burst-spread RED while the client lifts its BT cushion floor (`12.0 sf` / `30 ms`) without affecting non-BT low-latency paths.
- **Phone Mic Receiver (`65532/UDP`):** Integrates pure-Rust `nnnoiseless` (48 kHz / 10 ms RNNoise denoiser) and a click-free Push-to-Talk (PTT) gate alongside `MicRumbleAndNoiseGate`.

### Client Resilience & USB-C Fast-Rebind (`crates/client-engine`)

- **USB-C Fast-Rebind Handoff:** Coordinates with Android's USB-C attach monitor and probe gate via the client endpoint planner to promote an active Wi-Fi stream to `127.0.0.1` USB ADB (`2.5 ms`)—with safe rollback on probe failure—without tearing down the `AAudio` output stream.
- **`LateDropCushionTracker`:** Zero-allocation 32-slot missed-sequence ring with wrap-safe `delta.unsigned_abs()` accounting that applies a bounded `[0.5, 1.0] sf` cushion lift when packets arrive just past the playhead, cutting late drops by 63–90% under drift and uplink congestion.
- **`ScanShield`:** Detects periodic OS Wi-Fi scan blackouts (`>= 20` empty ticks on `1 sf` or `>= 48` on `2 sf`), holds an adaptive cushion up to **`275 ms`** (`SCAN_SHIELD_MAX_SUBFRAMES = 110.0`) for **`25 s`** (`SCAN_SHIELD_HOLD`), and decays smoothly at `0.20 sf` per `500 ms` feedback window (`SCAN_SHIELD_DECAY_STEP_SUBFRAMES`) once the hold expires. Medium blackouts (`>= 400 ms`) trigger a click-free live-edge relock (`clear_skipped_playhead_slots` + `arm_declick` + `reset_clock_window`).
- **`PacketTraceRing`:** Lock-free ring buffer recording per-packet arrival timing and codec mode, exporting `seq,send_ms,arrival_ms,lost,subframes,codec_mode` CSV traces for deterministic replay in `crates/sim-tests`.

## Studio DSP, Party Mode, Clock Recovery & Diagnostics

### Studio DSP Chain (`crates/protocol`)

- **Tone, Dynamics & Spatial:** `StudioEqualizer` (3-band parametric `StereoBiquad` + Preamp), `NightModeCompressor` (dynamic range compression + soft limiter), `BauerCrossfeedFilter` (3D headphone crossfeed), `ChannelRole` / `ChannelRoleBlender` (`Stereo`, `Left`, `Right`, `Center Vocal`, `Rear Surround`), `NoiseShapedQuantizer`, and `MicRumbleAndNoiseGate` (Phone Mic path).
- **Studio Diagnostics & Room Calibration Primitives:**
  - **`AudioSnapshotRing`:** Pre-allocated `5.76 MB` rolling **30-second** stereo PCM16 WAV ring (`SNAPSHOT_DURATION_SECS = 30`, `70.5 ns/sf` hot-path push) for instant on-device replay export on Android (MediaStore) and Desktop.
  - **`PingChimeGenerator`:** Synthesizes a click-free **1 kHz** speaker-identification chime mixed directly into the output subframe for multi-phone room setup.
  - **`ChannelCheckGenerator`:** Zero-allocation per-role calibration tone generator for verifying multi-phone spatial channel assignments (`Left`, `Right`, `Center`, `Rear`).
  - **Stereo L/R VU Peak Metering:** Real-time per-channel peak levels exported to Desktop Studio Console v4 PPM meters and Android JNI telemetry slots `25–26`.
- **Party Mode Per-Peer Controls (`PartyPeerState`):** Supports per-peer `gain_db` wire volume (with unique encrypted nonces per peer) and `±50 ms` per-peer delay trim across connected Party receivers.

### Clock Drift & Resampling

Crystal oscillators on PCs and phones typically drift by ±20 to ±200 ppm. AudioShare Ultra prevents underruns and pitch wobble using:

- **Error-Relative PI Clock Loop:** Tracks windowed FIFO depth against the adaptive target, ignores single-burst HAL troughs and ±1 frame CPAL callback jitter (`abs_diff >= 120` hysteresis), and steers the resampling ratio within `±600 ppm` (up to `+1,100 ppm` sustained drain after burst stalls).
- **20-Tap Kaiser-Windowed Sinc Resampler:** Resamples between `44.1 / 48 / 96 kHz` (`SINC_TAPS = 20`, `BETA = 7.5`) with downsampling anti-aliasing biquads, input clamping to `[-1.0e6, 1.0e6]` against driver NaNs, unity-mode history flushing on pull transitions, and a lock-free `BurstDecouplerRing` with raised-cosine partial-underrun fade-in.

### Verification & CI Quality Gates

The workspace enforces deterministic audio and transport regression testing via PR CI (`.github/workflows/ci.yml`: `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --exclude audioshare-sim-tests`, and `gradle :app:compileDebugKotlin`) plus release simulation suites in `crates/sim-tests` (`ci_quality_gate`, `extreme_loss_tests`, `property_engine_invariants`, Multi-Client Group Sync simulator, and `PacketTraceRing` CSV regression corpus) covering wire v3, Wi-Fi loss/clumps, BT 2.4 GHz coexistence, mesh AP roaming, clock drift, preset switches, and click/SNR ceilings.

## Security Model

- **Key Derivation & Session Handshake Salt:** Optional pairing PINs derive a 256-bit `SessionKey` via **PBKDF2-HMAC-SHA256** (`65,536` iterations) with per-session handshake salt support and strict zero-salt MAC rejection.
- **Authenticated Encryption:** Audio datagrams use **ChaCha20-Poly1305** AEAD (RFC 8439) binding the 16-byte wire header (including `WIRE_FLAG_CAPABILITY_EXT`) as AAD so header tampering or downgrade attacks fail authentication; `ASULCTR3` control packets and PIN-encrypted `BYE` packets are authenticated with 128-bit truncated HMAC-SHA256 (`b"ASULCTR3-MAC"`). Dual-Tier TX and per-peer Party `gain_db` streams enforce disjoint nonces so keys are never reused across distinct ciphertexts.
- **Session Salt Rotation & Zeroization:** Hosts rotate a fresh random session salt every `30 minutes` (`RECOMMENDED_SALT_ROTATION_SECS`) to prevent nonce reuse across multi-hour sessions, and `SessionKey` buffers are explicitly zeroized on engine stop/exit.
- **Android Keystore PIN Storage:** `HostPinStore` encrypts saved host PINs with Android Keystore AES-GCM keys and performs automatic recovery if keystore material is invalidated.

## Android Output, Per-App Capture & Android 15–17 Hardening

- **Low-Latency Default:** Native **AAudio Exclusive MMAP** (`sharing=0, perf=12, mmap=yes`, ~4–5 ms hardware burst), automatically reclaimed after transient notification/call `AUDIOFOCUS_GAIN`.
- **Dolby Atmos & Bluetooth Compatibility:** Automatically routes through the shared mixer with `2 × burst` double-buffering when Dolby Atmos / System Effects or Bluetooth A2DP/SCO/BLE is active, resetting `LossWindow` across HAL reopens so transient stream reopens never trigger false packet-loss spikes.
- **Per-App Audio Playback Capture (Android 10+ / API 29+):** `PhoneAudioCaster` builds an `AudioPlaybackCaptureConfiguration` targeting `USAGE_MEDIA`, `USAGE_GAME`, and `USAGE_UNKNOWN` while excluding AudioShare Ultra's own UID (`excludeUid(Process.myUid())`). Selected launcher app UIDs are registered via `addMatchingUid`; an empty selection captures all eligible playback audio (subject to OS `allowAudioPlaybackCapture="false"` and DRM opt-outs).
- **Android 15 (API 35) Foreground Service & State Architecture:** `AudioEngineService` consolidates lifecycle/session state in `ServiceSessionState` (`StateFlow`), implements `Service.onTimeout()` for clean foreground-service teardown, publishes `MediaStyle` lock-screen controls, updates the Quick Settings Tile latency subtitle, and persists per-route audio profiles (Wired DAC / BT / Speaker).
- **Android 17 (`targetSdk = 37`) Local Network Permission:** Android 17 gates LAN/RFC1918 socket access behind `ACCESS_LOCAL_NETWORK`. Without this grant, UDP `sendto`/`recvfrom` on **LAN Wi-Fi** and **USB Tethering (RFC1918)** peers (`65530/UDP` audio, `65531/UDP` discovery, `65532/UDP` Phone Mic) fails with `EPERM`, whereas loopback `127.0.0.1` USB ADB reverse tunnels remain unaffected.

## Related Documentation

- **[Project Overview](../README.md)** — Feature highlights, installation, and quick downloads.
- **[Changelog](../CHANGELOG.md)** — Verified release notes for `v1.2.0` (`v1.2-dev`) and `v1.1.1`.
- **[Documentation Index](README.md)** — Full guide directory and `wire v2` / `wire v3` compatibility notes.
- **[CLI & Diagnostics Reference](cli-and-diagnostics.md)** — `as-ultra` flags, live telemetry fields, and `sim_probe` / CI gate commands.
- **[Roadmap (`v1.0.0` → `v2.0`)](ROADMAP.md)** — Shipped `v1.0.x`–`v1.2-dev` milestones and planned `v1.3` / `v2.0` work.
- **[Simulation & Quality Gate Suite](../crates/sim-tests/README.md)** — Deterministic network emulator, 12 integration suites, and trace replay workflow.
