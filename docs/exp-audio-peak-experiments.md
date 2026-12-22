# `exp/audio-peak` Experimental Optimization & Verification Log

This document records every verified experiment cycle executed on the **`exp/audio-peak`** branch (branched from `dev` at `ff9925a`), including exact BEFORE-vs-AFTER benchmark numbers, closed-loop `sim_probe` and `ci_quality_gate` results, formal verification (`Kani` / `Miri`, zero Python), adversarial audit catches, deferred audits, and rejected dead ends.

> **Branch Policy:** All experiments live on `exp/audio-peak` (branched from `dev` `ff9925a`). `main` (`31934ea`) is untouched. Every merged commit passed fresh-context Adversarial Verification (`user:bug-hunter` + `user:formal-verifier`), `cargo clippy --all-targets -- -D warnings`, and release `ci_quality_gate` (`23/23`).

---

## Cumulative Snapshot (`dev` `ff9925a` → `exp/audio-peak`)

### 1. Verified Hot-Path, Crypto, Codec & Network Wins (`--release`, AMD EPYC 9B45)

| Experiment / Track | Target | Baseline (`ff9925a`) | Verified (`exp/audio-peak`) | Delta / Speedup | Formal & Gate Status |
| :--- | :--- | ---: | ---: | :--- | :--- |
| **T-02 (`192cf9c`)** | `CipherSuite::Aes128Gcm` (`240 B` enc / dec vs ChaCha20) | `1,792.9` / `1,763.6 ns` | **`244.4`** / **`241.9 ns`** | **7.34× faster (-86.4%)** *(ChaCha20 kept as default `0`)* | 3/3 Kani proofs + `23/23` gate |
| **T-02 (`192cf9c`)** | `OpusComplexity::LowPower(5)` vs `HighQuality(10)` | `16,919.5 ns/sf` (`59.0 B`) | **`13,240.7 ns/sf`** (`50.4 B`) | **-21.7% CPU, -14.6% bytes** *(Balanced `8` default)* | Verified + `23/23` gate |
| **T-04 (`1fb10dd`)** | `parabolic_sub_sample_free` NaN/Inf/overflow hardening | Panic/NaN risk on extreme finite inputs | Hardened + bounded | **Zero panics/NaN** | 4/4 Kani proofs + Miri + `23/23` gate |
| **T-01 (`856ad84`)** | `aa_biquad_cascaded_pipelined_fma` (`120f`) & `ClockDriftResampler` | `272.4 ns/sf` + `2048 B` memset/sf | **`247.9–251.2 ns/sf`**, `0 B` memset | **-8% to -9%** + eliminated 2048 B memset/sf | V-01 caught `MaybeUninit` UB on draft, fixed & re-approved |
| **E-03 (`59c9bdf`)** | `NoiseShapedQuantizer::quantize_stereo_subframe` | `489.0 ns/sf` | **`342.6 ns/sf`** | **-29.9% (`-146.4 ns/sf`)**, 100% bit-exact vs scalar | `60/60` tests + V-E03 approved |
| **E-04 (`8e29f3b`)** | `lpc_lossless`: branchless `encode_adpcm_step_fast` & CVSD `div64`/step | `fec_enc 1,188.5`, `vbr96k enc/dec 1,025.4/1,114.2 ns` | **`798.1`**, **`872.7` / `818.7 ns`** | **-32.8% FEC enc**, **-14.9% / -26.5% VBR 96k** | 3/3 Kani proofs (0/326 failed) + V-E04 approved |
| **W2-01 (`67e3638`)** | `client-engine`: `recvmmsg` batching (`UDP_BATCH_SIZE=32`), `ppoll`, `adb_bridge` `SO_RCVBUF` | Single-pkt `recv_from`, ms `poll`, 64 KB `adb_bridge` RX | **`recvmmsg` (3.5× RX syscall win)**, ns `ppoll`, 1 MiB RX | **-71.5% to -71.9% RX syscall ns/pkt** (loopback burst 16–32) | `172/172` tests + glibc/bionic/musl ABI audited + `23/23` gate |

---

## Experiment-by-Experiment Log

### Wave 1 — Core Protocol, DSP, Sequencer & Specialist Tracks

#### T-02 — Hardware-Accelerated `AES-128-GCM` & Configurable `OpusComplexity` (`192cf9c`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/Cargo.toml`, `crates/protocol/src/crypto.rs`, `crates/protocol/src/codec.rs`
- **Design:** Kept `CipherSuite::ChaCha20Poly1305` (`0`) as the universal default fallback (optimal for ARMv8.0 / non-AES-NI devices) and added `CipherSuite::Aes128Gcm` (`1`) with domain-separated subkey derivation (`ASUL-AES128GCM-KEY-v1`). Added `OpusComplexity` tiers: `LowPower(5)`, `Balanced(8)` (default), `HighQuality(10)`.
- **Measured Results:**
  - `aes128gcm_enc_240b = 244.4 ns` / `dec = 241.9 ns` vs ChaCha20-Poly1305 `1,792.9` / `1,763.6 ns` (**7.34× faster / -86.4%** on AES-NI).
  - `OpusComplexity`: `HQ(10) = 16,919.5 ns/sf (36.30 dB, 59.0 B)`, `Balanced(8) = 16,385.5 ns/sf`, `LowPower(5) = 13,240.7 ns/sf (32.56 dB, 50.4 B)` (**-21.7% CPU, -14.6% wire bytes**). Notably, `c=2` (`22,301.2 ns/sf`) and `c=0` (`19,637.9 ns/sf`) regressed slower in `opus-rs 0.1.42` and were excluded.
- **Verification:** `3/3` non-vacuous Kani harnesses verified; fresh Adversarial Verifier (`V-02`) `APPROVED`.

#### T-04 — Sequencer Formal Hardening (`1fb10dd`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/sequencer.rs`
- **Design:** Fixed Kani-caught `NaN`/Inf/huge-finite overflow edge cases in `parabolic_sub_sample_free` and added 4 Kani harnesses + Miri-verified wraparound/RED-priority tests.
- **Reverted Sub-Experiment (Hypothesis A):** Resetting `scan_shield` inside `complete_plc_burst_resync` regressed `wifi_ap_clump_184` (`19.27 → 18.66 dB`, silence gap `1,695 → 1,705 ms`) and was reverted before commit.
- **Verification:** `4/4` Kani harnesses verified, Miri clean, `172/172` `client-engine`, `42/42` `sequencer`, `23/23` `ci_quality_gate`; `V-04` `APPROVED`.

#### T-01 — AA Biquad FMA Decoupling & `ClockDriftResampler` Zero-Memset (`856ad84`) — **KEPT (FIXED & APPROVED)**
- **Files:** `crates/protocol/src/dsp.rs`
- **Design:** Algebraic DF2T FMA decoupling in `aa_biquad_cascaded_pipelined_fma` and eliminated a 2048 B per-subframe `memset` in `ClockDriftResampler::filter_input_chunk_planar_raw`.
- **Adversarial Audit Catch:** On the first draft (`626f75b`), Adversarial Verifier `V-01` caught a `MaybeUninit` UB (`from_raw_parts_mut` over uninitialized memory). `T-01` fixed it cleanly (`592192a`), `V-01` re-audited `APPROVED`, and the fix was squashed into `856ad84`.
- **Measured Results:** `aa_biquad_120f: 272.4 → 247.9–251.2 ns/sf` (**-8% to -9%**); `resamp_48_44k1: 1,033.8 → 1,023.7 ns/sf` (eliminated 2048 B `memset`/subframe).

#### T-03 — SmartAuto RED Stride Widening `(2,6)→(3,6)` (`517dce6`) — **REJECTED (NOT MERGED)**
- **Reason for Rejection:** Widening RED stride `(2,6)→(3,6)` + jitter-gated window-1 escalation regressed `smart_auto_marginal_pingpong` (`15.69 → 13.77 dB`, `plc 55 → 111`, `rms_flickers 115 → 199`) and `wifi_harsh` `plc` (`276 → 286`) for only `+0.04 dB` noise.
- **Valuable Ablation Discovery (Queued for Wave 3):** `sev=200` + `(3,6)` jumped `wifi_harsh` SNR from **`2.87 → 15.20 dB`** (`live_jumps 3 → 0`) and `wifi_loss_30pct` to `10.15 dB` (`silence_gap_ms 677.5 → 590.0 ms`), *only* failing because client-side `ScanShield` mistook the recovered `t=2179 ms` burst for a Wi-Fi AP scan clump (`lat_p95 135.46 → 273.46 ms`).

#### E-01 — Network Kernel & Wi-Fi QoS Audit — **DEFERRED → IMPLEMENTED IN WAVE 2 (`W2-01`)**
- **Loopback UDP Batching Benchmark (`1380 B`, `5,000` iters):**
  - `burst=16`: RX `1,014.9 → 289.2 ns/pkt` (**3.51×, -71.5%**), syscalls `16 → 1`.
  - `burst=32`: RX `761.8 → 213.9 ns/pkt` (**3.56×, -71.9%**); TX `1,938.3 → 1,169.6 ns/pkt` (**1.66×, -39.7%**).
  - `burst=64`: RX `628.8 → 214.4 ns/pkt` (**2.93×, -65.9%**); TX `1,680.0 → 1,000.5 ns/pkt` (**1.68×, -40.4%**).
- **Audit Findings:** `adb_bridge.rs:274` shrank `SO_RCVBUF` to 64 KB while leaving `SO_SNDBUF` at 1 MB; `client-engine/src/lib.rs:430` used ms-quantized `libc::poll` instead of `libc::ppoll`; missing `IP_MTU_DISCOVER = IP_PMTUDISC_DO`.

#### E-02 — OS RT Audio Callback & Threading Audit — **DEFERRED → IMPLEMENTING IN WAVE 2 (`W2-02`)**
- **Audit Findings:** `CaptureWakeup` in `host-engine/src/capture.rs:32-54` used `RwLock<Option<Thread>>` + false sharing inside the RT audio callback; missing macOS `THREAD_TIME_CONSTRAINT_POLICY` in `host-engine/src/lib.rs:220-275`; `Mutex<u64> + Condvar` on `SCHED_FIFO` threads in `virtual_mic.rs:1178-1212`; false sharing in `CallbackContext`/`InputContext` in `android_aaudio.rs:184-207,763-786`.

#### E-03 — `NoiseShapedQuantizer` SIMD Recurrence Optimization (`59c9bdf`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/sync_and_eq.rs`
- **Design:** Shortened the error-recurrence critical path in `NoiseShapedQuantizer::quantize_stereo_subframe` with parallel `fmsub` + `round_ps`.
- **Reverted Sub-Experiment:** `NightModeCompressor` 2-pass/3-pass SSE/f64 splits regressed severely (`377 → 1,551–2,574 ns/sf`) and were reverted.
- **Measured Results:** `489.0 → 342.6 ns/sf` (**-29.9%**, `-146.4 ns/sf`, 100% bit-exact parity vs scalar, `60/60` tests, 0 clippy warnings); `V-E03` `APPROVED`.
- **Android NEON Note:** Do not set global `+aes,+pmull` RUSTFLAGS (causes `SIGILL` on ARMv8.0); rely on runtime `is_aarch64_feature_detected!("aes")`.

#### E-04 — Psychoacoustic / LPC Branchless ADPCM & CVSD (`8e29f3b`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/lpc_lossless.rs`
- **Design:** Flattened `encode_adpcm_step_fast` 4-level branching tree into branchless magnitude quantization + single `IMA_NEXT_STATE[idx][mag]` lookup; added `cvsd_step_update_branchless` and `div_64_trunc_i32`.
- **Measured Results:** `fec_enc_fast` `1,188.5 → 798.1 ns` (**-32.8%**); `vbr_96k encode_vbr` `1,025.4 → 872.7 ns` (**-14.9%**); `vbr_96k decode_vbr` `1,114.2 → 818.7 ns` (**-26.5%**).
- **Opus 1.5 Finding:** `opus-rs 0.1.42` has no DRED/LACE/OSCE support and disables in-band FEC for `CeltOnly` (`RestrictedLowDelay`); Wire v3 `TAG_OPUS_RED` remains the right redundancy mechanism.
- **Verification:** `3/3` Kani harnesses verified (`0/326` failed across `proof_cvsd_step_update_equiv`, `proof_div_64_trunc_equiv`, `proof_encode_adpcm_step_equiv`), `41/41` `lpc_lossless` tests, `23/23` `ci_quality_gate`; `V-E04` `APPROVED`.

#### E-05 — Compiler PGO & `target-cpu=x86-64-v3` Benchmark — **BENCHMARKED (CI PIPELINE CANDIDATE)**
- **PGO (`-Cprofile-generate` / `-Cprofile-use` trained on 5 `sim_probe` scenarios + 18 protocol benches):**
  - 18 protocol microbenches total: `9.39 s → 6.80 s` (**-27.6%**), with **100% identical `sim_probe` CSV parity**.
  - Binary size shrank: `sim_probe` `-3.2%` (`1,946,144 → 1,883,496 B`), protocol test binary `-10.6%` (`3,667,896 → 3,279,864 B`).
  - Top PGO wins: `resamp_48_44k1` **-66.5%** (2.99×), `decode_lossless_adaptive` **-60.4%** (2.53×), `vbr_enc_320_scalar` **-55.5%**, `resample_drift` **-52.4%**, `fec_dec_fast` **-50.8%**, `aead_dec_240b` **-35.6%**.
- **`target-cpu=x86-64-v3`:** ChaCha20-Poly1305 `3,807.6 → 1,854.6 ns` (**2.05×**), `lim_boost` scalar **3.52×**, `vu_peak_lr_packed` scalar **3.06×**, `sinc_old_arm64_ref` **1.99×**.

---

### Wave 2 — Engine, Kernel & Real-Time Implementations

#### W2-01 — `recvmmsg` Batched UDP RX, Nanosecond `ppoll`, `adb_bridge` RX Headroom (`67e3638`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/udp_batch.rs` (new), `crates/client-engine/src/lib.rs`, `crates/client-engine/src/adb_bridge.rs`
- **Design:**
  - Added zero-alloc-per-call `UdpBatchRx<32>` wrapping `libc::recvmmsg(..., MSG_DONTWAIT)` on Linux/Android with portable `recv_from` fallback, safe unaligned `AF_INET`/`AF_INET6` `sockaddr_storage` conversion, `MSG_TRUNC` propagation, and `EINTR` retry.
  - Wired `UdpBatchRx` into `client-engine`'s hot `'drain` loop with exact `(256 - raw_rx_drained).min(128 - packets_drained).min(32)` cap and in-place AEAD decryption.
  - Replaced ms-quantized `libc::poll` with nanosecond `libc::ppoll` in `wait_udp_readable` and removed redundant `set_read_timeout` after `set_nonblocking(true)`.
  - Removed the `65_536 B` `SO_RCVBUF` shrink in `adb_bridge.rs` so both RX and TX preserve 1 MiB headroom.
- **Verification:** `172/172` `client-engine` unit tests (including 7 new `udp_batch` tests), `0` clippy warnings, `23/23` `ci_quality_gate`, and glibc/bionic(32/64-bit)/musl ABI audit directly against `libc-0.2.191`; `V-W2-01` `APPROVED`.

---

### In-Flight / Upcoming Waves (Updated Live as Verified)
- **E-06 (Weak-Memory Concurrency & Formal Verifier):** Active (`wire.rs`, `latency.rs`, `clock_sync.rs`, `rebind.rs`).
- **W2-02 (Wait-Free `CaptureWakeup`, macOS Mach RT Policy, `IP_MTU_DISCOVER`, AAudio `CachePadded`):** Pending adversarial verification.
- **W2-03 (`ASULCAP1` `AES-128-GCM` Negotiation + Phone Mic Random `stream_epoch`):** Queued.
- **Wave 3 Specialist Experiments:**
  - **W3-01:** Joint Sender RED + Client `ScanShield` Burst Discrimination (`wifi_harsh` `+12 dB` target).
  - **W3-02:** Kernel Packet Timestamps (`SO_TIMESTAMPNS` / `SCM_TIMESTAMPNS`) for Clock-Drift PLL.
  - **W3-03:** Party Mode `sendmmsg` Multi-Client TX Fan-Out (`control_plane.rs`).
  - **W3-04:** Runtime SIMD Dispatch (`#[target_feature]`) for Remaining Scalar DSP Loops (`lim_boost`, `vu_peak_lr_packed`, `sinc`).
  - **W3-05:** Adaptive 2–4 Subframe Bundling Prototype (Battery / Wi-Fi Radio Coalescing).
  - **W3-06:** Adversarial Wire/Control-Plane Fuzz & Property Verification (`wire.rs`, `ASULCAP1`, RED).
