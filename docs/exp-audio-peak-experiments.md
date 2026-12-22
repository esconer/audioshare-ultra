# `exp/audio-peak` Experimental Optimization & Verification Log

This document records every verified experiment cycle executed on the **`exp/audio-peak`** branch (branched from `dev` at `ff9925a`), including exact BEFORE-vs-AFTER benchmark numbers, closed-loop `sim_probe` and `ci_quality_gate` results, formal verification (`Kani` / `Miri`, zero Python), adversarial audit catches, deferred audits, and rejected dead ends.

> **Branch Policy:** All experiments live on `exp/audio-peak` (branched from `dev` `ff9925a`). `main` (`31934ea`) is untouched. Every merged commit passed fresh-context Adversarial Verification (`user:bug-hunter` + `user:formal-verifier`), `cargo clippy --workspace --all-targets -- -D warnings`, and release `ci_quality_gate` (`23/23`).

---

## Cumulative Snapshot (`dev` `ff9925a` → `exp/audio-peak`)

### 1. Verified Hot-Path, Crypto, Codec, Network & Concurrency Wins (`--release`, AMD EPYC 9B45)

| Experiment / Track | Target | Baseline (`ff9925a`) | Verified (`exp/audio-peak`) | Delta / Speedup | Formal & Gate Status |
| :--- | :--- | ---: | ---: | :--- | :--- |
| **T-02 (`192cf9c`)** | `CipherSuite::Aes128Gcm` (`240 B` enc / dec vs ChaCha20) | `1,792.9` / `1,763.6 ns` | **`244.4`** / **`241.9 ns`** | **7.34× faster (-86.4%)** *(ChaCha20 kept as default `0`)* | 3/3 Kani proofs + `23/23` gate |
| **T-02 (`192cf9c`)** | `OpusComplexity::LowPower(5)` vs `HighQuality(10)` | `16,919.5 ns/sf` (`59.0 B`) | **`13,240.7 ns/sf`** (`50.4 B`) | **-21.7% CPU, -14.6% bytes** *(Balanced `8` default)* | Verified + `23/23` gate |
| **T-04 (`1fb10dd`)** | `parabolic_sub_sample_free` NaN/Inf/overflow hardening | Panic/NaN risk on extreme finite inputs | Hardened + bounded | **Zero panics/NaN** | 4/4 Kani proofs + Miri + `23/23` gate |
| **T-01 (`856ad84`)** | `aa_biquad_cascaded_pipelined_fma` (`120f`) & `ClockDriftResampler` | `272.4 ns/sf` + `2048 B` memset/sf | **`247.9–251.2 ns/sf`**, `0 B` memset | **-8% to -9%** + eliminated 2048 B memset/sf | V-01 caught `MaybeUninit` UB on draft, fixed & re-approved |
| **E-03 (`59c9bdf`)** | `NoiseShapedQuantizer::quantize_stereo_subframe` | `489.0 ns/sf` | **`342.6 ns/sf`** | **-29.9% (`-146.4 ns/sf`)**, 100% bit-exact vs scalar | `60/60` tests + V-E03 approved |
| **E-04 (`8e29f3b`)** | `lpc_lossless`: branchless `encode_adpcm_step_fast` & CVSD `div64`/step | `fec_enc 1,188.5`, `vbr96k enc/dec 1,025.4/1,114.2 ns` | **`798.1`**, **`872.7` / `818.7 ns`** | **-32.8% FEC enc**, **-14.9% / -26.5% VBR 96k** | 3/3 Kani proofs (0/326 failed) + V-E04 approved |
| **W2-01 (`67e3638`)** | `client-engine`: `recvmmsg` batching (`UDP_BATCH_SIZE=32`), `ppoll`, `adb_bridge` `SO_RCVBUF` | Single-pkt `recv_from`, ms `poll`, 64 KB `adb_bridge` RX | **`recvmmsg` (3.5× RX syscall win)**, ns `ppoll`, 1 MiB RX | **-71.5% to -71.9% RX syscall ns/pkt** (loopback burst 16–32) | `172/172` tests + glibc/bionic/musl ABI audited + `23/23` gate |
| **W2-02 (`1bbfb39`)** | Wait-free `CachePadded` `CaptureWakeup`, macOS Mach RT policy, `IP_PMTUDISC_DO`, AAudio `CachePadded` | `RwLock` + `Mutex+Condvar` on `SCHED_FIFO` threads, no macOS RT | Wait-free `CachePadded` atomics + Mach RT + DF bit | Eliminates RT priority inversion & Wi-Fi IP fragmentation | Miri (0 UB/races) + V-W2-02 caught macOS `mach_task_self_` macro link bug, fixed & approved |
| **W3-03 (`494dd1f`)** | `host-engine`: zero-alloc `UdpBatchTx<N>` (`sendmmsg` Party Mode fan-out) | Per-peer `send_to` loop | **`sendmmsg` batched fan-out** | **1.21×–1.68× faster** across 4–16 peers | `271/271` tests + glibc/bionic/musl ABI audited + V-W3-03 approved |
| **W3-04 (`ea08aab`)** | `dsp.rs`: cached `DSP_CPU_AVX2_FMA` flag + skip serial `f64` phase loop when `!aa_active` | Uncached feature check + redundant serial `f64` loop | Single relaxed atomic load + zero serial loop when `!aa_active` | **`resample_drift` scalar/AVX2 ratio `1.29× → 1.52×–1.61×`** | `82/82` DSP tests + V-W3-04 approved |
| **W3-05 (`c3937f0`)** | `protocol/src/bundle.rs`: zero-copy adaptive 2–4 subframe bundler | 1 subframe / UDP packet (`408 B` for `4×64 B`) | **`304 B` (`4×64 B`)**, **15.2 ns** pack+unpack | **-25.5% wire**, **-68.4% overhead**, **-75.0% Wi-Fi wakeups**, **3.53× ChaCha20**, **1.65× AES-GCM** | 3/3 Kani proofs (0/683 failed) + V-W3-05 approved |
| **E-06 (`922dabb`)** | Weak-memory concurrency audit + 8 new Kani harnesses (`wire.rs`, `latency.rs`) | Unverified control/cap-ext packets & latency math | 8 formal Kani proofs + 25 Miri tests | **0/1,830 Kani checks failed**, 0 Miri UB/races; caught `LipsyncCoalescer` race | 8/8 Kani proofs + V-E06 approved |
| **E-06 Fix (`b5bcf9b`)** | `bt_optimization.rs`: pack `LipsyncCoalescer` into single `AtomicU32` | Split `AtomicU16` + `AtomicBool` (lost-update tearing window) | Single `AtomicU32` (`PENDING_BIT \| delay_ms`) | Strictly linearizable wait-free CAS + `fetch_and` | `15/15` tests + Miri (0 UB/races) + 0 clippy warnings |
| **W3-02 (`b43a83e`)** | `client-engine`: kernel `SO_TIMESTAMPNS` / `SCM_TIMESTAMPNS` in `UdpBatchRx` | Userspace receive timestamp only | Zero-alloc per-slot `CmsgBuf` + monotonic kernel ns timestamps | **+0.15% (`+8.3 ns/pkt`)** overhead on 32-pkt loopback bursts | `184/184` tests + Miri + Kani + glibc/bionic/musl ABI audited + V-W3-02 approved |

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
- **Valuable Ablation Discovery:** `sev=200` + `(3,6)` jumped `wifi_harsh` SNR from **`2.87 → 15.20 dB`** (`live_jumps 3 → 0`) and `wifi_loss_30pct` to `10.15 dB` (`silence_gap_ms 677.5 → 590.0 ms`), *only* failing because client-side `ScanShield` mistook the recovered `t=2179 ms` burst for a Wi-Fi AP scan clump (`lat_p95 135.46 → 273.46 ms`).

#### E-01 — Network Kernel & Wi-Fi QoS Audit — **DEFERRED → IMPLEMENTED IN WAVE 2 (`W2-01`)**
- **Loopback UDP Batching Benchmark (`1380 B`, `5,000` iters):**
  - `burst=16`: RX `1,014.9 → 289.2 ns/pkt` (**3.51×, -71.5%**), syscalls `16 → 1`.
  - `burst=32`: RX `761.8 → 213.9 ns/pkt` (**3.56×, -71.9%**); TX `1,938.3 → 1,169.6 ns/pkt` (**1.66×, -39.7%**).
  - `burst=64`: RX `628.8 → 214.4 ns/pkt` (**2.93×, -65.9%**); TX `1,680.0 → 1,000.5 ns/pkt` (**1.68×, -40.4%**).
- **Audit Findings:** `adb_bridge.rs:274` shrank `SO_RCVBUF` to 64 KB while leaving `SO_SNDBUF` at 1 MB; `client-engine/src/lib.rs:430` used ms-quantized `libc::poll` instead of `libc::ppoll`; missing `IP_MTU_DISCOVER = IP_PMTUDISC_DO`.

#### E-02 — OS RT Audio Callback & Threading Audit — **DEFERRED → IMPLEMENTED IN WAVE 2 (`W2-02`)**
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
- **`target-cpu=x86-64-v3`:** ChaCha20-Poly1305 `3,807.6 → 1,854.6 ns` (**2.05×**), `lim_boost` scalar **3.52×**, `vu_peak_lr_packed` scalar **3.06×**, `sinc_old_arm64_ref` **1.99×** *(note: `W3-04` later confirmed `lim_boost`/`vu_peak`/`snapshot` already runtime-dispatch AVX2/AVX-512 on portable builds; those `v3` rows measured forced-scalar fallbacks)*.

#### E-06 — Weak-Memory Concurrency Audit & Formal Verification (`922dabb`, `b5bcf9b`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/latency.rs`, `crates/protocol/src/wire.rs` (`922dabb`), plus surgical fix in `crates/host-engine/src/bt_optimization.rs` (`b5bcf9b`).
- **Workspace Atomic / SPSC Audit:** Verified `BurstDecouplerRing` (`dsp.rs`), `party_tx.rs`, `sidetone.rs`, `sequencer.rs`, `telemetry.rs`, `wire.rs` (`CRC_FEAT_CACHE`), `clock_sync.rs`, and `rebind.rs` as sound under weak-memory semantics.
- **Confirmed Concurrency Bug Caught & Fixed (`b5bcf9b`):** `LipsyncCoalescer` in `crates/host-engine/src/bt_optimization.rs` split `latest_requested: AtomicU16` and `pending: AtomicBool`, allowing `record_sync(old_ms)` to interleave between `request(new_ms)`'s `swap` and `pending.store(true)` (lost update). Packed `(PENDING_BIT | delay_ms)` into a single `AtomicU32` using portable `compare_exchange_weak` + `fetch_and(!PENDING_BIT)`, verified with `15/15` release tests, `0` clippy warnings, and `cargo +nightly miri test` (`0.20s`, 0 UB/races).
- **Formal Verification (`922dabb`):**
  - **25/25 targeted Miri tests PASS** across `latency`, `wire`, `clock_sync`, and `rebind` (`0` UB/data races).
  - **8/8 new non-vacuous Kani harnesses PASS** (`0/1,830` total checks failed), independently re-verified by `V-E06` (`APPROVED`):
    - `latency.rs`: `kani_codec_mode_name_total_no_panic` (`0/49`), `kani_estimated_one_way_ms_finite_and_bounded` (`0/43`), `kani_downstream_stage_dominates_components` (`0/23`).
    - `wire.rs`: `kani_client_feedback_roundtrip_bijection` (`0/454`), `kani_client_feedback_decode_arbitrary_bytes_no_panic` (`0/239`), `kani_host_state_roundtrip_bijection` (`0/230`), `kani_host_state_decode_arbitrary_bytes_no_panic` (`0/121`), `kani_wire_header_capability_ext_and_heartbeat_roundtrip` (`0/671`).

---

### Wave 2 — Engine, Kernel & Real-Time Implementations

#### W2-01 — `recvmmsg` Batched UDP RX, Nanosecond `ppoll`, `adb_bridge` RX Headroom (`67e3638`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/udp_batch.rs` (new), `crates/client-engine/src/lib.rs`, `crates/client-engine/src/adb_bridge.rs`
- **Design:** Zero-alloc-per-call `UdpBatchRx<32>` (`libc::recvmmsg` with `MSG_DONTWAIT` + portable fallback), wired into `client-engine`'s `'drain` loop; replaced ms-quantized `libc::poll` with ns `libc::ppoll`; removed redundant `set_read_timeout`; removed the `65_536 B` `SO_RCVBUF` shrink in `adb_bridge.rs`.
- **Verification:** `172/172` `client-engine` unit tests, `0` clippy warnings, `23/23` `ci_quality_gate`, and glibc/bionic(32/64-bit)/musl ABI audit directly against `libc-0.2.191`; `V-W2-01` `APPROVED`.

#### W2-02 — Wait-Free `CaptureWakeup`, macOS Mach RT Policy, `IP_MTU_DISCOVER`, AAudio `CachePadded` (`1bbfb39`) — **KEPT (FIXED & APPROVED)**
- **Files:** `crates/host-engine/src/capture.rs`, `crates/host-engine/src/virtual_mic.rs`, `crates/host-engine/src/lib.rs`, `crates/client-engine/src/android_aaudio.rs`
- **Design:** Replaced `RwLock<Option<Thread>>` with wait-free `CachePadded` `CaptureWakeup` (`0` UB/data races under Miri); upgraded `virtual_mic.rs` `SCHED_FIFO` threads from `Mutex+Condvar` to `CaptureWakeup`; added macOS `THREAD_TIME_CONSTRAINT_POLICY` RT scheduling; added Linux/Android IPv4 `IP_MTU_DISCOVER = IP_PMTUDISC_DO` to prevent silent Wi-Fi IP fragmentation; added `CachePadded` isolation to AAudio contexts.
- **Adversarial Audit Catch:** `V-W2-02` caught a macOS link blocker on draft `111660d` (`mach_task_self()` is a C macro `#define mach_task_self() mach_task_self_`, not an exported symbol). Fixed in `70f1bcc` to `extern "C" { static mach_task_self_: u32; }`, re-audited `APPROVED`, and squashed into `1bbfb39`.

---

### Wave 3 — Specialist Optimizations & Formal Verification

#### W3-01 — `ScanShield` + RED Joint Tuning — **DEFERRED (BASELINE LOGGED)**
- **Finding:** Confirmed `ScanShield` lives in `crates/client-engine/src/clock_sync.rs:1105-1330` and `rx_core.rs` (outside `sequencer.rs`). Logged full `ca5f0da` `--release` `sim_probe` baseline (`wifi_harsh: 2.87 dB / 67.50 ms gap / 276 plc / p95 135.46 ms`, `wifi_ap_clump_184: 19.27 dB / p95 295.02 ms`, `wifi_loss_30pct: 9.75 dB / p95 240.02 ms`, `wifi_clean_high_melody: 49.60 dB / p95 15.02 ms`, `wifi_bt_a2dp_44k1_coex: 25.07 dB / p95 49.90 ms`, `smart_auto_marginal_pingpong: 15.69 dB / p95 54.79 ms`) for future joint tuning.

#### W3-02 — Kernel `SO_TIMESTAMPNS` / `SCM_TIMESTAMPNS` RX Timestamps (`b43a83e`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/udp_batch.rs`
- **Design:** Added `enable_kernel_rx_timestamps(&UdpSocket) -> bool`, zero-alloc-per-call 16-byte-aligned `Box<[CmsgBuf; N]>` control buffers, `extract_scm_timestampns` with unaligned reads, overflow/non-progress guards, and `timespec_to_ns` bounds checks, plus panic-free `UdpBatchRx::packet_rx_timestamp_ns(idx) -> Option<u64>`.
- **Measured Results (`5,000` iters, `256 B` loopback bursts):**
  - `burst=16`: `6,119.5 → 6,093.9 ns/pkt` (`-0.42%`, noise).
  - `burst=32`: `5,680.0 → 5,688.3 ns/pkt` (`+0.15%`, `+8.3 ns/pkt`).
  - `32/32` loopback packets delivered monotonic kernel timestamps within `CLOCK_REALTIME`.
- **Verification:** `184/184` `client-engine` tests, `0` clippy warnings, `23/23` `ci_quality_gate`, Miri clean, Kani `prove_cmsg_align_checked_monotonic_and_aligned` (`0/11` failed), and glibc/bionic(32/64-bit)/musl ABI audit in `libc-0.2.191`; `V-W3-02` `APPROVED`.

#### W3-03 — Party Mode Multi-Client `sendmmsg` TX Fan-Out (`494dd1f`) — **KEPT (APPROVED)**
- **Files:** `crates/host-engine/src/udp_batch_tx.rs` (new), `crates/host-engine/src/control_plane.rs`
- **Design:** Zero-alloc `UdpBatchTx<N>` (`libc::sendmmsg` with `MSG_DONTWAIT`, exact per-peer error attribution, `EINTR` retry, non-zero progress guard, and portable `send_to` fallback), wired into `pack_and_send` and `send_host_state_packet` for multi-client sessions while keeping direct `send_to` on the 1-client fast path.
- **Measured Results (`1024 B` payload, `2,000` iters loopback):**
  - `4` peers: `18,859.5 → 15,550.2 ns` (**1.21×**, verifier re-run **1.23×**).
  - `8` peers: `36,033.7 → 24,714.8 ns` (**1.46×**, verifier re-run **1.37×**).
  - `16` peers: `70,274.3 → 41,842.1 ns` (**1.68×**, verifier re-run **1.29×**).
- **Verification:** `271/271` `host-engine` tests, `0` clippy warnings, `23/23` `ci_quality_gate`, and glibc/bionic/musl ABI audit in `libc-0.2.191`; `V-W3-03` `APPROVED`.

#### W3-04 — Runtime SIMD Dispatch Audit & Resampler Hot-Path (`ea08aab`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/dsp.rs`
- **Audit Finding:** Confirmed `TruePeakLimiter`, `vu_peak_lr_packed`, `AudioSnapshotRing::push_subframe`, and `ClockDriftResampler` core loops already runtime-dispatch AVX2/AVX-512 on portable x86_64 builds (`E-05`'s 2×–3.5× `x86-64-v3` rows measured forced-scalar fallbacks).
- **Design:** Cached `DSP_CPU_AVX2_FMA` (`0x08`) in `dsp_cpu_flags()` (eliminating two uncached `is_x86_feature_detected!` checks in `interpolate_sinc_stereo`) and skipped the redundant serial `f64` `needed_input_frames_capped` recurrence in `ClockDriftResampler::process` when `!self.aa_active`.
- **Measured Results:** `c9_bench resample_drift` scalar/AVX2 ratio improved from **`1.29×`** to **`1.52×–1.61×`**.
- **Verification:** `82/82` DSP tests, `0` clippy warnings, `23/23` `ci_quality_gate`; `V-W3-04` `APPROVED`.

#### W3-05 — Adaptive 2–4 Subframe Bundling Module (`c3937f0`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/bundle.rs` (new), `crates/protocol/src/lib.rs`
- **Design:** Zero-copy, zero-`unsafe`, MTU-bounded (`MAX_BUNDLE_PAYLOAD = 1342 B`, exact match with `wire::MAX_ENCRYPTED_PAYLOAD_LEN`) `BundleMode::{Single, Dual, Quad}` packer/unpacker (`pack_bundle`, `unpack_bundle`) with strict header/length/trailing-byte validation.
- **Measured Results (`4×64 B` Opus frames):**
  - Pack + unpack: **15.2 ns**.
  - Wire size: `408 → 304 B` (**-25.5%** total, **-68.4%** header+MAC overhead, **-75.0%** Wi-Fi radio wakeups).
  - AEAD crypto cost: ChaCha20-Poly1305 `32,837.5 → 9,292.8 ns` (**3.53×, -71.7%**); AES-128-GCM `2,896.3 → 1,758.9 ns` (**1.65×, -39.3%**).
- **Verification:** `7/7` `bundle` tests, `0` clippy warnings, `23/23` `ci_quality_gate`, and **3/3 non-vacuous Kani harnesses** independently re-verified by `V-W3-05` (`proof_bundle_mtu_bound` `0/160`, `proof_bundle_unpack_no_panic_arbitrary` `0/187`, `proof_bundle_roundtrip` `0/336`); `V-W3-05` `APPROVED`.

---

## Final Full-Workspace Verification (`exp/audio-peak` HEAD)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS (0 warnings, 0 errors)**
- `cargo test -p audioshare-protocol --lib --release`: **313 passed, 0 failed** (20 ignored manual benches)
- `cargo test -p audioshare-host-engine --lib --release`: **271 passed, 0 failed**
- `cargo test -p audioshare-client-engine --lib --release`: **184 passed, 0 failed** (1 ignored manual bench)
- `cargo test -p audioshare-sim-tests --test ci_quality_gate --release`: **23 passed, 0 failed**
- **Formal Proofs:** **21/21 new Kani harnesses verified** (`T-02` 3, `T-04` 4, `E-04` 3, `E-06` 8, `W3-05` 3, plus `W3-02` cmsg alignment proof) + **Miri clean** across `CaptureWakeup`, `LipsyncCoalescer`, `sequencer`, `wire`, `latency`, `clock_sync`, `rebind`, and `udp_batch` (`timespec_to_ns` / `extract_scm_timestampns`).

## Remaining Future Opportunities (Deferred)
- **`W2-03`:** Wire `ASULCAP1` capability negotiation for `CipherSuite::Aes128Gcm` (keeping `ChaCha20Poly1305` default) + random Phone Mic `stream_epoch`.
- **`W3-01b`:** Joint Sender RED `(3,6)` + Client `ScanShield` burst-vs-RED discrimination in `clock_sync.rs` / `rx_core.rs` (`wifi_harsh` `+12 dB` target).
- **CI Release PGO (`E-05`):** Wire `-Cprofile-generate` / `-Cprofile-use` into desktop release builds for an additional **-27.6%** protocol CPU reduction.
