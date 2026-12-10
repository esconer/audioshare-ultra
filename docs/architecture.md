# Architecture & Audio Engine

AudioShare Ultra is organized as a seven-crate Rust workspace plus a native Kotlin/Jetpack Compose Android client. All real-time audio processing, packetization, cryptography, resampling, and packet-loss concealment live in Rust (`crates/protocol`, `crates/host-engine`, `crates/client-engine`).

## Workspace Architecture

| Crate / Directory | Responsibility |
| --- | --- |
| `crates/protocol` | Frozen `wire v2` packet format, CRC16 LUT, ChaCha20-Poly1305 AEAD, 16/24-bit LPC, Opus RLD (`opus-rs 0.1.42`), adaptive RED, WSOLA sequencer, Kaiser-sinc resampler, EQ/limiter/crossfeed |
| `crates/host-engine` | OS loopback & per-app capture (WASAPI / PipeWire `parec`), Smart Auto profile governor, capture pacer, UDP/ADB fan-out, LAN discovery, Windows SoftAP, and Phone Mic receiver |
| `crates/client-engine` | UDP & ADB TCP receiver, adaptive jitter buffer, Opus/LPC decode, WSOLA/CELT PLC, error-relative PI clock controller, and AAudio/CPAL output |
| `crates/android-jni` | JNI entry points, AAudio output lifecycle, hardware mic & Party Mode (`AudioPlaybackCapture`) transmitter |
| `crates/desktop-gui` | Native `egui` desktop interface (Windows & Linux) |
| `crates/cli` | `as-ultra` headless host, client, benchmark, and soak CLI |
| `crates/sim-tests` | Deterministic network emulator (loss, clumps, drift, jitter, Dolby/BT HAL bursts), `ci_quality_gate` (18 gates), and `sim_probe` |
| `android/` | Kotlin + Jetpack Compose Android app (`minSdk 26`, `targetSdk 37` in `v1.0.1`, AAudio Exclusive MMAP + shared Dolby/BT routing, per-app `AudioPlaybackCapture`, and `ACCESS_LOCAL_NETWORK` permission flow) |

## Frozen `wire v2` Protocol

All `v1.0.x` releases use `wire v2` (`WIRE_MAGIC = 0xA4`, feedback magic `ASULCTR2`), keeping datagrams within `MAX_SAFE_UDP_PAYLOAD` to avoid IP fragmentation on Wi-Fi links.

- **Audio Subframe Quantum:** `2.5 ms` (`120` stereo frames at `48 kHz`).
  - Wired USB uses `1 sf` (`2.5 ms`, `400 pps`).
  - Standard Wi-Fi uses `2 sf` (`5.0 ms`, `200 pps`).
  - `Max Stability (2.4 GHz)` and severe-loss `Smart Auto` use `4 sf` (`10.0 ms`, `100 pps`).
- **Control Feedback (`ClientFeedbackPacket`, 36 bytes):** Carries rolling FEC/loss rate (`fec_rate_permille`), separated `bluetooth_delay_ms` and `hardware_delay_ms`, volume sync, remote commands, a strictly monotonic `feedback_seq` (64-packet sliding anti-replay window), and a 128-bit truncated HMAC-SHA256 tag when encrypted.

## Codec Pipeline & Adaptive Recovery

### 1. Lossless & Compressed Backends

- **Causal 2nd-Order LPC (16-bit & 24-bit):** Zero-lookahead bit-exact lossless compression with automatic raw fallback on incompressible frames.
- **Opus RLD (`opus-rs 0.1.42`, pure Rust):** Runs in `RestrictedLowDelay` mode at `48 kHz` (`2.5 ms` frames, `2.5 ms` encoder lookahead). Every compressed subframe is self-tagged (`0x7F` for Opus RLD, `0x7E` for zero-lookahead pure-Rust VBR fallback), allowing mid-stream switching with zero receiver restart.
- **Smart Auto Probe Gate:** Monitors loss windows and enforces a 15-second dwell before promoting back to lossless, with a 5-second fast-collapse detector (`SMART_AUTO_FAST_COLLAPSE_WINDOW`) and a 300-second lockout after repeated fast collapses to prevent codec flapping.

### 2. Loss-Adaptive Opus RED & WSOLA/CELT PLC

- **Adaptive `(1, 3)` / `(1, 4)` Opus RED:** Under `OpusRld`, `OpusRedHistory` maintains a 5-slot ring of encoded packets packed into `WireHeader::fec_n1` and `fec_n2` (`TAG_OPUS_RED = 0xF1`, `<= 255 B` per slot, zero wire header change). For 4-subframe packets, constrained VBR (`set_vbr_constraint(true)`) keeps blobs under 255 bytes while loss-adaptive strides `(1, 3)` and `(1, 4)` heal up to 4 consecutive dropped Wi-Fi packets before PLC ever engages.
- **Sub-Sample Pitch-Interpolated WSOLA PLC:** When primary and RED/FEC slots are all missing on lossless/VBR paths, `ZeroJitterSequencer` estimates the fundamental pitch period with `f64` cumulative energy prefix sums and parabolic sub-sample refinement (`sample_wsola_at`), crossfading recovery transitions with raised-cosine windows and smoothly ramping to silence past 40 ms. On Opus paths, libopus-parity CELT PLC handles gaps directly.

## Clock Drift & Resampling

Crystal oscillators on PCs and phones typically drift by ±20 to ±200 ppm. AudioShare Ultra eliminates buffer underruns and audible pitch wobble using:

- **Error-Relative PI Clock Loop:** Tracks windowed FIFO depth against the adaptive target, ignores single-burst HAL troughs and ±1 frame CPAL callback jitter (`abs_diff >= 120` hysteresis), and steers resampling ratio smoothly within `±600 ppm` (up to `1,100 ppm` sustained drain after burst stalls).
- **20-Tap Kaiser-Windowed Sinc Resampler:** Resamples between `44.1 / 48 / 96 kHz` with downsampling anti-aliasing biquads (input-clamped to `[-1.0e6, 1.0e6]` to prevent NaN poisoning from driver glitches) and a lock-free `BurstDecouplerRing` (with cache-line-padded indices and click-free underrun recovery fade-in).

## Security Model

- **Key Derivation:** Optional pairing PINs derive a 256-bit `SessionKey` via **PBKDF2-HMAC-SHA256** (65,536 iterations).
- **Authenticated Encryption:** Audio datagrams use **ChaCha20-Poly1305** AEAD (RFC 8439) binding the wire header as AAD so header tampering or downgrade attacks fail authentication.
- **Session Salt Rotation & Zeroization:** Hosts rotate a fresh random session salt every 30 minutes to prevent nonce reuse across long multi-hour sessions, and `SessionKey` buffers are explicitly zeroized on `ClientEngine::stop()`, `HostEngine::stop()`, `PhoneMicReceiver::stop()`/`set_session_key()`, and `PhoneMicTransmitter` exit.

## Android Output Architecture

- **Low-Latency Default:** Native **AAudio Exclusive MMAP** (`sharing=0, perf=12, mmap=yes`, ~4–5 ms hardware burst), automatically reclaimed after transient notification/call `AUDIOFOCUS_GAIN`.
- **Dolby Atmos & Bluetooth Compatibility:** Automatically routes through the shared mixer with `2 × burst` double-buffering when **Dolby Atmos / System Effects** or **Bluetooth A2DP/SCO/BLE** is active, resetting `LossWindow` across HAL reopens so transient stream reopens never trigger false packet-loss spikes.

## Android Per-App Capture & Android 17 Networking (`v1.0.1`)

- **Per-App Audio Playback Capture (Android 10+ / API 29+):** `PhoneAudioCaster` builds an `AudioPlaybackCaptureConfiguration` targeting `USAGE_MEDIA`, `USAGE_GAME`, and `USAGE_UNKNOWN` while always excluding AudioShare Ultra's own UID (`excludeUid(Process.myUid())`) to prevent feedback loops. When the user selects one or more apps in the multi-select launcher app picker, each selected app UID is registered via `AudioPlaybackCaptureConfiguration.Builder.addMatchingUid`; an empty selection captures all eligible playback audio. Android's audio policy framework enforces per-app opt-outs (`android:allowAudioPlaybackCapture="false"`) and DRM-protected streams, which yield silence by OS design.
- **Android 17 (`targetSdk = 37`) Local Network Permission:** Android 17 gates LAN/RFC1918 socket access behind the `ACCESS_LOCAL_NETWORK` runtime permission. Without this grant, kernel UDP `sendto`/`recvfrom` operations on LAN peers (`65530/UDP` audio, `65531/UDP` discovery, `65532/UDP` Phone Mic) fail with `EPERM`, whereas loopback `127.0.0.1` ADB reverse tunnels remain unaffected.
