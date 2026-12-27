# `exp/audio-peak` Experimental Optimization & Verification Log

This document records every verified experiment cycle executed on the **`exp/audio-peak`** branch (branched from `dev` at `ff9925a`), including exact BEFORE-vs-AFTER benchmark numbers, closed-loop `sim_probe` and `ci_quality_gate` results, formal verification (`Kani` / `Miri`, zero Python), adversarial audit catches, deferred audits, and rejected dead ends.

> **Branch Policy:** All experiments live on `exp/audio-peak` (branched from `dev` `ff9925a`). `dev` (`ff9925a`) and `main` (`31934ea`) remain untouched until explicit user merge approval. Every landed commit passed fresh-context Adversarial Verification (`user:bug-hunter` + `user:formal-verifier`), `cargo clippy --workspace --all-targets -- -D warnings`, and release `ci_quality_gate` (`23/23`).

---

## Cumulative Snapshot (`dev` `ff9925a` → `exp/audio-peak`)

### 1. Verified Hot-Path, Crypto, Codec, Network, OS RT, Lip-Sync & Formal Wins (`--release`, AMD EPYC 9B45)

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
| **W4-01 (`bdddaad`)** | `ASULCAP1` `CAP_CIPHER_AES128_GCM` (`1<<4`) + `platform_has_hw_aes()` + fleet intersection | Static `LOCAL_SUPPORTED_CAPS`, no AES negotiation | Runtime HW-AES detection + mixed-fleet ChaCha20 fallback | Safe automatic AES-128-GCM eligibility without breaking legacy peers | 2/2 Kani proofs (0/30 failed) + V-W4-01 approved |
| **W4-02 (`4b7f6ff`)** | `client-engine`: live `SO_TIMESTAMPNS` RX wiring via `KernelRxClock` | Userspace `Instant::now()` only | Zero-alloc `KernelRxClock` (50 ms NTP step guard + 2 ms jitter clamp) | Removes OS wake-jitter from RX clock & jitter estimation | 2/2 Kani proofs (0/317 failed) + Miri (6/6) + V-W4-02 approved |
| **W4-03 (`f2584a7`)** | `clock_sync.rs` / `rx_core.rs`: `live_jump_scan_shield_span` (90–120 ms blind spot fix) | `wifi_harsh` SNR `2.87 dB`, `67.50 ms` gap, `3` LiveJumps | **`13.38 dB` SNR (+10.51 dB)**, **`40.00 ms` gap (-41%)**, `1` LiveJump | **-52% dropout samples**, **-52% late drops**, 100% bit-exact on all 5 other scenarios | Miri clean + `23/23` gate + V-W4-03 approved |
| **W4-04 (`765309e`)** | Runtime `HostEngine::{set_opus_complexity, opus_complexity}` + `scripts/build_pgo_release.sh` | Fixed compile-time Opus complexity, manual PGO | Change-guarded atomic complexity switching + automated PGO release script | Zero-alloc runtime switching + repeatable **-27.6%** PGO builds | `bash -n` + Miri + `23/23` gate + V-W4-04 approved |
| **W5-05 (`1a36310`)** | `protocol/src/net_qos.rs`: unified cross-platform WMM QoS / DSCP socket tagging | Inline `socket2` `set_tos`/`set_tclass_v6` | Typed `DscpClass` (`MediaCs5` `0xA0` `AC_VI` default), IPv4 `IP_TOS` + IPv6 `IPV6_TCLASS` | ECN-zero guaranteed; loopback `getsockopt` verified | Miri + `23/23` gate + V-W5-05 approved |
| **W5-01 (`388802c`)** | Live end-to-end `ASULCAP1` `AES-128-GCM` TX/RX switching (`host-engine` + `client-engine`) | ChaCha20-only TX/RX | Pre-keyed `SessionKeyPair`, dual-tier fanout, sticky `preferred_rx_suite` fallback | **7.34× faster AEAD** on capable fleets, zero Wire v3 changes, seamless mixed-fleet fallback | Tag-before-decrypt verified in crate sources + V-W5-01 approved |
| **W5-04 (`566e56c`)** | Android dynamic `dlsym` API 33+ ADPF (`APerformanceHint_*`) + callback TID + `adpf.rs` | No ADPF hooks, `Vec` alloc in `nativeGetRealtimeTids` | RAII `AdpfHintSession` (`OnceLock` `dlsym`), `CachePadded` callback TID, stack `collect_unique_tids` | Zero link-time API 33 requirement, zero JNI heap alloc | Official NDK ABI verified + Miri (5/5) + V-W5-04 approved |
| **W5-03 (`6b86b06`)** | Windows RAII `WinTimerPeriodGuard` + `desktop-gui` unfocused/minimized repaint throttling | Unpaired timer period, 60 ms unfocused & 250 ms minimized idle repaints | RAII `timeBeginPeriod(1)`/`timeEndPeriod(1)` + unfocused `60 → 250 ms` + minimized toast `0 Hz` | Lower idle/background GPU+CPU wakeups, safer Windows timer cleanup | Miri (3/3) + `112/112` GUI tests + V-W5-03 approved |
| **W5-06 (`b9b7353`)** | Hoist `UdpBatchTx<32>` (~6 KiB) out of `pack_and_send` + host `zero_alloc_hotpath` test | Per-call ~6 KiB stack init in `pack_and_send` | `THREAD_BATCH_TX` + `pack_and_send_with_batch` + `#[global_allocator]` test | Proves `(0 allocs, 0 reallocs)` across plaintext, ChaCha20, AES-128-GCM, bundles, loopback UDP | Miri + `23/23` gate + V-W5-06 approved |
| **W5-02 (`cac6b50`)** | Adaptive 2–4 subframe `bundle.rs` TX/RX wiring behind `CAP_SUBFRAME_BUNDLE` (`1<<5`) | Unwired `bundle.rs` module | Runtime `set_bundle_depth(1\|2\|4)` (default `1`), stack `SubframeBundleAccumulator`, mixed-fleet safe | Opt-in battery/Wi-Fi mode (**-75% radio wakeups**, **-25.5% wire**) with zero legacy collision | 2/2 Kani proofs (0/522 failed) + V-W5-02 approved |
| **W6-01 (`2fcaa54`)** | Localhost `127.0.0.1:19847` `/v1/lipsync` endpoint + `LipsyncSyncController` + `mpv`/VLC bridges | No external player lip-sync API | Lock-free 59-bit `AtomicLipsyncState`, 12 ms deadband / 1.5 s hold, Cinema-Sync 65 ms floor, `mpv` Lua + VLC script | Automatic **±2–5 ms** movie/video lip-sync with zero audio-thread overhead | Kani (0/227 failed) + Miri (5/5) + `bash -n` + V-W6-01 approved |
| **W6-02 (`87f9fe7`)** | Formal verification expansion (`clock_sync.rs` ScanShield + `net_qos.rs` DSCP) | Unit-tested only | 3 non-vacuous Kani proofs + 10/10 `kani::cover!` witnesses | Machine-checked overflow/NaN/bounds freedom for ScanShield & 64-point ECN-zero DSCP bijection | 3/3 Kani proofs (0/52 failed, 10/10 cover) + V-W6-02 approved |
| **W6-03 (`e4acdb4`)** | Client-engine thread-scoped `zero_alloc_rx_hotpath` proof (`#[global_allocator]`) | No steady-state client RX allocation guard | Per-thread `pthread_self()`/`GetCurrentThreadId()` `CountingAllocator` + non-vacuous canary | Proves `(0 allocs, 0 reallocs)` across Resampler, Quantizer, LPC, Bundle, AEAD, `RxCore` | V-W6-03 caught `libtest` cross-thread flake, fixed & re-approved (10/10 runs) |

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
- **Valuable Ablation Discovery:** `sev=200` + `(3,6)` jumped `wifi_harsh` SNR from **`2.87 → 15.20 dB`** (`live_jumps 3 → 0`) and `wifi_loss_30pct` to `10.15 dB` (`silence_gap_ms 677.5 → 590.0 ms`), *only* failing because client-side `ScanShield` mistook the recovered `t=2179 ms` burst for a Wi-Fi AP scan clump (`lat_p95 135.46 → 273.46 ms`). This discovery led directly to the Wave 4 **`W4-03`** fix (`f2584a7`).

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

#### E-05 — Compiler PGO & `target-cpu=x86-64-v3` Benchmark — **AUTOMATED IN WAVE 4 (`W4-04`)**
- **PGO (`-Cprofile-generate` / `-Cprofile-use` trained on 5 `sim_probe` scenarios + 18 protocol benches):**
  - 18 protocol microbenches total: `9.39 s → 6.80 s` (**-27.6%**), with **100% identical `sim_probe` CSV parity**.
  - Binary size shrank: `sim_probe` `-3.2%` (`1,946,144 → 1,883,496 B`), protocol test binary `-10.6%` (`3,667,896 → 3,279,864 B`).
  - Top PGO wins: `resamp_48_44k1` **-66.5%** (2.99×), `decode_lossless_adaptive` **-60.4%** (2.53×), `vbr_enc_320_scalar` **-55.5%**, `resample_drift` **-52.4%**, `fec_dec_fast` **-50.8%**, `aead_dec_240b` **-35.6%**.

#### E-06 — Weak-Memory Concurrency Audit & Formal Verification (`922dabb`, `b5bcf9b`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/latency.rs`, `crates/protocol/src/wire.rs` (`922dabb`), plus surgical fix in `crates/host-engine/src/bt_optimization.rs` (`b5bcf9b`).
- **Workspace Atomic / SPSC Audit:** Verified `BurstDecouplerRing` (`dsp.rs`), `party_tx.rs`, `sidetone.rs`, `sequencer.rs`, `telemetry.rs`, `wire.rs` (`CRC_FEAT_CACHE`), `clock_sync.rs`, and `rebind.rs` as sound under weak-memory semantics.
- **Confirmed Concurrency Bug Caught & Fixed (`b5bcf9b`):** `LipsyncCoalescer` in `crates/host-engine/src/bt_optimization.rs` split `latest_requested: AtomicU16` and `pending: AtomicBool`, allowing `record_sync(old_ms)` to interleave between `request(new_ms)`'s `swap` and `pending.store(true)` (lost update). Packed `(PENDING_BIT | delay_ms)` into a single `AtomicU32` using portable `compare_exchange_weak` + `fetch_and(!PENDING_BIT)`, verified with `15/15` release tests, `0` clippy warnings, and `cargo +nightly miri test` (`0.20s`, 0 UB/races).
- **Formal Verification (`922dabb`):**
  - **25/25 targeted Miri tests PASS** across `latency`, `wire`, `clock_sync`, and `rebind` (`0` UB/data races).
  - **8/8 new non-vacuous Kani harnesses PASS** (`0/1,830` total checks failed), independently re-verified by `V-E06` (`APPROVED`).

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

#### W3-01 — `ScanShield` + RED Joint Tuning — **BASELINE LOGGED → SOLVED IN WAVE 4 (`W4-03`)**
- Logged full `ca5f0da` `--release` `sim_probe` baseline (`wifi_harsh: 2.87 dB / 67.50 ms gap / 276 plc / p95 135.46 ms`, plus all 5 other scenarios).

#### W3-02 — Kernel `SO_TIMESTAMPNS` / `SCM_TIMESTAMPNS` RX Timestamps (`b43a83e`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/udp_batch.rs`
- **Design:** Added `enable_kernel_rx_timestamps(&UdpSocket) -> bool`, zero-alloc-per-call 16-byte-aligned `Box<[CmsgBuf; N]>` control buffers, `extract_scm_timestampns` with unaligned reads, overflow/non-progress guards, and `timespec_to_ns` bounds checks, plus panic-free `UdpBatchRx::packet_rx_timestamp_ns(idx) -> Option<u64>`.
- **Measured Results:** `burst=32`: `+0.15%` (`+8.3 ns/pkt`); `32/32` loopback packets delivered monotonic kernel timestamps.
- **Verification:** `184/184` `client-engine` tests, Miri clean, Kani `prove_cmsg_align_checked_monotonic_and_aligned` (`0/11` failed), `V-W3-02` `APPROVED`.

#### W3-03 — Party Mode Multi-Client `sendmmsg` TX Fan-Out (`494dd1f`) — **KEPT (APPROVED)**
- **Files:** `crates/host-engine/src/udp_batch_tx.rs` (new), `crates/host-engine/src/control_plane.rs`
- **Measured Results (`1024 B` payload, `2,000` iters loopback):** `4` peers **1.21×**, `8` peers **1.46×**, `16` peers **1.68×** (`V-W3-03` `APPROVED`).

#### W3-04 — Runtime SIMD Dispatch Audit & Resampler Hot-Path (`ea08aab`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/dsp.rs`
- **Design:** Cached `DSP_CPU_AVX2_FMA` (`0x08`) in `dsp_cpu_flags()` and skipped redundant serial `f64` recurrence when `!self.aa_active`. `resample_drift` scalar/AVX2 ratio improved from **`1.29×` → `1.52×–1.61×`** (`V-W3-04` `APPROVED`).

#### W3-05 — Adaptive 2–4 Subframe Bundling Module (`c3937f0`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/bundle.rs` (new), `crates/protocol/src/lib.rs`
- **Measured Results (`4×64 B` Opus frames):** Pack+unpack **15.2 ns**; wire size `408 → 304 B` (**-25.5%** total, **-68.4%** overhead, **-75.0%** Wi-Fi wakeups); ChaCha20 **3.53×**, AES-128-GCM **1.65×**; **3/3 Kani proofs** (`0/683` failed); `V-W3-05` `APPROVED`.

---

### Wave 4 — Live Wiring, ScanShield Breakthrough & PGO Automation

#### W4-01 — `ASULCAP1` `AES-128-GCM` Capability Negotiation (`bdddaad`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/{crypto.rs, wire.rs}`, `crates/host-engine/src/{control_plane.rs, tests.rs}`
- **Design:** Added `CAP_CIPHER_AES128_GCM` (`1 << 4`), `platform_has_hw_aes()` (zero `unsafe`: checks `aes + pclmulqdq` on `x86_64`, `aes` on `aarch64`), `local_supported_caps()`, `negotiate_cipher_suite()`, and mixed-fleet-safe `effective_batch_cipher_suite()`.
- **Verification:** `2/2` Kani proofs (`0/30` failed), `314` protocol + `272` host tests, `23/23` gate; `V-W4-01` `APPROVED`.

#### W4-02 — Live `SO_TIMESTAMPNS` Wiring via `KernelRxClock` (`4b7f6ff`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/{udp_batch.rs, lib.rs}`
- **Design:** Enabled kernel RX timestamps on UDP bind/rebind (skipping ADB TCP) and fed `packet_rx_timestamp_ns()` through zero-alloc `KernelRxClock` (`50 ms` NTP step guard + `2 ms` backward-jitter clamp + `reset()` on rebind preserving global monotonicity).
- **Verification:** `2/2` Kani proofs (`0/317` failed across `prove_kernel_rx_clock_monotonic_and_bounded` and `prove_kernel_rx_clock_reset_preserves_monotonicity`), `6/6` Miri, `190` client tests, `23/23` gate; `V-W4-02` `APPROVED`.

#### W4-03 — `ScanShield` RED-Active Burst `LiveJump` Fix (`f2584a7`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/{clock_sync.rs, rx_core.rs}`
- **Design:** Closed the 90–120 ms (`36–47 sf`) blind spot on non-BT Wi-Fi with active loss/RED via `live_jump_scan_shield_span()`: promotes `stall_span` to `SCAN_SHIELD_2SF_TRIGGER_EMPTY_TICKS` (`48 sf` / 120 ms) only when `!bt_active && last_loss_permille > 0 && pre_batch_empty_ticks >= 16 && d_max >= 36`.
- **Measured Impact on `wifi_harsh` (`smart_auto`):**
  - `tracked_snr_db`: **`2.87 → 13.38 dB` (+10.51 dB)**
  - `silence_gap_ms`: **`67.50 → 40.00 ms` (-41%)**
  - `dropout_samples`: **`3,021 → 1,464` (-52%)**, `late_dropped`: **`190 → 92` (-52%)**, `plc`: **`276 → 201` (-27%)**
  - `live_jumps`: **`3 → 1`**, `tgt_max_ms`: **`167.5 → 150.0 ms`**, `spectral_lsd_db`: **`17.379 → 13.717 dB`**
  - **Zero regression:** All 5 other `sim_probe` scenarios stayed 100% bit-exact identical.
- **Verification:** `185` client tests, Miri clean, `23/23` gate; `V-W4-03` `APPROVED`.

#### W4-04 — Runtime `OpusComplexity` Wiring & Automated PGO Script (`765309e`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/opus_codec.rs`, `crates/host-engine/src/lib.rs`, `scripts/build_pgo_release.sh`
- **Design:** Exposed `OpusComplexity::{as_u8, try_from_u8, from_u8}` and atomic `HostEngine::{set_opus_complexity, opus_complexity}` (default `Balanced`, change-guarded zero-alloc TX loop). Added `scripts/build_pgo_release.sh` with `set -euo pipefail` and `trap cleanup EXIT`.
- **Verification:** `bash -n`, `36` opus + `272` host tests, Miri clean, `23/23` gate; `V-W4-04` `APPROVED`.

---

### Wave 5 — Full Live Wiring, Platform RT, Zero-Alloc & Adaptive Bundling

#### W5-05 — Cross-Platform WMM QoS / DSCP Socket Tagging (`1a36310`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/{net_qos.rs, lib.rs}`, `crates/protocol/Cargo.toml`, `Cargo.lock`, `crates/host-engine/src/lib.rs`, `crates/client-engine/src/lib.rs`
- **Design:** Unified DSCP socket tagging into `DscpClass` (`BestEffort`, `VideoAf41`, `MediaCs5` `0xA0` `#[default]` matching existing `AC_VI` contract, `VoiceEf`) with strict ECN-zero masking (`(dscp & 0x3F) << 2`) and best-effort `IP_TOS` / `IPV6_TCLASS`.
- **Verification:** Loopback `getsockopt` readback, Miri clean, `23/23` gate; `V-W5-05` `APPROVED`.

#### W5-01 — End-to-End Live `ASULCAP1` `AES-128-GCM` TX/RX Negotiation (`388802c`) — **KEPT (APPROVED)**
- **Files:** `crates/host-engine/src/{lib.rs, tests.rs}`, `crates/client-engine/src/{lib.rs, tests.rs}`
- **Design:** Added zero-alloc pre-keyed `SessionKeyPair` / `RxSessionKeyPair` (zeroized on swap/reload/exit), dual-tier fanout (`CleanWired` on `Aes128Gcm`, mixed tiers safely on `ChaCha20Poly1305`), and sticky `preferred_rx_suite` O(1) fast path with seamless fallback — **zero Wire v3 format changes**.
- **Verification:** Verifier `V-W5-01` audited `chacha20poly1305-0.10.1` and `aes-gcm-0.10.3` crate sources directly to confirm both verify their 128-bit MAC/GHASH tag *before* modifying payload bytes; `273` host + `192` client + `23/23` gate; `V-W5-01` `APPROVED`.

#### W5-04 — Android Dynamic API 33+ ADPF & JNI Zero-Alloc (`566e56c`) — **KEPT (APPROVED)**
- **Files:** `crates/android-jni/src/{adpf.rs, lib.rs}`, `crates/client-engine/src/android_aaudio.rs`
- **Design:** Dynamic `dlsym` `OnceLock` bindings for Android API 33+ `APerformanceHint_*` (`AdpfHintSession` RAII wrapper, `Send` + `!Sync`, graceful `None` on API < 33), lock-free `CachePadded<AtomicI32>` AAudio callback TID capture, pure `adpf.rs` budgeting/deadband policy, and zero-alloc stack `collect_unique_tids` replacing `Vec` in `nativeGetRealtimeTids`.
- **Verification:** All 5 NDK C function pointer signatures verified against official `<android/performance_hint.h>` ABI; `91` JNI + `184` client + `5/5` Miri + `23/23` gate; `V-W5-04` `APPROVED`.

#### W5-03 — Windows RAII Timer Guard & Desktop GUI Idle Repaint Throttling (`6b86b06`) — **KEPT (APPROVED)**
- **Files:** `crates/host-engine/src/capture.rs`, `crates/desktop-gui/src/{state.rs, main.rs, tests.rs}`
- **Design:** Added `WinTimerPeriodGuard` (`timeBeginPeriod(1)` / `timeEndPeriod(1)` paired strictly on `TIMERR_NOERROR`), pure `duration_to_win_relative_due_time_100ns`, unfocused GUI meter throttling (`60 ms → 250 ms`), minimized idle toast suppression (`0 Hz`), and accurate minimized footer status.
- **Verification:** Miri (`3/3`), `112/112` GUI tests, `23/23` gate; `V-W5-03` `APPROVED`.

#### W5-06 — Hoisted `UdpBatchTx<32>` & Host Zero-Alloc Hotpath Test (`b9b7353`) — **KEPT (APPROVED)**
- **Files:** `crates/host-engine/src/{control_plane.rs, tests.rs}`, `crates/host-engine/tests/zero_alloc_hotpath.rs` (new)
- **Design:** Hoisted ~6 KiB `UdpBatchTx<32>` into `THREAD_BATCH_TX` (`try_borrow_mut()` with safe fallback) + `pack_and_send_with_batch` for zero-TLS reuse; added dedicated `#[global_allocator]` `zero_alloc_hotpath` integration test proving `(0 allocs, 0 reallocs)` across plaintext, ChaCha20, AES-128-GCM, 2/4-subframe bundles, and loopback UDP.
- **Verification:** Miri clean, `zero_alloc_hotpath` pass, `23/23` gate; `V-W5-06` `APPROVED`.

#### W5-02 — Adaptive 2–4 Subframe Bundling Wiring (`cac6b50`) — **KEPT (APPROVED)**
- **Files:** `crates/protocol/src/{wire.rs, bundle.rs}`, `crates/host-engine/src/{lib.rs, tests.rs}`, `crates/client-engine/src/{lib.rs, tests.rs}`
- **Design:** Added `CAP_SUBFRAME_BUNDLE = 1 << 5`, stack-allocated `SubframeBundleAccumulator` (flushing on full, mode/seq discontinuity, MTU, or timeout), runtime `HostEngine::{set_bundle_depth, bundle_depth}` (`1 | 2 | 4`, default `1` = off) with mixed-fleet fallback, and zero-alloc `unpack_primary_subframes` on client RX (verified collision-free with legacy `[u16 BE len]` framing since `MAX_SAFE_UDP_PAYLOAD = 1380` restricts `prim[0]` to `0x00..=0x05`, never `0xB3`).
- **Verification:** `2/2` Kani proofs (`0/522` failed), `320` protocol + `275` host + `193` client + `23/23` gate; `V-W5-02` `APPROVED`.

---

### Wave 6 — Live Lip-Sync Sync Endpoint, Formal Expansion & Client Zero-Alloc Proof

#### W6-01 — Live Media Lip-Sync Localhost Endpoint & Player Bridges (`2fcaa54`) — **KEPT (APPROVED)**
- **Files:** `crates/host-engine/src/{lipsync_sync.rs, lib.rs}`, `scripts/mpv-audioshare-sync.lua`, `scripts/vlc-audioshare-sync.sh`
- **Design:** Built lock-free 59-bit `AtomicLipsyncState`, hysteretic `LipsyncSyncController` (12 ms deadband, 1.5 s hold, immediate snap on stream stop / BT flip / ScanShield arm), `CinemaSyncState` (65 ms buffer floor coupling when a player heartbeats within 5 s), and strict `127.0.0.1:19847` `LipsyncSyncServer` (`GET /v1/lipsync`, 200 ms slowloris read/write timeouts, 1024 B bounded stack read, RAII loopback-waker `Drop`). Added zero-Python `mpv` Lua script and VLC HTTP bridge script.
- **Verification:** `bash -n`, `6/6` tests (incl. loopback HTTP + `Drop`), `5/5` Miri, Kani `kani_lipsync_controller_bounds_and_stop` (`0/227` failed), `23/23` gate; `V-W6-01` `APPROVED`.

#### W6-02 — Formal Verification Expansion (`87f9fe7`) — **KEPT (APPROVED)**
- **Files:** `crates/client-engine/src/clock_sync.rs`, `crates/protocol/src/net_qos.rs`
- **Design:** Added 3 non-vacuous Kani harnesses with 10/10 `kani::cover!` witnesses: `kani_live_jump_scan_shield_span_safety_and_gating` (`0/28`), `kani_scan_shield_bounded_cushion` (`0/3`, verifying finite `[12.0, 110.0]` and NaN recovery), and `kani_dscp_to_tos_byte_ecn_zero_and_bijection` (`0/21`, all 64 RFC 2474 codepoints).
- **Verification:** `3/3` Kani proofs (`0/52` failed, `10/10` cover satisfied), `23/23` gate; `V-W6-02` `APPROVED`.

#### W6-03 — Client-Engine Thread-Scoped Zero-Alloc RX & DSP Proof (`e4acdb4`) — **KEPT (FIXED & APPROVED)**
- **Files:** `crates/client-engine/tests/zero_alloc_rx_hotpath.rs` (new)
- **Adversarial Audit Catch:** `V-W6-03` rejected both initial drafts (`60af34ce` and `54d381b`) after catching real cross-thread `libtest` runner allocation pollution (`2/5` release runs failed with `(4, 0)`). Fixed in `b4d5ec3` using a lock-free, TLS-free, allocation-free `TRACKED_THREAD` filter (`pthread_self()` on Unix / `GetCurrentThreadId()` on Windows) + non-vacuous `black_box(Box::new(1u64))` canary, then re-verified **10/10 consecutive release runs (`0.02s` each)**; `V-W6-03` `APPROVED`.

---

## Final Full-Workspace Verification (`exp/audio-peak` HEAD)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS (0 warnings, 0 errors)**
- `cargo test -p audioshare-protocol --lib --release`: **320 passed, 0 failed** (20 ignored manual benches)
- `cargo test -p audioshare-host-engine --lib --release`: **285 passed, 0 failed**
- `cargo test -p audioshare-host-engine --test zero_alloc_hotpath --release`: **1 passed, 0 failed** (`0.02s`)
- `cargo test -p audioshare-client-engine --lib --release`: **193 passed, 0 failed** (1 ignored manual bench)
- `cargo test -p audioshare-client-engine --test zero_alloc_rx_hotpath --release`: **1 passed, 0 failed** (`0.02s`)
- `cargo test -p audioshare-android-jni --lib --release`: **91 passed, 0 failed**
- `cargo test -p audioshare-desktop-gui --bins --release`: **112 passed, 0 failed**
- `cargo test -p audioshare-sim-tests --test ci_quality_gate --release`: **23 passed, 0 failed** (`9.66s`)
- **Total:** **1,026 passed, 0 failed, 0 clippy warnings**
- **Formal Proofs:** **31/31 Kani formal verification harnesses verified (0 failures)** across `protocol`, `host-engine`, and `client-engine`, plus **Miri clean** across all pure and `unsafe` concurrency/FFI/DSP targets (zero Python anywhere).

---

### Wave 7 — Practical Power, Web Listener, Phone Mic & Polyphase Sinc Experiments (`N1–N6`) + New Simulation Suites (`S1–S3`)

All Wave 7 experiments ran via isolated Git worktrees on `exp/audio-peak` (base `5873c16`, keeping `dev` `ff9925a` and `main` `31934ea` untouched), with independent fresh-context Adversarial Verifier audits (`user:bug-hunter` + `user:formal-verifier`), Kani formal proofs, Miri UB checks, and zero Python anywhere.

#### Summary Table (`5873c16` → `bad1ee4`)

| ID / Commit | Experiment | BEFORE (`5873c16`) | AFTER (`exp/audio-peak`) | Measured Impact | Formal & Audit Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **N1 (`c939bc1`)** | Phone Mic Mute/Silence DTX + `DscpClass::VoiceEf` (`AC_VO`) | Hardware mic streamed continuously at `200 pps` (Wi-Fi) / `400 pps` (USB); untagged UDP | Pure zero-alloc `HwMicDtxState` (immediate mute DTX, `1.5 s / 600 sf` hangover, `200 ms` `SilenceHeartbeat`, instant wake) + `VoiceEf` (`0xB8`) | Mute/silence: **-97.5%** Wi-Fi (`5 pps`), **-98.75%** USB (`5 pps`); 60 s call (`S3`): **~50%** fewer packets, `0` clipped onsets | Kani `0/97` (4/4 covers) + Miri `2/2` + `APPROVED` |
| **N2 (`3c47640`)** | `WebListenerHub` 10 ms batching + 4:1 IMA-ADPCM + `AudioWorklet` | `400 msg/s` raw PCM16 LE (`1,536.0 kbps`, `1,920 B / 10 ms`), `AudioBufferSourceNode` only | `100 msg/s` 10 ms batch + self-contained `0xA5` IMA-ADPCM (`490 B / 10 ms`) + Blob `AudioWorklet` ring buffer (auto HTTP fallback) | **4.0× fewer WS msgs (-75.0%)**, **-74.48% bandwidth** (`1,536 → 392 kbps`) | Kani `2/2` (`0/489`, `0/121`) + Miri `4/4` + JS/Rust bit-exact parity + `APPROVED` |
| **N3 (`238fe33`, `86070ad`)** | Context-aware bundling, Party `LowPower` Opus, Android idle-DTX/USB power | Dormant `bundle_depth`/`opus_complexity`; Android held Wi-Fi locks on USB/DTX silence | Auto `bundle_depth` (`4` cinema / `2` BT A2DP, gated on `CAP_SUBFRAME_BUNDLE`), `LowPower` Opus on `>=3` peers, USB/loopback & idle-DTX lock relaxation with `2 s` resume wake | Zero-alloc policy + tightened `2 s` resume wake fix from adversarial audit | Kani `2/2` (`0/21`, `0/6`) + `zero_alloc_hotpath` + `APPROVED` *(Kotlin static)* |
| **N5 (`67549b3`)** | Instant Phone Mic reconnects via CSPRNG `stream_epoch` | Fixed `stream_id = 0` collided with `ReplayWindow` on `<1.5 s` reconnects | Non-zero CSPRNG `stream_epoch` (`1..=255`) in `WireHeader::stream_id`, checked **strictly after AEAD** | Eliminates up to **`5,000 ms` outage** (`1,000–2,000` dropped pkts) on `<1.5 s` toggle | Kani `0/76` + Miri `2/2` + AEAD ordering verified + `APPROVED` |
| **N6 (`2d3c053`, `5af9919`)** | Polyphase sinc resampler table + SIMD 4-frame kernel (`dsp.rs`) | `resamp_48_44k1=1,732.9`, `sinc_simd=1,450.0`, `resample_drift=1,355.2 ns` | Cycle 2: `SINC_PHASES=128` (`10.3 KB` L1d-fit), AVX2+FMA-first dispatch, 4-frame batch, merged L/R reduction, `ratio` NaN/neg guard | **`resamp_48_44k1`: 1,202.7 ns (-30.60%, 1.44×)**; **`sinc_simd`: 930.3 ns (-35.84%, 1.56×)**; **`resample_drift`: 921.4 ns (-32.01%, 1.47×)** | Cycle 1 rejected & fixed; Kani `2/2` (`0/21`, `0/24`) + Miri `3/3` + `APPROVED` |
| **N4 (`bad1ee4`)** | Lock-free PC speaker-bleed sidechain ducker (`virtual_mic.rs`) | No far-end speaker bleed ducking for open-speaker Phone Mic calls | Lock-free `AtomicU32` RMS + `100 ms` stale decay from `realtime_tx_loop`; opt-in `SpeakerBleedDucker` (`-15 dB` default, `12..=18 dB` clamped, `5 ms` attack/release, default `false`) | **`-15 dB` bleed attenuation** during silence with `<10 ms` speech release, `0` headphone regression | Kani `0/88` (non-vacuous) + Miri `4/4` + `zero_alloc_hotpath` + `APPROVED` |

#### Adversarial Audit Catches Resolved in Wave 7
- **N6 Cycle 1 (`8349986`) → `REJECTED_REGRESSION` → Fixed in `5af9919`:** Verifier caught `+27.8%` / `+28.0%` regression on `resamp_48_44k1` and `sinc_resampler_simd` (`SINC_PHASES=256` L1d bloat + build-lock contention), unclamped `ratio < 0.0` / `NaN` in the 4-frame batched loop, and a tautological `verify_sinc_window_slice_bounds` Kani harness. Cycle 2 reverted `SINC_PHASES` to `128`, added the `ratio.is_finite() && ratio >= 0.0` guard, dropped the tautological harness, and re-verified 30.6%–35.8% speedups.
- **N3 (`d6004fe`) → Tightened in `86070ad`:** Verifier noted a `15 s` Wi-Fi lock re-acquisition lag when audio resumed after idle-DTX relaxation. Tightened `silenceWatchdogRunnable` to poll every `2 s` while relaxed and named all cadence constants.

#### New Simulation Suites (`S1–S3`) & Measured Design Thresholds
- **S1 (`883d480`) — `crates/sim-tests/tests/exp_bundled_loss_sims.rs`:** Bundled-packet loss blast radius (`depth = 1 | 2 | 4`) across 0–30% loss.
  - At `moderate_5pct`, `depth=4` crosses `20.0 ms` severe bursts (`17`, `5.8%`) while `depth=1/2` stay at `0`. At `harsh_10pct_burst`, `depth=4` turns `100%` of bursts into `>=20 ms` dropouts (`max_gap = 190.0 ms`; `500.0 ms` at 30% GE).
  - **Takeaway for N3:** Auto-fallback to `depth = 1` at `>= 4.5%–5%` sustained loss; re-enable at `<= 1.5%`.
- **S2 (`8b3fe1e`) — `crates/sim-tests/tests/exp_lipsync_drift_sims.rs`:** `LipsyncSyncController` drift stability.
  - `wifi_clean_jitter`: `0` visible updates (`8 ms` max err). `wifi_bt_a2dp_coex`: `0` visible updates (`24 ms` max err, `1500 ms` hold absorbs ±18 ms bursts). `wifi_ramp190`: `6` updates (`20 ms` recovery). `bt_flip_and_stop`: `0 ms` snap error/recovery.
- **S3 (`4b2562f`) — `crates/sim-tests/tests/exp_phone_mic_uplink_sims.rs`:** 60 s Phone Mic voice call (`35%` speech / `50%` silence / `15%` muted).
  - **N1 DTX:** `12,000 → 6,055` pkts on Wi-Fi (**49.5% saved**), `24,000 → 11,955` pkts on USB (**50.2% saved**), `0` clipped speech onsets.
  - **N5 Reconnect:** `<1,500 ms` restart drops `1,000` Wi-Fi / `2,000` USB pkts (`5,000.0 ms` outage) before N5 vs **`0`** with `stream_epoch`.
  - **N4 Bleed:** Gate Auto alone attenuates `-24 dBFS` bleed by only `0.49 dB`; adding `-15 dB / 5 ms` sidechain ducking gives **`15.49 dB`** attenuation with **`4.38 ms` attack / `7.88 ms` release**.

#### Final Wave 7 Workspace Gate (`exp/audio-peak` @ `bad1ee4`)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS (0 warnings, 0 errors)**
- `cargo test -p audioshare-protocol --lib --release`: **330 passed, 0 failed** (20 ignored benches)
- `cargo test -p audioshare-host-engine --lib --release`: **299 passed, 0 failed**
- `cargo test -p audioshare-host-engine --test zero_alloc_hotpath --release`: **1 passed, 0 failed** (`0.02s`)
- `cargo test -p audioshare-client-engine --lib --release`: **193 passed, 0 failed** (1 ignored bench)
- `cargo test -p audioshare-client-engine --test zero_alloc_rx_hotpath --release`: **1 passed, 0 failed** (`0.03s`)
- `cargo test -p audioshare-android-jni --lib --release`: **97 passed, 0 failed**
- `cargo test -p audioshare-desktop-gui --bins --release`: **122 passed, 0 failed**
- `cargo test -p audioshare-sim-tests --test ci_quality_gate --release`: **23 passed, 0 failed** (`9.76s`; `resampler_unity=36.0 ns`, `crc16=2.7 ns`, `wsola_plc=207.7 ns`, `encode_lossless=94.8 ns`)
- `cargo test -p audioshare-sim-tests --test exp_bundled_loss_sims --release`: **1 passed, 0 failed** (`1.04s`)
- `cargo test -p audioshare-sim-tests --test exp_lipsync_drift_sims --release`: **1 passed, 0 failed** (`0.00s`)
- `cargo test -p audioshare-sim-tests --test exp_phone_mic_uplink_sims --release`: **3 passed, 0 failed** (`0.01s`)
- **Total:** **1,071 passed, 0 failed, 0 clippy warnings** (plus Android Kotlin files verified statically; no local Gradle/Android SDK in VM).

### Wave 8 — Max Practical Wins Pass (`W8-1`–`W8-5`, `exp/audio-peak`)

All five experiments were implemented in isolated git worktrees, audited independently by fresh-context Adversarial Verifiers (plus Kani/Miri where applicable), cherry-picked onto `exp/audio-peak` (`dab0fa7` → `2971f86`), and verified with zero regressions. **`dev` and `main` remain untouched.**

| ID | Commit | Summary & Key Files | Verified BEFORE → AFTER | Formal / Audit Gate |
| --- | --- | --- | --- | --- |
| **W8-1** | `dab0fa7` | Loss-gated bundling hysteresis (`>= 45‰` disable → `depth = 1`, `<= 15‰` re-enable, hold in `16..=44‰`) in `host-engine/src/lib.rs` reading lock-free `max_client_true_loss_permille` (skips `clients.lock()` when tripped); wired live `HostEngine::set_cinema_sync_active` from `lipsync_state` / `VlcHttpBridge::is_connected` in `desktop-gui/src/main.rs` | Unwired Cinema Sync + un-gated `depth = 4` bursts (`20–190 ms` gaps at 5–10% loss) → live edge-triggered Cinema Sync flag + automatic fallback to `depth = 1` on harsh Wi-Fi | **APPROVED**; Kani `prove_bundle_loss_gate_hysteresis_and_depth_cap`: **`0 of 7 failed`**; `zero_alloc_hotpath`: PASS |
| **W8-2** | `b8f4d47` | Opt-in `Speaker-Bleed Ducking` toggle + config persistence (`phone_rx_speaker_bleed_ducking`, default `false`) inside `Advanced Mic Processing` drawer (`desktop-gui/src/{main,settings,os_worker,host_views,tests}.rs`), gated on `VirtualMicForCalls` with `"Bleed Duck"` summary pill | Engine-only ducker (no UI) → persistent desktop toggle synced on start/restart; legacy configs default `false` | **APPROVED** (0 blocking; 2 low maintenance notes on redundant `remote_config_gen` pull and inline pill helper) |
| **W8-3** | `dd39684` | Collision-free consecutive Phone Mic `stream_epoch` (`LAST_MIC_STREAM_EPOCH: AtomicU8` + bijective `next_unique_stream_epoch` via `try_update`) in `android-jni/src/{party_tx,tests}.rs` | `1/255` (`~0.39%`) consecutive-restart collision fallback to 1.5 s idle reset → **`0%`** consecutive collisions (exhaustive `65,536` pairs tested) | **APPROVED**; Kani `kani_next_unique_stream_epoch`: **`0 of 9 failed` (`6/6` covers)**; Miri: PASS |
| **W8-4** | `f13c493` | Deep-cushion backlog trim tightening (`DEEP_CUSHION_TRIM_THRESHOLD_SUBFRAMES = 48.0`, margin `(pkt + 2.0).clamp(4.0, 6.0).max(hal_burst_sf + 1.0)`, `trigger_extra = 2.0`) + `rx_silence`-gated `scan_shield` escalation in `client-engine/src/{clock_sync,rx_core}.rs` | **`wifi_loss_30pct`:** `tgt_max` `275.0 → 175.0 ms` (**`-100.0 ms`**), `p50/p95/p99/max` `239.54/240.02/249.10/249.12 → 197.52 ms` (**`-42.0 to -51.6 ms`**), `plc` `916 (130/786) → 892 (146/746)` (**`-40` gap PLC**), `silence_gaps` `677.5 → 637.5 ms`, `SNR` `+0.30 dB`, `SegMinSNR` `+3.17 dB`. **`wifi_harsh_smart_auto_music_like`:** `p95/tail_p50` `180.35/180.29 → 167.85/167.79 ms` (**`-12.50 ms`**), `TrackedSNR` `+0.22 dB`. **`wifi_ap_clump_184`:** `p50/p95/p99/max` **`-5.00 ms`**. **`wifi_bt_a2dp_coex_torture` & `wifi_mesh_roaming_blackout`:** identical. All 5: `0` xruns, `0/0` clicks, `0` clipped | Audited directly; `zero_alloc_rx_hotpath`: PASS; `ci_quality_gate`: 23/23 PASS *(minor non-blocking doc comment typo: `36 sf` vs `48.0 sf` constant)* |
| **W8-5** | `1c316a0`, `2971f86` | Cycle 1 (`40bcff7` / `1c316a0`) was **`REJECTED_REGRESSION`** by independent A/B verifier (`soft_limit_quiet` `-28.1%`, but `soft_limit_hot` **`+10.3% to +18.8%`** from resetting `i = 0`). Cycle 2 (`71949d9` / `2971f86`) breaks early in AVX-512F/AVX2 read-only scan and resumes limiting at failing index `i`; tightened exact `to_bits()` assertions | `soft_limit_quiet`: `16.0 → 14.9 ns` (**`-6.9%`**, zero dirty writebacks). `soft_limit_hot`: `78.4` (C1) → **`67.6 ns`** (C2, regression eliminated vs `66.0–67.2 ns` baseline) | Cycle 1 **`REJECTED_REGRESSION`** → Cycle 2 fixed + `331/331` tests & `clippy -D warnings` clean; Miri PASS on `w8_5_soft_limit_post_resample_bit_exact_and_edges` |

#### Final Wave 8 Workspace Gate (`exp/audio-peak` @ `2971f86`)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS (0 warnings, 0 errors)**
- `cargo test --release -p audioshare-protocol --lib`: **331 passed, 0 failed** (20 ignored benches)
- `cargo test --release -p audioshare-host-engine --lib`: **300 passed, 0 failed** (`299/300` parallel + `test_web_listener_tcp_loopback_http_ws_and_pcm16_frame` `1/1` single-threaded after transient `EINTR`)
- `cargo test --release -p audioshare-host-engine --test zero_alloc_hotpath`: **1 passed, 0 failed** (`0.02s`)
- `cargo test --release -p audioshare-client-engine --lib`: **195 passed, 0 failed** (1 ignored bench)
- `cargo test --release -p audioshare-client-engine --test zero_alloc_rx_hotpath`: **1 passed, 0 failed** (`0.03s`)
- `cargo test --release -p audioshare-android-jni --lib`: **99 passed, 0 failed**
- `cargo test --release -p audioshare-desktop-gui --bins`: **122 passed, 0 failed**
- `cargo test --release -p audioshare-sim-tests --test ci_quality_gate -- --nocapture --test-threads=1`: **23 passed, 0 failed** (`18.85s`; `resampler_unity=36.6 ns`, `crc16=2.4 ns`, `wsola_plc=169.2 ns`, `encode_lossless=96.0 ns`)
- `cargo test --release -p audioshare-sim-tests --test exp_bundled_loss_sims`: **1 passed, 0 failed** (`1.00s`)
- `cargo test --release -p audioshare-sim-tests --test exp_lipsync_drift_sims`: **1 passed, 0 failed** (`0.00s`)
- `cargo test --release -p audioshare-sim-tests --test exp_phone_mic_uplink_sims`: **3 passed, 0 failed** (`0.01s`)
- **Total:** **1,077 passed, 0 failed, 0 clippy warnings** (plus Android Kotlin files remain static-only; no local Gradle/Android SDK in VM).

---

### Wave 9 — USB Clean 10 ms Floor & Full-Repo Bug Hunt (Waves 1 & 2)

#### W9-1 — Clean USB 10 ms Floor & ADB TCP Hardening (`2f2ceab`, `e4a29b9`) — **KEPT (APPROVED)**
- **Design:** Tightened clean USB floor from `15.02 ms` to `10.02 ms` (`4.0 sf`) with one-way `usb_clean_boot` latch to prevent mid-stream clock-drift slew on lossless USB, preserving both USB ADB TCP and USB Tethering UDP transports.
- **Measured `sim_probe --transport usb_clean --secs 12`:** `p50=p95=p99=max=10.02 ms`, `ppm=0`, `SNR=55.04 dB`, `TrackedSNR=60.67 dB`, `clicks=0/0`, `xruns=0`.

#### Bug Hunt Wave 1 — Diff Audit (`ff9925a..e4a29b9`) (`7393150..d49bb88`) — **15 CONFIRMED FIXED (APPROVED)**
- 10 parallel Finders → 20 candidates → 8 independent fresh-context Confirmers → **15 `CONFIRMED_BUG`**, 3 `FALSE_POSITIVE`, 1 `HYPOTHESIS`.
- Fixed across 5 audited commits (`7393150`, `3abec62`, `83c4cb0`, `4662ace`, `d49bb88`), verified with Kani (`0/60`, `0/82`), Miri Stacked Borrows (`0 UB`), and 3 independent Adversarial Verifiers (`5/5 APPROVED`).

#### Bug Hunt Wave 2 — Full-Repo Audit (`d49bb88`) (`5a857b8..88dd750`) — **11 CONFIRMED FIXED (APPROVED)**
- 10 parallel Finders (2 subsystems clean: Protocol Audio/DSP and Desktop GUI) → 20 candidates → 9 independent fresh-context Confirmers → **11 `CONFIRMED_BUG`** (1 P1, 3 P2, 7 P3), **9 `FALSE_POSITIVE`** rejected.
- Fixed across 5 commits, audited by an independent fresh-context Fix Auditor (`APPROVED`):
  - `5a857b8` (`client-engine`): `W2-H3-1` (P1) bounded direct-UDP USB route-error failover retries/cooldown via `should_trigger_usb_route_error_failover` + `usb_failover_exhausted`; `W2-H3-3` (P3) gated Android AAudio reopen lifecycle via `should_run_output_reopen_lifecycle`.
  - `d60cfdc` (`host-engine`): `W2-H5-1` (P2) bounded `pa_simple_read` fallback via `PulseSimpleInFlightGuard` and restored `capture_nonblocking` on exit; `W2-H5-2` (P2) bounded all 4 Linux lipsync `pactl`/`pw-cli` calls with 1 s timeout, C locale, and 256 KiB sinks cap; `W2-H5-3` (P3) removed `alsa.card` fallback in `parse_sink_info`.
  - `2f2f477` (`host-engine`): `W2-H5-4` (P3) rejected PID 0 in Windows isolation (`validate_windows_isolation_pid` + tasklist filter); `W2-H5-5` (P3) added `active_t` Acquire guards before WASAPI `Initialize`/`Start`; `W2-H6-1` (P3) tracked and joined ADB session threads in `AdbUsbWatcher::drop`.
  - `c63b608` (`host-engine`): `W2-H7-1` (P2) closed `web_listener` `handle_connection` vs `stop_locked` TOCTOU race under `clients.lock()`; `W2-H7-2` (P3) required `\r\n\r\n` terminator in `lipsync_sync::handle_client`.
  - `88dd750` (`android-jni`): `W2-H8-1` (P3) added `SidetoneProcessor::process_frame_into` to avoid dead internal ring writes in the RT mic TX loop.
- **Verification:** `cargo clippy --workspace --all-targets -- -D warnings` (0 warnings); unit & integration suites green (`android-jni` 100/100, `cli` 36/36, `client-engine` 202+1/203, `desktop-gui` 124/124, `host-engine` 312+1/313, `protocol` 346/346, `sim-tests` integration 106/106, `sim_probe --transport usb_clean` `10.02 ms` / `0 ppm` / `60.67 dB`). Pre-existing `sim-tests --lib` `wifi_loss_30pct_all_codecs_zero_click_and_bounded_resilience` (`trims=5, jumps=1`, untouched by Wave 2) noted separately.
---

### Wave 10 & Final `exp/audio-peak` Hardening (`0ef0dfd` → `4cac7d7`)

- **Phone Mic Uplink Overhaul (`0ef0dfd`, `15826ab`):** Switched Android capture to `AAUDIO_INPUT_PRESET_VOICE_RECOGNITION` (`preset = 6`), added `0..+24 dB` pre-RNNoise `MicInputGainSmoother` + soft-knee limiter, and expanded `exp_phone_mic_uplink_sims` to `4` integration tests.
- **RX Hardening & Tier-Upgrading PLL Freeze (`7c31f60`, `918184a`):** Eliminated `usb_coalesce_stall` xruns and `wifi_track_switch_short_gap` major clicks; added tier-upgrading `150/600 ms` PLL freeze to prevent drift-estimator corruption during transient stalls.
- **Final Bug Fixes (`4cac7d7`):** Fixed confirmed bugs `B1`, `B2`, and `B4` with dedicated unit regression tests, verified with `0` clippy warnings and Android cross-check pass.

#### Final 3-Way Cross-Branch Snapshot (`v1.1.1` vs `v1.2.0` vs `exp/audio-peak` @ `4cac7d7`)

| Metric | `v1.1.1` (`9569d9b`) | `v1.2.0` (`87aa453`) | `exp/audio-peak` (`4cac7d7`) |
| --- | --- | --- | --- |
| **Workspace Tests (default + `#[ignore]` = total)** | `795 + 20 = 815` | `1,106 + 20 = 1,126` | **`1,279 + 23 = 1,302`** |
| **Kani Formal Proofs (`#[kani::proof]`)** | `0` | `11` | **`62`** (`41` / `11` / `8` / `2`) |
| **`sim_probe` (29 Presets) XRuns / Major Clicks / Clipped** | `1 / 1 / 0` | `1 / 1 / 0` | **`0 / 0 / 0`** |
| **`wifi_loss_30pct` p50 / p99 / `tgt_max`** | `239.5 / 249.1 / 275.0 ms` | `239.5 / 249.1 / 275.0 ms` | **`207.5 / 207.5 / 175.0 ms`** |
| **`wifi_mesh_roaming_blackout` TrackedSNR** | `18.1 dB` | `18.1 dB` | **`21.9 dB`** |
| **AEAD 240 B Enc / Dec (ChaCha20 vs `AES-128-GCM`)** | `2,115.2 / 2,106.3 ns` | `2,115.2 / 2,106.3 ns` | **`282.1 / 298.3 ns`** (`7.3× / 6.8×`) |
| **`sinc_resampler_simd` / `resamp_48_44k1`** | `1,772.5 / 2,078.8 ns` | `1,465.0 / 1,699.6 ns` | **`938.9 / 1,240.0 ns`** (`-35.9% / -27.0%`) |
| **`soft_limit_quiet` / `nsq_scalar` / `nsq_simd`** | `15.4 / 1,808.3 / 714.4 ns` | `17.3 / 1,808.3 / 714.4 ns` | **`10.2 / 1,308.0 / 662.4 ns`** |
