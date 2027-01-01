use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Queue errors below this are sub-frame phase beat between packet arrival
/// and DAC callbacks, not clock drift. Feeding them into the integral term
/// slowly winds it up and releases the accumulated correction as a ratio step.
const CLOCK_LOOP_INTEGRAL_DEADBAND_SUBFRAMES: f64 = 0.15;

/// 20-tap Kaiser-windowed sinc polyphase interpolator (beta = 7.5, fc = 0.96).
/// Provides flat passband response up to 19 kHz and > 80 dB SNR / aliasing
/// rejection across all fractional clock-drift phases, eliminating the audible
/// 15-16 kHz shimmer and -23 dB imaging grit of 4-point Hermite cubic
/// interpolation. Group delay is 10 samples (0.21 ms at 48 kHz).
const SINC_TAPS: usize = 20;
const SINC_CENTER: usize = 9;
const SINC_PHASES: usize = 128;

#[repr(C, align(64))]
struct AlignedSincTable {
    rows: [[f32; SINC_TAPS]; SINC_PHASES + 1],
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    let half_x = 0.5 * x;
    for k in 1..=25 {
        let r = half_x / (k as f64);
        term *= r * r;
        sum += term;
        if term < 1e-15 * sum {
            break;
        }
    }
    sum
}

fn build_sinc_table(fc: f64) -> [[f32; SINC_TAPS]; SINC_PHASES + 1] {
    const BETA: f64 = 7.5;
    const HALF_WIDTH: f64 = (SINC_TAPS as f64) * 0.5;
    let inv_i0_beta = 1.0 / bessel_i0(BETA);
    let mut table = [[0.0f32; SINC_TAPS]; SINC_PHASES + 1];

    // Generate all phases 0..=SINC_PHASES continuously from the same
    // Kaiser-windowed sinc formula. Hardcoding unit impulses at phase 0/1
    // creates an 11.8x kernel discontinuity that causes severe mirror imaging
    // on 96/192 kHz DACs and fractional clock-drift sweeps; exact 1:1 unity
    // pass-through is handled explicitly when `ratio == 1.0 && phase == 0.0`.
    for (p, row) in table.iter_mut().enumerate().take(SINC_PHASES + 1) {
        let frac = (p as f64) / (SINC_PHASES as f64);
        let mut raw = [0.0f64; SINC_TAPS];
        let mut sum = 0.0f64;
        for (k, raw_coeff) in raw.iter_mut().enumerate().take(SINC_TAPS) {
            let x = (k as f64) - (SINC_CENTER as f64) - frac;
            let norm_x = x / HALF_WIDTH;
            let win = bessel_i0(BETA * (1.0 - norm_x * norm_x).max(0.0).sqrt()) * inv_i0_beta;
            let sinc = if x.abs() < 1e-12 {
                1.0
            } else {
                let arg = std::f64::consts::PI * fc * x;
                arg.sin() / arg
            };
            let coeff = sinc * win;
            *raw_coeff = coeff;
            sum += coeff;
        }
        let inv_sum = 1.0 / sum;
        for (dst, src) in row.iter_mut().zip(raw.iter()) {
            *dst = (*src * inv_sum) as f32;
        }
    }
    table
}

fn sinc_table() -> &'static [[f32; SINC_TAPS]; SINC_PHASES + 1] {
    static TABLE: OnceLock<AlignedSincTable> = OnceLock::new();
    &TABLE
        .get_or_init(|| AlignedSincTable {
            rows: build_sinc_table(0.96),
        })
        .rows
}

#[cfg(target_arch = "x86_64")]
const DSP_CPU_INIT: u8 = 0x80;
#[cfg(target_arch = "x86_64")]
const DSP_CPU_AVX512F: u8 = 0x01;
#[cfg(target_arch = "x86_64")]
const DSP_CPU_AVX512F_DQ: u8 = 0x02;
#[cfg(target_arch = "x86_64")]
const DSP_CPU_AVX2: u8 = 0x04;
#[cfg(target_arch = "x86_64")]
const DSP_CPU_AVX2_FMA: u8 = 0x08;

#[cfg(target_arch = "x86_64")]
static DSP_CPU_FLAGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn init_dsp_cpu_flags() -> u8 {
    let mut flags = DSP_CPU_INIT;
    if std::arch::is_x86_feature_detected!("avx512f") {
        flags |= DSP_CPU_AVX512F;
        if std::arch::is_x86_feature_detected!("avx512dq") {
            flags |= DSP_CPU_AVX512F_DQ;
        }
    }
    if std::arch::is_x86_feature_detected!("avx2") {
        flags |= DSP_CPU_AVX2;
        if std::arch::is_x86_feature_detected!("fma") {
            flags |= DSP_CPU_AVX2_FMA;
        }
    }
    DSP_CPU_FLAGS.store(flags, std::sync::atomic::Ordering::Relaxed);
    flags
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn dsp_cpu_flags() -> u8 {
    let f = DSP_CPU_FLAGS.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 { f } else { init_dsp_cpu_flags() }
}

#[inline(always)]
fn sanitize_f32_scalar(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0e6, 1.0e6)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_copy_f32_scalar(src: &[f32], dst: &mut [f32]) {
    debug_assert_eq!(src.len(), dst.len());
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = sanitize_f32_scalar(s);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn sanitize_copy_f32_avx512(src: &[f32], dst: &mut [f32]) {
    unsafe {
        use core::arch::x86_64::*;
        let len = src.len().min(dst.len());
        let s_ptr = src.as_ptr();
        let d_ptr = dst.as_mut_ptr();
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);

        let mut i = 0usize;
        while i + 32 <= len {
            let v0 = _mm512_loadu_ps(s_ptr.add(i));
            let v1 = _mm512_loadu_ps(s_ptr.add(i + 16));
            // 0x99 = QNaN (0x01) | +Inf (0x08) | -Inf (0x10) | SNaN (0x80).
            let nf0 = _mm512_fpclass_ps_mask(v0, 0x99);
            let nf1 = _mm512_fpclass_ps_mask(v1, 0x99);
            let c0 = _mm512_maskz_min_ps(!nf0, _mm512_max_ps(v0, neg_lim), pos_lim);
            let c1 = _mm512_maskz_min_ps(!nf1, _mm512_max_ps(v1, neg_lim), pos_lim);
            _mm512_storeu_ps(d_ptr.add(i), c0);
            _mm512_storeu_ps(d_ptr.add(i + 16), c1);
            i += 32;
        }
        if i + 16 <= len {
            let v = _mm512_loadu_ps(s_ptr.add(i));
            let c = _mm512_min_ps(_mm512_max_ps(v, neg_lim), pos_lim);
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            _mm512_storeu_ps(d_ptr.add(i), _mm512_maskz_mov_ps(!nf, c));
            i += 16;
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let v = _mm512_maskz_loadu_ps(mask, s_ptr.add(i));
            let c = _mm512_min_ps(_mm512_max_ps(v, neg_lim), pos_lim);
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            _mm512_mask_storeu_ps(d_ptr.add(i), mask, _mm512_maskz_mov_ps(!nf, c));
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn fast_copy_f32_avx512(src: *const f32, dst: *mut f32, len: usize) {
    unsafe {
        use core::arch::x86_64::*;
        if len == 240 {
            let v0 = _mm512_loadu_ps(src);
            let v1 = _mm512_loadu_ps(src.add(16));
            let v2 = _mm512_loadu_ps(src.add(32));
            let v3 = _mm512_loadu_ps(src.add(48));
            _mm512_storeu_ps(dst, v0);
            _mm512_storeu_ps(dst.add(16), v1);
            _mm512_storeu_ps(dst.add(32), v2);
            _mm512_storeu_ps(dst.add(48), v3);

            let v4 = _mm512_loadu_ps(src.add(64));
            let v5 = _mm512_loadu_ps(src.add(80));
            let v6 = _mm512_loadu_ps(src.add(96));
            let v7 = _mm512_loadu_ps(src.add(112));
            _mm512_storeu_ps(dst.add(64), v4);
            _mm512_storeu_ps(dst.add(80), v5);
            _mm512_storeu_ps(dst.add(96), v6);
            _mm512_storeu_ps(dst.add(112), v7);

            let v8 = _mm512_loadu_ps(src.add(128));
            let v9 = _mm512_loadu_ps(src.add(144));
            let v10 = _mm512_loadu_ps(src.add(160));
            let v11 = _mm512_loadu_ps(src.add(176));
            _mm512_storeu_ps(dst.add(128), v8);
            _mm512_storeu_ps(dst.add(144), v9);
            _mm512_storeu_ps(dst.add(160), v10);
            _mm512_storeu_ps(dst.add(176), v11);

            let v12 = _mm512_loadu_ps(src.add(192));
            let v13 = _mm512_loadu_ps(src.add(208));
            let v14 = _mm512_loadu_ps(src.add(224));
            _mm512_storeu_ps(dst.add(192), v12);
            _mm512_storeu_ps(dst.add(208), v13);
            _mm512_storeu_ps(dst.add(224), v14);
            return;
        }
        let mut i = 0usize;
        while i + 64 <= len {
            let v0 = _mm512_loadu_ps(src.add(i));
            let v1 = _mm512_loadu_ps(src.add(i + 16));
            let v2 = _mm512_loadu_ps(src.add(i + 32));
            let v3 = _mm512_loadu_ps(src.add(i + 48));
            _mm512_storeu_ps(dst.add(i), v0);
            _mm512_storeu_ps(dst.add(i + 16), v1);
            _mm512_storeu_ps(dst.add(i + 32), v2);
            _mm512_storeu_ps(dst.add(i + 48), v3);
            i += 64;
        }
        if i + 32 <= len {
            let v0 = _mm512_loadu_ps(src.add(i));
            let v1 = _mm512_loadu_ps(src.add(i + 16));
            _mm512_storeu_ps(dst.add(i), v0);
            _mm512_storeu_ps(dst.add(i + 16), v1);
            i += 32;
        }
        if i + 16 <= len {
            let v = _mm512_loadu_ps(src.add(i));
            _mm512_storeu_ps(dst.add(i), v);
            i += 16;
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let v = _mm512_maskz_loadu_ps(mask, src.add(i));
            _mm512_mask_storeu_ps(dst.add(i), mask, v);
        }
    }
}

/// Fused single-pass contiguous unity resampler kernel (AVX-512F+DQ, `req_samples >= 48`):
/// 1. Emits 11 delayed stereo frames directly from `unity_hist[26..48]` -> `out[0..22]`.
/// 2. 4x-unrolled ZMM sanitize+clamp directly from `ring_src[0..req_samples-48]` -> `out[22..req_samples-26]`.
/// 3. Single-pass sanitize of the final 48 floats (`ring_src[req_samples-48..req_samples]`) into 3 ZMMs,
///    writing the 26 output floats to `out_dst` and all 48 floats to `unity_hist[0..48]` (zero double-reads,
///    zero double-sanitizes, zero deinterleave/re-interleave permutes!).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn unity_contiguous_avx512(
    ring_src: *const f32,
    out_dst: *mut f32,
    unity_hist: &mut [f32; 48],
    req_samples: usize,
) {
    unsafe {
        use core::arch::x86_64::*;
        const DELAY: usize = SINC_TAPS - SINC_CENTER; // 11
        const DST_START: usize = DELAY * 2; // 22
        const NON_FINITE_IMM: i32 = 0x99;

        let body_samples = req_samples - 48;
        let uh = unity_hist.as_mut_ptr();
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);

        // 1. Emit 11 delayed stereo frames directly from unity_hist[26..48] -> out_dst[0..22].
        let d_s1 = _mm512_castps_si512(_mm512_loadu_ps(uh.add(16)));
        let d_s2 = _mm512_castps_si512(_mm512_loadu_ps(uh.add(32)));
        let out0 = _mm512_castsi512_ps(_mm512_alignr_epi32(d_s2, d_s1, 10));
        let d_hi8 = _mm512_extractf32x8_ps(_mm512_castsi512_ps(d_s2), 1);
        let d_lo4 = _mm256_castps256_ps128(d_hi8);
        let d_hi4 = _mm256_extractf128_ps(d_hi8, 1);
        let out1_4 = _mm_shuffle_ps(d_lo4, d_hi4, 0x4E);
        _mm512_storeu_ps(out_dst, out0);
        _mm_storeu_ps(out_dst.add(16), out1_4);
        let hi2_bits = _mm_extract_epi64(_mm_castps_si128(d_hi4), 1) as u64;
        (out_dst.add(20) as *mut u64).write_unaligned(hi2_bits);

        // 2. 4x-unrolled AVX-512 sanitize+clamp from ring_src[0..req_samples-48] -> out_dst[22..].
        let dst_body = out_dst.add(DST_START);
        if body_samples == 192 {
            macro_rules! san4 {
                ($off:expr) => {{
                    let v0 = _mm512_loadu_ps(ring_src.add($off));
                    let v1 = _mm512_loadu_ps(ring_src.add($off + 16));
                    let v2 = _mm512_loadu_ps(ring_src.add($off + 32));
                    let v3 = _mm512_loadu_ps(ring_src.add($off + 48));
                    let nf0 = _mm512_fpclass_ps_mask(v0, NON_FINITE_IMM);
                    let nf1 = _mm512_fpclass_ps_mask(v1, NON_FINITE_IMM);
                    let nf2 = _mm512_fpclass_ps_mask(v2, NON_FINITE_IMM);
                    let nf3 = _mm512_fpclass_ps_mask(v3, NON_FINITE_IMM);
                    let c0 = _mm512_maskz_min_ps(!nf0, _mm512_max_ps(v0, neg_lim), pos_lim);
                    let c1 = _mm512_maskz_min_ps(!nf1, _mm512_max_ps(v1, neg_lim), pos_lim);
                    let c2 = _mm512_maskz_min_ps(!nf2, _mm512_max_ps(v2, neg_lim), pos_lim);
                    let c3 = _mm512_maskz_min_ps(!nf3, _mm512_max_ps(v3, neg_lim), pos_lim);
                    _mm512_storeu_ps(dst_body.add($off), c0);
                    _mm512_storeu_ps(dst_body.add($off + 16), c1);
                    _mm512_storeu_ps(dst_body.add($off + 32), c2);
                    _mm512_storeu_ps(dst_body.add($off + 48), c3);
                }};
            }
            san4!(0);
            san4!(64);
            san4!(128);
        } else {
            let mut i = 0usize;
            while i + 64 <= body_samples {
                let v0 = _mm512_loadu_ps(ring_src.add(i));
                let v1 = _mm512_loadu_ps(ring_src.add(i + 16));
                let v2 = _mm512_loadu_ps(ring_src.add(i + 32));
                let v3 = _mm512_loadu_ps(ring_src.add(i + 48));
                let nf0 = _mm512_fpclass_ps_mask(v0, NON_FINITE_IMM);
                let nf1 = _mm512_fpclass_ps_mask(v1, NON_FINITE_IMM);
                let nf2 = _mm512_fpclass_ps_mask(v2, NON_FINITE_IMM);
                let nf3 = _mm512_fpclass_ps_mask(v3, NON_FINITE_IMM);
                let c0 = _mm512_maskz_min_ps(!nf0, _mm512_max_ps(v0, neg_lim), pos_lim);
                let c1 = _mm512_maskz_min_ps(!nf1, _mm512_max_ps(v1, neg_lim), pos_lim);
                let c2 = _mm512_maskz_min_ps(!nf2, _mm512_max_ps(v2, neg_lim), pos_lim);
                let c3 = _mm512_maskz_min_ps(!nf3, _mm512_max_ps(v3, neg_lim), pos_lim);
                _mm512_storeu_ps(dst_body.add(i), c0);
                _mm512_storeu_ps(dst_body.add(i + 16), c1);
                _mm512_storeu_ps(dst_body.add(i + 32), c2);
                _mm512_storeu_ps(dst_body.add(i + 48), c3);
                i += 64;
            }
            if i + 32 <= body_samples {
                let v0 = _mm512_loadu_ps(ring_src.add(i));
                let v1 = _mm512_loadu_ps(ring_src.add(i + 16));
                let nf0 = _mm512_fpclass_ps_mask(v0, NON_FINITE_IMM);
                let nf1 = _mm512_fpclass_ps_mask(v1, NON_FINITE_IMM);
                let c0 = _mm512_maskz_min_ps(!nf0, _mm512_max_ps(v0, neg_lim), pos_lim);
                let c1 = _mm512_maskz_min_ps(!nf1, _mm512_max_ps(v1, neg_lim), pos_lim);
                _mm512_storeu_ps(dst_body.add(i), c0);
                _mm512_storeu_ps(dst_body.add(i + 16), c1);
                i += 32;
            }
            if i + 16 <= body_samples {
                let v = _mm512_loadu_ps(ring_src.add(i));
                let nf = _mm512_fpclass_ps_mask(v, NON_FINITE_IMM);
                let c = _mm512_maskz_min_ps(!nf, _mm512_max_ps(v, neg_lim), pos_lim);
                _mm512_storeu_ps(dst_body.add(i), c);
                i += 16;
            }
            let rem = body_samples - i;
            if rem > 0 {
                let mask = ((1u32 << rem) - 1) as __mmask16;
                let v = _mm512_maskz_loadu_ps(mask, ring_src.add(i));
                let nf = _mm512_fpclass_ps_mask(v, NON_FINITE_IMM);
                let c = _mm512_maskz_min_ps(!nf, _mm512_max_ps(v, neg_lim), pos_lim);
                _mm512_mask_storeu_ps(dst_body.add(i), mask, c);
            }
        }

        // 3. Single-pass sanitize of final 48 floats -> out_dst tail (26 floats) + unity_hist[0..48].
        let t_src = ring_src.add(body_samples);
        let t0 = _mm512_loadu_ps(t_src);
        let t1 = _mm512_loadu_ps(t_src.add(16));
        let t2 = _mm512_loadu_ps(t_src.add(32));
        let nf0 = _mm512_fpclass_ps_mask(t0, NON_FINITE_IMM);
        let nf1 = _mm512_fpclass_ps_mask(t1, NON_FINITE_IMM);
        let nf2 = _mm512_fpclass_ps_mask(t2, NON_FINITE_IMM);
        let s0 = _mm512_maskz_min_ps(!nf0, _mm512_max_ps(t0, neg_lim), pos_lim);
        let s1 = _mm512_maskz_min_ps(!nf1, _mm512_max_ps(t1, neg_lim), pos_lim);
        let s2 = _mm512_maskz_min_ps(!nf2, _mm512_max_ps(t2, neg_lim), pos_lim);

        _mm512_storeu_ps(dst_body.add(body_samples), s0);
        // Write 10 floats of s1 as 8-float YMM + 2-float u64 (avoids slow masked ZMM store).
        _mm256_storeu_ps(dst_body.add(body_samples + 16), _mm512_castps512_ps256(s1));
        let s1_q2 = _mm512_extractf32x4_ps(s1, 2);
        let tail2_bits = _mm_cvtsi128_si64(_mm_castps_si128(s1_q2)) as u64;
        (dst_body.add(body_samples + 24) as *mut u64).write_unaligned(tail2_bits);

        _mm512_storeu_ps(uh, s0);
        _mm512_storeu_ps(uh.add(16), s1);
        _mm512_storeu_ps(uh.add(32), s2);
    }
}

/// Fused single-pass contiguous unity resampler kernel (AVX2, `req_samples >= 48`):
/// 1. Emits 11 delayed stereo frames directly from `unity_hist[26..48]` -> `out_dst[0..22]`.
/// 2. 2x-unrolled YMM sanitize+clamp directly from `ring_src[0..req_samples-48]` -> `out_dst[22..req_samples-26]`.
/// 3. Single-pass sanitize of final 48 floats (`ring_src[req_samples-48..req_samples]`) into 6 YMMs,
///    writing the 26 output floats to `out_dst` and all 48 floats to `unity_hist[0..48]`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn unity_contiguous_avx2(
    ring_src: *const f32,
    out_dst: *mut f32,
    unity_hist: &mut [f32; 48],
    req_samples: usize,
) {
    unsafe {
        use core::arch::x86_64::*;
        const DELAY: usize = SINC_TAPS - SINC_CENTER; // 11
        const DST_START: usize = DELAY * 2; // 22

        let body_samples = req_samples - 48;
        let uh = unity_hist.as_mut_ptr();
        let neg_lim = _mm256_set1_ps(-1.0e6);
        let pos_lim = _mm256_set1_ps(1.0e6);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);

        // 1. Emit 11 delayed stereo frames (22 floats) from unity_hist[26..48] -> out_dst[0..22].
        let h0 = _mm256_loadu_ps(uh.add(26));
        let h1 = _mm256_loadu_ps(uh.add(34));
        let h2 = _mm_loadu_ps(uh.add(42));
        let h_tail2 = (uh.add(46) as *const u64).read_unaligned();
        _mm256_storeu_ps(out_dst, h0);
        _mm256_storeu_ps(out_dst.add(8), h1);
        _mm_storeu_ps(out_dst.add(16), h2);
        (out_dst.add(20) as *mut u64).write_unaligned(h_tail2);

        macro_rules! san8 {
            ($v:expr) => {{
                let v = $v;
                let c = _mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim);
                let fin = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v), inf, _CMP_LT_OQ);
                _mm256_and_ps(c, fin)
            }};
        }

        // 2. 2x-unrolled AVX2 sanitize+clamp from ring_src[0..body_samples] -> out_dst[22..].
        let dst_body = out_dst.add(DST_START);
        let mut i = 0usize;
        while i + 16 <= body_samples {
            let s0 = san8!(_mm256_loadu_ps(ring_src.add(i)));
            let s1 = san8!(_mm256_loadu_ps(ring_src.add(i + 8)));
            _mm256_storeu_ps(dst_body.add(i), s0);
            _mm256_storeu_ps(dst_body.add(i + 8), s1);
            i += 16;
        }
        if i + 8 <= body_samples {
            let s0 = san8!(_mm256_loadu_ps(ring_src.add(i)));
            _mm256_storeu_ps(dst_body.add(i), s0);
            i += 8;
        }
        while i < body_samples {
            *dst_body.add(i) = sanitize_f32_scalar(*ring_src.add(i));
            i += 1;
        }

        // 3. Single-pass sanitize of final 48 floats -> out_dst tail (26 floats) + unity_hist[0..48].
        let t_src = ring_src.add(body_samples);
        let s0 = san8!(_mm256_loadu_ps(t_src));
        let s1 = san8!(_mm256_loadu_ps(t_src.add(8)));
        let s2 = san8!(_mm256_loadu_ps(t_src.add(16)));
        let s3 = san8!(_mm256_loadu_ps(t_src.add(24)));
        let s4 = san8!(_mm256_loadu_ps(t_src.add(32)));
        let s5 = san8!(_mm256_loadu_ps(t_src.add(40)));

        _mm256_storeu_ps(dst_body.add(body_samples), s0);
        _mm256_storeu_ps(dst_body.add(body_samples + 8), s1);
        _mm256_storeu_ps(dst_body.add(body_samples + 16), s2);
        let tail2_bits = _mm_cvtsi128_si64(_mm_castps_si128(_mm256_castps256_ps128(s3))) as u64;
        (dst_body.add(body_samples + 24) as *mut u64).write_unaligned(tail2_bits);

        _mm256_storeu_ps(uh, s0);
        _mm256_storeu_ps(uh.add(8), s1);
        _mm256_storeu_ps(uh.add(16), s2);
        _mm256_storeu_ps(uh.add(24), s3);
        _mm256_storeu_ps(uh.add(32), s4);
        _mm256_storeu_ps(uh.add(40), s5);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_copy_f32_avx2(src: &[f32], dst: &mut [f32]) {
    unsafe {
        use core::arch::x86_64::*;
        let len = src.len().min(dst.len());
        let s_ptr = src.as_ptr();
        let d_ptr = dst.as_mut_ptr();
        let neg_lim = _mm256_set1_ps(-1.0e6);
        let pos_lim = _mm256_set1_ps(1.0e6);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);

        let mut i = 0usize;
        while i + 16 <= len {
            let v0 = _mm256_loadu_ps(s_ptr.add(i));
            let v1 = _mm256_loadu_ps(s_ptr.add(i + 8));
            let c0 = _mm256_min_ps(_mm256_max_ps(v0, neg_lim), pos_lim);
            let c1 = _mm256_min_ps(_mm256_max_ps(v1, neg_lim), pos_lim);
            let m0 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v0), inf, _CMP_LT_OQ);
            let m1 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v1), inf, _CMP_LT_OQ);
            _mm256_storeu_ps(d_ptr.add(i), _mm256_and_ps(c0, m0));
            _mm256_storeu_ps(d_ptr.add(i + 8), _mm256_and_ps(c1, m1));
            i += 16;
        }
        if i + 8 <= len {
            let v = _mm256_loadu_ps(s_ptr.add(i));
            let clamped = _mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim);
            let abs_v = _mm256_andnot_ps(sign_mask, v);
            let finite_mask = _mm256_cmp_ps(abs_v, inf, _CMP_LT_OQ);
            _mm256_storeu_ps(d_ptr.add(i), _mm256_and_ps(clamped, finite_mask));
            i += 8;
        }
        while i < len {
            *d_ptr.add(i) = sanitize_f32_scalar(*s_ptr.add(i));
            i += 1;
        }
    }
}

#[inline]
fn sanitize_copy_f32(src: &[f32], dst: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        let f = dsp_cpu_flags();
        if (f & DSP_CPU_AVX512F_DQ) != 0 {
            // SAFETY: Bounds checked (`src.len().min(dst.len())`) and gated by cached AVX-512F+DQ detection.
            unsafe { sanitize_copy_f32_avx512(src, dst) };
            return;
        }
        if (f & DSP_CPU_AVX2) != 0 {
            // SAFETY: Bounds checked (`src.len().min(dst.len())`) and gated by cached AVX2 detection.
            unsafe { sanitize_copy_f32_avx2(src, dst) };
            return;
        }
    }
    sanitize_copy_f32_scalar(src, dst);
}

#[inline]
fn sanitize_in_place_f32_scalar(buf: &mut [f32]) {
    for v in buf.iter_mut() {
        *v = sanitize_f32_scalar(*v);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_in_place_f32_avx2(buf: &mut [f32]) {
    unsafe {
    use core::arch::x86_64::*;
    let len = buf.len();
    let ptr = buf.as_mut_ptr();
    let neg_lim = _mm256_set1_ps(-1.0e6);
    let pos_lim = _mm256_set1_ps(1.0e6);
    let sign_mask = _mm256_set1_ps(-0.0);
    let inf = _mm256_set1_ps(f32::INFINITY);

    let mut i = 0usize;
    while i + 8 <= len {
        let v = _mm256_loadu_ps(ptr.add(i));
        let clamped = _mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim);
        let abs_v = _mm256_andnot_ps(sign_mask, v);
        let finite_mask = _mm256_cmp_ps(abs_v, inf, _CMP_LT_OQ);
        let out = _mm256_and_ps(clamped, finite_mask);
        _mm256_storeu_ps(ptr.add(i), out);
        i += 8;
    }
    while i < len {
        *ptr.add(i) = sanitize_f32_scalar(*ptr.add(i));
        i += 1;
    }
    }
}

#[inline]
fn sanitize_in_place_f32(buf: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        if (dsp_cpu_flags() & DSP_CPU_AVX2) != 0 {
            // SAFETY: Bounds checked (`buf.len()`) and gated by cached AVX2 detection.
            unsafe { sanitize_in_place_f32_avx2(buf) };
            return;
        }
    }
    sanitize_in_place_f32_scalar(buf);
}

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
#[inline(always)]
fn interpolate_sinc_kernel_scalar(
    hist_l: &[f32; SINC_TAPS],
    hist_r: &[f32; SINC_TAPS],
    row0: &[f32; SINC_TAPS],
    row1: &[f32; SINC_TAPS],
    one_minus: f32,
    alpha: f32,
) -> (f32, f32) {
    // 4-way unrolled 20-tap dot product using exact `row0[k] * one_minus + row1[k] * alpha`
    // weights and symmetric outer-to-center reduction `((t0..4 + t16..20) + (t4..8 + t12..16)) + t8..12`.
    // Summing the small outer wings before the center lobe preserves precision on +20 dBFS rails
    // (< 1e-6 vs AVX2/AVX-512F+FMA) while emitting pure 4-wide SSE2/NEON `mulps`/`addps` with zero unsafe.
    // 4-way unrolled 20-tap dot product using single-broadcast lerp
    // `row0[k] + (row1[k] - row0[k]) * alpha` (avoids LLVM cross-broadcast
    // `shufps` storms on SSE2/NEON) and adding the center lobe (k=8..12) last
    // so outer-wing rounding never drifts past < 1e-6 on +20 dBFS rails.
    let _ = one_minus;
    #[inline(always)]
    fn w4(row0: &[f32; SINC_TAPS], row1: &[f32; SINC_TAPS], k: usize, alpha: f32) -> [f32; 4] {
        [
            row0[k] + (row1[k] - row0[k]) * alpha,
            row0[k + 1] + (row1[k + 1] - row0[k + 1]) * alpha,
            row0[k + 2] + (row1[k + 2] - row0[k + 2]) * alpha,
            row0[k + 3] + (row1[k + 3] - row0[k + 3]) * alpha,
        ]
    }
    let w0 = w4(row0, row1, 0, alpha);
    let mut acc_l = [hist_l[0] * w0[0], hist_l[1] * w0[1], hist_l[2] * w0[2], hist_l[3] * w0[3]];
    let mut acc_r = [hist_r[0] * w0[0], hist_r[1] * w0[1], hist_r[2] * w0[2], hist_r[3] * w0[3]];
    for k in [4usize, 12, 16, 8] {
        let w = w4(row0, row1, k, alpha);
        acc_l = [
            acc_l[0] + hist_l[k] * w[0],
            acc_l[1] + hist_l[k + 1] * w[1],
            acc_l[2] + hist_l[k + 2] * w[2],
            acc_l[3] + hist_l[k + 3] * w[3],
        ];
        acc_r = [
            acc_r[0] + hist_r[k] * w[0],
            acc_r[1] + hist_r[k + 1] * w[1],
            acc_r[2] + hist_r[k + 2] * w[2],
            acc_r[3] + hist_r[k + 3] * w[3],
        ];
    }
    (
        (acc_l[0] + acc_l[1]) + (acc_l[2] + acc_l[3]),
        (acc_r[0] + acc_r[1]) + (acc_r[2] + acc_r[3]),
    )
}

/// Zero-unsafe portable 20-tap Kaiser-sinc resampler over a contiguous planar
/// history+input window (`buf_l`/`buf_r` of length >= `SINC_TAPS + in_avail`).
/// Eliminates per-sample `copy_within` history shifts and uses the 4-way
/// unrolled dot product so ARM64 NEON auto-vectorizes cleanly.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
#[inline]
fn resample_window_scalar(
    buf_l: &[f32],
    buf_r: &[f32],
    in_avail: usize,
    out_stereo: &mut [f32],
    phase: &mut f64,
    ratio: f64,
    table: &[[f32; SINC_TAPS]; SINC_PHASES + 1],
) -> (usize, usize) {
    assert!(buf_l.len() >= SINC_TAPS + in_avail);
    assert!(buf_r.len() >= SINC_TAPS + in_avail);
    let out_pairs = out_stereo.as_chunks_mut::<2>().0;
    let max_out_frames = out_pairs.len();
    let mut p = *phase;
    let mut base = 0usize;
    let mut out_idx = 0usize;
    let unity_exact = ratio == 1.0;

    loop {
        while p < 1.0 && out_idx < max_out_frames {
            if unity_exact && p == 0.0 {
                out_pairs[out_idx][0] = buf_l[base + SINC_CENTER];
                out_pairs[out_idx][1] = buf_r[base + SINC_CENTER];
            } else {
                let frac = (p as f32).clamp(0.0, 1.0);
                let scaled = frac * (SINC_PHASES as f32);
                let idx = (scaled as usize).min(SINC_PHASES - 1);
                let alpha = scaled - (idx as f32);
                let one_minus = 1.0 - alpha;
                let row0 = &table[idx];
                let row1 = &table[idx + 1];
                let bl: &[f32; SINC_TAPS] = buf_l[base..base + SINC_TAPS]
                    .try_into()
                    .expect("buf_l window has SINC_TAPS elements");
                let br: &[f32; SINC_TAPS] = buf_r[base..base + SINC_TAPS]
                    .try_into()
                    .expect("buf_r window has SINC_TAPS elements");
                let (l, r) = interpolate_sinc_kernel_scalar(bl, br, row0, row1, one_minus, alpha);
                out_pairs[out_idx][0] = l;
                out_pairs[out_idx][1] = r;
            }
            out_idx += 1;
            p += ratio;
        }
        while p >= 1.0 && base < in_avail {
            base += 1;
            p -= 1.0;
        }
        if out_idx >= max_out_frames || base >= in_avail {
            break;
        }
    }
    *phase = p;
    (base, out_idx)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn interpolate_sinc_kernel_avx2_fma(
    hist_l: &[f32; SINC_TAPS],
    hist_r: &[f32; SINC_TAPS],
    row0: &[f32; SINC_TAPS],
    row1: &[f32; SINC_TAPS],
    one_minus: f32,
    alpha: f32,
) -> (f32, f32) {
    unsafe {
        use core::arch::x86_64::*;
        let _ = one_minus;
        // Fixed SINC_TAPS == 20: 8 + 8 (AVX2) + 4 (SSE) taps, all statically in-bounds.
        let v_al = _mm256_set1_ps(alpha);

        let r0_0 = _mm256_loadu_ps(row0.as_ptr());
        let r1_0 = _mm256_loadu_ps(row1.as_ptr());
        let w0 = _mm256_fmadd_ps(_mm256_sub_ps(r1_0, r0_0), v_al, r0_0);
        let mut acc_l = _mm256_mul_ps(_mm256_loadu_ps(hist_l.as_ptr()), w0);
        let mut acc_r = _mm256_mul_ps(_mm256_loadu_ps(hist_r.as_ptr()), w0);

        let r0_1 = _mm256_loadu_ps(row0.as_ptr().add(8));
        let r1_1 = _mm256_loadu_ps(row1.as_ptr().add(8));
        let w1 = _mm256_fmadd_ps(_mm256_sub_ps(r1_1, r0_1), v_al, r0_1);
        acc_l = _mm256_fmadd_ps(_mm256_loadu_ps(hist_l.as_ptr().add(8)), w1, acc_l);
        acc_r = _mm256_fmadd_ps(_mm256_loadu_ps(hist_r.as_ptr().add(8)), w1, acc_r);

        // Remaining 4 taps (16..20): reuse low 128-bit lane of v_al
        let v_al4 = _mm256_castps256_ps128(v_al);
        let r0_2 = _mm_loadu_ps(row0.as_ptr().add(16));
        let r1_2 = _mm_loadu_ps(row1.as_ptr().add(16));
        let w2 = _mm_fmadd_ps(_mm_sub_ps(r1_2, r0_2), v_al4, r0_2);
        let tail_l = _mm_mul_ps(_mm_loadu_ps(hist_l.as_ptr().add(16)), w2);
        let tail_r = _mm_mul_ps(_mm_loadu_ps(hist_r.as_ptr().add(16)), w2);

        // Horizontal reduction: combine 256-bit halves + 128-bit tail
        let sum_l4 = _mm_add_ps(
            _mm_add_ps(_mm256_castps256_ps128(acc_l), _mm256_extractf128_ps(acc_l, 1)),
            tail_l,
        );
        let sum_r4 = _mm_add_ps(
            _mm_add_ps(_mm256_castps256_ps128(acc_r), _mm256_extractf128_ps(acc_r, 1)),
            tail_r,
        );
        let shuf_l = _mm_movehdup_ps(sum_l4);
        let pair_l = _mm_add_ps(sum_l4, shuf_l);
        let res_l = _mm_cvtss_f32(_mm_add_ss(pair_l, _mm_movehl_ps(pair_l, pair_l)));

        let shuf_r = _mm_movehdup_ps(sum_r4);
        let pair_r = _mm_add_ps(sum_r4, shuf_r);
        let res_r = _mm_cvtss_f32(_mm_add_ss(pair_r, _mm_movehl_ps(pair_r, pair_r)));
        (res_l, res_r)
    }
}

/// Computes the clamped polyphase table index `idx in 0..SINC_PHASES` and
/// fractional interpolation weight `alpha in [0.0, 1.0]` for any finite phase.
/// Extracted so Kani can exhaustively verify table-index bounds (`idx + 1 <= SINC_PHASES`).
#[inline(always)]
fn sinc_phase_index_alpha(phase: f64) -> (usize, f32) {
    let frac = (phase as f32).clamp(0.0, 1.0);
    let scaled = frac * (SINC_PHASES as f32);
    let idx = (scaled as usize).min(SINC_PHASES - 1);
    let alpha = scaled - (idx as f32);
    (idx, alpha)
}

/// Fast-path phase index/alpha when caller already guarantees `0.0 <= phase < 1.0`.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn sinc_phase_index_alpha_unit(phase: f64) -> (usize, f32) {
    let scaled = (phase as f32) * (SINC_PHASES as f32);
    let idx = (scaled as usize).min(SINC_PHASES - 1);
    let alpha = scaled - (idx as f32);
    (idx, alpha)
}

/// Hoisted AVX-512F+FMA 20-tap Kaiser-sinc resampler over a contiguous planar
/// history+input window (`buf_l`/`buf_r` of length `SINC_TAPS + in_avail`).
/// Uses 4-frame batched phase calculation to break the serial `p += ratio` ->
/// table-load -> FMA dependency chain, and a merged L/R horizontal reduction
/// with a single 64-bit stereo store per frame.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "fma")]
unsafe fn resample_window_avx512_fma(
    buf_l: *const f32,
    buf_r: *const f32,
    in_avail: usize,
    out_stereo: &mut [f32],
    phase: &mut f64,
    ratio: f64,
    table: &[[f32; SINC_TAPS]; SINC_PHASES + 1],
) -> (usize, usize) {
    unsafe {
        use core::arch::x86_64::*;
        let max_out_frames = out_stereo.len() / 2;
        let mut p = *phase;
        let mut base = 0usize;
        let mut out_idx = 0usize;
        let out_ptr = out_stereo.as_mut_ptr();

        macro_rules! eval_sinc_avx512_at {
            ($base_v:expr, $idx_v:expr, $alpha_v:expr, $out_i:expr) => {{
                let row0 = table.get_unchecked($idx_v).as_ptr();
                let row1 = table.get_unchecked($idx_v + 1).as_ptr();

                // Taps 0..16 in one 512-bit ZMM using single-broadcast lerp:
                // r0 + (r1 - r0) * alpha
                let v_al = _mm512_set1_ps($alpha_v);
                let r0_0 = _mm512_loadu_ps(row0);
                let w0 = _mm512_fmadd_ps(
                    _mm512_sub_ps(_mm512_loadu_ps(row1), r0_0),
                    v_al,
                    r0_0,
                );
                let acc_l = _mm512_mul_ps(_mm512_loadu_ps(buf_l.add($base_v)), w0);
                let acc_r = _mm512_mul_ps(_mm512_loadu_ps(buf_r.add($base_v)), w0);

                // Taps 16..20 in one 128-bit XMM reusing low 128-bit lane of v_al
                let v_al4 = _mm512_castps512_ps128(v_al);
                let r0_1 = _mm_loadu_ps(row0.add(16));
                let w1 = _mm_fmadd_ps(
                    _mm_sub_ps(_mm_loadu_ps(row1.add(16)), r0_1),
                    v_al4,
                    r0_1,
                );
                let tail_l = _mm_mul_ps(_mm_loadu_ps(buf_l.add($base_v + 16)), w1);
                let tail_r = _mm_mul_ps(_mm_loadu_ps(buf_r.add($base_v + 16)), w1);

                // Pure AVX-512F reduction (no AVX-512DQ) + merged stereo store
                let l0 = _mm512_castps512_ps128(acc_l);
                let l1 = _mm512_extractf32x4_ps(acc_l, 1);
                let l2 = _mm512_extractf32x4_ps(acc_l, 2);
                let l3 = _mm512_extractf32x4_ps(acc_l, 3);
                let sum_l4 = _mm_add_ps(_mm_add_ps(_mm_add_ps(l0, l1), _mm_add_ps(l2, l3)), tail_l);

                let r0 = _mm512_castps512_ps128(acc_r);
                let r1 = _mm512_extractf32x4_ps(acc_r, 1);
                let r2 = _mm512_extractf32x4_ps(acc_r, 2);
                let r3 = _mm512_extractf32x4_ps(acc_r, 3);
                let sum_r4 = _mm_add_ps(_mm_add_ps(_mm_add_ps(r0, r1), _mm_add_ps(r2, r3)), tail_r);

                let lo = _mm_unpacklo_ps(sum_l4, sum_r4);
                let hi = _mm_unpackhi_ps(sum_l4, sum_r4);
                let lr01 = _mm_add_ps(lo, hi);
                let lr = _mm_add_ps(lr01, _mm_movehl_ps(lr01, lr01));
                _mm_store_sd(out_ptr.add($out_i * 2) as *mut f64, _mm_castps_pd(lr));
            }};
        }

        if ratio == 1.0 {
            loop {
                while p < 1.0 && out_idx < max_out_frames {
                    if p == 0.0 {
                        *out_ptr.add(out_idx * 2) = *buf_l.add(base + SINC_CENTER);
                        *out_ptr.add(out_idx * 2 + 1) = *buf_r.add(base + SINC_CENTER);
                    } else {
                        let (idx, alpha) = sinc_phase_index_alpha(p);
                        eval_sinc_avx512_at!(base, idx, alpha, out_idx);
                    }
                    out_idx += 1;
                    p += ratio;
                }
                while p >= 1.0 && base < in_avail {
                    base += 1;
                    p -= 1.0;
                }
                if out_idx >= max_out_frames || base >= in_avail {
                    break;
                }
            }
        } else {
            // Fast 4-frame batched path when p is finite in [0, 1) and ratio is finite >= 0.
            let mut batch_exhausted = false;
            if ratio.is_finite() && ratio >= 0.0 && (0.0..1.0).contains(&p) && base < in_avail {
                let mut bases = [0usize; 4];
                let mut idxs = [0usize; 4];
                let mut alphas = [0.0f32; 4];
                while out_idx + 4 <= max_out_frames && base < in_avail {
                    let mut filled = 0usize;
                    while filled < 4 {
                        let (idx, alpha) = sinc_phase_index_alpha_unit(p);
                        bases[filled] = base;
                        idxs[filled] = idx;
                        alphas[filled] = alpha;
                        filled += 1;
                        p += ratio;
                        while p >= 1.0 && base < in_avail {
                            base += 1;
                            p -= 1.0;
                        }
                        if p >= 1.0 || base >= in_avail {
                            break;
                        }
                    }
                    if filled == 4 {
                        eval_sinc_avx512_at!(bases[0], idxs[0], alphas[0], out_idx);
                        eval_sinc_avx512_at!(bases[1], idxs[1], alphas[1], out_idx + 1);
                        eval_sinc_avx512_at!(bases[2], idxs[2], alphas[2], out_idx + 2);
                        eval_sinc_avx512_at!(bases[3], idxs[3], alphas[3], out_idx + 3);
                        out_idx += 4;
                    } else {
                        for k in 0..filled {
                            eval_sinc_avx512_at!(bases[k], idxs[k], alphas[k], out_idx + k);
                        }
                        out_idx += filled;
                        batch_exhausted = true;
                        break;
                    }
                }
                if base >= in_avail {
                    batch_exhausted = true;
                }
            }
            if !batch_exhausted {
                loop {
                    while p < 1.0 && out_idx < max_out_frames {
                    let (idx, alpha) = sinc_phase_index_alpha(p);
                    eval_sinc_avx512_at!(base, idx, alpha, out_idx);
                    out_idx += 1;
                    p += ratio;
                }
                while p >= 1.0 && base < in_avail {
                    base += 1;
                    p -= 1.0;
                }
                    if out_idx >= max_out_frames || base >= in_avail {
                        break;
                    }
                }
            }
        }
        *phase = p;
        (base, out_idx)
    }
}

/// Hoisted AVX2+FMA 20-tap Kaiser-sinc resampler over a contiguous planar
/// history+input window (`buf_l`/`buf_r` of length `SINC_TAPS + in_avail`).
/// Uses 4-frame batched phase calculation and merged L/R horizontal reduction
/// with a single 64-bit stereo store per frame.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn resample_window_avx2_fma(
    buf_l: *const f32,
    buf_r: *const f32,
    in_avail: usize,
    out_stereo: &mut [f32],
    phase: &mut f64,
    ratio: f64,
    table: &[[f32; SINC_TAPS]; SINC_PHASES + 1],
) -> (usize, usize) {
    unsafe {
        use core::arch::x86_64::*;
        let max_out_frames = out_stereo.len() / 2;
        let mut p = *phase;
        let mut base = 0usize;
        let mut out_idx = 0usize;
        let out_ptr = out_stereo.as_mut_ptr();

        macro_rules! eval_sinc_avx2_at {
            ($base_v:expr, $idx_v:expr, $alpha_v:expr, $out_i:expr) => {{
                let row0 = table.get_unchecked($idx_v).as_ptr();
                let row1 = table.get_unchecked($idx_v + 1).as_ptr();

                // Single-broadcast lerp: r0 + (r1 - r0) * alpha
                let v_al = _mm256_set1_ps($alpha_v);

                let r0_0 = _mm256_loadu_ps(row0);
                let w0 = _mm256_fmadd_ps(
                    _mm256_sub_ps(_mm256_loadu_ps(row1), r0_0),
                    v_al,
                    r0_0,
                );
                let mut acc_l = _mm256_mul_ps(_mm256_loadu_ps(buf_l.add($base_v)), w0);
                let mut acc_r = _mm256_mul_ps(_mm256_loadu_ps(buf_r.add($base_v)), w0);

                let r0_1 = _mm256_loadu_ps(row0.add(8));
                let w1 = _mm256_fmadd_ps(
                    _mm256_sub_ps(_mm256_loadu_ps(row1.add(8)), r0_1),
                    v_al,
                    r0_1,
                );
                acc_l = _mm256_fmadd_ps(_mm256_loadu_ps(buf_l.add($base_v + 8)), w1, acc_l);
                acc_r = _mm256_fmadd_ps(_mm256_loadu_ps(buf_r.add($base_v + 8)), w1, acc_r);

                // Reuse low 128-bit lane of v_al instead of re-broadcasting _mm_set1_ps.
                let v_al4 = _mm256_castps256_ps128(v_al);
                let r0_2 = _mm_loadu_ps(row0.add(16));
                let w2 = _mm_fmadd_ps(
                    _mm_sub_ps(_mm_loadu_ps(row1.add(16)), r0_2),
                    v_al4,
                    r0_2,
                );
                let tail_l = _mm_mul_ps(_mm_loadu_ps(buf_l.add($base_v + 16)), w2);
                let tail_r = _mm_mul_ps(_mm_loadu_ps(buf_r.add($base_v + 16)), w2);

                let sum_l4 = _mm_add_ps(
                    _mm_add_ps(_mm256_castps256_ps128(acc_l), _mm256_extractf128_ps(acc_l, 1)),
                    tail_l,
                );
                let sum_r4 = _mm_add_ps(
                    _mm_add_ps(_mm256_castps256_ps128(acc_r), _mm256_extractf128_ps(acc_r, 1)),
                    tail_r,
                );
                let lo = _mm_unpacklo_ps(sum_l4, sum_r4);
                let hi = _mm_unpackhi_ps(sum_l4, sum_r4);
                let lr01 = _mm_add_ps(lo, hi);
                let lr = _mm_add_ps(lr01, _mm_movehl_ps(lr01, lr01));
                _mm_store_sd(out_ptr.add($out_i * 2) as *mut f64, _mm_castps_pd(lr));
            }};
        }

        if ratio == 1.0 {
            loop {
                while p < 1.0 && out_idx < max_out_frames {
                    if p == 0.0 {
                        *out_ptr.add(out_idx * 2) = *buf_l.add(base + SINC_CENTER);
                        *out_ptr.add(out_idx * 2 + 1) = *buf_r.add(base + SINC_CENTER);
                    } else {
                        let (idx, alpha) = sinc_phase_index_alpha(p);
                        eval_sinc_avx2_at!(base, idx, alpha, out_idx);
                    }
                    out_idx += 1;
                    p += ratio;
                }
                while p >= 1.0 && base < in_avail {
                    base += 1;
                    p -= 1.0;
                }
                if out_idx >= max_out_frames || base >= in_avail {
                    break;
                }
            }
        } else {
            let mut batch_exhausted = false;
            if ratio.is_finite() && ratio >= 0.0 && (0.0..1.0).contains(&p) && base < in_avail {
                let mut bases = [0usize; 4];
                let mut idxs = [0usize; 4];
                let mut alphas = [0.0f32; 4];
                while out_idx + 4 <= max_out_frames && base < in_avail {
                    let mut filled = 0usize;
                    while filled < 4 {
                        let (idx, alpha) = sinc_phase_index_alpha_unit(p);
                        bases[filled] = base;
                        idxs[filled] = idx;
                        alphas[filled] = alpha;
                        filled += 1;
                        p += ratio;
                        while p >= 1.0 && base < in_avail {
                            base += 1;
                            p -= 1.0;
                        }
                        if p >= 1.0 || base >= in_avail {
                            break;
                        }
                    }
                    if filled == 4 {
                        eval_sinc_avx2_at!(bases[0], idxs[0], alphas[0], out_idx);
                        eval_sinc_avx2_at!(bases[1], idxs[1], alphas[1], out_idx + 1);
                        eval_sinc_avx2_at!(bases[2], idxs[2], alphas[2], out_idx + 2);
                        eval_sinc_avx2_at!(bases[3], idxs[3], alphas[3], out_idx + 3);
                        out_idx += 4;
                    } else {
                        for k in 0..filled {
                            eval_sinc_avx2_at!(bases[k], idxs[k], alphas[k], out_idx + k);
                        }
                        out_idx += filled;
                        batch_exhausted = true;
                        break;
                    }
                }
                if base >= in_avail {
                    batch_exhausted = true;
                }
            }
            if !batch_exhausted {
                loop {
                    while p < 1.0 && out_idx < max_out_frames {
                    let (idx, alpha) = sinc_phase_index_alpha(p);
                    eval_sinc_avx2_at!(base, idx, alpha, out_idx);
                    out_idx += 1;
                    p += ratio;
                }
                while p >= 1.0 && base < in_avail {
                    base += 1;
                    p -= 1.0;
                }
                    if out_idx >= max_out_frames || base >= in_avail {
                        break;
                    }
                }
            }
        }
        *phase = p;
        (base, out_idx)
    }
}

/// ARM64 NEON 20-tap Kaiser-sinc stereo interpolation kernel.
/// Uses 5 x `float32x4_t` in `[0, 4, 12, 16, 8]` order (center lobe last for
/// `< 1e-6` parity on +20 dBFS rails) and single-broadcast lerp
/// `vfmaq_f32(r0, vsubq_f32(r1, r0), v_alpha)`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn interpolate_sinc_kernel_neon(
    hist_l: *const f32,
    hist_r: *const f32,
    row0: *const f32,
    row1: *const f32,
    alpha: f32,
) -> (f32, f32) {
    unsafe {
        use core::arch::aarch64::{
            vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32, vmulq_f32, vsubq_f32,
        };
        let v_alpha = vdupq_n_f32(alpha);

        let r0_0 = vld1q_f32(row0);
        let r1_0 = vld1q_f32(row1);
        let w0 = vfmaq_f32(r0_0, vsubq_f32(r1_0, r0_0), v_alpha);
        let mut acc_l = vmulq_f32(vld1q_f32(hist_l), w0);
        let mut acc_r = vmulq_f32(vld1q_f32(hist_r), w0);

        macro_rules! mac4 {
            ($k:expr) => {{
                let r0 = vld1q_f32(row0.add($k));
                let r1 = vld1q_f32(row1.add($k));
                let w = vfmaq_f32(r0, vsubq_f32(r1, r0), v_alpha);
                acc_l = vfmaq_f32(acc_l, vld1q_f32(hist_l.add($k)), w);
                acc_r = vfmaq_f32(acc_r, vld1q_f32(hist_r.add($k)), w);
            }};
        }

        // Outer wings before center lobe (k = 8..12) to match scalar precision.
        mac4!(4);
        mac4!(12);
        mac4!(16);
        mac4!(8);

        (vaddvq_f32(acc_l), vaddvq_f32(acc_r))
    }
}

/// Hoisted ARM64 NEON 20-tap Kaiser-sinc resampler over a contiguous planar
/// history+input window (`buf_l`/`buf_r` of length `SINC_TAPS + in_avail`).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn resample_window_neon(
    buf_l: *const f32,
    buf_r: *const f32,
    in_avail: usize,
    out_stereo: &mut [f32],
    phase: &mut f64,
    ratio: f64,
    table: &[[f32; SINC_TAPS]; SINC_PHASES + 1],
) -> (usize, usize) {
    unsafe {
        let max_out_frames = out_stereo.len() / 2;
        let mut p = *phase;
        let mut base = 0usize;
        let mut out_idx = 0usize;
        let out_ptr = out_stereo.as_mut_ptr();

        macro_rules! eval_sinc_neon {
            () => {{
                let frac = (p as f32).clamp(0.0, 1.0);
                let scaled = frac * (SINC_PHASES as f32);
                let idx = (scaled as usize).min(SINC_PHASES - 1);
                let alpha = scaled - (idx as f32);
                let row0 = table.get_unchecked(idx).as_ptr();
                let row1 = table.get_unchecked(idx + 1).as_ptr();
                let (res_l, res_r) = interpolate_sinc_kernel_neon(
                    buf_l.add(base),
                    buf_r.add(base),
                    row0,
                    row1,
                    alpha,
                );
                *out_ptr.add(out_idx * 2) = res_l;
                *out_ptr.add(out_idx * 2 + 1) = res_r;
            }};
        }

        if ratio == 1.0 {
            loop {
                while p < 1.0 && out_idx < max_out_frames {
                    if p == 0.0 {
                        *out_ptr.add(out_idx * 2) = *buf_l.add(base + SINC_CENTER);
                        *out_ptr.add(out_idx * 2 + 1) = *buf_r.add(base + SINC_CENTER);
                    } else {
                        eval_sinc_neon!();
                    }
                    out_idx += 1;
                    p += ratio;
                }
                while p >= 1.0 && base < in_avail {
                    base += 1;
                    p -= 1.0;
                }
                if out_idx >= max_out_frames || base >= in_avail {
                    break;
                }
            }
        } else {
            loop {
                while p < 1.0 && out_idx < max_out_frames {
                    eval_sinc_neon!();
                    out_idx += 1;
                    p += ratio;
                }
                while p >= 1.0 && base < in_avail {
                    base += 1;
                    p -= 1.0;
                }
                if out_idx >= max_out_frames || base >= in_avail {
                    break;
                }
            }
        }
        *phase = p;
        (base, out_idx)
    }
}

/// ARM64 NEON stereo sanitize+clamp+deinterleave using `vld2q_f32`.
/// Matches `sanitize_f32_scalar`: finite values clamped to `[-1e6, 1e6]`,
/// NaN and ±Inf mapped to `0.0`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn sanitize_deinterleave_stereo_neon(
    in_stereo: &[f32],
    l_ptr: *mut f32,
    r_ptr: *mut f32,
    frames: usize,
) {
    unsafe {
        use core::arch::aarch64::{
            vabsq_f32, vandq_u32, vcltq_f32, vdupq_n_f32, vld2q_f32, vmaxq_f32, vminq_f32,
            vreinterpretq_f32_u32, vreinterpretq_u32_f32, vst1q_f32,
        };
        let frames = (in_stereo.len() / 2).min(frames);
        let s_ptr = in_stereo.as_ptr();
        let neg_lim = vdupq_n_f32(-1.0e6);
        let pos_lim = vdupq_n_f32(1.0e6);
        let inf = vdupq_n_f32(f32::INFINITY);

        let mut k = 0usize;
        while k + 4 <= frames {
            let pair = vld2q_f32(s_ptr.add(k * 2));
            let fin_l = vcltq_f32(vabsq_f32(pair.0), inf);
            let fin_r = vcltq_f32(vabsq_f32(pair.1), inf);
            let cl = vminq_f32(vmaxq_f32(pair.0, neg_lim), pos_lim);
            let cr = vminq_f32(vmaxq_f32(pair.1, neg_lim), pos_lim);
            let out_l = vreinterpretq_f32_u32(vandq_u32(vreinterpretq_u32_f32(cl), fin_l));
            let out_r = vreinterpretq_f32_u32(vandq_u32(vreinterpretq_u32_f32(cr), fin_r));
            vst1q_f32(l_ptr.add(k), out_l);
            vst1q_f32(r_ptr.add(k), out_r);
            k += 4;
        }
        while k < frames {
            *l_ptr.add(k) = sanitize_f32_scalar(*s_ptr.add(k * 2));
            *r_ptr.add(k) = sanitize_f32_scalar(*s_ptr.add(k * 2 + 1));
            k += 1;
        }
    }
}

#[derive(Clone, Copy)]
struct AaBiquadStage {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl AaBiquadStage {
    const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn reset_state(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    fn configure_lowpass(&mut self, norm_fc: f32, q: f32) {
        let w0 = std::f32::consts::TAU * norm_fc;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let inv_a0 = 1.0 / (1.0 + alpha);
        self.b0 = ((1.0 - cos_w0) * 0.5) * inv_a0;
        self.b1 = (1.0 - cos_w0) * inv_a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w0) * inv_a0;
        self.a2 = (1.0 - alpha) * inv_a0;
        self.reset_state();
    }

    #[inline(always)]
    fn process_pair(&mut self, in_l: f32, in_r: f32) -> (f32, f32) {
        let yl = self.b0 * in_l + self.z1_l;
        self.z1_l = self.b1 * in_l - self.a1 * yl + self.z2_l;
        self.z2_l = self.b2 * in_l - self.a2 * yl;

        let yr = self.b0 * in_r + self.z1_r;
        self.z1_r = self.b1 * in_r - self.a1 * yr + self.z2_r;
        self.z2_r = self.b2 * in_r - self.a2 * yr;
        (yl, yr)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn sanitize_deinterleave_stereo_avx512(
    in_stereo: &[f32],
    l_ptr: *mut f32,
    r_ptr: *mut f32,
    frames: usize,
) {
    unsafe {
        use core::arch::x86_64::*;
        let frames = (in_stereo.len() / 2).min(frames);
        let s_ptr = in_stereo.as_ptr();
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);
        let deint_idx = _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 1, 3, 5, 7, 9, 11, 13, 15);

        let mut k = 0usize;
        while k + 8 <= frames {
            let v = _mm512_loadu_ps(s_ptr.add(k * 2));
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            let c = _mm512_maskz_min_ps(!nf, _mm512_max_ps(v, neg_lim), pos_lim);
            let deint = _mm512_permutexvar_ps(deint_idx, c);
            _mm256_storeu_ps(l_ptr.add(k), _mm512_castps512_ps256(deint));
            _mm256_storeu_ps(r_ptr.add(k), _mm512_extractf32x8_ps(deint, 1));
            k += 8;
        }
        while k < frames {
            *l_ptr.add(k) = sanitize_f32_scalar(*s_ptr.add(k * 2));
            *r_ptr.add(k) = sanitize_f32_scalar(*s_ptr.add(k * 2 + 1));
            k += 1;
        }
    }
}

/// 1-sample pipelined 4-wide SSE+FMA 4th-order Butterworth stereo anti-aliasing
/// filter (`[stage1_L, stage1_R, stage2_L, stage2_R]` in one XMM register).
/// Input `san_stereo` must already be sanitized to finite `[-1e6, 1e6]` with
/// `ANTI_DENORMAL` added.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
unsafe fn aa_biquad_cascaded_pipelined_fma(
    s1: &mut AaBiquadStage,
    s2: &mut AaBiquadStage,
    san_stereo: &[f32],
    l_ptr: *mut f32,
    r_ptr: *mut f32,
    frames: usize,
) {
    unsafe {
        use core::arch::x86_64::*;
        if frames == 0 {
            return;
        }
        let in_ptr = san_stereo.as_ptr();

        let (y1_0_l, y1_0_r) = s1.process_pair(*in_ptr, *in_ptr.add(1));
        if frames == 1 {
            let (y2_l, y2_r) = s2.process_pair(y1_0_l, y1_0_r);
            *l_ptr = y2_l;
            *r_ptr = y2_r;
            return;
        }

        let b0 = _mm_setr_ps(s1.b0, s1.b0, s2.b0, s2.b0);
        let c1 = _mm_setr_ps(
            s1.b1 - s1.a1 * s1.b0,
            s1.b1 - s1.a1 * s1.b0,
            s2.b1 - s2.a1 * s2.b0,
            s2.b1 - s2.a1 * s2.b0,
        );
        let c2 = _mm_setr_ps(
            s1.b2 - s1.a2 * s1.b0,
            s1.b2 - s1.a2 * s1.b0,
            s2.b2 - s2.a2 * s2.b0,
            s2.b2 - s2.a2 * s2.b0,
        );
        let neg_a1 = _mm_setr_ps(-s1.a1, -s1.a1, -s2.a1, -s2.a1);
        let neg_a2 = _mm_setr_ps(-s1.a2, -s1.a2, -s2.a2, -s2.a2);
        let mut z1 = _mm_setr_ps(s1.z1_l, s1.z1_r, s2.z1_l, s2.z1_r);
        let mut z2 = _mm_setr_ps(s1.z2_l, s1.z2_r, s2.z2_l, s2.z2_r);
        let mut y1_prev = _mm_setr_ps(y1_0_l, y1_0_r, 0.0, 0.0);

        for k in 1..frames {
            let in_k = _mm_castpd_ps(_mm_load_sd(in_ptr.add(k * 2) as *const f64));
            let x = _mm_movelh_ps(in_k, y1_prev);
            let y = _mm_fmadd_ps(b0, x, z1);
            let t1 = _mm_fmadd_ps(c1, x, z2);
            let t2 = _mm_mul_ps(c2, x);
            let next_z1 = _mm_fmadd_ps(neg_a1, z1, t1);
            z2 = _mm_fmadd_ps(neg_a2, z1, t2);
            z1 = next_z1;

            let hi = _mm_movehl_ps(y, y);
            _mm_store_ss(l_ptr.add(k - 1), hi);
            _mm_store_ss(r_ptr.add(k - 1), _mm_shuffle_ps::<0x55>(hi, hi));
            y1_prev = y;
        }

        let mut z1_arr = [0.0f32; 4];
        let mut z2_arr = [0.0f32; 4];
        _mm_storeu_ps(z1_arr.as_mut_ptr(), z1);
        _mm_storeu_ps(z2_arr.as_mut_ptr(), z2);
        s1.z1_l = z1_arr[0];
        s1.z1_r = z1_arr[1];
        s2.z1_l = z1_arr[2];
        s2.z1_r = z1_arr[3];
        s1.z2_l = z2_arr[0];
        s1.z2_r = z2_arr[1];
        s2.z2_l = z2_arr[2];
        s2.z2_r = z2_arr[3];

        let y1_last_l = _mm_cvtss_f32(y1_prev);
        let y1_last_r = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(y1_prev, y1_prev));
        let (y2_l, y2_r) = s2.process_pair(y1_last_l, y1_last_r);
        *l_ptr.add(frames - 1) = y2_l;
        *r_ptr.add(frames - 1) = y2_r;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn sanitize_add_antidenormal_avx512(src: &[f32], dst: &mut [core::mem::MaybeUninit<f32>]) {
    unsafe {
        use core::arch::x86_64::*;
        const ANTI_DENORMAL: f32 = 1.0e-25;
        let len = src.len().min(dst.len());
        let s_ptr = src.as_ptr();
        let d_ptr = dst.as_mut_ptr() as *mut f32;
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);
        let ad = _mm512_set1_ps(ANTI_DENORMAL);

        let mut i = 0usize;
        while i + 16 <= len {
            let v = _mm512_loadu_ps(s_ptr.add(i));
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            let c = _mm512_maskz_min_ps(!nf, _mm512_max_ps(v, neg_lim), pos_lim);
            _mm512_storeu_ps(d_ptr.add(i), _mm512_add_ps(c, ad));
            i += 16;
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let v = _mm512_maskz_loadu_ps(mask, s_ptr.add(i));
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            let c = _mm512_maskz_min_ps(!nf, _mm512_max_ps(v, neg_lim), pos_lim);
            _mm512_mask_storeu_ps(d_ptr.add(i), mask, _mm512_add_ps(c, ad));
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_deinterleave_stereo_avx2(
    in_stereo: &[f32],
    l_ptr: *mut f32,
    r_ptr: *mut f32,
    frames: usize,
) {
    unsafe {
        use core::arch::x86_64::*;
        let frames = (in_stereo.len() / 2).min(frames);
        let s_ptr = in_stereo.as_ptr();
        let neg_lim = _mm256_set1_ps(-1.0e6);
        let pos_lim = _mm256_set1_ps(1.0e6);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);

        let mut k = 0usize;
        while k + 4 <= frames {
            let v = _mm256_loadu_ps(s_ptr.add(k * 2));
            let fin = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v), inf, _CMP_LT_OQ);
            let c = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim), fin);
            let lo = _mm256_castps256_ps128(c);
            let hi = _mm256_extractf128_ps(c, 1);
            _mm_storeu_ps(l_ptr.add(k), _mm_shuffle_ps::<0x88>(lo, hi));
            _mm_storeu_ps(r_ptr.add(k), _mm_shuffle_ps::<0xDD>(lo, hi));
            k += 4;
        }
        while k < frames {
            *l_ptr.add(k) = sanitize_f32_scalar(*s_ptr.add(k * 2));
            *r_ptr.add(k) = sanitize_f32_scalar(*s_ptr.add(k * 2 + 1));
            k += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_add_antidenormal_avx2(src: &[f32], dst: &mut [core::mem::MaybeUninit<f32>]) {
    unsafe {
        use core::arch::x86_64::*;
        const ANTI_DENORMAL: f32 = 1.0e-25;
        let len = src.len().min(dst.len());
        let s_ptr = src.as_ptr();
        let d_ptr = dst.as_mut_ptr() as *mut f32;
        let neg_lim = _mm256_set1_ps(-1.0e6);
        let pos_lim = _mm256_set1_ps(1.0e6);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);
        let ad = _mm256_set1_ps(ANTI_DENORMAL);

        let mut i = 0usize;
        while i + 8 <= len {
            let v = _mm256_loadu_ps(s_ptr.add(i));
            let fin = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v), inf, _CMP_LT_OQ);
            let c = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim), fin);
            _mm256_storeu_ps(d_ptr.add(i), _mm256_add_ps(c, ad));
            i += 8;
        }
        while i < len {
            *d_ptr.add(i) = sanitize_f32_scalar(*s_ptr.add(i)) + ANTI_DENORMAL;
            i += 1;
        }
    }
}

/// 1. Jitter-Immune Windowed-Min DLL + 20-Tap Kaiser Windowed-Sinc Polyphase Resampler
pub struct ClockDriftResampler {
    phase: f64,
    /// Conversion from the 48 kHz network stream to the output device.
    ///
    /// This is the *input frames per output frame* ratio: an output device
    /// running at 44.1 kHz needs `48_000 / 44_100`, while a 48 kHz device
    /// needs `1.0`. `ratio` below is always `base_ratio * (1 + drift)`.
    pub base_ratio: f64,
    pub ratio: f64,
    hist_l: [f32; SINC_TAPS],
    hist_r: [f32; SINC_TAPS],
    /// Interleaved 20-frame delay line maintained in steady-state AVX-512 unity mode
    /// to avoid per-subframe deinterleave/re-interleave permutes. Lazily flushed back
    /// to planar `hist_l`/`hist_r` whenever any non-unity or fallback path executes.
    unity_hist: [f32; 48],
    unity_hist_dirty: bool,
    /// Bandwidth-scaled Kaiser-sinc table used only when downsampling (`base_ratio > 1.02`).
    custom_sinc: Option<Box<[[f32; SINC_TAPS]; SINC_PHASES + 1]>>,
    /// Running sum of (observed queue depth - clock setpoint) over the current
    /// 200-tick window. A windowed mean of the *error* cancels periodic HAL
    /// burst sawtooths while tracking both positive and negative drift.
    err_sum_window: f64,
    window_ticks: u32,
    integral_err: f64,
    low_jitter_fast_acq: bool,
    acq_windows: u32,
    sustained_excess_windows: u8,
    // 4th-order cascaded Butterworth anti-aliasing LPF (2 biquad stages, -24 dB/oct).
    // Active only when the input rate exceeds the output rate by >2% (44.1 kHz A2DP,
    // 96 kHz -> 48 kHz capture); completely bypassed (zero CPU cost) on native 48 kHz streams.
    aa_active: bool,
    aa_stage1: AaBiquadStage,
    aa_stage2: AaBiquadStage,
    #[cfg(target_arch = "x86_64")]
    has_avx512f_dq: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx512f_fma: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
    #[cfg(target_arch = "x86_64")]
    has_fma: bool,
    #[cfg(all(test, target_arch = "aarch64"))]
    force_scalar_neon: bool,
}

impl ClockDriftResampler {
    pub fn new() -> Self {
        Self {
            phase: 0.0,
            base_ratio: 1.0,
            ratio: 1.0,
            hist_l: [0.0; SINC_TAPS],
            hist_r: [0.0; SINC_TAPS],
            unity_hist: [0.0; 48],
            unity_hist_dirty: false,
            custom_sinc: None,
            err_sum_window: 0.0,
            window_ticks: 0,
            integral_err: 0.0,
            low_jitter_fast_acq: false,
            acq_windows: 0,
            sustained_excess_windows: 0,
            aa_active: false,
            aa_stage1: AaBiquadStage::identity(),
            aa_stage2: AaBiquadStage::identity(),
            #[cfg(target_arch = "x86_64")]
            has_avx512f_dq: std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512dq"),
            #[cfg(target_arch = "x86_64")]
            has_avx512f_fma: std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("fma"),
            #[cfg(target_arch = "x86_64")]
            has_avx2: std::arch::is_x86_feature_detected!("avx2"),
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
            #[cfg(target_arch = "x86_64")]
            has_fma: std::arch::is_x86_feature_detected!("fma"),
            #[cfg(all(test, target_arch = "aarch64"))]
            force_scalar_neon: false,
        }
    }

    /// Enable gated fast initial clock-drift acquisition (~10 s) when the caller
    /// observes a clean, low-jitter link (`jitter < 2 ms && empty_ticks == 0`).
    #[inline]
    pub fn set_low_jitter_fast_acq(&mut self, enabled: bool) {
        self.low_jitter_fast_acq = enabled;
    }

    /// Configure exact input -> output sample rates. Automatically enables the
    /// 4th-order Butterworth anti-aliasing filter + bandwidth-scaled Kaiser-sinc
    /// kernel only when downsampling (`ratio > 1.02`).
    #[inline]
    pub fn set_sample_rates(&mut self, input_rate_hz: u32, output_rate_hz: u32) {
        let in_r = input_rate_hz.clamp(8_000, 384_000) as f64;
        let out_r = output_rate_hz.clamp(8_000, 384_000) as f64;
        let new_base = in_r / out_r;
        if (new_base - self.base_ratio).abs() > 1e-9 {
            self.base_ratio = new_base;
            self.reset_clock_controller();
            self.configure_anti_aliasing(new_base);
            if new_base > 1.02 {
                let fc = (0.90 / new_base).clamp(0.05, 0.96);
                self.custom_sinc = Some(Box::new(build_sinc_table(fc)));
            } else {
                self.custom_sinc = None;
            }
        }
    }

    fn configure_anti_aliasing(&mut self, base_ratio: f64) {
        self.aa_stage1.reset_state();
        self.aa_stage2.reset_state();
        if base_ratio <= 1.02 {
            self.aa_active = false;
            return;
        }
        // 4th-order cascaded Butterworth (-24 dB/oct): Q1 = 1/(2*cos(pi/8)),
        // Q2 = 1/(2*cos(3*pi/8)). Cutoff at 0.45 * output_rate in input cycles.
        const Q1: f32 = 0.541_196_1;
        const Q2: f32 = 1.306_563;
        let norm_fc = (0.45 / base_ratio).clamp(0.02, 0.46) as f32;
        self.aa_stage1.configure_lowpass(norm_fc, Q1);
        self.aa_stage2.configure_lowpass(norm_fc, Q2);
        self.aa_active = true;
    }

    #[inline(always)]
    fn filter_input_pair(&mut self, in_l: f32, in_r: f32) -> (f32, f32) {
        let safe_l = if in_l.is_finite() { in_l.clamp(-1.0e6, 1.0e6) } else { 0.0 };
        let safe_r = if in_r.is_finite() { in_r.clamp(-1.0e6, 1.0e6) } else { 0.0 };
        if !self.aa_active {
            return (safe_l, safe_r);
        }
        const ANTI_DENORMAL: f32 = 1.0e-25;
        let (l1, r1) = self.aa_stage1.process_pair(safe_l + ANTI_DENORMAL, safe_r + ANTI_DENORMAL);
        self.aa_stage2.process_pair(l1, r1)
    }

    /// Batch sanitize + optional 4th-order Butterworth AA filter + deinterleave
    /// into planar `dst_l`/`dst_r` slices.
    #[inline]
    fn filter_input_chunk_planar(&mut self, in_stereo: &[f32], dst_l: &mut [f32], dst_r: &mut [f32]) {
        let frames = (in_stereo.len() / 2).min(dst_l.len()).min(dst_r.len());
        // SAFETY: `dst_l` and `dst_r` are valid, disjoint, writable slices of at least `frames` elements.
        unsafe {
            self.filter_input_chunk_planar_raw(in_stereo, dst_l.as_mut_ptr(), dst_r.as_mut_ptr(), frames);
        }
    }

    /// SAFETY: `dst_l` and `dst_r` must each be valid for writes of `frames` contiguous `f32` values
    /// (may point to uninitialized memory; writes every index in `0..frames` without reading).
    #[inline]
    unsafe fn filter_input_chunk_planar_raw(
        &mut self,
        in_stereo: &[f32],
        dst_l: *mut f32,
        dst_r: *mut f32,
        frames: usize,
    ) {
        let frames = (in_stereo.len() / 2).min(frames);
        if frames == 0 {
            return;
        }
        if !self.aa_active {
            #[cfg(target_arch = "x86_64")]
            if self.has_avx512f_dq {
                // SAFETY: Bounds clamped to `frames`, gated 1-to-1 by AVX-512F+DQ.
                unsafe {
                    sanitize_deinterleave_stereo_avx512(
                        &in_stereo[..frames * 2],
                        dst_l,
                        dst_r,
                        frames,
                    );
                }
                return;
            } else if self.has_avx2 {
                // SAFETY: Bounds clamped to `frames`, gated 1-to-1 by AVX2.
                unsafe {
                    sanitize_deinterleave_stereo_avx2(
                        &in_stereo[..frames * 2],
                        dst_l,
                        dst_r,
                        frames,
                    );
                }
                return;
            }
            #[cfg(all(target_arch = "aarch64", not(test)))]
            {
                // SAFETY: Bounds clamped to `frames`; NEON is mandatory on AArch64.
                unsafe {
                    sanitize_deinterleave_stereo_neon(
                        &in_stereo[..frames * 2],
                        dst_l,
                        dst_r,
                        frames,
                    );
                }
                return;
            }
            #[cfg(all(target_arch = "aarch64", test))]
            if !self.force_scalar_neon {
                // SAFETY: Bounds clamped to `frames`; NEON is mandatory on AArch64.
                unsafe {
                    sanitize_deinterleave_stereo_neon(
                        &in_stereo[..frames * 2],
                        dst_l,
                        dst_r,
                        frames,
                    );
                }
                return;
            }
            #[cfg(any(not(target_arch = "aarch64"), test))]
            {
                for k in 0..frames {
                    unsafe {
                        dst_l.add(k).write(sanitize_f32_scalar(in_stereo[k * 2]));
                        dst_r.add(k).write(sanitize_f32_scalar(in_stereo[k * 2 + 1]));
                    }
                }
                return;
            }
        }

        #[cfg(target_arch = "x86_64")]
        if self.has_fma {
            const MAX_BATCH: usize = 256;
            let mut offset = 0usize;
            let mut san = [core::mem::MaybeUninit::<f32>::uninit(); MAX_BATCH * 2];
            while offset < frames {
                let n = (frames - offset).min(MAX_BATCH);
                let n2 = n * 2;
                let src_slice = &in_stereo[offset * 2..(offset + n) * 2];
                // SAFETY: Each branch initializes every element of `san[..n2]` via
                // `MaybeUninit::write` or raw SIMD stores without ever creating `&mut [f32]`
                // over uninitialized bytes.
                if self.has_avx512f_dq {
                    unsafe {
                        sanitize_add_antidenormal_avx512(src_slice, &mut san[..n2]);
                    }
                } else if self.has_avx2 {
                    unsafe {
                        sanitize_add_antidenormal_avx2(src_slice, &mut san[..n2]);
                    }
                } else {
                    const ANTI_DENORMAL: f32 = 1.0e-25;
                    for i in 0..n2 {
                        san[i].write(sanitize_f32_scalar(src_slice[i]) + ANTI_DENORMAL);
                    }
                }
                // SAFETY: All `n2` elements in `san[..n2]` have been initialized above.
                let san_slice =
                    unsafe { core::slice::from_raw_parts(san.as_ptr() as *const f32, n2) };
                // SAFETY: `san_slice`, `dst_l`, `dst_r` all cover `n` frames; gated 1-to-1 by FMA.
                unsafe {
                    aa_biquad_cascaded_pipelined_fma(
                        &mut self.aa_stage1,
                        &mut self.aa_stage2,
                        san_slice,
                        dst_l.add(offset),
                        dst_r.add(offset),
                        n,
                    );
                }
                offset += n;
            }
            return;
        }

        for k in 0..frames {
            let (fl, fr) = self.filter_input_pair(in_stereo[k * 2], in_stereo[k * 2 + 1]);
            unsafe {
                dst_l.add(k).write(fl);
                dst_r.add(k).write(fr);
            }
        }
    }

    /// Point the resampler at the sample rate AAudio actually opened.
    ///
    /// Android may route output through a 44.1 kHz A2DP link even though the
    /// network stream is 48 kHz. Forcing 48 kHz into that route makes
    /// AudioFlinger resample through the normal mixer (where OEM effects such
    /// as Dolby live). Letting AAudio pick the route's native rate keeps the
    /// stream eligible for the low-latency mixer; this resampler then performs
    /// the 48 kHz-to-native conversion and the clock-drift correction in one
    /// pass. Changing the rate resets the drift controller because its queue
    /// observations were expressed in the previous output rate.
    #[inline]
    pub fn set_output_sample_rate(&mut self, output_rate_hz: u32) {
        self.set_sample_rates(crate::SAMPLE_RATE, output_rate_hz);
    }

    /// Convert an output-sample count into 2.5 ms network subframes.
    ///
    /// The decoupler is filled at the output rate, so `240` samples are one
    /// subframe only when that rate is 48 kHz. At 44.1 kHz one subframe is
    /// `240 / 1.088...` ~= 220.5 samples; without this conversion the client
    /// would overestimate its buffer depth and let the DAC run dry.
    #[inline]
    pub fn samples_to_subframes(&self, samples: usize) -> f32 {
        (samples as f64 * self.base_ratio / crate::SUBFRAME_STEREO_SAMPLES as f64) as f32
    }

    /// Convert 2.5 ms subframes into an output-sample count for the current
    /// output rate. Rounded to a whole stereo frame so L/R stay aligned.
    #[inline]
    pub fn subframes_to_samples(&self, subframes: usize) -> usize {
        let samples = (subframes as f64 * crate::SUBFRAME_STEREO_SAMPLES as f64) / self.base_ratio;
        let rounded = (samples.round() as usize) & !1;
        if subframes == 0 {
            0
        } else {
            rounded.max(2)
        }
    }

    /// Clear the in-progress 500 ms error window after a stall/PLC event while
    /// preserving the learned steady-state crystal offset (`integral_err`, `ratio`).
    #[inline]
    pub fn reset_clock_window(&mut self) {
        self.err_sum_window = 0.0;
        self.window_ticks = 0;
        self.sustained_excess_windows = 0;
    }

    /// Flush sinc delay line, anti-aliasing biquad state, and phase on DTX wake.
    #[inline]
    pub fn reset_filter_state(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        self.unity_hist.fill(0.0);
        self.unity_hist_dirty = false;
        self.aa_stage1.reset_state();
        self.aa_stage2.reset_state();
        self.phase = 0.0;
    }

    /// Reset the entire clock-drift controller (`ratio`, `integral_err`,
    /// `acq_windows`, and the active error window) back to `base_ratio` while
    /// preserving the configured sample-rate ratio and filter state.
    #[inline]
    pub fn reset_clock_controller(&mut self) {
        self.ratio = self.base_ratio;
        self.integral_err = 0.0;
        self.acq_windows = 0;
        self.err_sum_window = 0.0;
        self.window_ticks = 0;
        self.sustained_excess_windows = 0;
    }

    /// Observe current queue depth every 2.5ms subframe.
    /// Uses a 200-subframe (500ms) error-relative windowed mean so periodic HAL
    /// bursts cancel out while tracking both positive and negative crystal drift.
    #[inline]
    pub fn update_clock_loop(&mut self, current_queued_subframes: f32, target_min_subframes: f32) {
        if !current_queued_subframes.is_finite() || !target_min_subframes.is_finite() {
            return;
        }
        self.err_sum_window += (current_queued_subframes as f64) - (target_min_subframes as f64);
        self.window_ticks += 1;

        if self.window_ticks >= 200 {
            let raw_err = self.err_sum_window / (self.window_ticks as f64);
            // Bound single-window error as anti-windup against AP clump dumps /
            // transient backlog spikes.
            let err = raw_err.clamp(-6.0, 6.0);
            let fast_acq = self.low_jitter_fast_acq && self.acq_windows < 20;

            // Hold the learned crystal offset inside the deadband rather than
            // decaying it. Anti-windup clamps per-window steps; +/-120.0 gives
            // +/-600 ppm steady-state integral authority for real crystals.
            if err.abs() > CLOCK_LOOP_INTEGRAL_DEADBAND_SUBFRAMES {
                let ki_step = if fast_acq { 2.5 } else { 0.6 };
                let step = err.clamp(-1.0, 1.0) * ki_step;
                self.integral_err = (self.integral_err + step).clamp(-120.0, 120.0);
            }

            // Symmetric +/- 600 ppm crystal-drift authority in steady state, with an
            // inaudible (+1100 ppm max, ~1.9 cents) proportional excess-cushion drain
            // when `raw_err > 4.0` (>10 ms above target) so post-spike latency recovers
            // ~2x faster without winding up `integral_err`.
            const KP: f64 = 0.00012;
            const MAX_DRIFT_RATIO: f64 = 0.0006;
            const MAX_EXCESS_DRAIN_RATIO: f64 = 0.0011;
            const MAX_FAST_STEP_RATIO: f64 = 0.000025; // <= 25 ppm per 500 ms window
            if raw_err > 4.0 {
                self.sustained_excess_windows = self.sustained_excess_windows.saturating_add(1);
            } else {
                self.sustained_excess_windows = 0;
            }
            // Only unlock proportional excess-cushion drain after >=2 consecutive
            // 500 ms windows (>=1.0 s) above target so single-window AP clump
            // dumps remain strictly anti-windup clamped at +/- 600 ppm.
            let (max_pos_ratio, p_term) = if raw_err > 4.0 && self.sustained_excess_windows >= 2 {
                let excess_err = raw_err.clamp(4.0, 14.0);
                (MAX_EXCESS_DRAIN_RATIO, KP * excess_err)
            } else {
                (MAX_DRIFT_RATIO, KP * err)
            };
            let corr = (p_term + 0.000005 * self.integral_err)
                .clamp(-MAX_DRIFT_RATIO, max_pos_ratio);
            let target_ratio = self.base_ratio * (1.0 + corr);

            let prev_ratio = if self.ratio.is_finite() && self.ratio > 1e-9 {
                self.ratio
            } else {
                self.base_ratio
            };
            let ema = if fast_acq { 0.40 } else { 0.25 };
            let mut next_ratio = (1.0 - ema) * prev_ratio + ema * target_ratio;
            if fast_acq {
                let max_delta = self.base_ratio * MAX_FAST_STEP_RATIO;
                next_ratio = next_ratio.clamp(prev_ratio - max_delta, prev_ratio + max_delta);
            }
            if next_ratio.is_finite() {
                self.ratio = next_ratio.max(1e-9);
            }
            self.acq_windows = self.acq_windows.saturating_add(1);
            self.err_sum_window = 0.0;
            self.window_ticks = 0;
        }
    }

    #[inline(always)]
    fn sanitize_phase_and_ratio(&mut self) {
        if !self.ratio.is_finite() || self.ratio <= 1e-9 {
            self.ratio = if self.base_ratio.is_finite() && self.base_ratio > 1e-9 {
                self.base_ratio
            } else {
                1.0
            };
        }
        if !self.phase.is_finite() || self.phase < 0.0 {
            self.phase = 0.0;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[cold]
    #[inline(never)]
    fn sync_planar_to_unity_hist(&mut self) {
        for k in 0..SINC_TAPS {
            self.unity_hist[8 + k * 2] = self.hist_l[k];
            self.unity_hist[8 + k * 2 + 1] = self.hist_r[k];
        }
        self.unity_hist_dirty = true;
    }

    #[cold]
    #[inline(never)]
    fn flush_unity_hist_to_planar(&mut self) {
        for k in 0..SINC_TAPS {
            self.hist_l[k] = self.unity_hist[8 + k * 2];
            self.hist_r[k] = self.unity_hist[8 + k * 2 + 1];
        }
        self.unity_hist_dirty = false;
    }

    #[inline(always)]
    fn push_history_pair(&mut self, fl: f32, fr: f32) {
        self.hist_l.copy_within(1..SINC_TAPS, 0);
        self.hist_r.copy_within(1..SINC_TAPS, 0);
        self.hist_l[SINC_TAPS - 1] = fl;
        self.hist_r[SINC_TAPS - 1] = fr;
    }

    #[inline(always)]
    fn interpolate_sinc_stereo(
        ratio: f64,
        phase: f64,
        hist_l: &[f32; SINC_TAPS],
        hist_r: &[f32; SINC_TAPS],
        table: &[[f32; SINC_TAPS]; SINC_PHASES + 1],
    ) -> (f32, f32) {
        // Preserve bit-exact unity pass-through ONLY when truly locked at 1:1
        // with zero fractional phase; all other ratios (96/192 kHz DACs, 44.1
        // kHz, active clock-drift slewing) use the continuous Kaiser-sinc table
        // at every phase including 0.0 so no phase-0/1 discontinuity occurs.
        if ratio == 1.0 && phase == 0.0 {
            return (hist_l[SINC_CENTER], hist_r[SINC_CENTER]);
        }
        let frac = (phase as f32).clamp(0.0, 1.0);
        let scaled = frac * (SINC_PHASES as f32);
        let idx = (scaled as usize).min(SINC_PHASES - 1);
        let alpha = scaled - (idx as f32);
        #[cfg(not(target_arch = "aarch64"))]
        let one_minus = 1.0 - alpha;
        let row0 = &table[idx];
        let row1 = &table[idx + 1];

        #[cfg(target_arch = "x86_64")]
        {
            if (dsp_cpu_flags() & DSP_CPU_AVX2_FMA) != 0 {
                // SAFETY: All slices are fixed-size [f32; 20] and gated by cached AVX2+FMA detection.
                return unsafe {
                    interpolate_sinc_kernel_avx2_fma(hist_l, hist_r, row0, row1, one_minus, alpha)
                };
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: All slices are fixed-size [f32; 20]; NEON is mandatory on AArch64.
            unsafe {
                interpolate_sinc_kernel_neon(
                    hist_l.as_ptr(),
                    hist_r.as_ptr(),
                    row0.as_ptr(),
                    row1.as_ptr(),
                    alpha,
                )
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        interpolate_sinc_kernel_scalar(hist_l, hist_r, row0, row1, one_minus, alpha)
    }

    /// Exact number of input stereo frames required by [`Self::process_pull`]
    /// and [`Self::process_from_ring`] to produce `out_frames` output stereo
    /// frames at the current phase and ratio.
    ///
    /// Executes the exact same IEEE-754 `phase += ratio` / `phase -= 1.0`
    /// recurrence as the inner resampler loop so batched pulls never over-read
    /// or discard a popped frame on rounding boundaries.
    #[inline]
    pub fn needed_input_frames(&self, out_frames: usize) -> usize {
        let ratio = if self.ratio.is_finite() && self.ratio > 1e-9 {
            self.ratio.min(64.0)
        } else if self.base_ratio.is_finite() && self.base_ratio > 1e-9 {
            self.base_ratio.min(64.0)
        } else {
            1.0
        };
        let mut p = if self.phase.is_finite() && self.phase >= 0.0 {
            self.phase.min(64.0)
        } else {
            0.0
        };
        let mut shifts = 0usize;
        for _ in 0..out_frames {
            while p >= 1.0 {
                shifts += 1;
                p -= 1.0;
            }
            p += ratio;
        }
        while p >= 1.0 {
            shifts += 1;
            p -= 1.0;
        }
        shifts
    }

    /// Equivalent to `self.needed_input_frames(out_frames).min(limit)`, with an
    /// O(1) fast path when `out_frames * ratio >= limit + 2` and early break at
    /// `shifts >= limit` so large output buffers never waste thousands of loop
    /// iterations computing shifts that will immediately be clamped.
    #[inline]
    pub fn needed_input_frames_capped(&self, out_frames: usize, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let ratio = if self.ratio.is_finite() && self.ratio > 1e-9 {
            self.ratio.min(64.0)
        } else if self.base_ratio.is_finite() && self.base_ratio > 1e-9 {
            self.base_ratio.min(64.0)
        } else {
            1.0
        };
        if (out_frames as f64) * ratio >= limit.saturating_add(2) as f64 {
            return limit;
        }
        let mut p = if self.phase.is_finite() && self.phase >= 0.0 {
            self.phase.min(64.0)
        } else {
            0.0
        };
        let mut shifts = 0usize;
        for _ in 0..out_frames {
            while p >= 1.0 {
                shifts += 1;
                if shifts >= limit {
                    return limit;
                }
                p -= 1.0;
            }
            p += ratio;
        }
        while p >= 1.0 {
            shifts += 1;
            if shifts >= limit {
                return limit;
            }
            p -= 1.0;
        }
        shifts
    }

    /// Resamples interleaved stereo input into interleaved stereo output.
    /// Returns number of stereo frames (sample pairs) written to `out_stereo`.
    pub fn process(&mut self, in_stereo: &[f32], out_stereo: &mut [f32]) -> usize {
        self.sanitize_phase_and_ratio();
        let in_frames = in_stereo.len() / 2;
        let max_out_frames = out_stereo.len() / 2;

        // Unity 1:1 fast path: exact 11-frame delay + [-1e6, 1e6] sanitization/clamp,
        // reusing the fused AVX-512/AVX2 unity kernels without planar deinterleaving.
        if self.ratio == 1.0
            && self.phase == 0.0
            && !self.aa_active
            && in_frames > 0
            && max_out_frames > 0
        {
            let frames = in_frames.min(max_out_frames);
            let req_samples = frames * 2;
            const DELAY: usize = SINC_TAPS - SINC_CENTER; // 11
            if frames >= SINC_TAPS {
                #[cfg(target_arch = "x86_64")]
                {
                    if req_samples >= 48 && self.has_avx512f_dq {
                        if !self.unity_hist_dirty {
                            self.sync_planar_to_unity_hist();
                        }
                        // SAFETY: `in_stereo` and `out_stereo` cover `req_samples >= 48`,
                        // gated 1-to-1 by AVX-512F+DQ detection.
                        unsafe {
                            unity_contiguous_avx512(
                                in_stereo.as_ptr(),
                                out_stereo.as_mut_ptr(),
                                &mut self.unity_hist,
                                req_samples,
                            );
                        }
                        return frames;
                    }
                    if req_samples >= 48 && self.has_avx2 {
                        if !self.unity_hist_dirty {
                            self.sync_planar_to_unity_hist();
                        }
                        // SAFETY: `in_stereo` and `out_stereo` cover `req_samples >= 48`,
                        // gated 1-to-1 by AVX2 detection.
                        unsafe {
                            unity_contiguous_avx2(
                                in_stereo.as_ptr(),
                                out_stereo.as_mut_ptr(),
                                &mut self.unity_hist,
                                req_samples,
                            );
                        }
                        return frames;
                    }
                }
                if self.unity_hist_dirty {
                    self.flush_unity_hist_to_planar();
                }
                let direct_samples = (frames - DELAY) * 2;
                let dst_start = DELAY * 2;
                for k in 0..DELAY {
                    out_stereo[k * 2] = self.hist_l[SINC_CENTER + k];
                    out_stereo[k * 2 + 1] = self.hist_r[SINC_CENTER + k];
                }
                sanitize_copy_f32(
                    &in_stereo[..direct_samples],
                    &mut out_stereo[dst_start..dst_start + direct_samples],
                );
                const FROM_OUT: usize = SINC_TAPS - DELAY; // 9
                let out_tail_start = req_samples - FROM_OUT * 2;
                for k in 0..FROM_OUT {
                    self.hist_l[k] = out_stereo[out_tail_start + k * 2];
                    self.hist_r[k] = out_stereo[out_tail_start + k * 2 + 1];
                }
                let mut tail_san = [0.0f32; DELAY * 2];
                sanitize_copy_f32(&in_stereo[direct_samples..req_samples], &mut tail_san);
                for k in 0..DELAY {
                    self.hist_l[FROM_OUT + k] = tail_san[k * 2];
                    self.hist_r[FROM_OUT + k] = tail_san[k * 2 + 1];
                }
                return frames;
            }
            // Short unity path (1 <= frames < SINC_TAPS).
            if self.unity_hist_dirty {
                self.flush_unity_hist_to_planar();
            }
            let from_hist = frames.min(DELAY);
            for k in 0..from_hist {
                out_stereo[k * 2] = self.hist_l[SINC_CENTER + k];
                out_stereo[k * 2 + 1] = self.hist_r[SINC_CENTER + k];
            }
            let mut in_san = [0.0f32; (SINC_TAPS - 1) * 2];
            sanitize_copy_f32(&in_stereo[..req_samples], &mut in_san[..req_samples]);
            if frames > DELAY {
                let direct_samples = (frames - DELAY) * 2;
                out_stereo[DELAY * 2..DELAY * 2 + direct_samples]
                    .copy_from_slice(&in_san[..direct_samples]);
            }
            let keep = SINC_TAPS - frames;
            self.hist_l.copy_within(frames..SINC_TAPS, 0);
            self.hist_r.copy_within(frames..SINC_TAPS, 0);
            for k in 0..frames {
                self.hist_l[keep + k] = in_san[k * 2];
                self.hist_r[keep + k] = in_san[k * 2 + 1];
            }
            return frames;
        }

        if self.unity_hist_dirty {
            self.flush_unity_hist_to_planar();
        }
        let mut in_idx = 0usize;
        let mut out_idx = 0usize;
        let default_table = sinc_table();

        if in_frames > 0 && max_out_frames > 0 {
            const CHUNK: usize = 256;
            let mut buf_l = [core::mem::MaybeUninit::<f32>::uninit(); SINC_TAPS + CHUNK];
            let mut buf_r = [core::mem::MaybeUninit::<f32>::uninit(); SINC_TAPS + CHUNK];
            while in_idx < in_frames && out_idx < max_out_frames {
                let rem_in = in_frames - in_idx;
                let rem_out = max_out_frames - out_idx;
                let limit = rem_in.min(CHUNK);
                // When the AA filter is inactive, deinterleave+sanitize is stateless
                // and `resample_window_*` stops at `rem_out` and returns exact `consumed`,
                // so calling the serial f64 `needed_input_frames_capped` loop is redundant.
                let chunk = if self.aa_active {
                    self.needed_input_frames_capped(rem_out, limit)
                } else {
                    limit
                };
                let bl_ptr = buf_l.as_mut_ptr() as *mut f32;
                let br_ptr = buf_r.as_mut_ptr() as *mut f32;
                // SAFETY: `0..SINC_TAPS` are initialized from `self.hist_l`/`self.hist_r` and
                // `SINC_TAPS..SINC_TAPS + chunk` are initialized by `filter_input_chunk_planar_raw`
                // before forming initialized `&[f32]` slices of length `SINC_TAPS + chunk`.
                let (bl, br) = unsafe {
                    core::ptr::copy_nonoverlapping(self.hist_l.as_ptr(), bl_ptr, SINC_TAPS);
                    core::ptr::copy_nonoverlapping(self.hist_r.as_ptr(), br_ptr, SINC_TAPS);
                    self.filter_input_chunk_planar_raw(
                        &in_stereo[in_idx * 2..(in_idx + chunk) * 2],
                        bl_ptr.add(SINC_TAPS),
                        br_ptr.add(SINC_TAPS),
                        chunk,
                    );
                    (
                        core::slice::from_raw_parts(bl_ptr as *const f32, SINC_TAPS + chunk),
                        core::slice::from_raw_parts(br_ptr as *const f32, SINC_TAPS + chunk),
                    )
                };
                let table = self.custom_sinc.as_deref().unwrap_or(default_table);
                let out_slice = &mut out_stereo[out_idx * 2..(out_idx + rem_out) * 2];
                let (consumed, produced) = {
                    #[cfg(target_arch = "x86_64")]
                    {
                        // SAFETY: `bl`/`br` have `SINC_TAPS + chunk` valid floats,
                        // `out_slice` has `rem_out * 2` floats, and each tier is gated 1-to-1.
                        // Prefer AVX2+FMA over AVX-512F+FMA on 20-tap polyphase sinc:
                        // empirical bench shows 922 ns (AVX2) vs 1205 ns (AVX-512F)
                        // because AVX2 avoids ZMM extractf32x4 lane-crossing stalls.
                        if self.has_avx2_fma {
                            unsafe {
                                resample_window_avx2_fma(
                                    bl.as_ptr(),
                                    br.as_ptr(),
                                    chunk,
                                    out_slice,
                                    &mut self.phase,
                                    self.ratio,
                                    table,
                                )
                            }
                        } else if self.has_avx512f_fma {
                            unsafe {
                                resample_window_avx512_fma(
                                    bl.as_ptr(),
                                    br.as_ptr(),
                                    chunk,
                                    out_slice,
                                    &mut self.phase,
                                    self.ratio,
                                    table,
                                )
                            }
                        } else {
                            resample_window_scalar(
                                bl,
                                br,
                                chunk,
                                out_slice,
                                &mut self.phase,
                                self.ratio,
                                table,
                            )
                        }
                    }
                    #[cfg(all(target_arch = "aarch64", not(test)))]
                    {
                        // SAFETY: `bl`/`br` have `SINC_TAPS + chunk` valid floats,
                        // `out_slice` has `rem_out * 2` floats; NEON is mandatory on AArch64.
                        unsafe {
                            resample_window_neon(
                                bl.as_ptr(),
                                br.as_ptr(),
                                chunk,
                                out_slice,
                                &mut self.phase,
                                self.ratio,
                                table,
                            )
                        }
                    }
                    #[cfg(all(target_arch = "aarch64", test))]
                    {
                        if self.force_scalar_neon {
                            resample_window_scalar(
                                bl,
                                br,
                                chunk,
                                out_slice,
                                &mut self.phase,
                                self.ratio,
                                table,
                            )
                        } else {
                            // SAFETY: `bl`/`br` have `SINC_TAPS + chunk` valid floats,
                            // `out_slice` has `rem_out * 2` floats; NEON is mandatory on AArch64.
                            unsafe {
                                resample_window_neon(
                                    bl.as_ptr(),
                                    br.as_ptr(),
                                    chunk,
                                    out_slice,
                                    &mut self.phase,
                                    self.ratio,
                                    table,
                                )
                            }
                        }
                    }
                    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                    {
                        resample_window_scalar(
                            bl,
                            br,
                            chunk,
                            out_slice,
                            &mut self.phase,
                            self.ratio,
                            table,
                        )
                    }
                };
                self.hist_l.copy_from_slice(&bl[consumed..consumed + SINC_TAPS]);
                self.hist_r.copy_from_slice(&br[consumed..consumed + SINC_TAPS]);
                in_idx += consumed;
                out_idx += produced;
                if consumed == 0 && produced == 0 {
                    break;
                }
            }
        }
        out_idx
    }

    /// Pull-mode resampler: consumes `in_stereo` (sized via
    /// [`Self::needed_input_frames`]) and fills `out_stereo`, emitting any
    /// trailing output frames satisfied by the updated history window after the
    /// final input frame is shifted in.
    pub fn process_pull(&mut self, in_stereo: &[f32], out_stereo: &mut [f32]) -> usize {
        if self.unity_hist_dirty {
            self.flush_unity_hist_to_planar();
        }
        self.sanitize_phase_and_ratio();
        let max_out_frames = out_stereo.len() / 2;
        let mut out_idx = self.process(in_stereo, out_stereo);
        if self.phase < 1.0 && out_idx < max_out_frames && self.unity_hist_dirty {
            self.flush_unity_hist_to_planar();
        }
        let default_table = sinc_table();
        while self.phase < 1.0 && out_idx < max_out_frames {
            let (l, r) = Self::interpolate_sinc_stereo(self.ratio, self.phase, &self.hist_l, &self.hist_r, self.custom_sinc.as_deref().unwrap_or(default_table));
            out_stereo[out_idx * 2] = l;
            out_stereo[out_idx * 2 + 1] = r;
            out_idx += 1;
            self.phase += self.ratio;
        }
        out_idx
    }

    /// Pull-mode resampler driven directly by a [`BurstDecouplerRing`].
    ///
    /// Pops input from `ring` if and only if `self.phase >= 1.0`,
    /// eliminating any IEEE-754 rounding discrepancy between `floor(phase + N*ratio)`
    /// and repeated `phase += ratio` additions. Guarantees that every sample in
    /// `out_stereo` is filled and zero popped input frames are ever discarded.
    /// Input is pulled in batches of at most 64 stereo frames (128 samples) to
    /// keep the ring access count low; the fade/dither behavior of
    /// `pop_exact_or_dither` is preserved unchanged.
    pub fn process_from_ring(
        &mut self,
        ring: &BurstDecouplerRing,
        dither_rng: &mut u32,
        out_stereo: &mut [f32],
    ) {
        let out_frames = out_stereo.len() / 2;
        if out_frames == 0 {
            return;
        }

        if self.ratio == 1.0 && self.phase == 0.0 && !self.aa_active {
            self.process_from_ring_unity(ring, dither_rng, out_stereo, out_frames);
            return;
        }
        self.sanitize_phase_and_ratio();
        if self.unity_hist_dirty {
            self.flush_unity_hist_to_planar();
        }

        // Stack-only batch scratch: at most 64 stereo frames per ring access,
        // no heap. `needed_input_frames` runs the exact phase recurrence below,
        // so `to_pop` matches the true shift count bit-for-bit and zero popped
        // frames are ever stranded in `scratch`.
        let default_table = sinc_table();
        let mut to_pop = self.needed_input_frames(out_frames);
        let mut out_idx = 0usize;
        let mut scratch = [0.0f32; 128];
        let mut buf_l = [0.0f32; SINC_TAPS + 64];
        let mut buf_r = [0.0f32; SINC_TAPS + 64];

        while out_idx < out_frames || to_pop > 0 {
            let pull_frames = to_pop.min(64);
            buf_l[..SINC_TAPS].copy_from_slice(&self.hist_l);
            buf_r[..SINC_TAPS].copy_from_slice(&self.hist_r);
            if pull_frames > 0 {
                ring.pop_exact_or_dither(&mut scratch[..pull_frames * 2], dither_rng);
                to_pop -= pull_frames;
                self.filter_input_chunk_planar(
                    &scratch[..pull_frames * 2],
                    &mut buf_l[SINC_TAPS..SINC_TAPS + pull_frames],
                    &mut buf_r[SINC_TAPS..SINC_TAPS + pull_frames],
                );
            }
            let rem_out = out_frames - out_idx;
            let table = self.custom_sinc.as_deref().unwrap_or(default_table);
            let out_slice = &mut out_stereo[out_idx * 2..(out_idx + rem_out) * 2];
            let (consumed, produced) = {
                #[cfg(target_arch = "x86_64")]
                {
                    // SAFETY: `buf_l`/`buf_r` have `SINC_TAPS + pull_frames` valid floats,
                    // `out_slice` has `rem_out * 2` floats, each tier gated 1-to-1.
                    if self.has_avx2_fma {
                        unsafe {
                            resample_window_avx2_fma(
                                buf_l.as_ptr(),
                                buf_r.as_ptr(),
                                pull_frames,
                                out_slice,
                                &mut self.phase,
                                self.ratio,
                                table,
                            )
                        }
                    } else if self.has_avx512f_fma {
                        unsafe {
                            resample_window_avx512_fma(
                                buf_l.as_ptr(),
                                buf_r.as_ptr(),
                                pull_frames,
                                out_slice,
                                &mut self.phase,
                                self.ratio,
                                table,
                            )
                        }
                    } else {
                        resample_window_scalar(
                            &buf_l,
                            &buf_r,
                            pull_frames,
                            out_slice,
                            &mut self.phase,
                            self.ratio,
                            table,
                        )
                    }
                }
                #[cfg(all(target_arch = "aarch64", not(test)))]
                {
                    // SAFETY: `buf_l`/`buf_r` have `SINC_TAPS + pull_frames` valid floats,
                    // `out_slice` has `rem_out * 2` floats; NEON is mandatory on AArch64.
                    unsafe {
                        resample_window_neon(
                            buf_l.as_ptr(),
                            buf_r.as_ptr(),
                            pull_frames,
                            out_slice,
                            &mut self.phase,
                            self.ratio,
                            table,
                        )
                    }
                }
                #[cfg(all(target_arch = "aarch64", test))]
                {
                    if self.force_scalar_neon {
                        resample_window_scalar(
                            &buf_l,
                            &buf_r,
                            pull_frames,
                            out_slice,
                            &mut self.phase,
                            self.ratio,
                            table,
                        )
                    } else {
                        // SAFETY: `buf_l`/`buf_r` have `SINC_TAPS + pull_frames` valid floats,
                        // `out_slice` has `rem_out * 2` floats; NEON is mandatory on AArch64.
                        unsafe {
                            resample_window_neon(
                                buf_l.as_ptr(),
                                buf_r.as_ptr(),
                                pull_frames,
                                out_slice,
                                &mut self.phase,
                                self.ratio,
                                table,
                            )
                        }
                    }
                }
                #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                {
                    resample_window_scalar(
                        &buf_l,
                        &buf_r,
                        pull_frames,
                        out_slice,
                        &mut self.phase,
                        self.ratio,
                        table,
                    )
                }
            };
            self.hist_l.copy_from_slice(&buf_l[consumed..consumed + SINC_TAPS]);
            self.hist_r.copy_from_slice(&buf_r[consumed..consumed + SINC_TAPS]);
            out_idx += produced;
            if consumed == 0 && produced == 0 {
                // Defensive FP-boundary guard: pull 1 frame if phase >= 1.0.
                if self.phase >= 1.0 {
                    ring.pop_exact_or_dither(&mut scratch[..2], dither_rng);
                    let (fl, fr) = self.filter_input_pair(scratch[0], scratch[1]);
                    self.push_history_pair(fl, fr);
                    self.phase -= 1.0;
                } else {
                    break;
                }
            }
        }
    }

    /// Bit-exact unity fast path (native 48 kHz with zero drift and no AA filter):
    /// preserves the exact 11-frame (`SINC_TAPS - SINC_CENTER`) delay line and NaN
    /// sanitization while avoiding per-sample phase math, `needed_input_frames()`,
    /// and sinc table lookups. Outlined so the drifting loop stays compact.
    #[inline]
    fn process_from_ring_unity(
        &mut self,
        ring: &BurstDecouplerRing,
        dither_rng: &mut u32,
        out_stereo: &mut [f32],
        out_frames: usize,
    ) {
        const DELAY: usize = SINC_TAPS - SINC_CENTER; // 11
        let req_samples = out_frames * 2;

        // Zero-scratch steady-state fast path: read directly from `ring.buf`,
        // sanitize in-flight with AVX2 into `out_stereo`, and update `hist_l/r`
        // without allocating or zero-initializing a stack scratch buffer.
        if out_frames >= SINC_TAPS
            && !ring.discard_pending.0.load(Ordering::Acquire)
            && !ring.needs_recovery_fade.0.load(Ordering::Relaxed)
        {
            let r = ring.read_idx.0.load(Ordering::Relaxed);
            let w = ring.write_idx.0.load(Ordering::Acquire);
            if w.wrapping_sub(r) >= req_samples {
                let buf_ptr = ring.buf.as_ptr() as *const f32;
                let first_off = r & FIFO_MASK;
                let direct_samples = (out_frames - DELAY) * 2;
                let dst_start = DELAY * 2;

                let first_avail = FIFO_CAPACITY - first_off;
                if first_avail >= req_samples {
                    // Single contiguous run (no wraparound: ~99.6% of subframes).
                    #[cfg(target_arch = "x86_64")]
                    {
                        if req_samples >= 48 && self.has_avx512f_dq {
                            if !self.unity_hist_dirty {
                                self.sync_planar_to_unity_hist();
                            }
                            // SAFETY: `first_off + req_samples <= FIFO_CAPACITY`, `out_stereo.len() >= req_samples`,
                            // `out_frames >= SINC_TAPS`, and gated by AVX-512F+DQ detection.
                            unsafe {
                                unity_contiguous_avx512(
                                    buf_ptr.add(first_off),
                                    out_stereo.as_mut_ptr(),
                                    &mut self.unity_hist,
                                    req_samples,
                                );
                            }
                            ring.read_idx.0.store(r.wrapping_add(req_samples), Ordering::Release);
                            return;
                        }
                        if req_samples >= 48 && self.has_avx2 {
                            if !self.unity_hist_dirty {
                                self.sync_planar_to_unity_hist();
                            }
                            // SAFETY: `first_off + req_samples <= FIFO_CAPACITY`, `out_stereo.len() >= req_samples`,
                            // `out_frames >= SINC_TAPS`, and gated 1-to-1 by AVX2 detection.
                            unsafe {
                                unity_contiguous_avx2(
                                    buf_ptr.add(first_off),
                                    out_stereo.as_mut_ptr(),
                                    &mut self.unity_hist,
                                    req_samples,
                                );
                            }
                            ring.read_idx.0.store(r.wrapping_add(req_samples), Ordering::Release);
                            return;
                        }
                    }

                    if self.unity_hist_dirty {
                        self.flush_unity_hist_to_planar();
                    }

                    // 1. Emit the 11 delayed frames from history.
                    for k in 0..DELAY {
                        out_stereo[k * 2] = self.hist_l[SINC_CENTER + k];
                        out_stereo[k * 2 + 1] = self.hist_r[SINC_CENTER + k];
                    }

                    // SAFETY: `first_off + req_samples <= FIFO_CAPACITY` and `avail >= req_samples`
                    // under SPSC ownership (consumer owns `r..w`).
                    let ring_slice = unsafe {
                        core::slice::from_raw_parts(buf_ptr.add(first_off), req_samples)
                    };
                    sanitize_copy_f32(
                        &ring_slice[..direct_samples],
                        &mut out_stereo[dst_start..dst_start + direct_samples],
                    );

                    const FROM_OUT: usize = SINC_TAPS - DELAY; // 9
                    let out_tail_start = req_samples - FROM_OUT * 2;
                    for k in 0..FROM_OUT {
                        self.hist_l[k] = out_stereo[out_tail_start + k * 2];
                        self.hist_r[k] = out_stereo[out_tail_start + k * 2 + 1];
                    }
                    let mut tail_san = [0.0f32; DELAY * 2];
                    sanitize_copy_f32(&ring_slice[direct_samples..req_samples], &mut tail_san);
                    for k in 0..DELAY {
                        self.hist_l[FROM_OUT + k] = tail_san[k * 2];
                        self.hist_r[FROM_OUT + k] = tail_san[k * 2 + 1];
                    }
                } else {
                    if self.unity_hist_dirty {
                        self.flush_unity_hist_to_planar();
                    }
                    // 1. Emit the 11 delayed frames from history.
                    for k in 0..DELAY {
                        out_stereo[k * 2] = self.hist_l[SINC_CENTER + k];
                        out_stereo[k * 2 + 1] = self.hist_r[SINC_CENTER + k];
                    }
                    // Wraparound split across physical end of ring buffer.
                    let part1 = direct_samples.min(first_avail);
                    if part1 > 0 {
                        let s1 = unsafe {
                            core::slice::from_raw_parts(buf_ptr.add(first_off), part1)
                        };
                        sanitize_copy_f32(s1, &mut out_stereo[dst_start..dst_start + part1]);
                    }
                    if part1 < direct_samples {
                        let part2 = direct_samples - part1;
                        let s2 = unsafe { core::slice::from_raw_parts(buf_ptr, part2) };
                        sanitize_copy_f32(
                            s2,
                            &mut out_stereo[dst_start + part1..dst_start + direct_samples],
                        );
                    }
                    const FROM_OUT: usize = SINC_TAPS - DELAY; // 9
                    let out_tail_start = req_samples - FROM_OUT * 2;
                    for k in 0..FROM_OUT {
                        self.hist_l[k] = out_stereo[out_tail_start + k * 2];
                        self.hist_r[k] = out_stereo[out_tail_start + k * 2 + 1];
                    }
                    for k in 0..DELAY {
                        let idx_l = (r.wrapping_add(direct_samples + k * 2)) & FIFO_MASK;
                        let idx_r = (r.wrapping_add(direct_samples + k * 2 + 1)) & FIFO_MASK;
                        // SAFETY: Masked index is strictly `< FIFO_CAPACITY`.
                        unsafe {
                            self.hist_l[FROM_OUT + k] = sanitize_f32_scalar(*buf_ptr.add(idx_l));
                            self.hist_r[FROM_OUT + k] = sanitize_f32_scalar(*buf_ptr.add(idx_r));
                        }
                    }
                }

                ring.read_idx
                    .0
                    .store(r.wrapping_add(req_samples), Ordering::Release);
                return;
            }
        }

        // Cold/fallback path: underrun, short burst (<20 frames), recovery fade, or pending clear.
        self.process_from_ring_unity_fallback(ring, dither_rng, out_stereo, out_frames);
    }

    #[cold]
    #[inline(never)]
    fn process_from_ring_unity_fallback(
        &mut self,
        ring: &BurstDecouplerRing,
        dither_rng: &mut u32,
        out_stereo: &mut [f32],
        out_frames: usize,
    ) {
        if self.unity_hist_dirty {
            self.flush_unity_hist_to_planar();
        }
        const DELAY: usize = SINC_TAPS - SINC_CENTER; // 11
        let mut scratch = [0.0f32; 256];
        let mut written = 0usize;
        let mut tail_l = self.hist_l;
        let mut tail_r = self.hist_r;
        while written < out_frames {
            let batch = (out_frames - written).min(128);
            let read_len = batch * 2;
            ring.pop_exact_or_dither(&mut scratch[..read_len], dither_rng);

            let from_hist = batch.min(DELAY);
            for k in 0..from_hist {
                let out_idx = (written + k) * 2;
                out_stereo[out_idx] = tail_l[SINC_CENTER + k];
                out_stereo[out_idx + 1] = tail_r[SINC_CENTER + k];
            }

            if batch > DELAY {
                let direct_samples = (batch - DELAY) * 2;
                let dst_start = (written + DELAY) * 2;
                sanitize_copy_f32(
                    &scratch[..direct_samples],
                    &mut out_stereo[dst_start..dst_start + direct_samples],
                );
                sanitize_in_place_f32(&mut scratch[direct_samples..read_len]);

                if batch >= SINC_TAPS {
                    const FROM_OUT: usize = SINC_TAPS - DELAY; // 9
                    let out_tail_start = dst_start + direct_samples - FROM_OUT * 2;
                    for k in 0..FROM_OUT {
                        tail_l[k] = out_stereo[out_tail_start + k * 2];
                        tail_r[k] = out_stereo[out_tail_start + k * 2 + 1];
                    }
                    for k in 0..DELAY {
                        tail_l[FROM_OUT + k] = scratch[direct_samples + k * 2];
                        tail_r[FROM_OUT + k] = scratch[direct_samples + k * 2 + 1];
                    }
                } else {
                    let keep = SINC_TAPS - batch;
                    tail_l.copy_within(batch..SINC_TAPS, 0);
                    tail_r.copy_within(batch..SINC_TAPS, 0);
                    let direct_frames = batch - DELAY;
                    for k in 0..direct_frames {
                        tail_l[keep + k] = out_stereo[dst_start + k * 2];
                        tail_r[keep + k] = out_stereo[dst_start + k * 2 + 1];
                    }
                    for k in 0..DELAY {
                        tail_l[keep + direct_frames + k] = scratch[direct_samples + k * 2];
                        tail_r[keep + direct_frames + k] = scratch[direct_samples + k * 2 + 1];
                    }
                }
            } else {
                sanitize_in_place_f32(&mut scratch[..read_len]);
                let keep = SINC_TAPS - batch;
                tail_l.copy_within(batch..SINC_TAPS, 0);
                tail_r.copy_within(batch..SINC_TAPS, 0);
                for k in 0..batch {
                    tail_l[keep + k] = scratch[k * 2];
                    tail_r[keep + k] = scratch[k * 2 + 1];
                }
            }
            written += batch;
        }
        self.hist_l = tail_l;
        self.hist_r = tail_r;
    }
}

impl Default for ClockDriftResampler {
    fn default() -> Self {
        Self::new()
    }
}

/// 2. Wait-Free SPSC Sample FIFO (Decouples 120-frame network quantum from Android SoC getFramesPerBurst())
const FIFO_CAPACITY: usize = 65536; // Power of 2 (32768 stereo frames = 682 ms @ 48 kHz / 341 ms @ 96 kHz)
const FIFO_MASK: usize = FIFO_CAPACITY - 1;

#[repr(align(64))]
struct CachePadded<T>(T);

struct ActiveFlagGuard<'a>(&'a AtomicBool);

impl Drop for ActiveFlagGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct BurstDecouplerRing {
    write_idx: CachePadded<AtomicUsize>,
    read_idx: CachePadded<AtomicUsize>,
    needs_recovery_fade: CachePadded<AtomicBool>,
    discard_until: CachePadded<AtomicUsize>,
    discard_pending: CachePadded<AtomicBool>,
    producer_active: CachePadded<AtomicBool>,
    consumer_active: CachePadded<AtomicBool>,
    // Heap-boxed to avoid a 256 KB stack frame during `new()` on Android threads.
    buf: Box<[UnsafeCell<f32>]>,
    #[cfg(target_arch = "x86_64")]
    has_avx512f: bool,
}

// SAFETY: `producer_active` and `consumer_active` enforce runtime single-producer /
// single-consumer exclusivity across `&self` calls (`push_samples`, `pop_exact_or_dither`,
// and `clear_when_quiescent`). At most one producer writes disjoint slots before
// publishing `write_idx` with `Release`, and at most one consumer reads published
// slots after loading `write_idx` with `Acquire`.
unsafe impl Sync for BurstDecouplerRing {}

impl BurstDecouplerRing {
    pub fn new() -> Self {
        let buf = (0..FIFO_CAPACITY)
            .map(|_| UnsafeCell::new(0.0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            write_idx: CachePadded(AtomicUsize::new(0)),
            read_idx: CachePadded(AtomicUsize::new(0)),
            needs_recovery_fade: CachePadded(AtomicBool::new(false)),
            discard_until: CachePadded(AtomicUsize::new(0)),
            discard_pending: CachePadded(AtomicBool::new(false)),
            producer_active: CachePadded(AtomicBool::new(false)),
            consumer_active: CachePadded(AtomicBool::new(false)),
            buf,
            #[cfg(target_arch = "x86_64")]
            has_avx512f: std::arch::is_x86_feature_detected!("avx512f"),
        }
    }

    #[inline]
    pub fn available_samples(&self) -> usize {
        // Load `read_idx` before `write_idx` so a concurrent consumer advancing
        // `read_idx` cannot make `w.wrapping_sub(r)` underflow for a 3rd-thread
        // observer; still cap to `FIFO_CAPACITY` if both cursors raced.
        let mut r = self.read_idx.0.load(Ordering::Acquire);
        let w = self.write_idx.0.load(Ordering::Acquire);
        if self.discard_pending.0.load(Ordering::Acquire) {
            let target = self.discard_until.0.load(Ordering::Acquire);
            if target.wrapping_sub(r) <= w.wrapping_sub(r) {
                r = target;
            }
        }
        let diff = w.wrapping_sub(r);
        diff.min(FIFO_CAPACITY)
    }

    /// Total interleaved samples the ring can hold. Callers that translate a
    /// time-based target (subframes) into samples must clamp to this, or a
    /// high-rate output device could produce a watermark the ring can never
    /// reach and keep the prebuffer loop running forever.
    #[inline]
    pub fn capacity_samples(&self) -> usize {
        FIFO_CAPACITY
    }

    /// Discard all buffered samples when the output consumer stream is stopped
    /// (quiescent). If a consumer is currently active inside
    /// `pop_exact_or_dither`, falls back to `request_clear()` so `read_idx` is
    /// never written concurrently from two threads.
    #[inline]
    pub fn clear_when_quiescent(&self) {
        if self
            .consumer_active
            .0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            self.request_clear();
            return;
        }
        let _guard = ActiveFlagGuard(&self.consumer_active.0);
        // Clear `discard_pending` before reading `write_idx` so a concurrent
        // `request_clear()` publishing a newer `discard_until` is never dropped.
        let _ = self.discard_pending.0.swap(false, Ordering::AcqRel);
        let w = self.write_idx.0.load(Ordering::Acquire);
        self.read_idx.0.store(w, Ordering::Release);
        self.needs_recovery_fade.0.store(false, Ordering::Relaxed);
    }

    /// SPSC-safe clear request from the producer thread while an active audio
    /// consumer may still be running.
    ///
    /// Records the producer's current `write_idx` so `available_samples()` sees
    /// `0` immediately and the consumer thread atomically advances `read_idx`
    /// with `needs_recovery_fade = true` on its next `pop_exact_or_dither`
    /// call without a cross-thread `read_idx` write race.
    #[inline]
    pub fn request_clear(&self) {
        let w = self.write_idx.0.load(Ordering::Relaxed);
        self.discard_until.0.store(w, Ordering::Relaxed);
        self.discard_pending.0.store(true, Ordering::Release);
    }

    #[inline]
    pub fn push_samples(&self, samples: &[f32]) -> usize {
        if self
            .producer_active
            .0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return 0;
        }
        let _guard = ActiveFlagGuard(&self.producer_active.0);
        let w = self.write_idx.0.load(Ordering::Relaxed);
        let r = self.read_idx.0.load(Ordering::Acquire);
        let free = FIFO_CAPACITY.saturating_sub(w.wrapping_sub(r));
        // The ring is stereo-interleaved. An odd write count would shift every
        // subsequent Left/Right pair by one sample, so always write whole frames.
        let to_write = samples.len().min(free) & !1;

        // Copy in at most two contiguous runs: one up to the physical end of
        // the buffer, then the wrapped remainder at the start. This replaces a
        // per-element RMW loop with two memcpy-class operations while keeping
        // the Release store below as the single publication point.
        let buf_ptr = self.buf.as_ptr() as *mut f32;
        let first_off = w & FIFO_MASK;
        let first_len = to_write.min(FIFO_CAPACITY - first_off);
        unsafe {
            #[cfg(target_arch = "x86_64")]
            {
                if self.has_avx512f {
                    fast_copy_f32_avx512(samples.as_ptr(), buf_ptr.add(first_off), first_len);
                    if first_len < to_write {
                        fast_copy_f32_avx512(
                            samples.as_ptr().add(first_len),
                            buf_ptr,
                            to_write - first_len,
                        );
                    }
                } else {
                    core::ptr::copy_nonoverlapping(samples.as_ptr(), buf_ptr.add(first_off), first_len);
                    if first_len < to_write {
                        core::ptr::copy_nonoverlapping(
                            samples.as_ptr().add(first_len),
                            buf_ptr,
                            to_write - first_len,
                        );
                    }
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                core::ptr::copy_nonoverlapping(samples.as_ptr(), buf_ptr.add(first_off), first_len);
                if first_len < to_write {
                    core::ptr::copy_nonoverlapping(
                        samples.as_ptr().add(first_len),
                        buf_ptr,
                        to_write - first_len,
                    );
                }
            }
        }
        self.write_idx.0
            .store(w.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// Pull exact `out.len()` samples required by Android AAudio hardware burst (e.g., 96, 128, or 192 stereo frames)
    #[inline]
    pub fn pop_exact_or_dither(&self, out: &mut [f32], dither_rng: &mut u32) -> bool {
        if self
            .consumer_active
            .0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            out.fill(0.0);
            return false;
        }
        let _guard = ActiveFlagGuard(&self.consumer_active.0);
        let mut r = self.read_idx.0.load(Ordering::Relaxed);
        let w = if self.discard_pending.0.load(Ordering::Acquire) && self.discard_pending.0.swap(false, Ordering::AcqRel) {
            let target = self.discard_until.0.load(Ordering::Acquire);
            let w_now = self.write_idx.0.load(Ordering::Acquire);
            if target.wrapping_sub(r) <= w_now.wrapping_sub(r) {
                r = target;
                self.read_idx.0.store(r, Ordering::Release);
                self.needs_recovery_fade.0.store(true, Ordering::Relaxed);
            }
            w_now
        } else {
            self.write_idx.0.load(Ordering::Acquire)
        };
        let avail = w.wrapping_sub(r);
        // The ring is stereo-interleaved. Advancing by an odd sample count
        // would make every later pull start on a Right sample, permanently
        // swapping channels. Consume whole frames only and pad a trailing odd
        // slot with silence.
        let req_even = out.len() & !1;
        if req_even == 0 {
            if let Some(slot) = out.first_mut() {
                *slot = 0.0;
            }
            return true;
        }

        if avail >= req_even {
            // Mirror `push_samples`: two contiguous runs instead of a
            // per-element read loop, published by the Release store below
            // after the copy has completed.
            let buf_ptr = self.buf.as_ptr() as *const f32;
            let first_off = r & FIFO_MASK;
            let first_len = req_even.min(FIFO_CAPACITY - first_off);
            unsafe {
                core::ptr::copy_nonoverlapping(buf_ptr.add(first_off), out.as_mut_ptr(), first_len);
                if first_len < req_even {
                    core::ptr::copy_nonoverlapping(
                        buf_ptr,
                        out.as_mut_ptr().add(first_len),
                        req_even - first_len,
                    );
                }
            }
            if req_even < out.len() {
                out[req_even] = 0.0;
            }
            let batch_frames = req_even / 2;
            if batch_frames >= 2 && self.needs_recovery_fade.0.load(Ordering::Relaxed) && self.needs_recovery_fade.0.swap(false, Ordering::Relaxed) {
                let fade_frames = batch_frames.min(16);
                for frame in 0..fade_frames {
                    let phase =
                        core::f32::consts::PI * frame as f32 / (fade_frames - 1) as f32;
                    let gain = 0.5 * (1.0 - phase.cos());
                    out[frame * 2] *= gain;
                    out[frame * 2 + 1] *= gain;
                }
            } else if batch_frames == 1 && self.needs_recovery_fade.0.load(Ordering::Relaxed) && self.needs_recovery_fade.0.swap(false, Ordering::Relaxed) {
                out[0] = 0.0;
                out[1] = 0.0;
            }
            self.read_idx.0
                .store(r.wrapping_add(req_even), Ordering::Release);
            true
        } else if req_even > 0 && (avail & !1) > 0 {
            let was_underrun = self.needs_recovery_fade.0.swap(true, Ordering::Relaxed);
            // Partial underrun: copy what is left, cross-fading the final
            // frames to zero and zero-filling the remainder. If the ring was
            // already in underrun recovery (`was_underrun`), also apply a
            // raised-cosine fade-in from 0.0 on the leading frames so
            // back-to-back partial underruns never step abruptly from silence.
            //
            // The faded/zero-filled audio is still delivered so the DAC sees
            // no discontinuity, but we report `false`: the caller did NOT get
            // the exact burst it asked for, so this counts as an underrun for
            // telemetry and any latency bookkeeping. Only a completely full
            // read reports `true`.
            let safe_avail = (avail & !1).min(req_even); // Keep stereo L/R alignment
            let safe_frames = safe_avail / 2;
            let fade_out_frames = safe_frames.min(16);
            let fade_out_start = safe_frames - fade_out_frames;
            let fade_in_frames = if was_underrun { safe_frames.min(16) } else { 0 };
            let buf_ptr = self.buf.as_ptr() as *const f32;
            for frame in 0..safe_frames {
                let mut gain = 1.0f32;
                if fade_in_frames > 0 && frame < fade_in_frames {
                    gain *= if fade_in_frames > 1 {
                        let phase =
                            core::f32::consts::PI * frame as f32 / (fade_in_frames - 1) as f32;
                        0.5 * (1.0 - phase.cos())
                    } else {
                        0.0
                    };
                }
                if frame >= fade_out_start {
                    let out_f = frame - fade_out_start;
                    gain *= if fade_out_frames > 1 {
                        let phase =
                            core::f32::consts::PI * out_f as f32 / (fade_out_frames - 1) as f32;
                        0.5 * (1.0 + phase.cos())
                    } else {
                        0.0
                    };
                }
                let i = frame * 2;
                let s_l = unsafe { *buf_ptr.add((r.wrapping_add(i)) & FIFO_MASK) } * gain;
                let s_r = unsafe { *buf_ptr.add((r.wrapping_add(i + 1)) & FIFO_MASK) } * gain;
                out[i] = s_l;
                out[i + 1] = s_r;
            }
            self.read_idx.0
                .store(r.wrapping_add(safe_avail), Ordering::Release);
            out[safe_avail..].fill(0.0);
            false
        } else {
            self.needs_recovery_fade.0.store(true, Ordering::Relaxed);
            // Inject -90 dBFS TPDF comfort dither so Bluetooth earbuds never sleep during DTX silence
            inject_bluetooth_keepalive_dither(out, dither_rng);
            false
        }
    }
}

impl Default for BurstDecouplerRing {
    fn default() -> Self {
        Self::new()
    }
}

/// 3. Studio Pre-Amp + Soft-Knee True-Peak Limiter (distortion-free loudness boost)
pub struct TruePeakLimiter {
    current_gain_linear: f32,
    target_gain_linear: f32,
    envelope: f32,
    #[cfg(target_arch = "x86_64")]
    has_avx512f_dq_fma: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

/// Unified AVX2 below-knee fast path (~10 ns SIMD finite+max-abs scan + optional SIMD scale +
/// direct branch-predicted envelope update, bit-exact with scalar).
/// Returns `true` if handled below-knee, or `false` if active limiting / sanitization is needed.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn limiter_try_below_knee_avx2(
    stereo_samples: &mut [f32],
    gain: f32,
    knee_start: f32,
    envelope: &mut f32,
) -> bool {
    unsafe {
        use core::arch::x86_64::*;
        const ATTACK: f32 = 0.25;
        const RELEASE: f32 = 0.0005;

        let mut env = *envelope;
        if env > knee_start {
            return false;
        }

        let len = stereo_samples.len();
        let ptr = stereo_samples.as_mut_ptr();
        let sign_bit = _mm256_set1_ps(-0.0);
        let v_lim = _mm256_set1_ps(1.0e6);
        let mut v_max0 = _mm256_setzero_ps();
        let mut v_max1 = _mm256_setzero_ps();
        let mut v_bad = _mm256_setzero_ps();
        let mut i = 0usize;
        while i + 16 <= len {
            let a0 = _mm256_andnot_ps(sign_bit, _mm256_loadu_ps(ptr.add(i)));
            let a1 = _mm256_andnot_ps(sign_bit, _mm256_loadu_ps(ptr.add(i + 8)));
            v_bad = _mm256_or_ps(v_bad, _mm256_cmp_ps(a0, v_lim, _CMP_NLE_UQ));
            v_bad = _mm256_or_ps(v_bad, _mm256_cmp_ps(a1, v_lim, _CMP_NLE_UQ));
            v_max0 = _mm256_max_ps(v_max0, a0);
            v_max1 = _mm256_max_ps(v_max1, a1);
            i += 16;
        }
        while i + 8 <= len {
            let a0 = _mm256_andnot_ps(sign_bit, _mm256_loadu_ps(ptr.add(i)));
            v_bad = _mm256_or_ps(v_bad, _mm256_cmp_ps(a0, v_lim, _CMP_NLE_UQ));
            v_max0 = _mm256_max_ps(v_max0, a0);
            i += 8;
        }
        if _mm256_movemask_ps(v_bad) != 0 {
            return false;
        }
        let v_max = _mm256_max_ps(v_max0, v_max1);
        let m4 = _mm_max_ps(
            _mm256_castps256_ps128(v_max),
            _mm256_extractf128_ps(v_max, 1),
        );
        let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));
        let mut max_in = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2)));
        while i < len {
            let s = *ptr.add(i);
            if !s.is_finite() || s.abs() > 1.0e6 {
                return false;
            }
            let a = s.abs();
            if a > max_in {
                max_in = a;
            }
            i += 1;
        }

        if max_in * gain > knee_start {
            return false;
        }

        if gain != 1.0 {
            let vg = _mm256_set1_ps(gain);
            let mut j = 0usize;
            while j + 16 <= len {
                let v0 = _mm256_loadu_ps(ptr.add(j));
                let v1 = _mm256_loadu_ps(ptr.add(j + 8));
                _mm256_storeu_ps(ptr.add(j), _mm256_mul_ps(v0, vg));
                _mm256_storeu_ps(ptr.add(j + 8), _mm256_mul_ps(v1, vg));
                j += 16;
            }
            while j + 8 <= len {
                let v0 = _mm256_loadu_ps(ptr.add(j));
                _mm256_storeu_ps(ptr.add(j), _mm256_mul_ps(v0, vg));
                j += 8;
            }
            while j < len {
                *ptr.add(j) *= gain;
                j += 1;
            }
        }

        if max_in == 0.0 && env == 0.0 {
            *envelope = 0.0;
            return true;
        }

        // Keep `if env < 1.0e-15` inside the release arm so LLVM preserves the predicted
        // branch on `peak > env` instead of if-converting it onto the serial `env` critical path.
        let (frames, rem) = stereo_samples.as_chunks::<2>();
        for frame in frames {
            let peak = frame[0].abs().max(frame[1].abs());
            if peak > env {
                env += ATTACK * (peak - env);
            } else {
                env += RELEASE * (peak - env);
                if env < 1.0e-15 {
                    env = 0.0;
                }
            }
        }
        if let Some(&tail) = rem.first() {
            let peak = tail.abs();
            if peak > env {
                env += ATTACK * (peak - env);
            } else {
                env += RELEASE * (peak - env);
                if env < 1.0e-15 {
                    env = 0.0;
                }
            }
        }
        *envelope = env;
        true
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq", enable = "fma")]
unsafe fn limiter_steady_chunk_avx512_fma(
    frames_buf: &mut [f32],
    n_frames: usize,
    gain: f32,
    knee_start: f32,
    ceiling: f32,
    headroom: f32,
    envelope: &mut f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        const ATTACK: f32 = 0.25;
        const ONE_MINUS_ATTACK: f32 = 1.0 - ATTACK;
        const RELEASE: f32 = 0.0005;
        const ONE_MINUS_RELEASE: f32 = 1.0 - RELEASE;
        debug_assert!(n_frames <= 128 && frames_buf.len() >= n_frames * 2);

        let ptr = frames_buf.as_mut_ptr();
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);
        let sign_bit = _mm512_set1_ps(-0.0);
        let v_gain = _mm512_set1_ps(gain);
        let v_knee = _mm512_set1_ps(knee_start);
        let v_att = _mm256_set1_ps(ATTACK);
        let v_rel = _mm256_set1_ps(RELEASE);
        let even_idx = _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 0, 0, 0, 0, 0, 0, 0, 0);
        let is_unity = gain == 1.0;

        let mut peaks = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let mut att_p = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let mut rel_p = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let peaks_ptr = peaks.as_mut_ptr() as *mut f32;
        let att_ptr = att_p.as_mut_ptr() as *mut f32;
        let rel_ptr = rel_p.as_mut_ptr() as *mut f32;

        let mut v_max_abs = _mm512_setzero_ps();
        let mut f = 0usize;
        while f + 8 <= n_frames {
            let i = f * 2;
            let v = _mm512_loadu_ps(ptr.add(i));
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            let san = _mm512_maskz_min_ps(!nf, _mm512_max_ps(v, neg_lim), pos_lim);
            let scaled = if is_unity { san } else { _mm512_mul_ps(san, v_gain) };
            let abs_s = _mm512_andnot_ps(sign_bit, scaled);
            v_max_abs = _mm512_max_ps(v_max_abs, abs_s);

            if !is_unity || nf != 0 || _mm512_cmp_ps_mask(abs_s, v_knee, _CMP_GT_OQ) != 0 {
                _mm512_storeu_ps(ptr.add(i), scaled);
            }

            let swapped = _mm512_permute_ps::<0xB1>(abs_s);
            let pair_max = _mm512_max_ps(abs_s, swapped);
            let p8 = _mm512_castps512_ps256(_mm512_permutexvar_ps(even_idx, pair_max));
            _mm256_storeu_ps(peaks_ptr.add(f), p8);
            _mm256_storeu_ps(att_ptr.add(f), _mm256_mul_ps(p8, v_att));
            _mm256_storeu_ps(rel_ptr.add(f), _mm256_mul_ps(p8, v_rel));
            f += 8;
        }

        let m8 = _mm256_max_ps(_mm512_castps512_ps256(v_max_abs), _mm512_extractf32x8_ps(v_max_abs, 1));
        let m4 = _mm_max_ps(_mm256_castps256_ps128(m8), _mm256_extractf128_ps(m8, 1));
        let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));
        let mut max_peak = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2)));

        while f < n_frames {
            let i = f * 2;
            let l = sanitize_f32_scalar(*ptr.add(i)) * gain;
            let r = sanitize_f32_scalar(*ptr.add(i + 1)) * gain;
            *ptr.add(i) = l;
            *ptr.add(i + 1) = r;
            let p = l.abs().max(r.abs());
            *peaks_ptr.add(f) = p;
            *att_ptr.add(f) = p * ATTACK;
            *rel_ptr.add(f) = p * RELEASE;
            if p > max_peak {
                max_peak = p;
            }
            f += 1;
        }

        let env = *envelope;

        // Unity / below-knee fast exit: no frame can exceed knee_start or ceiling.
        // Because `env` can decay by at most (1 - 0.0005)^128 = 0.938 per chunk,
        // if `env >= 1.1e-15` it can never cross the 1e-15 denormal floor inside the loop.
        if max_peak <= knee_start && env <= knee_start {
            let mut v_env = _mm_set_ss(env);
            let v_oma = _mm_set_ss(ONE_MINUS_ATTACK);
            let v_omr = _mm_set_ss(ONE_MINUS_RELEASE);
            if env >= 1.1e-15 {
                for k in 0..n_frames {
                    let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                    let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                    v_env = _mm_max_ss(e_att, e_rel);
                }
                *envelope = _mm_cvtss_f32(v_env);
            } else {
                for k in 0..n_frames {
                    let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                    let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                    let mut e = _mm_cvtss_f32(_mm_max_ss(e_att, e_rel));
                    if e < 1.0e-15 {
                        e = 0.0;
                    }
                    v_env = _mm_set_ss(e);
                }
                *envelope = _mm_cvtss_f32(v_env);
            }
            return;
        }

        // Active limiting path: branchless FMA+vmaxss envelope recurrence.
        let mut dets = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let dets_ptr = dets.as_mut_ptr() as *mut f32;
        let mut v_env = _mm_set_ss(env);
        let v_oma = _mm_set_ss(ONE_MINUS_ATTACK);
        let v_omr = _mm_set_ss(ONE_MINUS_RELEASE);
        if env >= 1.1e-15 {
            for k in 0..n_frames {
                let vp = _mm_load_ss(peaks_ptr.add(k));
                let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                v_env = _mm_max_ss(e_att, e_rel);
                _mm_store_ss(dets_ptr.add(k), _mm_max_ss(v_env, vp));
            }
        } else {
            for k in 0..n_frames {
                let vp = _mm_load_ss(peaks_ptr.add(k));
                let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                let mut e = _mm_cvtss_f32(_mm_max_ss(e_att, e_rel));
                if e < 1.0e-15 {
                    e = 0.0;
                }
                v_env = _mm_set_ss(e);
                _mm_store_ss(dets_ptr.add(k), _mm_max_ss(v_env, vp));
            }
        }
        *envelope = _mm_cvtss_f32(v_env);

        // Pass 3: 16-frame-wide AVX-512 soft-knee scale + clamp.
        let v_headroom = _mm512_set1_ps(headroom);
        let v_one = _mm512_set1_ps(1.0);
        let v_neg_ceil = _mm512_set1_ps(-ceiling);
        let v_pos_ceil = _mm512_set1_ps(ceiling);
        let dup_lo = _mm512_setr_epi32(0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7);
        let dup_hi = _mm512_setr_epi32(8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15);

        let mut k = 0usize;
        while k + 16 <= n_frames {
            let d = _mm512_loadu_ps(dets_ptr.add(k));
            let gt = _mm512_cmp_ps_mask(d, v_knee, _CMP_GT_OQ);
            if gt != 0 {
                let over = _mm512_sub_ps(d, v_knee);
                let frac = _mm512_div_ps(over, _mm512_add_ps(over, v_headroom));
                let compressed = _mm512_fmadd_ps(v_headroom, frac, v_knee);
                let scale = _mm512_mask_div_ps(v_one, gt, compressed, d);

                let s_lo = _mm512_permutexvar_ps(dup_lo, scale);
                let s_hi = _mm512_permutexvar_ps(dup_hi, scale);
                let x0 = _mm512_loadu_ps(ptr.add(k * 2));
                let x1 = _mm512_loadu_ps(ptr.add(k * 2 + 16));
                let y0 = _mm512_min_ps(_mm512_max_ps(_mm512_mul_ps(x0, s_lo), v_neg_ceil), v_pos_ceil);
                let y1 = _mm512_min_ps(_mm512_max_ps(_mm512_mul_ps(x1, s_hi), v_neg_ceil), v_pos_ceil);
                _mm512_storeu_ps(ptr.add(k * 2), y0);
                _mm512_storeu_ps(ptr.add(k * 2 + 16), y1);
            }
            k += 16;
        }
        while k < n_frames {
            let det = *dets_ptr.add(k);
            let mut l = *ptr.add(k * 2);
            let mut r = *ptr.add(k * 2 + 1);
            if det > knee_start {
                let over = det - knee_start;
                let compressed = knee_start + headroom * (over / (over + headroom));
                let scale = compressed / det;
                l *= scale;
                r *= scale;
            }
            *ptr.add(k * 2) = l.clamp(-ceiling, ceiling);
            *ptr.add(k * 2 + 1) = r.clamp(-ceiling, ceiling);
            k += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn limiter_steady_chunk_avx2_fma(
    frames_buf: &mut [f32],
    n_frames: usize,
    gain: f32,
    knee_start: f32,
    ceiling: f32,
    headroom: f32,
    envelope: &mut f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        const ATTACK: f32 = 0.25;
        const ONE_MINUS_ATTACK: f32 = 1.0 - ATTACK;
        const RELEASE: f32 = 0.0005;
        const ONE_MINUS_RELEASE: f32 = 1.0 - RELEASE;
        debug_assert!(n_frames <= 128 && frames_buf.len() >= n_frames * 2);

        let ptr = frames_buf.as_mut_ptr();
        let neg_lim = _mm256_set1_ps(-1.0e6);
        let pos_lim = _mm256_set1_ps(1.0e6);
        let sign_bit = _mm256_set1_ps(-0.0);
        let v_inf = _mm256_set1_ps(f32::INFINITY);
        let v_gain = _mm256_set1_ps(gain);
        let v_knee = _mm256_set1_ps(knee_start);
        let v_att4 = _mm_set1_ps(ATTACK);
        let v_rel4 = _mm_set1_ps(RELEASE);
        let is_unity = gain == 1.0;

        let mut peaks = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let mut att_p = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let mut rel_p = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let peaks_ptr = peaks.as_mut_ptr() as *mut f32;
        let att_ptr = att_p.as_mut_ptr() as *mut f32;
        let rel_ptr = rel_p.as_mut_ptr() as *mut f32;

        let mut v_max_abs = _mm256_setzero_ps();
        let mut f = 0usize;
        while f + 4 <= n_frames {
            let i = f * 2;
            let v = _mm256_loadu_ps(ptr.add(i));
            let fin = _mm256_cmp_ps(_mm256_andnot_ps(sign_bit, v), v_inf, _CMP_LT_OQ);
            let san = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim), fin);
            let scaled = if is_unity { san } else { _mm256_mul_ps(san, v_gain) };
            let abs_s = _mm256_andnot_ps(sign_bit, scaled);
            v_max_abs = _mm256_max_ps(v_max_abs, abs_s);

            if !is_unity
                || _mm256_movemask_ps(fin) != 0xFF
                || _mm256_movemask_ps(_mm256_cmp_ps(abs_s, v_knee, _CMP_GT_OQ)) != 0
            {
                _mm256_storeu_ps(ptr.add(i), scaled);
            }

            let swapped = _mm256_permute_ps::<0xB1>(abs_s);
            let pair_max = _mm256_max_ps(abs_s, swapped);
            let lo = _mm256_castps256_ps128(pair_max);
            let hi = _mm256_extractf128_ps(pair_max, 1);
            let p4 = _mm_shuffle_ps::<0x88>(lo, hi);
            _mm_storeu_ps(peaks_ptr.add(f), p4);
            _mm_storeu_ps(att_ptr.add(f), _mm_mul_ps(p4, v_att4));
            _mm_storeu_ps(rel_ptr.add(f), _mm_mul_ps(p4, v_rel4));
            f += 4;
        }

        let m4 = _mm_max_ps(
            _mm256_castps256_ps128(v_max_abs),
            _mm256_extractf128_ps(v_max_abs, 1),
        );
        let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));
        let mut max_peak = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2)));

        while f < n_frames {
            let i = f * 2;
            let l = sanitize_f32_scalar(*ptr.add(i)) * gain;
            let r = sanitize_f32_scalar(*ptr.add(i + 1)) * gain;
            *ptr.add(i) = l;
            *ptr.add(i + 1) = r;
            let p = l.abs().max(r.abs());
            *peaks_ptr.add(f) = p;
            *att_ptr.add(f) = p * ATTACK;
            *rel_ptr.add(f) = p * RELEASE;
            if p > max_peak {
                max_peak = p;
            }
            f += 1;
        }

        let env = *envelope;

        if max_peak <= knee_start && env <= knee_start {
            let mut v_env = _mm_set_ss(env);
            let v_oma = _mm_set_ss(ONE_MINUS_ATTACK);
            let v_omr = _mm_set_ss(ONE_MINUS_RELEASE);
            if env >= 1.1e-15 {
                for k in 0..n_frames {
                    let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                    let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                    v_env = _mm_max_ss(e_att, e_rel);
                }
                *envelope = _mm_cvtss_f32(v_env);
            } else {
                for k in 0..n_frames {
                    let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                    let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                    let mut e = _mm_cvtss_f32(_mm_max_ss(e_att, e_rel));
                    if e < 1.0e-15 {
                        e = 0.0;
                    }
                    v_env = _mm_set_ss(e);
                }
                *envelope = _mm_cvtss_f32(v_env);
            }
            return;
        }

        let mut dets = [core::mem::MaybeUninit::<f32>::uninit(); 128];
        let dets_ptr = dets.as_mut_ptr() as *mut f32;
        let mut v_env = _mm_set_ss(env);
        let v_oma = _mm_set_ss(ONE_MINUS_ATTACK);
        let v_omr = _mm_set_ss(ONE_MINUS_RELEASE);
        if env >= 1.1e-15 {
            for k in 0..n_frames {
                let vp = _mm_load_ss(peaks_ptr.add(k));
                let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                v_env = _mm_max_ss(e_att, e_rel);
                _mm_store_ss(dets_ptr.add(k), _mm_max_ss(v_env, vp));
            }
        } else {
            for k in 0..n_frames {
                let vp = _mm_load_ss(peaks_ptr.add(k));
                let e_att = _mm_fmadd_ss(v_oma, v_env, _mm_load_ss(att_ptr.add(k)));
                let e_rel = _mm_fmadd_ss(v_omr, v_env, _mm_load_ss(rel_ptr.add(k)));
                let mut e = _mm_cvtss_f32(_mm_max_ss(e_att, e_rel));
                if e < 1.0e-15 {
                    e = 0.0;
                }
                v_env = _mm_set_ss(e);
                _mm_store_ss(dets_ptr.add(k), _mm_max_ss(v_env, vp));
            }
        }
        *envelope = _mm_cvtss_f32(v_env);

        // Pass 3: 8-frame-wide AVX2+FMA soft-knee scale + clamp.
        let v_headroom = _mm256_set1_ps(headroom);
        let v_one = _mm256_set1_ps(1.0);
        let v_neg_ceil = _mm256_set1_ps(-ceiling);
        let v_pos_ceil = _mm256_set1_ps(ceiling);

        let mut k = 0usize;
        while k + 8 <= n_frames {
            let d = _mm256_loadu_ps(dets_ptr.add(k));
            let gt = _mm256_cmp_ps(d, v_knee, _CMP_GT_OQ);
            if _mm256_movemask_ps(gt) != 0 {
                let over = _mm256_sub_ps(d, v_knee);
                let frac = _mm256_div_ps(over, _mm256_add_ps(over, v_headroom));
                let compressed = _mm256_fmadd_ps(v_headroom, frac, v_knee);
                let scale = _mm256_blendv_ps(v_one, _mm256_div_ps(compressed, d), gt);

                let sc_lo = _mm256_castps256_ps128(scale);
                let sc_hi = _mm256_extractf128_ps(scale, 1);
                let s_lo = _mm256_set_m128(_mm_unpackhi_ps(sc_lo, sc_lo), _mm_unpacklo_ps(sc_lo, sc_lo));
                let s_hi = _mm256_set_m128(_mm_unpackhi_ps(sc_hi, sc_hi), _mm_unpacklo_ps(sc_hi, sc_hi));
                let x0 = _mm256_loadu_ps(ptr.add(k * 2));
                let x1 = _mm256_loadu_ps(ptr.add(k * 2 + 8));
                let y0 = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(x0, s_lo), v_neg_ceil), v_pos_ceil);
                let y1 = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(x1, s_hi), v_neg_ceil), v_pos_ceil);
                _mm256_storeu_ps(ptr.add(k * 2), y0);
                _mm256_storeu_ps(ptr.add(k * 2 + 8), y1);
            }
            k += 8;
        }
        while k < n_frames {
            let det = *dets_ptr.add(k);
            let mut l = *ptr.add(k * 2);
            let mut r = *ptr.add(k * 2 + 1);
            if det > knee_start {
                let over = det - knee_start;
                let compressed = knee_start + headroom * (over / (over + headroom));
                let scale = compressed / det;
                l *= scale;
                r *= scale;
            }
            *ptr.add(k * 2) = l.clamp(-ceiling, ceiling);
            *ptr.add(k * 2 + 1) = r.clamp(-ceiling, ceiling);
            k += 1;
        }
    }
}

impl TruePeakLimiter {
    #[inline]
    fn gain_db_to_linear(gain_db: f32) -> f32 {
        if !gain_db.is_finite() || gain_db <= -60.0 {
            0.0
        } else {
            10.0f32.powf(gain_db.clamp(-60.0, 24.0) / 20.0)
        }
    }

    pub fn new(gain_db: f32) -> Self {
        let g = Self::gain_db_to_linear(gain_db);
        Self {
            current_gain_linear: g,
            target_gain_linear: g,
            envelope: 0.0,
            #[cfg(target_arch = "x86_64")]
            has_avx512f_dq_fma: std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512dq")
                && std::arch::is_x86_feature_detected!("fma"),
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    pub fn set_gain_db(&mut self, gain_db: f32) {
        self.target_gain_linear = Self::gain_db_to_linear(gain_db);
    }

    #[inline]
    pub fn process_in_place(&mut self, stereo_samples: &mut [f32]) {
        const THRESHOLD: f32 = 0.85; // -1.4 dBFS soft-knee start when boosting
        const BOOST_CEILING: f32 = 0.955;
        const UNITY_CEILING: f32 = 0.995;
        const UNITY_THRESHOLD: f32 = 0.985;
        const ATTACK: f32 = 0.25;
        const RELEASE: f32 = 0.0005;

        // Steady-state fast path when pre-amp gain is settled (99.9% of subframes):
        // hoist gain, knee_start, ceiling, headroom, and envelope into registers.
        if (self.target_gain_linear - self.current_gain_linear).abs() <= 1.0e-5 {
            self.current_gain_linear = self.target_gain_linear;
            let gain = self.current_gain_linear;
            let boost_blend = if gain <= 1.0 + 1.0e-5 {
                0.0
            } else {
                ((gain - 1.0) / 0.05).clamp(0.0, 1.0)
            };
            let knee_start = UNITY_THRESHOLD - (UNITY_THRESHOLD - THRESHOLD) * boost_blend;
            let ceiling = UNITY_CEILING - (UNITY_CEILING - BOOST_CEILING) * boost_blend;
            let headroom = ceiling - knee_start;
            let mut env = self.envelope;

            #[cfg(target_arch = "x86_64")]
            if (self.has_avx512f_dq_fma && stereo_samples.len() >= 16)
                || (self.has_avx2_fma && stereo_samples.len() >= 8)
            {
                let use_avx512 = self.has_avx512f_dq_fma && stereo_samples.len() >= 16;
                // Hoisted ~10 ns AVX2 finite+max-abs below-knee fast path (bit-exact with scalar,
                // bypasses 3-array 1.5 KB stack spill and ZMM transitions on default 0 dB playback).
                // SAFETY: `self.has_avx2_fma` (or `self.has_avx512f_dq_fma` on Xeon) guarantees AVX2.
                if self.has_avx2_fma
                    && unsafe {
                        limiter_try_below_knee_avx2(stereo_samples, gain, knee_start, &mut env)
                    }
                {
                    self.envelope = env;
                    return;
                }

                let total_frames = stereo_samples.len() / 2;
                let mut offset = 0usize;
                while offset < total_frames {
                    let n = (total_frames - offset).min(128);
                    // SAFETY: slice covers `n * 2` floats, `n <= 128`, each tier gated 1-to-1.
                    if use_avx512 {
                        unsafe {
                            limiter_steady_chunk_avx512_fma(
                                &mut stereo_samples[offset * 2..(offset + n) * 2],
                                n,
                                gain,
                                knee_start,
                                ceiling,
                                headroom,
                                &mut env,
                            );
                        }
                    } else {
                        unsafe {
                            limiter_steady_chunk_avx2_fma(
                                &mut stereo_samples[offset * 2..(offset + n) * 2],
                                n,
                                gain,
                                knee_start,
                                ceiling,
                                headroom,
                                &mut env,
                            );
                        }
                    }
                    offset += n;
                }
                if stereo_samples.len() % 2 == 1 {
                    let tail = &mut stereo_samples[total_frames * 2];
                    let in_s = sanitize_f32_scalar(*tail);
                    let mut s = in_s * gain;
                    let peak = s.abs();
                    if peak > env {
                        env += ATTACK * (peak - env);
                    } else {
                        env += RELEASE * (peak - env);
                        if env < 1.0e-15 {
                            env = 0.0;
                        }
                    }
                    let det = env.max(peak);
                    if det > knee_start {
                        let over = det - knee_start;
                        let compressed = knee_start + headroom * (over / (over + headroom));
                        s *= compressed / det;
                    }
                    *tail = s.clamp(-ceiling, ceiling);
                }
                self.envelope = env;
                return;
            }

            // Hoisted NaN/Inf/range scan: 4-way unrolled integer bit-max catches
            // NaN, +/-Inf, and |s| > 1e6 in one auto-vectorizable pass.
            const LIMIT_BITS: u32 = 1.0e6f32.to_bits();
            let mut m0 = 0u32;
            let mut m1 = 0u32;
            let mut m2 = 0u32;
            let mut m3 = 0u32;
            let (chunks4, tail4) = stereo_samples.as_chunks::<4>();
            for c in chunks4 {
                m0 = m0.max(c[0].to_bits() & 0x7FFF_FFFF);
                m1 = m1.max(c[1].to_bits() & 0x7FFF_FFFF);
                m2 = m2.max(c[2].to_bits() & 0x7FFF_FFFF);
                m3 = m3.max(c[3].to_bits() & 0x7FFF_FFFF);
            }
            let mut max_abs_bits = m0.max(m1).max(m2.max(m3));
            for &s in tail4 {
                max_abs_bits = max_abs_bits.max(s.to_bits() & 0x7FFF_FFFF);
            }
            let max_in = if max_abs_bits > LIMIT_BITS {
                let mut clean_max = 0.0f32;
                for s in stereo_samples.iter_mut() {
                    let v = sanitize_f32_scalar(*s);
                    *s = v;
                    clean_max = clean_max.max(v.abs());
                }
                clean_max
            } else {
                f32::from_bits(max_abs_bits)
            };

            // Below-knee fast path: when env <= knee_start and max_in * gain <= knee_start,
            // convex attack/release guarantees det <= knee_start < ceiling for every frame.
            if env <= knee_start && max_in * gain <= knee_start {
                if gain == 1.0 {
                    let (frames, rem) = stereo_samples.as_chunks::<2>();
                    for frame in frames {
                        let peak = frame[0].abs().max(frame[1].abs());
                        if peak > env {
                            env += ATTACK * (peak - env);
                        } else {
                            env += RELEASE * (peak - env);
                            if env < 1.0e-15 {
                                env = 0.0;
                            }
                        }
                    }
                    if let Some(&tail) = rem.first() {
                        let peak = tail.abs();
                        if peak > env {
                            env += ATTACK * (peak - env);
                        } else {
                            env += RELEASE * (peak - env);
                            if env < 1.0e-15 {
                                env = 0.0;
                            }
                        }
                    }
                } else {
                    let (frames, rem) = stereo_samples.as_chunks_mut::<2>();
                    for frame in frames {
                        let l = frame[0] * gain;
                        let r = frame[1] * gain;
                        let peak = l.abs().max(r.abs());
                        if peak > env {
                            env += ATTACK * (peak - env);
                        } else {
                            env += RELEASE * (peak - env);
                            if env < 1.0e-15 {
                                env = 0.0;
                            }
                        }
                        frame[0] = l;
                        frame[1] = r;
                    }
                    if let Some(tail) = rem.first_mut() {
                        let s = *tail * gain;
                        let peak = s.abs();
                        if peak > env {
                            env += ATTACK * (peak - env);
                        } else {
                            env += RELEASE * (peak - env);
                            if env < 1.0e-15 {
                                env = 0.0;
                            }
                        }
                        *tail = s;
                    }
                }
                self.envelope = env;
                return;
            }

            let (frames, rem) = stereo_samples.as_chunks_mut::<2>();
            for frame in frames {
                let mut l = frame[0] * gain;
                let mut r = frame[1] * gain;
                let peak = l.abs().max(r.abs());

                if peak > env {
                    env += ATTACK * (peak - env);
                } else {
                    env += RELEASE * (peak - env);
                    if env < 1.0e-15 {
                        env = 0.0;
                    }
                }

                let det = env.max(peak);
                if det > knee_start {
                    let over = det - knee_start;
                    let compressed = knee_start + headroom * (over / (over + headroom));
                    let scale = compressed / det;
                    l *= scale;
                    r *= scale;
                }

                frame[0] = l.clamp(-ceiling, ceiling);
                frame[1] = r.clamp(-ceiling, ceiling);
            }
            if let Some(tail) = rem.first_mut() {
                let mut s = *tail * gain;
                let peak = s.abs();
                if peak > env {
                    env += ATTACK * (peak - env);
                } else {
                    env += RELEASE * (peak - env);
                    if env < 1.0e-15 {
                        env = 0.0;
                    }
                }
                let det = env.max(peak);
                if det > knee_start {
                    let over = det - knee_start;
                    let compressed = knee_start + headroom * (over / (over + headroom));
                    s *= compressed / det;
                }
                *tail = s.clamp(-ceiling, ceiling);
            }
            self.envelope = env;
            return;
        }

        let (frames, rem) = stereo_samples.as_chunks_mut::<2>();
        for frame in frames {
            let gain_diff = self.target_gain_linear - self.current_gain_linear;
            if gain_diff.abs() <= 1.0e-5 {
                // Snap past f32 ULP stall (exact 1.0 unity / exact 0.0 mute, no subnormals).
                self.current_gain_linear = self.target_gain_linear;
            } else {
                self.current_gain_linear += 0.01 * gain_diff;
            }
            // A non-finite or astronomically huge capture sample (driver glitch,
            // decoder damage) must not propagate NaN/Inf into the ring, DAC, or
            // envelope follower (finite > 2e37 * 15.85 would overflow to Inf and
            // turn `over / (over + headroom)` into NaN).
            let in_l = if frame[0].is_finite() {
                frame[0].clamp(-1.0e6, 1.0e6)
            } else {
                0.0
            };
            let in_r = if frame[1].is_finite() {
                frame[1].clamp(-1.0e6, 1.0e6)
            } else {
                0.0
            };
            let mut l = in_l * self.current_gain_linear;
            let mut r = in_r * self.current_gain_linear;
            let peak = l.abs().max(r.abs());

            if peak > self.envelope {
                self.envelope += ATTACK * (peak - self.envelope);
            } else {
                self.envelope += RELEASE * (peak - self.envelope);
                if self.envelope < 1.0e-15 {
                    self.envelope = 0.0;
                }
            }

            // At unity gain (<= 0 dB) remain bit-transparent up to 0.985 with a
            // 0.995 ceiling; when boosting > 0 dB, blend smoothly down to the
            // 0.85 soft knee / 0.955 ceiling.
            let boost_blend = if self.current_gain_linear <= 1.0 + 1.0e-5 {
                0.0
            } else {
                ((self.current_gain_linear - 1.0) / 0.05).clamp(0.0, 1.0)
            };
            let knee_start = UNITY_THRESHOLD - (UNITY_THRESHOLD - THRESHOLD) * boost_blend;
            let ceiling = UNITY_CEILING - (UNITY_CEILING - BOOST_CEILING) * boost_blend;
            let det = self.envelope.max(peak);
            if det > knee_start {
                let over = det - knee_start;
                let headroom = ceiling - knee_start;
                let compressed = knee_start + headroom * (over / (over + headroom));
                let scale = compressed / det;
                l *= scale;
                r *= scale;
            }

            frame[0] = l.clamp(-ceiling, ceiling);
            frame[1] = r.clamp(-ceiling, ceiling);
        }
        if let Some(tail) = rem.first_mut() {
            let gain_diff = self.target_gain_linear - self.current_gain_linear;
            if gain_diff.abs() <= 1.0e-5 {
                self.current_gain_linear = self.target_gain_linear;
            } else {
                self.current_gain_linear += 0.01 * gain_diff;
            }
            let in_s = if tail.is_finite() {
                tail.clamp(-1.0e6, 1.0e6)
            } else {
                0.0
            };
            let mut s = in_s * self.current_gain_linear;
            let peak = s.abs();
            if peak > self.envelope {
                self.envelope += ATTACK * (peak - self.envelope);
            } else {
                self.envelope += RELEASE * (peak - self.envelope);
                if self.envelope < 1.0e-15 {
                    self.envelope = 0.0;
                }
            }
            let boost_blend = if self.current_gain_linear <= 1.0 + 1.0e-5 {
                0.0
            } else {
                ((self.current_gain_linear - 1.0) / 0.05).clamp(0.0, 1.0)
            };
            let knee_start = UNITY_THRESHOLD - (UNITY_THRESHOLD - THRESHOLD) * boost_blend;
            let ceiling = UNITY_CEILING - (UNITY_CEILING - BOOST_CEILING) * boost_blend;
            let det = self.envelope.max(peak);
            if det > knee_start {
                let over = det - knee_start;
                let headroom = ceiling - knee_start;
                let compressed = knee_start + headroom * (over / (over + headroom));
                s *= compressed / det;
            }
            *tail = s.clamp(-ceiling, ceiling);
        }
    }
}

#[inline]
fn soft_limit_post_resample_scalar(samples: &mut [f32]) {
    const KNEE: f32 = 0.988;
    const HEADROOM: f32 = 0.011; // asymptotic ceiling = 0.999
    const KNEE_BITS: u32 = KNEE.to_bits();

    // Fast peak-check: any |s| > KNEE, +/-Inf, or NaN has (bits & 0x7FFF_FFFF) > KNEE_BITS.
    let mut m0 = 0u32;
    let mut m1 = 0u32;
    let mut m2 = 0u32;
    let mut m3 = 0u32;
    let (chunks, rem) = samples.as_chunks::<4>();
    for c in chunks {
        m0 = m0.max(c[0].to_bits() & 0x7FFF_FFFF);
        m1 = m1.max(c[1].to_bits() & 0x7FFF_FFFF);
        m2 = m2.max(c[2].to_bits() & 0x7FFF_FFFF);
        m3 = m3.max(c[3].to_bits() & 0x7FFF_FFFF);
    }
    let mut max_abs_bits = m0.max(m1).max(m2.max(m3));
    for &s in rem {
        max_abs_bits = max_abs_bits.max(s.to_bits() & 0x7FFF_FFFF);
    }
    if max_abs_bits <= KNEE_BITS {
        return;
    }

    for s in samples.iter_mut() {
        if !s.is_finite() {
            *s = 0.0;
            continue;
        }
        let a = s.abs();
        if a > KNEE {
            let over = a - KNEE;
            let shaped = KNEE + HEADROOM * (over / (over + HEADROOM));
            *s = shaped.copysign(*s);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn soft_limit_post_resample_avx512f(samples: &mut [f32]) {
    unsafe {
        use core::arch::x86_64::*;
        const KNEE: f32 = 0.988;
        const HEADROOM: f32 = 0.011;
        const KNEE_BITS: u32 = KNEE.to_bits();

        let len = samples.len();
        let ptr = samples.as_mut_ptr();
        let v_abs_mask = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);

        // Fast 4x unrolled branchless read-only scan: clean buffers (|x| <= 0.988)
        // return without dirtying cache lines or materializing shaping constants.
        let mut m0 = _mm512_setzero_si512();
        let mut m1 = _mm512_setzero_si512();
        let mut m2 = _mm512_setzero_si512();
        let mut m3 = _mm512_setzero_si512();
        let mut i = 0usize;
        while i + 64 <= len {
            let a0 = _mm512_and_si512(_mm512_castps_si512(_mm512_loadu_ps(ptr.add(i))), v_abs_mask);
            let a1 = _mm512_and_si512(_mm512_castps_si512(_mm512_loadu_ps(ptr.add(i + 16))), v_abs_mask);
            let a2 = _mm512_and_si512(_mm512_castps_si512(_mm512_loadu_ps(ptr.add(i + 32))), v_abs_mask);
            let a3 = _mm512_and_si512(_mm512_castps_si512(_mm512_loadu_ps(ptr.add(i + 48))), v_abs_mask);
            m0 = _mm512_max_epu32(m0, a0);
            m1 = _mm512_max_epu32(m1, a1);
            m2 = _mm512_max_epu32(m2, a2);
            m3 = _mm512_max_epu32(m3, a3);
            i += 64;
        }
        let mut mx = _mm512_max_epu32(_mm512_max_epu32(m0, m1), _mm512_max_epu32(m2, m3));
        while i + 16 <= len {
            let a = _mm512_and_si512(_mm512_castps_si512(_mm512_loadu_ps(ptr.add(i))), v_abs_mask);
            mx = _mm512_max_epu32(mx, a);
            i += 16;
        }
        let v_knee_bits = _mm512_set1_epi32(KNEE_BITS as i32);
        let mut tail_max = 0u32;
        if i < len {
            for &s in &samples[i..] {
                tail_max = tail_max.max(s.to_bits() & 0x7FFF_FFFF);
            }
        }
        if _mm512_cmpgt_epu32_mask(mx, v_knee_bits) == 0 && tail_max <= KNEE_BITS {
            return;
        }

        // Lazy constant materialization: only reached when at least one sample > KNEE or non-finite.
        let v_knee = _mm512_set1_ps(KNEE);
        let v_headroom = _mm512_set1_ps(HEADROOM);
        let v_inf = _mm512_set1_ps(f32::INFINITY);
        let v_sign_mask = _mm512_set1_epi32(0x8000_0000u32 as i32);

        let mut j = 0usize;
        while j + 16 <= len {
            let v = _mm512_loadu_ps(ptr.add(j));
            let vi = _mm512_castps_si512(v);
            let abs_v = _mm512_castsi512_ps(_mm512_and_si512(vi, v_abs_mask));
            let ok_mask = _mm512_cmp_ps_mask(abs_v, v_knee, _CMP_LE_OQ);
            if ok_mask != 0xFFFF {
                let over = _mm512_sub_ps(abs_v, v_knee);
                let ratio = _mm512_div_ps(over, _mm512_add_ps(over, v_headroom));
                let shaped = _mm512_add_ps(v_knee, _mm512_mul_ps(v_headroom, ratio));
                let sign_bits = _mm512_and_si512(vi, v_sign_mask);
                let signed_shaped =
                    _mm512_castsi512_ps(_mm512_or_si512(_mm512_castps_si512(shaped), sign_bits));
                let finite_mask = _mm512_cmp_ps_mask(abs_v, v_inf, _CMP_LT_OQ);
                let sanitized = _mm512_maskz_mov_ps(finite_mask, signed_shaped);
                let out = _mm512_mask_mov_ps(sanitized, ok_mask, v);
                _mm512_storeu_ps(ptr.add(j), out);
            }
            j += 16;
        }
        if j < len {
            soft_limit_post_resample_scalar(&mut samples[j..]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn soft_limit_post_resample_avx2(samples: &mut [f32]) {
    unsafe {
        use core::arch::x86_64::*;
        const KNEE: f32 = 0.988;
        const HEADROOM: f32 = 0.011;
        const KNEE_BITS: u32 = KNEE.to_bits();

        let len = samples.len();
        let ptr = samples.as_mut_ptr();
        let v_abs_mask = _mm256_set1_epi32(0x7FFF_FFFFu32 as i32);

        // Fast 4x unrolled branchless read-only scan: clean buffers (|x| <= 0.988)
        // return without dirtying cache lines or materializing shaping constants.
        let mut m0 = _mm256_setzero_si256();
        let mut m1 = _mm256_setzero_si256();
        let mut m2 = _mm256_setzero_si256();
        let mut m3 = _mm256_setzero_si256();
        let mut i = 0usize;
        while i + 32 <= len {
            let a0 = _mm256_and_si256(_mm256_castps_si256(_mm256_loadu_ps(ptr.add(i))), v_abs_mask);
            let a1 = _mm256_and_si256(_mm256_castps_si256(_mm256_loadu_ps(ptr.add(i + 8))), v_abs_mask);
            let a2 = _mm256_and_si256(_mm256_castps_si256(_mm256_loadu_ps(ptr.add(i + 16))), v_abs_mask);
            let a3 = _mm256_and_si256(_mm256_castps_si256(_mm256_loadu_ps(ptr.add(i + 24))), v_abs_mask);
            m0 = _mm256_max_epu32(m0, a0);
            m1 = _mm256_max_epu32(m1, a1);
            m2 = _mm256_max_epu32(m2, a2);
            m3 = _mm256_max_epu32(m3, a3);
            i += 32;
        }
        let mut mx = _mm256_max_epu32(_mm256_max_epu32(m0, m1), _mm256_max_epu32(m2, m3));
        while i + 8 <= len {
            let a = _mm256_and_si256(_mm256_castps_si256(_mm256_loadu_ps(ptr.add(i))), v_abs_mask);
            mx = _mm256_max_epu32(mx, a);
            i += 8;
        }
        let v_knee_bits = _mm256_set1_epi32(KNEE_BITS as i32);
        let mut tail_max = 0u32;
        if i < len {
            for &s in &samples[i..] {
                tail_max = tail_max.max(s.to_bits() & 0x7FFF_FFFF);
            }
        }
        // Sign bit is 0 in both `mx` (masked by 0x7FFF_FFFF) and `v_knee_bits`,
        // so signed cmpgt matches unsigned magnitude comparison identically.
        let gt = _mm256_cmpgt_epi32(mx, v_knee_bits);
        if _mm256_movemask_epi8(gt) == 0 && tail_max <= KNEE_BITS {
            return;
        }

        // Lazy constant materialization: only reached when at least one sample > KNEE or non-finite.
        let v_knee = _mm256_set1_ps(KNEE);
        let v_headroom = _mm256_set1_ps(HEADROOM);
        let v_inf = _mm256_set1_ps(f32::INFINITY);
        let v_sign_mask = _mm256_set1_ps(-0.0);

        let mut j = 0usize;
        while j + 8 <= len {
            let v = _mm256_loadu_ps(ptr.add(j));
            let abs_v = _mm256_andnot_ps(v_sign_mask, v);
            let ok = _mm256_cmp_ps(abs_v, v_knee, _CMP_LE_OQ);
            if _mm256_movemask_ps(ok) != 0xFF {
                let over = _mm256_sub_ps(abs_v, v_knee);
                let ratio = _mm256_div_ps(over, _mm256_add_ps(over, v_headroom));
                let shaped = _mm256_add_ps(v_knee, _mm256_mul_ps(v_headroom, ratio));
                let signed_shaped = _mm256_or_ps(shaped, _mm256_and_ps(v, v_sign_mask));
                let finite = _mm256_cmp_ps(abs_v, v_inf, _CMP_LT_OQ);
                let sanitized = _mm256_and_ps(signed_shaped, finite);
                let out = _mm256_blendv_ps(sanitized, v, ok);
                _mm256_storeu_ps(ptr.add(j), out);
            }
            j += 8;
        }
        if j < len {
            soft_limit_post_resample_scalar(&mut samples[j..]);
        }
    }
}

/// Transparent safety soft-clipper applied *after* fractional resampling so
/// inter-sample overshoots (> 0.988) smoothly round off below 0.999 instead of
/// hard-clipping in AAudio/CPAL. Bit-transparent <= 0.988.
#[inline]
pub fn soft_limit_post_resample(samples: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        let len = samples.len();
        if len >= 8 {
            let f = dsp_cpu_flags();
            if len >= 16 && (f & DSP_CPU_AVX512F) != 0 {
                // SAFETY: Bounds checked (`len >= 16`) and gated 1-to-1 by cached AVX-512F detection.
                unsafe { soft_limit_post_resample_avx512f(samples) };
                return;
            }
            if (f & DSP_CPU_AVX2) != 0 {
                // SAFETY: Bounds checked (`len >= 8`) and gated 1-to-1 by cached AVX2 detection.
                unsafe { soft_limit_post_resample_avx2(samples) };
                return;
            }
        }
    }
    soft_limit_post_resample_scalar(samples);
}

/// 4. -90 dBFS TPDF Dither Generator (Keeps phone DAC & Bluetooth earbuds awake during DTX silence)
#[inline]
pub fn inject_bluetooth_keepalive_dither(out: &mut [f32], rng_state: &mut u32) {
    const AMPLITUDE_MINUS_90DB: f32 = 0.000_031_62; // 10^(-90/20)
    let mut state = *rng_state;
    for sample in out.iter_mut() {
        // Xorshift32 PRNG
        let mut x = state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        state = x.max(1);

        let r1 = ((x & 0xFFFF) as f32 / 65535.0) - 0.5;
        let r2 = (((x >> 16) & 0xFFFF) as f32 / 65535.0) - 0.5;
        *sample = (r1 + r2) * AMPLITUDE_MINUS_90DB;
    }
    *rng_state = state;
}

/// 5. ITU-R BS.775 Multi-Channel Surround Downmixer (7.1 / 5.1 / Quad / Mono -> 2.0 Stereo)
///
/// Handles 5.1/7.1 headsets, planar Linux audio and mono sources.
#[cfg(target_arch = "x86_64")]
static DOWNMIX_AVX512_FMA_CACHE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn downmix_avx512_fma_init() -> u8 {
    let flag = if std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512dq")
        && std::arch::is_x86_feature_detected!("fma")
    {
        1
    } else if std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma")
    {
        2
    } else {
        3
    };
    DOWNMIX_AVX512_FMA_CACHE.store(flag, Ordering::Relaxed);
    flag
}

#[inline(always)]
fn downmix_soft_limit_scalar(v: f32) -> f32 {
    const KNEE: f32 = 0.92;
    const OVER_HEADROOM: f32 = 0.075; // asymptotic ceiling = 0.995
    let out = if v.is_finite() { v } else { 0.0 };
    let a = out.abs();
    if a > KNEE {
        let over = a - KNEE;
        (KNEE + OVER_HEADROOM * (over / (over + OVER_HEADROOM))).copysign(out)
    } else {
        out
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq", enable = "fma")]
unsafe fn downmix_51_avx512_fma(in_interleaved: &[f32], out_stereo: &mut [f32], frames: usize) {
    unsafe {
        use core::arch::x86_64::*;
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const KNEE: f32 = 0.92;
        const OVER_HEADROOM: f32 = 0.075;

        let s_ptr = in_interleaved.as_ptr();
        let d_ptr = out_stereo.as_mut_ptr();
        let v_center = _mm512_set1_ps(CENTER_MIX);
        let v_surr = _mm512_set1_ps(SURROUND_MIX);
        let v_headroom = _mm512_set1_ps(HEADROOM);
        let v_sign = _mm512_set1_ps(-0.0);
        let v_knee = _mm512_set1_ps(KNEE);
        let v_over_hr = _mm512_set1_ps(OVER_HEADROOM);

        let idx_f01 = _mm512_setr_epi32(0, 1, 6, 7, 12, 13, 18, 19, 24, 25, 30, 31, 0, 0, 0, 0);
        let idx_f2 = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 20, 21, 26, 27);
        let idx_c01 = _mm512_setr_epi32(2, 2, 8, 8, 14, 14, 20, 20, 26, 26, 0, 0, 0, 0, 0, 0);
        let idx_c2 = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 16, 16, 22, 22, 28, 28);
        let idx_b01 = _mm512_setr_epi32(4, 5, 10, 11, 16, 17, 22, 23, 28, 29, 0, 0, 0, 0, 0, 0);
        let idx_b2 = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 18, 19, 24, 25, 30, 31);

        let mut i = 0usize;
        while i + 8 <= frames {
            let sp = s_ptr.add(i * 6);
            let z0 = _mm512_loadu_ps(sp);
            let z1 = _mm512_loadu_ps(sp.add(16));
            let z2 = _mm512_loadu_ps(sp.add(32));

            let front = _mm512_permutex2var_ps(_mm512_permutex2var_ps(z0, idx_f01, z1), idx_f2, z2);
            let center = _mm512_permutex2var_ps(_mm512_permutex2var_ps(z0, idx_c01, z1), idx_c2, z2);
            let back = _mm512_permutex2var_ps(_mm512_permutex2var_ps(z0, idx_b01, z1), idx_b2, z2);

            let sum = _mm512_fmadd_ps(back, v_surr, _mm512_fmadd_ps(center, v_center, front));
            let mut out = _mm512_mul_ps(sum, v_headroom);
            let nf = _mm512_fpclass_ps_mask(out, 0x99);
            out = _mm512_maskz_mov_ps(!nf, out);

            let abs_o = _mm512_andnot_ps(v_sign, out);
            let gt = _mm512_cmp_ps_mask(abs_o, v_knee, _CMP_GT_OQ);
            if gt != 0 {
                let over = _mm512_sub_ps(abs_o, v_knee);
                let shaped = _mm512_fmadd_ps(
                    v_over_hr,
                    _mm512_div_ps(over, _mm512_add_ps(over, v_over_hr)),
                    v_knee,
                );
                let signed_shaped = _mm512_or_ps(shaped, _mm512_and_ps(out, v_sign));
                out = _mm512_mask_mov_ps(out, gt, signed_shaped);
            }
            _mm512_storeu_ps(d_ptr.add(i * 2), out);
            i += 8;
        }
        while i < frames {
            let sp = s_ptr.add(i * 6);
            let c = *sp.add(2) * CENTER_MIX;
            let l = (*sp + c + SURROUND_MIX * *sp.add(4)) * HEADROOM;
            let r = (*sp.add(1) + c + SURROUND_MIX * *sp.add(5)) * HEADROOM;
            *d_ptr.add(i * 2) = downmix_soft_limit_scalar(l);
            *d_ptr.add(i * 2 + 1) = downmix_soft_limit_scalar(r);
            i += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq", enable = "fma")]
unsafe fn downmix_71_avx512_fma(in_interleaved: &[f32], out_stereo: &mut [f32], frames: usize) {
    unsafe {
        use core::arch::x86_64::*;
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_71_MIX: f32 = 0.5;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const KNEE: f32 = 0.92;
        const OVER_HEADROOM: f32 = 0.075;

        let s_ptr = in_interleaved.as_ptr();
        let d_ptr = out_stereo.as_mut_ptr();
        let v_center = _mm512_set1_ps(CENTER_MIX);
        let v_surr71 = _mm512_set1_ps(SURROUND_71_MIX);
        let v_headroom = _mm512_set1_ps(HEADROOM);
        let v_sign = _mm512_set1_ps(-0.0);
        let v_knee = _mm512_set1_ps(KNEE);
        let v_over_hr = _mm512_set1_ps(OVER_HEADROOM);

        let idx_f = _mm512_setr_epi32(0, 1, 8, 9, 16, 17, 24, 25, 0, 0, 0, 0, 0, 0, 0, 0);
        let idx_c = _mm512_setr_epi32(2, 2, 10, 10, 18, 18, 26, 26, 0, 0, 0, 0, 0, 0, 0, 0);
        let idx_b = _mm512_setr_epi32(4, 5, 12, 13, 20, 21, 28, 29, 0, 0, 0, 0, 0, 0, 0, 0);
        let idx_s = _mm512_setr_epi32(6, 7, 14, 15, 22, 23, 30, 31, 0, 0, 0, 0, 0, 0, 0, 0);

        let mut i = 0usize;
        while i + 8 <= frames {
            let sp = s_ptr.add(i * 8);
            let z0 = _mm512_loadu_ps(sp);
            let z1 = _mm512_loadu_ps(sp.add(16));
            let z2 = _mm512_loadu_ps(sp.add(32));
            let z3 = _mm512_loadu_ps(sp.add(48));

            let front = _mm512_shuffle_f32x4::<0x44>(
                _mm512_permutex2var_ps(z0, idx_f, z1),
                _mm512_permutex2var_ps(z2, idx_f, z3),
            );
            let center = _mm512_shuffle_f32x4::<0x44>(
                _mm512_permutex2var_ps(z0, idx_c, z1),
                _mm512_permutex2var_ps(z2, idx_c, z3),
            );
            let back = _mm512_shuffle_f32x4::<0x44>(
                _mm512_permutex2var_ps(z0, idx_b, z1),
                _mm512_permutex2var_ps(z2, idx_b, z3),
            );
            let side = _mm512_shuffle_f32x4::<0x44>(
                _mm512_permutex2var_ps(z0, idx_s, z1),
                _mm512_permutex2var_ps(z2, idx_s, z3),
            );

            let surr = _mm512_add_ps(back, side);
            let sum = _mm512_fmadd_ps(surr, v_surr71, _mm512_fmadd_ps(center, v_center, front));
            let mut out = _mm512_mul_ps(sum, v_headroom);
            let nf = _mm512_fpclass_ps_mask(out, 0x99);
            out = _mm512_maskz_mov_ps(!nf, out);

            let abs_o = _mm512_andnot_ps(v_sign, out);
            let gt = _mm512_cmp_ps_mask(abs_o, v_knee, _CMP_GT_OQ);
            if gt != 0 {
                let over = _mm512_sub_ps(abs_o, v_knee);
                let shaped = _mm512_fmadd_ps(
                    v_over_hr,
                    _mm512_div_ps(over, _mm512_add_ps(over, v_over_hr)),
                    v_knee,
                );
                let signed_shaped = _mm512_or_ps(shaped, _mm512_and_ps(out, v_sign));
                out = _mm512_mask_mov_ps(out, gt, signed_shaped);
            }
            _mm512_storeu_ps(d_ptr.add(i * 2), out);
            i += 8;
        }
        while i < frames {
            let sp = s_ptr.add(i * 8);
            let c = *sp.add(2) * CENTER_MIX;
            let l = (*sp + c + SURROUND_71_MIX * (*sp.add(4) + *sp.add(6))) * HEADROOM;
            let r = (*sp.add(1) + c + SURROUND_71_MIX * (*sp.add(5) + *sp.add(7))) * HEADROOM;
            *d_ptr.add(i * 2) = downmix_soft_limit_scalar(l);
            *d_ptr.add(i * 2 + 1) = downmix_soft_limit_scalar(r);
            i += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn downmix_51_avx2_fma(in_interleaved: &[f32], out_stereo: &mut [f32], frames: usize) {
    unsafe {
        use core::arch::x86_64::*;
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const KNEE: f32 = 0.92;
        const OVER_HEADROOM: f32 = 0.075;

        let s_ptr = in_interleaved.as_ptr();
        let d_ptr = out_stereo.as_mut_ptr();
        let v_center = _mm256_set1_ps(CENTER_MIX);
        let v_surr = _mm256_set1_ps(SURROUND_MIX);
        let v_headroom = _mm256_set1_ps(HEADROOM);
        let v_sign = _mm256_set1_ps(-0.0);
        let v_inf = _mm256_set1_ps(f32::INFINITY);
        let v_knee = _mm256_set1_ps(KNEE);
        let v_over_hr = _mm256_set1_ps(OVER_HEADROOM);

        let mut i = 0usize;
        while i + 4 <= frames {
            let sp = s_ptr.add(i * 6);
            // 4 x 6ch = 24 floats across 3 YMMs:
            // a0 = [L0,R0,C0,LFE0 | BL0,BR0,L1,R1]
            // a1 = [C1,LFE1,BL1,BR1 | L2,R2,C2,LFE2]
            // a2 = [BL2,BR2,L3,R3 | C3,LFE3,BL3,BR3]
            let a0 = _mm256_loadu_ps(sp);
            let a1 = _mm256_loadu_ps(sp.add(8));
            let a2 = _mm256_loadu_ps(sp.add(16));

            let p0 = _mm256_permute2f128_ps::<0x30>(a0, a1); // [L0,R0,C0,LFE0 | L2,R2,C2,LFE2]
            let p1 = _mm256_permute2f128_ps::<0x21>(a0, a2); // [BL0,BR0,L1,R1 | BL2,BR2,L3,R3]
            let p2 = _mm256_permute2f128_ps::<0x30>(a1, a2); // [C1,LFE1,BL1,BR1 | C3,LFE3,BL3,BR3]

            let front = _mm256_shuffle_ps::<0xE4>(p0, p1);  // [L0,R0,L1,R1 | L2,R2,L3,R3]
            let back = _mm256_shuffle_ps::<0xE4>(p1, p2);   // [BL0,BR0,BL1,BR1 | BL2,BR2,BL3,BR3]
            let center = _mm256_shuffle_ps::<0x0A>(p0, p2); // [C0,C0,C1,C1 | C2,C2,C3,C3]

            let sum = _mm256_fmadd_ps(back, v_surr, _mm256_fmadd_ps(center, v_center, front));
            let raw = _mm256_mul_ps(sum, v_headroom);
            let fin = _mm256_cmp_ps(_mm256_andnot_ps(v_sign, raw), v_inf, _CMP_LT_OQ);
            let mut out = _mm256_and_ps(raw, fin);

            let abs_o = _mm256_andnot_ps(v_sign, out);
            let gt = _mm256_cmp_ps(abs_o, v_knee, _CMP_GT_OQ);
            if _mm256_movemask_ps(gt) != 0 {
                let over = _mm256_sub_ps(abs_o, v_knee);
                let shaped = _mm256_fmadd_ps(
                    v_over_hr,
                    _mm256_div_ps(over, _mm256_add_ps(over, v_over_hr)),
                    v_knee,
                );
                let signed_shaped = _mm256_or_ps(shaped, _mm256_and_ps(out, v_sign));
                out = _mm256_blendv_ps(out, signed_shaped, gt);
            }
            _mm256_storeu_ps(d_ptr.add(i * 2), out);
            i += 4;
        }
        while i < frames {
            let sp = s_ptr.add(i * 6);
            let c = *sp.add(2) * CENTER_MIX;
            let l = (*sp + c + SURROUND_MIX * *sp.add(4)) * HEADROOM;
            let r = (*sp.add(1) + c + SURROUND_MIX * *sp.add(5)) * HEADROOM;
            *d_ptr.add(i * 2) = downmix_soft_limit_scalar(l);
            *d_ptr.add(i * 2 + 1) = downmix_soft_limit_scalar(r);
            i += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn downmix_71_avx2_fma(in_interleaved: &[f32], out_stereo: &mut [f32], frames: usize) {
    unsafe {
        use core::arch::x86_64::*;
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_71_MIX: f32 = 0.5;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const KNEE: f32 = 0.92;
        const OVER_HEADROOM: f32 = 0.075;

        let s_ptr = in_interleaved.as_ptr();
        let d_ptr = out_stereo.as_mut_ptr();
        let v_center = _mm256_set1_ps(CENTER_MIX);
        let v_surr71 = _mm256_set1_ps(SURROUND_71_MIX);
        let v_headroom = _mm256_set1_ps(HEADROOM);
        let v_sign = _mm256_set1_ps(-0.0);
        let v_inf = _mm256_set1_ps(f32::INFINITY);
        let v_knee = _mm256_set1_ps(KNEE);
        let v_over_hr = _mm256_set1_ps(OVER_HEADROOM);

        let mut i = 0usize;
        while i + 4 <= frames {
            let sp = s_ptr.add(i * 8);
            let v0 = _mm256_loadu_ps(sp);
            let v1 = _mm256_loadu_ps(sp.add(8));
            let v2 = _mm256_loadu_ps(sp.add(16));
            let v3 = _mm256_loadu_ps(sp.add(24));

            let f01 = _mm256_permute2f128_ps::<0x20>(v0, v2);
            let f23 = _mm256_permute2f128_ps::<0x20>(v1, v3);
            let front = _mm256_shuffle_ps::<0x44>(f01, f23);
            let center = _mm256_shuffle_ps::<0xAA>(f01, f23);

            let s01 = _mm256_permute2f128_ps::<0x31>(v0, v2);
            let s23 = _mm256_permute2f128_ps::<0x31>(v1, v3);
            let back = _mm256_shuffle_ps::<0x44>(s01, s23);
            let side = _mm256_shuffle_ps::<0xEE>(s01, s23);

            let surr = _mm256_add_ps(back, side);
            let sum = _mm256_fmadd_ps(surr, v_surr71, _mm256_fmadd_ps(center, v_center, front));
            let raw = _mm256_mul_ps(sum, v_headroom);
            let fin = _mm256_cmp_ps(_mm256_andnot_ps(v_sign, raw), v_inf, _CMP_LT_OQ);
            let mut out = _mm256_and_ps(raw, fin);

            let abs_o = _mm256_andnot_ps(v_sign, out);
            let gt = _mm256_cmp_ps(abs_o, v_knee, _CMP_GT_OQ);
            if _mm256_movemask_ps(gt) != 0 {
                let over = _mm256_sub_ps(abs_o, v_knee);
                let shaped = _mm256_fmadd_ps(
                    v_over_hr,
                    _mm256_div_ps(over, _mm256_add_ps(over, v_over_hr)),
                    v_knee,
                );
                let signed_shaped = _mm256_or_ps(shaped, _mm256_and_ps(out, v_sign));
                out = _mm256_blendv_ps(out, signed_shaped, gt);
            }
            _mm256_storeu_ps(d_ptr.add(i * 2), out);
            i += 4;
        }
        while i < frames {
            let sp = s_ptr.add(i * 8);
            let c = *sp.add(2) * CENTER_MIX;
            let l = (*sp + c + SURROUND_71_MIX * (*sp.add(4) + *sp.add(6))) * HEADROOM;
            let r = (*sp.add(1) + c + SURROUND_71_MIX * (*sp.add(5) + *sp.add(7))) * HEADROOM;
            *d_ptr.add(i * 2) = downmix_soft_limit_scalar(l);
            *d_ptr.add(i * 2 + 1) = downmix_soft_limit_scalar(r);
            i += 1;
        }
    }
}

#[inline]
pub fn downmix_to_stereo(in_interleaved: &[f32], channels: usize, out_stereo: &mut [f32]) {
    const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2; // -3.0 dB (0.7071)
    const SURROUND_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
    const SURROUND_71_MIX: f32 = 0.5;
    const BACK_CENTER_MIX: f32 = 0.5;
    // Equal-power headroom for the stereo bus
    const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;

    if channels == 0 {
        return;
    }
    let frames = (in_interleaved.len() / channels).min(out_stereo.len() / 2);
    if frames == 0 {
        return;
    }

    #[cfg(target_arch = "x86_64")]
    if (channels == 6 || channels == 8) && frames >= 4 {
        let mut feat = DOWNMIX_AVX512_FMA_CACHE.load(Ordering::Relaxed);
        if feat == 0 {
            feat = downmix_avx512_fma_init();
        }
        if feat == 1 && frames >= 8 {
            if channels == 6 {
                // SAFETY: `frames <= in_interleaved.len()/6` and `out_stereo.len()/2`, gated 1-to-1 by AVX-512F+DQ+FMA.
                unsafe { downmix_51_avx512_fma(in_interleaved, out_stereo, frames) };
                return;
            } else {
                // SAFETY: `frames <= in_interleaved.len()/8` and `out_stereo.len()/2`, gated 1-to-1 by AVX-512F+DQ+FMA.
                unsafe { downmix_71_avx512_fma(in_interleaved, out_stereo, frames) };
                return;
            }
        }
        if feat == 2 {
            if channels == 6 {
                // SAFETY: `frames <= in_interleaved.len()/6` and `out_stereo.len()/2`, gated 1-to-1 by AVX2+FMA.
                unsafe { downmix_51_avx2_fma(in_interleaved, out_stereo, frames) };
                return;
            } else {
                // SAFETY: `frames <= in_interleaved.len()/8` and `out_stereo.len()/2`, gated 1-to-1 by AVX2+FMA.
                unsafe { downmix_71_avx2_fma(in_interleaved, out_stereo, frames) };
                return;
            }
        }
    }

    match channels {
        1 => {
            for i in 0..frames {
                let s = if in_interleaved[i].is_finite() { in_interleaved[i] } else { 0.0 };
                out_stereo[i * 2] = s;
                out_stereo[i * 2 + 1] = s;
            }
        }
        2 => {
            for i in 0..frames {
                let l = in_interleaved[i * 2];
                let r = in_interleaved[i * 2 + 1];
                out_stereo[i * 2] = if l.is_finite() { l } else { 0.0 };
                out_stereo[i * 2 + 1] = if r.is_finite() { r } else { 0.0 };
            }
        }
        3 => {
            for i in 0..frames {
                let src = &in_interleaved[i * 3..(i + 1) * 3];
                let c = src[2] * CENTER_MIX;
                out_stereo[i * 2] = downmix_soft_limit_scalar((src[0] + c) * HEADROOM);
                out_stereo[i * 2 + 1] = downmix_soft_limit_scalar((src[1] + c) * HEADROOM);
            }
        }
        4 => {
            for i in 0..frames {
                let src = &in_interleaved[i * 4..(i + 1) * 4];
                out_stereo[i * 2] = downmix_soft_limit_scalar((src[0] + SURROUND_MIX * src[2]) * HEADROOM);
                out_stereo[i * 2 + 1] = downmix_soft_limit_scalar((src[1] + SURROUND_MIX * src[3]) * HEADROOM);
            }
        }
        5 => {
            for i in 0..frames {
                let src = &in_interleaved[i * 5..(i + 1) * 5];
                let c = src[2] * CENTER_MIX;
                out_stereo[i * 2] = downmix_soft_limit_scalar((src[0] + c + SURROUND_MIX * src[3]) * HEADROOM);
                out_stereo[i * 2 + 1] = downmix_soft_limit_scalar((src[1] + c + SURROUND_MIX * src[4]) * HEADROOM);
            }
        }
        6 => {
            for i in 0..frames {
                let src = &in_interleaved[i * 6..(i + 1) * 6];
                let c = src[2] * CENTER_MIX;
                out_stereo[i * 2] = downmix_soft_limit_scalar((src[0] + c + SURROUND_MIX * src[4]) * HEADROOM);
                out_stereo[i * 2 + 1] = downmix_soft_limit_scalar((src[1] + c + SURROUND_MIX * src[5]) * HEADROOM);
            }
        }
        7 => {
            for i in 0..frames {
                let src = &in_interleaved[i * 7..(i + 1) * 7];
                let c = src[2] * CENTER_MIX;
                let bc = src[4] * BACK_CENTER_MIX;
                out_stereo[i * 2] = downmix_soft_limit_scalar((src[0] + c + bc + SURROUND_71_MIX * src[5]) * HEADROOM);
                out_stereo[i * 2 + 1] = downmix_soft_limit_scalar((src[1] + c + bc + SURROUND_71_MIX * src[6]) * HEADROOM);
            }
        }
        _ => {
            for i in 0..frames {
                let src = &in_interleaved[i * channels..(i + 1) * channels];
                let c = src[2] * CENTER_MIX;
                out_stereo[i * 2] = downmix_soft_limit_scalar((src[0] + c + SURROUND_71_MIX * (src[4] + src[6])) * HEADROOM);
                out_stereo[i * 2 + 1] = downmix_soft_limit_scalar((src[1] + c + SURROUND_71_MIX * (src[5] + src[7])) * HEADROOM);
            }
        }
    }
}

/// Expand a mono microphone capture into the interleaved stereo ring that the
/// transmitter consumes, optionally resampling the capture rate to the ring's
/// native 48 kHz rate first.
///
/// This is the pure, platform-independent extraction of the AAudio mono input
/// callback: Android delivers a mono `f32` buffer whose device capture rate may
/// differ from 48 kHz, while the downstream decoupler ring is always
/// interleaved stereo at 48 kHz. Keeping the expand + resample + push logic
/// here (instead of inside the JNI callback) lets it be unit-tested on any host.
///
/// * `mono` - mono capture samples, one `f32` per frame.
/// * `resampler` - carries phase/history across successive chunks; configure it
///   with [`ClockDriftResampler::set_sample_rates`] before the first call. It is
///   only touched when `needs_resample` is true.
/// * `out_scratch` - caller-owned destination for `resampler.process`; never
///   heap-allocated here. It also bounds how much output one resampler call may
///   emit. The function re-feeds any input the resampler could not consume in a
///   call, so a small scratch simply costs more loop iterations, not samples.
///
/// No heap allocation occurs: the stereo expansion uses a bounded stack array,
/// and input chunks larger than that array are processed in a loop.
#[inline]
pub fn push_mono_mic_chunk(
    ring: &BurstDecouplerRing,
    mono: &[f32],
    resampler: &mut ClockDriftResampler,
    needs_resample: bool,
    out_scratch: &mut [f32],
) {
    if mono.is_empty() {
        return;
    }

    // Bounded stack scratch for mono -> interleaved stereo expansion. A single
    // AAudio callback burst is at most a few hundred frames, so 256 leaves
    // margin while keeping the frame well inside real-time stack budgets.
    const EXPAND_FRAMES: usize = 256;
    let mut stereo = [0.0f32; EXPAND_FRAMES * 2];

    if !needs_resample {
        // Bypass: exact bit-for-bit `[s, s]` duplication, looping over chunks
        // larger than the expansion buffer. `out_scratch` is deliberately
        // unused on this path.
        let mut offset = 0usize;
        while offset < mono.len() {
            let frames = (mono.len() - offset).min(EXPAND_FRAMES);
            for (i, &sample) in mono[offset..offset + frames].iter().enumerate() {
                stereo[i * 2] = sample;
                stereo[i * 2 + 1] = sample;
            }
            ring.push_samples(&stereo[..frames * 2]);
            offset += frames;
        }
        return;
    }

    if out_scratch.len() < 2 {
        return; // no room for even one stereo output frame
    }

    // Resample path. Feed bounded mono chunks to `process`, then re-feed any
    // frames it could not consume because the output scratch filled up. The
    // exact consumed count is derived from the resampler's phase invariant
    // `phase_after = phase_before + produced * ratio - consumed`, so no input
    // is dropped regardless of how small `out_scratch` is.
    let mut offset = 0usize;
    while offset < mono.len() {
        let frames = (mono.len() - offset).min(EXPAND_FRAMES);
        for (i, &sample) in mono[offset..offset + frames].iter().enumerate() {
            stereo[i * 2] = sample;
            stereo[i * 2 + 1] = sample;
        }

        resampler.sanitize_phase_and_ratio();
        let phase_before = resampler.phase;
        let produced = resampler.process(&stereo[..frames * 2], out_scratch);
        if produced > 0 {
            ring.push_samples(&out_scratch[..produced * 2]);
        }

        let consumed_f64 =
            phase_before + produced as f64 * resampler.ratio - resampler.phase;
        let consumed = consumed_f64.round().max(0.0) as usize;
        if consumed == 0 {
            if produced == 0 {
                break; // no output capacity and no phase progress possible
            }
            // Output was produced but the phase never reached 1.0, so no input
            // frame was shifted into history yet. Retry the same chunk; phase
            // advances on every call, so the next iterations make progress.
            continue;
        }
        offset += consumed.min(frames);
    }
}


/// 6. Stereo Peak VU Meter (Packed L/R Percentages 0..=100)
///
/// Computes true stereo Left & Right peak percentages in `0..=100` packed as
/// `((left as u16) << 8) | (right as u16)`. Non-finite samples (`NaN`, `±Inf`)
/// are ignored (treated as `0.0`) so glitches never poison the meter.
/// Zero-allocation and auto-vectorizable via IEEE-754 order-preserving `u32`
/// magnitude reduction.
#[cfg(target_arch = "x86_64")]
static VU_CPU_FEAT_CACHE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn vu_cpu_feat_init() -> u8 {
    let flags = if std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512dq")
    {
        1
    } else if std::arch::is_x86_feature_detected!("avx2") {
        2
    } else {
        3
    };
    VU_CPU_FEAT_CACHE.store(flags, Ordering::Relaxed);
    flags
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn vu_peak_lr_packed_avx512_240(ptr: *const f32) -> u16 {
    unsafe {
        use core::arch::x86_64::*;
        const ABS_MAX_POS: i32 = 0x0B;
        let mut a0 = _mm512_range_ps::<ABS_MAX_POS>(_mm512_loadu_ps(ptr), _mm512_loadu_ps(ptr.add(64)));
        let mut a1 = _mm512_range_ps::<ABS_MAX_POS>(_mm512_loadu_ps(ptr.add(16)), _mm512_loadu_ps(ptr.add(80)));
        let mut a2 = _mm512_range_ps::<ABS_MAX_POS>(_mm512_loadu_ps(ptr.add(32)), _mm512_loadu_ps(ptr.add(96)));
        let mut a3 = _mm512_range_ps::<ABS_MAX_POS>(_mm512_loadu_ps(ptr.add(48)), _mm512_loadu_ps(ptr.add(112)));

        a0 = _mm512_range_ps::<ABS_MAX_POS>(a0, _mm512_loadu_ps(ptr.add(128)));
        a1 = _mm512_range_ps::<ABS_MAX_POS>(a1, _mm512_loadu_ps(ptr.add(144)));
        a2 = _mm512_range_ps::<ABS_MAX_POS>(a2, _mm512_loadu_ps(ptr.add(160)));
        a3 = _mm512_range_ps::<ABS_MAX_POS>(a3, _mm512_loadu_ps(ptr.add(176)));

        a0 = _mm512_range_ps::<ABS_MAX_POS>(a0, _mm512_loadu_ps(ptr.add(192)));
        a1 = _mm512_range_ps::<ABS_MAX_POS>(a1, _mm512_loadu_ps(ptr.add(208)));
        a2 = _mm512_range_ps::<ABS_MAX_POS>(a2, _mm512_loadu_ps(ptr.add(224)));

        // Merge with VRANGEPS::<0x0B> and floor against +0.0 so an all-NaN lane
        // never overwrites finite peaks in VMAXPS or poisons horizontal reduction.
        let m16 = _mm512_range_ps::<ABS_MAX_POS>(
            _mm512_range_ps::<ABS_MAX_POS>(
                _mm512_range_ps::<ABS_MAX_POS>(a0, a1),
                _mm512_range_ps::<ABS_MAX_POS>(a2, a3),
            ),
            _mm512_setzero_ps(),
        );
        let m8 = _mm256_max_ps(_mm512_castps512_ps256(m16), _mm512_extractf32x8_ps(m16, 1));
        let m4 = _mm_max_ps(_mm256_castps256_ps128(m8), _mm256_extractf128_ps(m8, 1));
        let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));

        let lr_bits = _mm_cvtsi128_si64(_mm_castps_si128(m2)) as u64;
        let l_bits = lr_bits as u32;
        let r_bits = (lr_bits >> 32) as u32;
        if (l_bits | r_bits) >= 0x7F80_0000 && (l_bits >= 0x7F80_0000 || r_bits >= 0x7F80_0000) {
            let slice = core::slice::from_raw_parts(ptr, 240);
            let (lb, rb) = vu_peak_lr_filtered_cold(slice);
            let l_pct = (f32::from_bits(lb).min(1.0) * 100.0).round() as u8;
            let r_pct = (f32::from_bits(rb).min(1.0) * 100.0).round() as u8;
            return ((l_pct as u16) << 8) | (r_pct as u16);
        }

        let scaled = _mm_mul_ps(_mm_min_ps(m2, _mm_set1_ps(1.0)), _mm_set1_ps(100.0));
        let rounded = _mm_cvttpd_epi32(_mm_add_pd(_mm_cvtps_pd(scaled), _mm_set1_pd(0.5)));
        let pcts = _mm_cvtsi128_si64(rounded) as u64;
        ((pcts as u16) << 8) | ((pcts >> 32) as u16)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn vu_peak_lr_packed_avx512(samples: &[f32]) -> u16 {
    unsafe {
        use core::arch::x86_64::*;
        // VRANGEPS imm8 = 0x0B: select max(|a|, |b|) with sign bit cleared (AVX-512DQ).
        // Fuses abs + max + memory load into a single instruction, cutting 30 ops to 11 ops for 240 floats.
        const ABS_MAX_POS: i32 = 0x0B;
        let ptr = samples.as_ptr();
        let len = samples.len();

        if len == 240 {
            return vu_peak_lr_packed_avx512_240(ptr);
        }

        let mut a0 = _mm512_setzero_ps();
        let mut a1 = _mm512_setzero_ps();
        let mut a2 = _mm512_setzero_ps();
        let mut a3 = _mm512_setzero_ps();
        let mut i = 0usize;
        while i + 64 <= len {
            a0 = _mm512_range_ps::<ABS_MAX_POS>(a0, _mm512_loadu_ps(ptr.add(i)));
            a1 = _mm512_range_ps::<ABS_MAX_POS>(a1, _mm512_loadu_ps(ptr.add(i + 16)));
            a2 = _mm512_range_ps::<ABS_MAX_POS>(a2, _mm512_loadu_ps(ptr.add(i + 32)));
            a3 = _mm512_range_ps::<ABS_MAX_POS>(a3, _mm512_loadu_ps(ptr.add(i + 48)));
            i += 64;
        }
        if i + 32 <= len {
            a0 = _mm512_range_ps::<ABS_MAX_POS>(a0, _mm512_loadu_ps(ptr.add(i)));
            a1 = _mm512_range_ps::<ABS_MAX_POS>(a1, _mm512_loadu_ps(ptr.add(i + 16)));
            i += 32;
        }
        if i + 16 <= len {
            a0 = _mm512_range_ps::<ABS_MAX_POS>(a0, _mm512_loadu_ps(ptr.add(i)));
            i += 16;
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            a0 = _mm512_range_ps::<ABS_MAX_POS>(a0, _mm512_maskz_loadu_ps(mask, ptr.add(i)));
        }
        let m16 = _mm512_max_ps(_mm512_max_ps(a0, a1), _mm512_max_ps(a2, a3));
        let m8 = _mm256_max_ps(_mm512_castps512_ps256(m16), _mm512_extractf32x8_ps(m16, 1));
        let m4 = _mm_max_ps(_mm256_castps256_ps128(m8), _mm256_extractf128_ps(m8, 1));
        let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));

        let lr_bits = _mm_cvtsi128_si64(_mm_castps_si128(m2)) as u64;
        let l_bits = lr_bits as u32;
        let r_bits = (lr_bits >> 32) as u32;
        if (l_bits | r_bits) >= 0x7F80_0000 && (l_bits >= 0x7F80_0000 || r_bits >= 0x7F80_0000) {
            let (lb, rb) = vu_peak_lr_filtered_cold(samples);
            let l_pct = (f32::from_bits(lb).min(1.0) * 100.0).round() as u8;
            let r_pct = (f32::from_bits(rb).min(1.0) * 100.0).round() as u8;
            return ((l_pct as u16) << 8) | (r_pct as u16);
        }

        // Promote `min(m2, 1.0) * 100.0` (f32) to f64, add 0.5, truncate to i32:
        // because f64 has 53 bits of mantissa vs f32's 24, `x_f64 + 0.5` never rounds
        // `0.5.next_down()` up to `1.0`, making this 100% bit-exact to `f32::round()`
        // across all non-negative f32s while cutting ~14 cycles vs `vroundps`.
        let scaled = _mm_mul_ps(_mm_min_ps(m2, _mm_set1_ps(1.0)), _mm_set1_ps(100.0));
        let rounded = _mm_cvttpd_epi32(_mm_add_pd(_mm_cvtps_pd(scaled), _mm_set1_pd(0.5)));
        let pcts = _mm_cvtsi128_si64(rounded) as u64;
        ((pcts as u16) << 8) | ((pcts >> 32) as u16)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn vu_peak_lr_packed_avx2(samples: &[f32]) -> u16 {
    unsafe {
        use core::arch::x86_64::*;
        let ptr = samples.as_ptr();
        let len = samples.len();
        let sign_mask = _mm256_set1_ps(-0.0);

        let mut a0 = _mm256_setzero_ps();
        let mut a1 = _mm256_setzero_ps();
        let mut a2 = _mm256_setzero_ps();
        let mut a3 = _mm256_setzero_ps();
        let mut i = 0usize;
        // Keep the running accumulator as `src2` of x86 `VMAXPS`: on NaN inputs,
        // `VMAXPS(src1, src2)` returns `src2`, so `a0..a3` (initialized to 0.0)
        // can never become NaN and finite peaks are never clobbered.
        while i + 32 <= len {
            a0 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i))), a0);
            a1 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i + 8))), a1);
            a2 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i + 16))), a2);
            a3 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i + 24))), a3);
            i += 32;
        }
        if i + 16 <= len {
            a0 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i))), a0);
            a1 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i + 8))), a1);
            i += 16;
        }
        if i + 8 <= len {
            a0 = _mm256_max_ps(_mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i))), a0);
            i += 8;
        }
        let m8 = _mm256_max_ps(_mm256_max_ps(a0, a1), _mm256_max_ps(a2, a3));
        let m4 = _mm_max_ps(_mm256_castps256_ps128(m8), _mm256_extractf128_ps(m8, 1));
        let mut m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));

        if i < len {
            let mut max_l = _mm_cvtss_f32(m2);
            let mut max_r = _mm_cvtss_f32(_mm_shuffle_ps::<0x55>(m2, m2));
            while i + 2 <= len {
                let al = (*ptr.add(i)).abs();
                let ar = (*ptr.add(i + 1)).abs();
                if al > max_l {
                    max_l = al;
                }
                if ar > max_r {
                    max_r = ar;
                }
                i += 2;
            }
            if i < len {
                let al = (*ptr.add(i)).abs();
                if al > max_l {
                    max_l = al;
                }
            }
            m2 = _mm_setr_ps(max_l, max_r, 0.0, 0.0);
        }

        let lr_bits = _mm_cvtsi128_si64(_mm_castps_si128(m2)) as u64;
        let l_bits = lr_bits as u32;
        let r_bits = (lr_bits >> 32) as u32;
        if (l_bits | r_bits) >= 0x7F80_0000 && (l_bits >= 0x7F80_0000 || r_bits >= 0x7F80_0000) {
            let (lb, rb) = vu_peak_lr_filtered_cold(samples);
            let l_pct = (f32::from_bits(lb).min(1.0) * 100.0).round() as u8;
            let r_pct = (f32::from_bits(rb).min(1.0) * 100.0).round() as u8;
            return ((l_pct as u16) << 8) | (r_pct as u16);
        }

        let scaled = _mm_mul_ps(_mm_min_ps(m2, _mm_set1_ps(1.0)), _mm_set1_ps(100.0));
        let rounded = _mm_cvttpd_epi32(_mm_add_pd(_mm_cvtps_pd(scaled), _mm_set1_pd(0.5)));
        let pcts = _mm_cvtsi128_si64(rounded) as u64;
        ((pcts as u16) << 8) | ((pcts >> 32) as u16)
    }
}

#[inline]
pub fn vu_peak_lr_packed(samples: &[f32]) -> u16 {
    #[cfg(target_arch = "x86_64")]
    {
        let mut f = VU_CPU_FEAT_CACHE.load(Ordering::Relaxed);
        if f == 1 && samples.len() == 240 {
            // SAFETY: Exact 240-element slice and gated 1-to-1 by AVX-512F+DQ detection.
            return unsafe { vu_peak_lr_packed_avx512_240(samples.as_ptr()) };
        }
        if f == 0 {
            f = vu_cpu_feat_init();
            if f == 1 && samples.len() == 240 {
                return unsafe { vu_peak_lr_packed_avx512_240(samples.as_ptr()) };
            }
        }
        if f == 1 && samples.len() >= 16 {
            // SAFETY: Bounds checked (`samples.len()`) and gated 1-to-1 by AVX-512F+DQ detection.
            return unsafe { vu_peak_lr_packed_avx512(samples) };
        }
        if f == 2 && samples.len() >= 8 {
            // SAFETY: Bounds checked (`samples.len()`) and gated 1-to-1 by AVX2 detection.
            return unsafe { vu_peak_lr_packed_avx2(samples) };
        }
    }
    // Accumulate 4 stereo frames (8 samples) as finite f32 magnitudes.
    // On baseline x86_64 (SSE2) and ARM64 (NEON), float max maps to native
    // SIMD instructions (`maxps` / `fmax`), whereas `u32::max` lacks SSE2 SIMD.
    // For any NaN sample, `nan.abs() > acc` is false (ignored automatically);
    // only ±Inf can pollute `acc`, caught once at the end by `is_finite()`.
    let mut acc = [0.0f32; 8];
    let (octs, rem) = samples.as_chunks::<8>();
    for &chunk in octs {
        for i in 0..8 {
            let v = chunk[i].abs();
            if v > acc[i] {
                acc[i] = v;
            }
        }
    }
    let mut max_l = acc[0].max(acc[2]).max(acc[4]).max(acc[6]);
    let mut max_r = acc[1].max(acc[3]).max(acc[5]).max(acc[7]);

    let (pairs, tail) = rem.as_chunks::<2>();
    for &[l, r] in pairs {
        let al = l.abs();
        let ar = r.abs();
        if al > max_l {
            max_l = al;
        }
        if ar > max_r {
            max_r = ar;
        }
    }
    if let Some(&l) = tail.first() {
        let al = l.abs();
        if al > max_l {
            max_l = al;
        }
    }

    if !max_l.is_finite() || !max_r.is_finite() {
        let (lb, rb) = vu_peak_lr_filtered_cold(samples);
        max_l = f32::from_bits(lb);
        max_r = f32::from_bits(rb);
    }

    let l_pct = (max_l.min(1.0) * 100.0).round() as u8;
    let r_pct = (max_r.min(1.0) * 100.0).round() as u8;
    ((l_pct as u16) << 8) | (r_pct as u16)
}

#[cold]
#[inline(never)]
fn vu_peak_lr_filtered_cold(samples: &[f32]) -> (u32, u32) {
    const ABS_MASK: u32 = 0x7FFF_FFFF;
    const EXP_INF: u32 = 0x7F80_0000;

    let mut max_l_bits: u32 = 0;
    let mut max_r_bits: u32 = 0;
    let (frames, remainder) = samples.as_chunks::<2>();
    for &[l, r] in frames {
        let lb = l.to_bits() & ABS_MASK;
        let rb = r.to_bits() & ABS_MASK;
        if lb < EXP_INF {
            max_l_bits = max_l_bits.max(lb);
        }
        if rb < EXP_INF {
            max_r_bits = max_r_bits.max(rb);
        }
    }
    if let Some(&l) = remainder.first() {
        let lb = l.to_bits() & ABS_MASK;
        if lb < EXP_INF {
            max_l_bits = max_l_bits.max(lb);
        }
    }
    (max_l_bits, max_r_bits)
}

/// Unpack a stereo VU peak word produced by [`vu_peak_lr_packed`] into `(left_pct, right_pct)`.
#[inline]
pub const fn unpack_vu_lr(packed: u16) -> (u8, u8) {
    ((packed >> 8) as u8, (packed & 0xFF) as u8)
}

/// 7. Pre-Allocated 30-Second Rolling Stereo PCM16 Audio Snapshot Ring
///
/// Heap-allocates a fixed 5.76 MB (`48_000 * 30 * 2` `i16`) buffer once at
/// initialization. `push_subframe` performs zero allocations and writes
/// contiguously without mid-subframe wrap checks because `SNAPSHOT_RING_SAMPLES`
/// is an exact multiple (`12_000x`) of `SUBFRAME_STEREO_SAMPLES`.
pub const SNAPSHOT_DURATION_SECS: usize = 30;
pub const SNAPSHOT_RING_SAMPLES: usize =
    crate::SAMPLE_RATE as usize * SNAPSHOT_DURATION_SECS * crate::CHANNELS;

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct SnapshotCacheLine([i16; 32]);

const SNAPSHOT_RING_LINES: usize = SNAPSHOT_RING_SAMPLES / 32;

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq", enable = "avx512bw")]
unsafe fn quantize_f32_to_i16_240_avx512_aligned(
    src: &[f32; crate::SUBFRAME_STEREO_SAMPLES],
    dst: *mut i16,
    pf_ptr: *const i8,
) {
    unsafe {
        use core::arch::x86_64::*;
        const NON_FINITE_IMM: i32 = 0x99;

        // Prefetch 4 subframes (1920 bytes) ahead for write into L1/L2 from L3.
        _mm_prefetch(pf_ptr, _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(64), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(128), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(192), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(256), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(320), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(384), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(448), _MM_HINT_ET0);

        let sp = src.as_ptr();
        let neg_one = _mm512_set1_ps(-1.0);
        let pos_one = _mm512_set1_ps(1.0);
        let scale = _mm512_set1_ps(32_767.0);
        let perm = _mm512_setr_epi64(0, 2, 4, 6, 1, 3, 5, 7);

        // 64-byte aligned backing (`SnapshotCacheLine`) guarantees every 64B store
        // lands on a single cache line with zero split-line penalties; `fpclass`
        // runs in parallel with `max->min` and masks at `mul`.
        macro_rules! q32_aligned {
            ($off:expr) => {{
                let v0 = _mm512_loadu_ps(sp.add($off));
                let v1 = _mm512_loadu_ps(sp.add($off + 16));
                let nf0 = _mm512_fpclass_ps_mask(v0, NON_FINITE_IMM);
                let nf1 = _mm512_fpclass_ps_mask(v1, NON_FINITE_IMM);
                let c0 = _mm512_min_ps(_mm512_max_ps(v0, neg_one), pos_one);
                let c1 = _mm512_min_ps(_mm512_max_ps(v1, neg_one), pos_one);
                let q0 = _mm512_cvttps_epi32(_mm512_maskz_mul_ps(!nf0, c0, scale));
                let q1 = _mm512_cvttps_epi32(_mm512_maskz_mul_ps(!nf1, c1, scale));
                let packed = _mm512_permutexvar_epi64(perm, _mm512_packs_epi32(q0, q1));
                _mm512_store_si512(dst.add($off) as *mut __m512i, packed);
            }};
        }
        macro_rules! q16_aligned {
            ($off:expr) => {{
                let v = _mm512_loadu_ps(sp.add($off));
                let nf = _mm512_fpclass_ps_mask(v, NON_FINITE_IMM);
                let c = _mm512_min_ps(_mm512_max_ps(v, neg_one), pos_one);
                let i16v = _mm512_cvtepi32_epi16(_mm512_cvttps_epi32(_mm512_maskz_mul_ps(!nf, c, scale)));
                _mm256_store_si256(dst.add($off) as *mut __m256i, i16v);
            }};
        }

        if (dst as usize) & 63 == 0 {
            q32_aligned!(0);
            q32_aligned!(32);
            q32_aligned!(64);
            q32_aligned!(96);
            q32_aligned!(128);
            q32_aligned!(160);
            q32_aligned!(192);
            q16_aligned!(224);
        } else {
            q16_aligned!(0);
            q32_aligned!(16);
            q32_aligned!(48);
            q32_aligned!(80);
            q32_aligned!(112);
            q32_aligned!(144);
            q32_aligned!(176);
            q32_aligned!(208);
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn quantize_f32_to_i16_240_avx2_nt(
    src: &[f32; crate::SUBFRAME_STEREO_SAMPLES],
    dst: *mut i16,
) {
    unsafe {
        use core::arch::x86_64::*;
        let sp = src.as_ptr();
        let neg_one = _mm256_set1_ps(-1.0);
        let pos_one = _mm256_set1_ps(1.0);
        let scale = _mm256_set1_ps(32_767.0);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);
        let mut i = 0usize;
        while i < crate::SUBFRAME_STEREO_SAMPLES {
            let v0 = _mm256_loadu_ps(sp.add(i));
            let v1 = _mm256_loadu_ps(sp.add(i + 8));
            let m0 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v0), inf, _CMP_LT_OQ);
            let m1 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v1), inf, _CMP_LT_OQ);
            let c0 = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v0, neg_one), pos_one), m0);
            let c1 = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v1, neg_one), pos_one), m1);
            let q0 = _mm256_cvttps_epi32(_mm256_mul_ps(c0, scale));
            let q1 = _mm256_cvttps_epi32(_mm256_mul_ps(c1, scale));
            let packed = _mm256_permute4x64_epi64(_mm256_packs_epi32(q0, q1), 0xD8);
            _mm256_stream_si256(dst.add(i) as *mut __m256i, packed);
            i += 16;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn quantize_f32_to_i16_240_avx2_aligned(
    src: &[f32; crate::SUBFRAME_STEREO_SAMPLES],
    dst: *mut i16,
    pf_ptr: *const i8,
) {
    unsafe {
        use core::arch::x86_64::*;
        _mm_prefetch(pf_ptr, _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(64), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(128), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(192), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(256), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(320), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(384), _MM_HINT_ET0);
        _mm_prefetch(pf_ptr.add(448), _MM_HINT_ET0);

        let sp = src.as_ptr();
        let neg_one = _mm256_set1_ps(-1.0);
        let pos_one = _mm256_set1_ps(1.0);
        let scale = _mm256_set1_ps(32_767.0);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);

        macro_rules! q16 {
            ($off:expr) => {{
                let v0 = _mm256_loadu_ps(sp.add($off));
                let v1 = _mm256_loadu_ps(sp.add($off + 8));
                let m0 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v0), inf, _CMP_LT_OQ);
                let m1 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, v1), inf, _CMP_LT_OQ);
                let c0 = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v0, neg_one), pos_one), m0);
                let c1 = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v1, neg_one), pos_one), m1);
                let q0 = _mm256_cvttps_epi32(_mm256_mul_ps(c0, scale));
                let q1 = _mm256_cvttps_epi32(_mm256_mul_ps(c1, scale));
                let packed = _mm256_permute4x64_epi64(_mm256_packs_epi32(q0, q1), 0xD8);
                _mm256_store_si256(dst.add($off) as *mut __m256i, packed);
            }};
        }

        let mut i = 0usize;
        while i + 32 <= crate::SUBFRAME_STEREO_SAMPLES {
            q16!(i);
            q16!(i + 16);
            i += 32;
        }
        q16!(224);
    }
}

pub struct AudioSnapshotRing {
    buf: Box<[SnapshotCacheLine]>,
    write_pos: usize,
    filled: usize,
    #[cfg(target_arch = "x86_64")]
    has_avx512f_dq_bw: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2: bool,
}

impl AudioSnapshotRing {
    pub fn new() -> Self {
        const _: () = assert!(SNAPSHOT_RING_SAMPLES.is_multiple_of(crate::SUBFRAME_STEREO_SAMPLES));
        const _: () = assert!(SNAPSHOT_RING_SAMPLES.is_multiple_of(32));
        Self {
            buf: vec![SnapshotCacheLine([0i16; 32]); SNAPSHOT_RING_LINES].into_boxed_slice(),
            write_pos: 0,
            filled: 0,
            #[cfg(target_arch = "x86_64")]
            has_avx512f_dq_bw: std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512dq")
                && std::arch::is_x86_feature_detected!("avx512bw"),
            #[cfg(target_arch = "x86_64")]
            has_avx2: std::arch::is_x86_feature_detected!("avx2"),
        }
    }

    #[inline(always)]
    fn as_i16_slice(&self) -> &[i16] {
        // SAFETY: `SnapshotCacheLine` is `#[repr(C, align(64))]` wrapping `[i16; 32]`
        // with zero padding, so `SNAPSHOT_RING_LINES` elements form a contiguous
        // `SNAPSHOT_RING_SAMPLES`-element `i16` slice.
        unsafe { core::slice::from_raw_parts(self.buf.as_ptr() as *const i16, SNAPSHOT_RING_SAMPLES) }
    }

    #[inline(always)]
    fn as_i16_mut_slice(&mut self) -> &mut [i16] {
        // SAFETY: Same layout guarantee with `&mut self` exclusivity.
        unsafe {
            core::slice::from_raw_parts_mut(self.buf.as_mut_ptr() as *mut i16, SNAPSHOT_RING_SAMPLES)
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.write_pos = 0;
        self.filled = 0;
    }

    #[inline]
    pub fn len_samples(&self) -> usize {
        self.filled
    }

    #[inline]
    pub fn capacity_samples(&self) -> usize {
        SNAPSHOT_RING_SAMPLES
    }

    /// Quantize and append one 2.5 ms stereo subframe (`240` `f32` samples) with
    /// zero heap allocations. Non-finite samples are sanitized to `0`.
    #[inline]
    pub fn push_subframe(&mut self, stereo_f32: &[f32; crate::SUBFRAME_STEREO_SAMPLES]) {
        let start = self.write_pos;
        #[cfg(target_arch = "x86_64")]
        {
            if self.has_avx512f_dq_bw {
                let dst_ptr = unsafe { (self.buf.as_mut_ptr() as *mut i16).add(start) };
                let next = start + crate::SUBFRAME_STEREO_SAMPLES;
                let pf_off = if start + crate::SUBFRAME_STEREO_SAMPLES * 8 < SNAPSHOT_RING_SAMPLES {
                    start + crate::SUBFRAME_STEREO_SAMPLES * 8
                } else {
                    0
                };
                let pf_ptr = unsafe { (self.buf.as_ptr() as *const i16).add(pf_off) as *const i8 };
                // SAFETY: `start + 240 <= SNAPSHOT_RING_SAMPLES`, `self.buf` is 64-byte aligned,
                // and gated 1-to-1 by AVX-512F+DQ+BW detection.
                unsafe { quantize_f32_to_i16_240_avx512_aligned(stereo_f32, dst_ptr, pf_ptr) };
                self.write_pos = if next >= SNAPSHOT_RING_SAMPLES { 0 } else { next };
                if self.filled < SNAPSHOT_RING_SAMPLES {
                    self.filled = (self.filled + crate::SUBFRAME_STEREO_SAMPLES).min(SNAPSHOT_RING_SAMPLES);
                }
                return;
            }
            if self.has_avx2 {
                let dst_ptr = unsafe { (self.buf.as_mut_ptr() as *mut i16).add(start) };
                let next = start + crate::SUBFRAME_STEREO_SAMPLES;
                let pf_off = if start + crate::SUBFRAME_STEREO_SAMPLES * 8 < SNAPSHOT_RING_SAMPLES {
                    start + crate::SUBFRAME_STEREO_SAMPLES * 8
                } else {
                    0
                };
                let pf_ptr = unsafe { (self.buf.as_ptr() as *const i16).add(pf_off) as *const i8 };
                // SAFETY: `start + 240 <= SNAPSHOT_RING_SAMPLES`, `dst_ptr` is 32-byte aligned,
                // and gated 1-to-1 by AVX2 detection.
                unsafe { quantize_f32_to_i16_240_avx2_aligned(stereo_f32, dst_ptr, pf_ptr) };
                self.write_pos = if next >= SNAPSHOT_RING_SAMPLES { 0 } else { next };
                if self.filled < SNAPSHOT_RING_SAMPLES {
                    self.filled = (self.filled + crate::SUBFRAME_STEREO_SAMPLES).min(SNAPSHOT_RING_SAMPLES);
                }
                return;
            }
        }
        let dst: &mut [i16; crate::SUBFRAME_STEREO_SAMPLES] =
            (&mut self.as_i16_mut_slice()[start..start + crate::SUBFRAME_STEREO_SAMPLES])
                .try_into()
                .expect("write_pos is always subframe-aligned inside SNAPSHOT_RING_SAMPLES");
        let mut non_finite_mask = 0u32;
        for &s in stereo_f32.iter() {
            non_finite_mask |= u32::from((s.to_bits() & 0x7f80_0000) == 0x7f80_0000);
        }
        if non_finite_mask == 0 {
            for i in 0..crate::SUBFRAME_STEREO_SAMPLES {
                let clamped = stereo_f32[i].clamp(-1.0, 1.0);
                // SAFETY: `non_finite_mask == 0` proves `stereo_f32[i]` is finite, so
                // `clamped * 32_767.0` is finite and strictly within `[-32767.0, 32767.0]`.
                dst[i] = unsafe { (clamped * 32_767.0).to_int_unchecked::<i16>() };
            }
        } else {
            for i in 0..crate::SUBFRAME_STEREO_SAMPLES {
                let s = stereo_f32[i];
                let finite = if s.is_finite() { s } else { 0.0 };
                dst[i] = (finite.clamp(-1.0, 1.0) * 32_767.0) as i16;
            }
        }
        let next = start + crate::SUBFRAME_STEREO_SAMPLES;
        self.write_pos = if next >= SNAPSHOT_RING_SAMPLES { 0 } else { next };
        if self.filled < SNAPSHOT_RING_SAMPLES {
            self.filled = (self.filled + crate::SUBFRAME_STEREO_SAMPLES).min(SNAPSHOT_RING_SAMPLES);
        }
    }

    /// Write a valid 44-byte RIFF/WAVE PCM16 header followed by all buffered
    /// stereo samples in chronological order (oldest to newest).
    pub fn export_wav(&self, out: &mut Vec<u8>) {
        // Ensure all prior non-temporal streaming stores are globally visible before reading.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::x86_64::_mm_sfence();
        }
        let data_bytes = (self.filled * 2) as u32;
        let riff_chunk_size = 36u32.saturating_add(data_bytes);
        let num_channels = crate::CHANNELS as u16;
        let sample_rate = crate::SAMPLE_RATE;
        let bits_per_sample: u16 = 16;
        let block_align = num_channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);

        out.clear();
        out.reserve(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_chunk_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&num_channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());

        if self.filled == 0 {
            return;
        }

        #[inline]
        fn extend_i16_le_bytes(out: &mut Vec<u8>, src: &[i16]) {
            #[cfg(target_endian = "little")]
            {
                // SAFETY: `i16` has no padding bits, `u8` has alignment 1, and on little-endian
                // targets the in-memory layout of `&[i16]` is bit-identical to consecutive `to_le_bytes()`.
                let bytes =
                    unsafe { core::slice::from_raw_parts(src.as_ptr() as *const u8, src.len() * 2) };
                out.extend_from_slice(bytes);
            }
            #[cfg(not(target_endian = "little"))]
            {
                for &s in src {
                    out.extend_from_slice(&s.to_le_bytes());
                }
            }
        }

        let samples = self.as_i16_slice();
        if self.filled < samples.len() {
            extend_i16_le_bytes(out, &samples[..self.filled]);
        } else {
            extend_i16_le_bytes(out, &samples[self.write_pos..]);
            extend_i16_le_bytes(out, &samples[..self.write_pos]);
        }
    }
}

impl Default for AudioSnapshotRing {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pull every sample currently queued in the ring as interleaved stereo.
    fn drain_ring(ring: &BurstDecouplerRing) -> Vec<f32> {
        let samples = ring.available_samples();
        let mut out = vec![0.0f32; samples];
        let mut rng = 0x1234_5678u32;
        ring.pop_exact_or_dither(&mut out, &mut rng);
        out
    }

    #[test]
    fn test_burst_decoupler_with_android_192_frame_burst() {
        let ring = BurstDecouplerRing::new();
        // Push four 120-frame (240 sample) network subframes = 960 samples
        let net_subframe = [0.42f32; 240];
        for _ in 0..4 {
            assert_eq!(ring.push_samples(&net_subframe), 240);
        }

        // Pull two 192-frame (384 sample) Android AAudio hardware bursts
        let mut aaudio_burst = [0.0f32; 384];
        let mut rng = 12345u32;
        assert!(ring.pop_exact_or_dither(&mut aaudio_burst, &mut rng));
        assert_eq!(aaudio_burst[0], 0.42);
        assert!(ring.pop_exact_or_dither(&mut aaudio_burst, &mut rng));
        assert_eq!(ring.available_samples(), 960 - 768);

        // Third pull: only 192 samples remaining (< 384 request).
        // The ring cross-fades the last 16 stereo frames to zero so the next
        // callback starts from silence instead of a full-scale step, and now
        // reports `false` because the exact burst was not available.
        assert!(!ring.pop_exact_or_dither(&mut aaudio_burst, &mut rng));
        assert_eq!(aaudio_burst[0], 0.42);
        assert_eq!(aaudio_burst[159], 0.42); // last sample before the fade
        assert!((aaudio_burst[160] - 0.42).abs() < 1.0e-6); // fade starts at unity
        assert!(aaudio_burst[191].abs() < 1.0e-6); // last frame faded to zero
        assert!(aaudio_burst[192..].iter().all(|&s| s == 0.0));
        assert_eq!(ring.available_samples(), 0);

        // Fourth pull: 0 samples remaining -> comfort dither injected and returns false
        assert!(!ring.pop_exact_or_dither(&mut aaudio_burst, &mut rng));
    }

    #[test]
    fn test_fifo_capacity_holds_64_subframes_at_96khz() {
        assert_eq!(FIFO_CAPACITY, 65_536);
        assert!(FIFO_CAPACITY.is_power_of_two());
        let ring = BurstDecouplerRing::new();
        assert_eq!(ring.capacity_samples(), 65_536);

        let mut resampler = ClockDriftResampler::new();

        // 48 kHz output: base_ratio 1.0, so 64 subframes are 15,360 samples.
        resampler.set_output_sample_rate(48_000);
        assert_eq!(resampler.base_ratio, 1.0);
        assert_eq!(resampler.subframes_to_samples(64), 15_360);
        assert!((resampler.samples_to_subframes(65_536) - 273.066_67).abs() < 1e-3);
        assert!(resampler.subframes_to_samples(64) + 240 <= ring.capacity_samples());

        // 96 kHz output: base_ratio 0.5, so 64 subframes are 30,720 output
        // samples and the ring holds 136.53 subframe equivalents. 137
        // subframes (65,760 samples) would overflow.
        resampler.set_output_sample_rate(96_000);
        assert_eq!(resampler.base_ratio, 0.5);
        assert_eq!(resampler.subframes_to_samples(64), 30_720);
        assert!((resampler.samples_to_subframes(65_536) - 136.533_33).abs() < 1e-3);
        assert!(resampler.subframes_to_samples(137) > ring.capacity_samples());

        // Simulate the client refill loop: push one output subframe at a
        // time until the 64-subframe watermark is reached. Every push must
        // be accepted whole, and one more subframe must still fit.
        let watermark = resampler
            .subframes_to_samples(64)
            .min(ring.capacity_samples() - 2);
        let subframe_samples = resampler.subframes_to_samples(1);
        assert_eq!(subframe_samples, 480);
        let chunk = vec![0.25f32; subframe_samples];
        let mut pushes = 0;
        while ring.available_samples() < watermark {
            assert_eq!(ring.push_samples(&chunk), chunk.len());
            pushes += 1;
        }
        assert_eq!(pushes, 64);
        assert_eq!(ring.available_samples(), watermark);
        assert!(watermark + subframe_samples <= ring.capacity_samples());
    }

    #[test]
    fn test_anti_aliasing_filter_only_when_downsampling() {
        let mut r = ClockDriftResampler::new();
        r.set_sample_rates(48_000, 48_000);
        assert!(!r.aa_active, "native 48 kHz must bypass the LPF");
        r.set_sample_rates(48_000, 44_100);
        assert!(r.aa_active, "48->44.1 kHz downsampling must enable the LPF");
        r.set_sample_rates(96_000, 48_000);
        assert!(r.aa_active, "96->48 kHz capture must enable the LPF");
        // A 2 kHz tone through the filter path must stay finite and bounded.
        let mut out = [0.0f32; 64];
        let mut input = [0.0f32; 128];
        for i in 0..64 {
            let v = (i as f32 * 0.5).sin() * 0.5;
            input[i * 2] = v;
            input[i * 2 + 1] = v;
        }
        r.process(&input, &mut out);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    }

    #[test]
    fn test_soft_limit_post_resample_bounds_overshoot() {
        let mut s = [1.23f32, -1.23, 0.5, -0.5, 0.985, -0.985, 0.988, -0.988];
        soft_limit_post_resample(&mut s);
        assert!(s.iter().all(|v| v.abs() < 0.999));
        assert_eq!(s[2], 0.5);
        assert_eq!(s[3], -0.5);
        assert_eq!(s[4], 0.985); // bit-transparent below the knee
        assert_eq!(s[5], -0.985);
        assert_eq!(s[6], 0.988); // bit-transparent at the knee
        assert_eq!(s[7], -0.988);
        assert!(s[0] > 0.988 && s[0] < 0.999);
        assert!(s[1] < -0.988 && s[1] > -0.999);
    }

    #[test]
    fn test_reset_clock_controller_restores_base_ratio_and_clears_state() {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(44_100);
        let expected_base = 48_000.0 / 44_100.0;
        for _ in 0..450 {
            resampler.update_clock_loop(12.0, 8.0);
        }
        assert_ne!(resampler.ratio, expected_base);
        assert_ne!(resampler.integral_err, 0.0);
        assert!(resampler.acq_windows > 0);
        assert!(resampler.window_ticks > 0);
        assert_ne!(resampler.err_sum_window, 0.0);

        resampler.reset_clock_controller();
        assert_eq!(resampler.base_ratio, expected_base);
        assert_eq!(resampler.ratio, expected_base);
        assert_eq!(resampler.integral_err, 0.0);
        assert_eq!(resampler.acq_windows, 0);
        assert_eq!(resampler.err_sum_window, 0.0);
        assert_eq!(resampler.window_ticks, 0);
    }

    #[test]
    fn test_burst_ring_indices_are_cache_line_padded() {
        assert!(std::mem::align_of::<CachePadded<AtomicUsize>>() >= 64);
        assert!(std::mem::size_of::<CachePadded<AtomicUsize>>() >= 64);
        let ring = BurstDecouplerRing::new();
        let off_w = std::mem::offset_of!(BurstDecouplerRing, write_idx);
        let off_r = std::mem::offset_of!(BurstDecouplerRing, read_idx);
        assert_ne!(off_w / 64, off_r / 64, "write/read indices share a cache line");
        let _ = ring;
    }

    #[test]
    fn test_proto02_burst_ring_concurrent_guards_are_sound() {
        use std::sync::Arc;
        use std::thread;
        let ring = Arc::new(BurstDecouplerRing::new());
        let mut handles = Vec::new();
        for tid in 0..2 {
            let r = Arc::clone(&ring);
            handles.push(thread::spawn(move || {
                let samples = [if tid == 0 { 0.25f32 } else { -0.25f32 }; 64];
                for _ in 0..500 {
                    let _ = r.push_samples(&samples);
                }
            }));
        }
        for _ in 0..2 {
            let r = Arc::clone(&ring);
            handles.push(thread::spawn(move || {
                let mut out = [0.0f32; 64];
                let mut rng = 1u32;
                for i in 0..500 {
                    let _ = r.pop_exact_or_dither(&mut out, &mut rng);
                    for &s in &out {
                        assert!(s.is_finite());
                    }
                    if i % 100 == 0 {
                        r.clear_when_quiescent();
                    }
                }
            }));
        }
        for h in handles {
            h.join().expect("thread must not panic");
        }
    }

    #[test]
    fn test_true_peak_limiter_prevents_clipping_at_plus_20db() {
        let mut limiter = TruePeakLimiter::new(20.0); // +20 dB (10x linear amplification!)
        let mut loud_signal = [0.5f32; 240]; // 0.5 * 10.0 = 5.0 (would clip brutally without limiter)
        limiter.process_in_place(&mut loud_signal);

        for &s in &loud_signal {
            assert!(s.abs() <= 0.989, "Sample clipped: {}", s);
        }
    }

    #[test]
    fn test_true_peak_limiter_unity_gain_is_transparent_below_ceiling() {
        let mut limiter = TruePeakLimiter::new(0.0);
        let mut signal = [0.0f32; 480];
        for (i, s) in signal.iter_mut().enumerate() {
            *s = if i % 2 == 0 { 0.9 } else { -0.9 };
        }
        limiter.process_in_place(&mut signal);

        // 0.9 is below the -0.1 dBFS ceiling, so a 0 dB pre-amp must not
        // touch it. The old soft knee compressed anything above 0.85.
        for &s in &signal {
            assert_eq!(s.abs(), 0.9, "unity gain must be bit-transparent: {}", s);
        }
    }

    #[test]
    fn test_true_peak_limiter_unity_gain_still_catches_samples_above_ceiling() {
        let mut limiter = TruePeakLimiter::new(0.0);
        let mut signal = [1.0f32; 480];
        limiter.process_in_place(&mut signal);

        for &s in &signal {
            assert!(
                s.abs() <= 0.995,
                "unity gain must still honour ceiling: {}",
                s
            );
        }
        // After the envelope tracks the full-scale input the soft knee must
        // pull it below the hard clamp, so this is not just clipping.
        assert!(
            signal[signal.len() - 1].abs() < 0.995,
            "soft knee should engage for overs: {}",
            signal[signal.len() - 1]
        );
    }

    #[test]
    fn test_hermite_resampler_preserves_dc_and_ratio() {
        let mut resampler = ClockDriftResampler::new();
        resampler.ratio = 44_100.0 / 48_000.0;

        let in_frames = 480usize;
        let mut input = vec![0.0f32; in_frames * 2];
        for frame in input.as_chunks_mut::<2>().0 {
            frame[0] = 0.25;
            frame[1] = -0.5;
        }

        let mut output = vec![0.0f32; 1024];
        let out_frames = resampler.process(&input, &mut output);
        assert!(
            out_frames > 400 && out_frames < 600,
            "unexpected resampled frame count: {}",
            out_frames
        );

        // The 4-point history has filled long before the tail; DC must survive.
        for frame in output[..out_frames * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .skip(out_frames - 100)
        {
            assert!((frame[0] - 0.25).abs() < 1e-4, "L drift: {}", frame[0]);
            assert!((frame[1] + 0.5).abs() < 1e-4, "R drift: {}", frame[1]);
        }
    }

    #[test]
    fn test_resampler_follows_native_output_sample_rate() {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(44_100);

        // 48 kHz input to 44.1 kHz output: 240 input frames produce ~220.5
        // output frames, not 240.
        let expected_base = 48_000.0 / 44_100.0;
        assert!((resampler.base_ratio - expected_base).abs() < 1e-12);
        assert!((resampler.ratio - expected_base).abs() < 1e-12);

        let input = [0.1f32; 480];
        let mut output = [0.0f32; 4096];
        let out_frames = resampler.process(&input, &mut output);
        assert!(
            (219..=221).contains(&out_frames),
            "44.1 kHz output frame count: {}",
            out_frames
        );

        // One 2.5 ms subframe at 44.1 kHz must stay one subframe in the
        // client's buffer accounting, and the sample counts must be even.
        assert_eq!(resampler.subframes_to_samples(1), 220);
        assert_eq!(resampler.subframes_to_samples(2), 440);
        assert_eq!(resampler.subframes_to_samples(0), 0);
        let subframes = resampler.samples_to_subframes(220);
        assert!((subframes - 1.0).abs() < 0.01, "got {}", subframes);

        // A high-rate USB DAC needs more output samples than the input
        // subframe provides; the old +16 sample buffer would have truncated it.
        resampler.set_output_sample_rate(96_000);
        assert_eq!(resampler.subframes_to_samples(1), 480);
        let out_frames = resampler.process(&input, &mut output);
        assert!(
            (479..=481).contains(&out_frames),
            "96 kHz output frame count: {}",
            out_frames
        );

        // Re-applying the same rate must not discard the current drift
        // correction or reset the phase history.
        let corrected = resampler.base_ratio * 1.0001;
        resampler.ratio = corrected;
        resampler.set_output_sample_rate(96_000);
        assert!((resampler.ratio - corrected).abs() < 1e-12);
    }

    #[test]
    fn test_clock_loop_correction_is_relative_to_base_ratio() {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(44_100);
        let base = resampler.base_ratio;
        for _ in 0..200 {
            resampler.update_clock_loop(3.0, 2.0);
        }
        let correction = resampler.ratio / base - 1.0;
        assert!(
            correction > 0.0 && correction <= 0.0005,
            "correction must be reported around the output base ratio: {}",
            correction
        );
    }

    #[test]
    fn test_clock_controller_bounds_correction_to_600ppm() {
        let mut resampler = ClockDriftResampler::new();
        // Normal drift: err = 1.0 subframe
        for _ in 0..200 {
            resampler.update_clock_loop(3.0, 2.0);
        }
        let normal_corr = resampler.ratio - 1.0;
        assert!(normal_corr > 0.0 && normal_corr <= 0.0006);

        let mut spike_resampler = ClockDriftResampler::new();
        for _ in 0..200 {
            spike_resampler.update_clock_loop(8.0, 2.0);
        }
        let spike_corr = spike_resampler.ratio - 1.0;
        assert!(
            spike_corr > 0.0 && spike_corr <= 0.0006 + 1e-9,
            "Spike correction must stay within +/-600 ppm to prevent pitch warble: {}",
            spike_corr
        );
    }

    #[test]
    fn test_true_peak_limiter_gain_smoothing() {
        let mut limiter = TruePeakLimiter::new(0.0);
        limiter.set_gain_db(12.0); // Step up target
        let mut samples = [0.1f32; 240];
        limiter.process_in_place(&mut samples);
        // First sample should not immediately jump to full 12dB (3.98x)
        assert!(samples[0] < 0.1 * 3.9);
        // Later samples should smoothly ramp upward
        assert!(samples[238] > samples[0]);
    }

    #[test]
    fn test_clock_drift_windowed_mean_rejects_single_tick_dip() {
        let mut resampler = ClockDriftResampler::new();
        // A locked stream with a single-tick packet-arrival dip must not be
        // mistaken for drift: the error-relative windowed mean divides the
        // -4 subframe dip across 200 ticks => -0.02, inside the deadband.
        for _ in 0..200 {
            resampler.update_clock_loop(4.0, 4.0);
        }
        resampler.update_clock_loop(0.0, 4.0);
        for _ in 0..199 {
            resampler.update_clock_loop(4.0, 4.0);
        }
        let corr_ppm = (resampler.ratio / resampler.base_ratio - 1.0) * 1e6;
        assert!(
            corr_ppm.abs() < 20.0,
            "single-tick dip must not move the clock lock: {} ppm",
            corr_ppm
        );
    }

    #[test]
    fn test_clock_loop_smooths_normal_ratio_changes() {
        let mut resampler = ClockDriftResampler::new();
        for _ in 0..200 {
            resampler.update_clock_loop(3.0, 2.0);
        }
        let first_ratio = resampler.ratio;
        assert!(first_ratio > 1.0);
        // Target correction for err=1.0 is ~52.5 ppm. The first window must
        // apply only part of it instead of jumping to the full target.
        assert!(
            first_ratio < 1.000_10,
            "normal ratio correction must slew, got {}",
            first_ratio
        );

        for _ in 0..200 {
            resampler.update_clock_loop(3.0, 2.0);
        }
        assert!(
            resampler.ratio > first_ratio,
            "ratio must converge toward the target over successive windows"
        );
    }

    #[test]
    fn test_clock_loop_integral_deadband_ignores_phase_beat() {
        let mut resampler = ClockDriftResampler::new();
        // A 0.05-subframe error is normal packet/DAC phase beat, not drift.
        for _ in 0..400 {
            resampler.update_clock_loop(2.05, 2.0);
        }
        assert_eq!(
            resampler.integral_err, 0.0,
            "sub-deadband error must not wind up the integral term"
        );
    }

    #[test]
    fn test_burst_decoupler_near_full_underrun_fades_to_zero() {
        let ring = BurstDecouplerRing::new();
        // One stereo frame short of a full 384-sample AAudio burst.
        let input = [0.5f32; 382];
        assert_eq!(ring.push_samples(&input), 382);

        let mut out = [0.0f32; 384];
        let mut rng = 7u32;
        // Only 382 of 384 samples are available: the faded audio is delivered
        // but a partial read now reports an underrun.
        assert!(!ring.pop_exact_or_dither(&mut out, &mut rng));
        assert_eq!(out[0], 0.5);
        // The old 0.985 tail left the final sample at ~98.5% amplitude and
        // the next empty callback clicked at -90 dBFS comfort dither.
        assert_eq!(out[383], 0.0);
        assert_eq!(ring.available_samples(), 0);

        assert!(!ring.pop_exact_or_dither(&mut out, &mut rng));
        assert!(out.iter().all(|sample| sample.abs() <= 0.0001));
    }

    #[test]
    fn test_burst_decoupler_odd_push_preserves_stereo_alignment() {
        let ring = BurstDecouplerRing::new();
        // An odd caller slice must not write a half frame.
        assert_eq!(ring.push_samples(&[1.0, 2.0, 3.0]), 2);
        assert_eq!(ring.available_samples(), 2);

        assert_eq!(ring.push_samples(&[4.0, 5.0]), 2);
        assert_eq!(ring.available_samples(), 4);

        let mut out = [0.0f32; 4];
        let mut rng = 1u32;
        assert!(ring.pop_exact_or_dither(&mut out, &mut rng));
        assert_eq!(out, [1.0, 2.0, 4.0, 5.0]);
    }

    #[test]
    fn test_burst_decoupler_odd_pop_preserves_stereo_alignment() {
        let ring = BurstDecouplerRing::new();
        assert_eq!(ring.push_samples(&[1.0, 2.0, 3.0, 4.0]), 4);

        // A caller asking for an odd sample count must not advance the read
        // cursor by a half frame; the unpaired trailing sample is dropped and
        // the next pull still starts on a Left sample.
        let mut out = [0.0f32; 3];
        let mut rng = 1u32;
        assert!(ring.pop_exact_or_dither(&mut out, &mut rng));
        assert_eq!(&out[..2], &[1.0, 2.0]);
        assert_eq!(out[2], 0.0);
        assert_eq!(ring.available_samples(), 2);

        assert_eq!(ring.push_samples(&[5.0, 6.0]), 2);
        let mut out4 = [0.0f32; 4];
        assert!(ring.pop_exact_or_dither(&mut out4, &mut rng));
        assert_eq!(out4, [3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn test_true_peak_limiter_recovers_from_non_finite_input() {
        let mut limiter = TruePeakLimiter::new(0.0);
        let mut poisoned = [f32::NAN, f32::INFINITY];
        limiter.process_in_place(&mut poisoned);
        assert!(
            poisoned.iter().all(|sample| sample.is_finite()),
            "non-finite input must not reach the output"
        );

        let mut normal = [0.25f32, -0.25, 0.5, -0.5];
        limiter.process_in_place(&mut normal);
        assert!(
            normal.iter().all(|sample| sample.is_finite()),
            "a single NaN frame must not poison the limiter envelope"
        );
        assert!((normal[0] - 0.25).abs() < 1e-3);
        assert!((normal[1] + 0.25).abs() < 1e-3);
    }

    #[test]
    fn test_true_peak_limiter_nan_gain_stays_finite() {
        // f32::NAN <= -60.0 is false and NAN.clamp(..) returns NAN, so an
        // unguarded conversion poisons both gain fields and every later sample.
        let mut limiter = TruePeakLimiter::new(f32::NAN);
        assert!(limiter.current_gain_linear.is_finite());
        assert!(limiter.target_gain_linear.is_finite());
        assert_eq!(limiter.current_gain_linear, 0.0);

        let mut signal = [0.5f32; 240];
        limiter.process_in_place(&mut signal);
        assert!(signal.iter().all(|s| s.is_finite()));

        limiter.set_gain_db(f32::INFINITY);
        assert!(limiter.target_gain_linear.is_finite());
    }

    #[test]
    fn test_downmix_to_stereo_sanitizes_non_finite_channels() {
        let input = [f32::NAN, 0.5, f32::INFINITY, -0.25, 0.1, f32::NEG_INFINITY];
        let mut out = [0.0f32; 6];
        downmix_to_stereo(&input, 2, &mut out);
        assert!(
            out.iter().all(|sample| sample.is_finite()),
            "non-finite capture samples must be replaced with silence"
        );
        assert_eq!(out[1], 0.5);
        assert_eq!(out[3], -0.25);
        assert_eq!(out[4], 0.1);
    }

    #[test]
    fn test_downmix_to_stereo_zero_channels_does_not_panic() {
        // channels == 0 previously made `frames == in.len()` and produced an
        // empty `src` slice, panicking on `src[0]` under panic=abort.
        let mut out = [0.0f32; 4];
        downmix_to_stereo(&[1.0], 0, &mut out);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn test_downmix_to_stereo_clamps_to_output_length() {
        // A short destination must bound the work instead of indexing past it.
        let input = [0.5f32; 12]; // 6 stereo frames
        let mut out = [0.0f32; 4]; // room for 2 frames only
        downmix_to_stereo(&input, 2, &mut out);
        assert_eq!(out, [0.5, 0.5, 0.5, 0.5]);
    }

    #[test]
    fn test_downmix_to_stereo_preserves_center_dialogue_on_odd_and_spatial_layouts() {
        // Center-only dialogue (channel 2 = 0.8) must land equally in L & R at
        // 0.8 * (1/sqrt(2)) * (1/sqrt(2)) = 0.4 on 3, 5, 7, 10 (7.1.2), 12 (7.1.4), and 16 ch.
        for channels in [3usize, 5, 7, 10, 12, 16] {
            let mut input = vec![0.0f32; channels * 2];
            input[2] = 0.8;
            input[channels + 2] = -0.8;
            let mut out = [0.0f32; 4];
            downmix_to_stereo(&input, channels, &mut out);
            assert!(
                (out[0] - 0.4).abs() < 1e-5 && (out[1] - 0.4).abs() < 1e-5,
                "channels={channels} dropped Center dialogue: {:?}",
                out
            );
            assert!(
                (out[2] + 0.4).abs() < 1e-5 && (out[3] + 0.4).abs() < 1e-5,
                "channels={channels} frame 1 mismatch: {:?}",
                out
            );
        }
    }

    #[test]
    fn test_soft_limit_post_resample_sanitizes_non_finite() {
        let mut s = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5];
        soft_limit_post_resample(&mut s);
        assert!(s.iter().all(|v| v.is_finite()));
        assert_eq!(s[3], 0.5);
    }

    #[test]
    fn test_process_pull_emits_exact_requested_frames_across_rates() {
        for &rate in &[44_100, 48_000, 88_200, 96_000, 192_000] {
            let mut resampler = ClockDriftResampler::new();
            resampler.set_output_sample_rate(rate);

            let req_frames = 240;
            let mut output = vec![0.0f32; req_frames * 2];

            for _ in 0..20 {
                let needed = resampler.needed_input_frames(req_frames);
                let input = vec![0.5f32; needed * 2];
                let produced = resampler.process_pull(&input, &mut output);
                assert_eq!(
                    produced, req_frames,
                    "Rate {} failed: requested {} frames, produced {}",
                    rate, req_frames, produced
                );
            }
        }
    }

    #[test]
    fn test_process_from_ring_exact_frames() {
        for &rate in &[44_100, 48_000, 88_200, 96_000, 192_000] {
            let mut resampler = ClockDriftResampler::new();
            resampler.set_output_sample_rate(rate);
            let ring = BurstDecouplerRing::new();

            // Push initial buffer into ring
            let subframe = [0.25f32; 240];
            for _ in 0..10 {
                ring.push_samples(&subframe);
            }

            let mut rng = 12345u32;
            let req_frames = 441; // Non-trivial frame size (10ms @ 44.1kHz)
            let mut output = vec![0.0f32; req_frames * 2];

            for _ in 0..5 {
                resampler.process_from_ring(&ring, &mut rng, &mut output);
                assert!(output.iter().all(|s| s.is_finite()));
            }
        }
    }

    #[test]
    fn test_process_from_ring_batch_pop_discards_no_samples() {
        // The 128-sample stack scratch must be refilled with only the frames
        // this call will actually consume. A naive fixed-size batch would read
        // 64 frames even when the phase invariant needs fewer, silently
        // stranding the surplus when the scratch goes out of scope.
        for &rate in &[44_100u32, 48_000, 96_000] {
            let mut resampler = ClockDriftResampler::new();
            resampler.set_output_sample_rate(rate);
            let ring = BurstDecouplerRing::new();
            let chunk = [0.25f32; 3000]; // 1500 stereo frames
            assert_eq!(ring.push_samples(&chunk), 3000);
            let mut expected = ring.available_samples();
            let mut rng = 1234u32;

            for &frames in &[100usize, 37, 191] {
                let needed = resampler.needed_input_frames(frames);
                let mut out = vec![0.0f32; frames * 2];
                resampler.process_from_ring(&ring, &mut rng, &mut out);
                expected -= needed * 2;
                assert_eq!(
                    ring.available_samples(),
                    expected,
                    "rate {rate}: batched pop consumed a different count than the phase invariant"
                );
            }
        }
    }

    // ---- p9-3c: pure mono microphone expand + optional resample helper ----

    #[test]
    fn test_push_mono_mic_chunk_resamples_16k_to_48k() {
        let ring = BurstDecouplerRing::new();
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(16_000, 48_000);
        assert!((resampler.ratio - 1.0 / 3.0).abs() < 1e-12);

        let input_frames = 4096usize;
        let mono: Vec<f32> = (0..input_frames)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                (std::f32::consts::TAU * 1_000.0 * t).sin() * 0.5
            })
            .collect();

        // Scratch comfortably larger than one 256-frame expansion block.
        let mut scratch = vec![0.0f32; 2048];
        push_mono_mic_chunk(&ring, &mono, &mut resampler, true, &mut scratch);

        let out = drain_ring(&ring);
        let out_frames = out.len() / 2;
        let expected = input_frames * 3; // 48 kHz / 16 kHz = 3x
        assert!(
            (out_frames as i64 - expected as i64).abs() <= 16,
            "16k->48k: ring received {} frames, expected ~{}",
            out_frames,
            expected
        );
        assert!(
            out.iter().all(|s| s.is_finite()),
            "16k->48k resampling produced a non-finite sample"
        );
        // Mono expands to identical L/R; the same filter/interpolation is
        // applied to both channels, so they must stay equal after resampling.
        for pair in out.as_chunks::<2>().0 {
            assert!(
                (pair[0] - pair[1]).abs() < 1e-6,
                "L/R drifted apart after mono resampling: {} vs {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn test_push_mono_mic_chunk_resamples_44k1_to_48k() {
        let ring = BurstDecouplerRing::new();
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(44_100, 48_000);
        let expected_ratio = 48_000.0 / 44_100.0;

        let input_frames = 4096usize;
        let mono: Vec<f32> = (0..input_frames)
            .map(|i| (i as f32 * 0.05).sin() * 0.4)
            .collect();

        let mut scratch = vec![0.0f32; 2048];
        push_mono_mic_chunk(&ring, &mono, &mut resampler, true, &mut scratch);

        let out = drain_ring(&ring);
        let out_frames = out.len() / 2;
        let expected = (input_frames as f64 * expected_ratio).round() as usize;
        assert!(
            (out_frames as i64 - expected as i64).abs() <= 16,
            "44.1k->48k: ring received {} frames, expected ~{}",
            out_frames,
            expected
        );
        assert!(
            out.iter().all(|s| s.is_finite()),
            "44.1k->48k resampling produced a non-finite sample"
        );
    }

    #[test]
    fn test_push_mono_mic_chunk_bypass_is_bit_exact_stereo_duplicate() {
        let ring = BurstDecouplerRing::new();
        let mut resampler = ClockDriftResampler::new(); // untouched on bypass
        // Tiny scratch (< mono length) proves the bypass path never depends on
        // resampler scratch space, and a >256-frame mono input proves looping.
        let mut scratch = [0.0f32; 16];
        let mono: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.017) - 8.0).collect();

        push_mono_mic_chunk(&ring, &mono, &mut resampler, false, &mut scratch);

        let out = drain_ring(&ring);
        assert_eq!(out.len(), mono.len() * 2);
        for (i, &sample) in mono.iter().enumerate() {
            assert_eq!(out[i * 2], sample, "L sample {} modified on bypass", i);
            assert_eq!(out[i * 2 + 1], sample, "R sample {} modified on bypass", i);
        }
        // Bypass must not advance resampler state.
        assert_eq!(resampler.phase, 0.0);
    }

    #[test]
    fn test_push_mono_mic_chunk_resample_loops_when_mono_exceeds_scratch() {
        let ring = BurstDecouplerRing::new();
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(16_000, 48_000);

        let input_frames = 4096usize;
        let mono = vec![0.25f32; input_frames];
        // Only 64 output frames of scratch: the 4096-frame mono input must be
        // split across many process() calls without losing any samples.
        let mut scratch = vec![0.0f32; 128];

        push_mono_mic_chunk(&ring, &mono, &mut resampler, true, &mut scratch);

        let out = drain_ring(&ring);
        let out_frames = out.len() / 2;
        let expected = input_frames * 3;
        assert!(
            (out_frames as i64 - expected as i64).abs() <= 16,
            "looped 16k->48k: ring received {} frames, expected ~{}",
            out_frames,
            expected
        );
        assert!(out.iter().all(|s| s.is_finite()));
        // A constant mono level must survive the loop as a constant stereo DC.
        let tail = &out[out.len().saturating_sub(200)..];
        assert!(tail.iter().all(|s| (s - 0.25).abs() < 1e-4));
    }

    #[test]
    fn test_push_mono_mic_chunk_recovers_from_nan_phase() {
        let ring = BurstDecouplerRing::new();
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(16_000, 48_000);
        resampler.phase = f64::NAN;
        let mono = vec![0.25f32; 256];
        let mut scratch = [0.0f32; 128];
        // With an un-sanitized phase_before, `NaN as usize == 0` forces
        // `consumed == 0` on every retry and this call never returns.
        push_mono_mic_chunk(&ring, &mono, &mut resampler, true, &mut scratch);
        assert!(resampler.phase.is_finite());
        let out = drain_ring(&ring);
        assert!(!out.is_empty(), "resampler must have emitted frames");
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn test_windowed_sinc_resampler_high_freq_snr_under_clock_drift() {
        // Verify that +200 ppm clock drift on a 15 kHz sine wave (sweeping
        // through all fractional phases in [0, 1)) maintains > 70 dB SNR
        // instead of the ~21 dB aliasing/rolloff shimmer of 4-point Hermite.
        let mut resampler = ClockDriftResampler::new();
        let ratio = 1.0002f64;
        resampler.ratio = ratio;

        let in_frames = 8192usize;
        let freq_hz = 15_000.0f64;
        let sample_rate = 48_000.0f64;
        let omega = std::f64::consts::TAU * freq_hz / sample_rate;
        let mut input = vec![0.0f32; in_frames * 2];
        for n in 0..in_frames {
            let s = (omega * n as f64).sin() as f32 * 0.5;
            input[n * 2] = s;
            input[n * 2 + 1] = -s;
        }

        let mut output = vec![0.0f32; in_frames * 2];
        let out_frames = resampler.process(&input, &mut output);
        assert!(out_frames > 4000);

        // Input sample index corresponding to output frame `m`:
        // `hist[SINC_TAPS - 1]` holds input `floor(m * ratio) - 1`, so
        // `hist[SINC_CENTER]` holds input `floor(m * ratio) - 1 - (SINC_TAPS - 1 - SINC_CENTER)`
        // = `floor(m * ratio) - 9`, and the interpolated continuous input time
        // is `m * ratio - (SINC_TAPS - SINC_CENTER)`.
        let group_delay = (SINC_TAPS - SINC_CENTER) as f64;
        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for m in 64..(out_frames - 64) {
            let t_in = (m as f64) * ratio - group_delay;
            let expected = (omega * t_in).sin() * 0.5;
            let got_l = output[m * 2] as f64;
            let got_r = output[m * 2 + 1] as f64;
            sig_pow += expected * expected;
            err_pow += (got_l - expected).powi(2) + (got_r + expected).powi(2);
        }
        let snr_db = 10.0 * ((2.0 * sig_pow) / err_pow.max(1e-20)).log10();
        assert!(
            snr_db > 70.0,
            "15 kHz resampler SNR under +200 ppm drift too low: {snr_db:.2} dB"
        );

        // Unity lock (ratio = 1.0, phase = 0.0) must remain bit-exact after
        // filling the history buffer.
        let mut unity = ClockDriftResampler::new();
        let mut unity_out = vec![0.0f32; 512];
        let u_frames = unity.process(&input[..512], &mut unity_out);
        assert!(u_frames > 32);
        for m in 20..u_frames {
            let src_idx = m - (SINC_TAPS - SINC_CENTER);
            assert_eq!(
                unity_out[m * 2],
                input[src_idx * 2],
                "unity resampler must be bit-exact at frame {m}"
            );
            assert_eq!(unity_out[m * 2 + 1], input[src_idx * 2 + 1]);
        }
    }

    #[test]
    fn test_windowed_sinc_96khz_upsample_has_no_phase_zero_imaging() {
        // 48 -> 96 kHz hits phase == 0.0 on every other output frame. Hardcoding
        // a unit impulse at table[0] created an 11.8x kernel jump and dropped
        // 18 kHz SNR from ~84 dB to ~56 dB.
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(96_000);

        let in_frames = 4096usize;
        let freq_hz = 18_000.0f64;
        let omega = std::f64::consts::TAU * freq_hz / 48_000.0;
        let mut input = vec![0.0f32; in_frames * 2];
        for n in 0..in_frames {
            let s = (omega * n as f64).sin() as f32 * 0.5;
            input[n * 2] = s;
            input[n * 2 + 1] = s;
        }
        let mut output = vec![0.0f32; in_frames * 4];
        let out_frames = resampler.process(&input, &mut output);
        assert!(out_frames > 4000);

        let group_delay = (SINC_TAPS - SINC_CENTER) as f64;
        let mut sig_pow = 0.0f64;
        let mut cross = 0.0f64;
        for m in 128..(out_frames - 128) {
            let t_in = (m as f64) * 0.5 - group_delay;
            let expected = (omega * t_in).sin() * 0.5;
            let got = output[m * 2] as f64;
            sig_pow += expected * expected;
            cross += got * expected;
        }
        let gain = cross / sig_pow;
        assert!(
            (gain - 1.0).abs() < 0.01,
            "96 kHz 18 kHz passband gain drifted: {gain:.5}"
        );
        let mut err_pow = 0.0f64;
        for m in 128..(out_frames - 128) {
            let t_in = (m as f64) * 0.5 - group_delay;
            let expected = (omega * t_in).sin() * 0.5 * gain;
            let got = output[m * 2] as f64;
            err_pow += (got - expected).powi(2);
        }
        let snr_db = 10.0 * ((sig_pow * gain * gain) / err_pow.max(1e-20)).log10();
        assert!(
            snr_db > 80.0,
            "96 kHz 18 kHz upsample SNR too low (phase-0 discontinuity): {snr_db:.2} dB"
        );
    }

    #[test]
    fn test_process_from_ring_never_drops_frame_on_44k1_to_48k_boundary() {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(44_100, 48_000);
        let ring = BurstDecouplerRing::new();
        let mut chunk = vec![0.0f32; 2000];
        for i in 0..1000 {
            chunk[i * 2] = i as f32;
            chunk[i * 2 + 1] = -(i as f32);
        }
        ring.push_samples(&chunk);
        let mut rng = 99u32;
        let mut out = vec![0.0f32; 480 * 2];
        let before = ring.available_samples();
        let needed = resampler.needed_input_frames(480);
        resampler.process_from_ring(&ring, &mut rng, &mut out);
        let consumed = (before - ring.available_samples()) / 2;
        assert_eq!(consumed, needed);
        // The last shifted frame in history must match the exact last popped frame.
        assert_eq!(resampler.hist_l[SINC_TAPS - 1], (consumed - 1) as f32);
    }

    #[test]
    fn test_limiter_huge_finite_input_and_nan_resampler_stay_finite() {
        let mut limiter = TruePeakLimiter::new(24.0);
        let mut huge = [1.0e38f32, -1.0e38f32, 0.25, -0.25];
        limiter.process_in_place(&mut huge);
        assert!(huge.iter().all(|s| s.is_finite()));
        let mut follow = [0.2f32, -0.2];
        limiter.process_in_place(&mut follow);
        assert!(follow.iter().all(|s| s.is_finite()));

        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(44_100);
        resampler.phase = f64::NAN;
        resampler.ratio = f64::NAN;
        let bad_in = [f32::NAN, f32::INFINITY, 0.5, -0.5, 0.5, -0.5];
        let mut out = [0.0f32; 16];
        let n = resampler.process(&bad_in, &mut out);
        assert!(n > 0);
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn test_true_peak_limiter_converges_to_exact_unity_and_flushes_denormals() {
        let mut limiter = TruePeakLimiter::new(12.0);
        // Establish a real (non-zero) envelope before returning to 0 dB.
        for _ in 0..2000 {
            let mut frame = [0.25f32, -0.25];
            limiter.process_in_place(&mut frame);
        }
        limiter.set_gain_db(0.0);
        for _ in 0..2000 {
            let mut frame = [0.25f32, -0.25];
            limiter.process_in_place(&mut frame);
        }
        // Without the 1.0e-5 snap the f32 ULP step stalls at ~1.000006.
        assert_eq!(
            limiter.current_gain_linear, 1.0,
            "0 dB pre-amp must converge to exact unity"
        );

        limiter.set_gain_db(-96.0);
        for _ in 0..2000 {
            let mut frame = [0.0f32, 0.0];
            limiter.process_in_place(&mut frame);
        }
        assert_eq!(
            limiter.current_gain_linear, 0.0,
            "mute must snap to exact 0.0, not a subnormal tail"
        );
        // RELEASE = 0.0005 needs ~69k samples to decay from ~1.0 below 1.0e-15.
        for _ in 0..100_000 {
            let mut frame = [0.0f32, 0.0];
            limiter.process_in_place(&mut frame);
        }
        assert_eq!(
            limiter.envelope, 0.0,
            "envelope must not decay into denormals"
        );
        // Deterministic subnormal injection proves the flush branch directly.
        limiter.envelope = 1.0e-16;
        let mut frame = [0.0f32, 0.0];
        limiter.process_in_place(&mut frame);
        assert_eq!(limiter.envelope, 0.0);
    }

    #[test]
    fn test_downmix_to_stereo_71_bounds_peaks_and_preserves_61_back_center() {
        // 1. Worst-case coherent full-scale 7.1 input must be bounded below 0.995
        //    by the multi-channel soft limiter instead of exceeding 1.0.
        let full_71 = [1.0f32; 8];
        let mut out_71 = [0.0f32; 2];
        downmix_to_stereo(&full_71, 8, &mut out_71);
        assert!(out_71.iter().all(|s| s.is_finite() && *s > 0.92 && *s < 0.995));

        // 2. 7.1 combined Back + Side surround power (SURROUND_71_MIX = 0.5)
        //    must match a single front channel instead of drowning Center by +6 dB.
        let surround_only_71 = [0.0f32, 0.0, 0.0, 0.0, 0.8, 0.8, 0.8, 0.8];
        let front_only_71 = [0.8f32, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut out_surr = [0.0f32; 2];
        let mut out_front = [0.0f32; 2];
        downmix_to_stereo(&surround_only_71, 8, &mut out_surr);
        downmix_to_stereo(&front_only_71, 8, &mut out_front);
        assert!((out_surr[0] - out_front[0]).abs() < 1.0e-6);
        assert!((out_surr[1] - out_front[1]).abs() < 1.0e-6);

        // 3. 6.1 Back Center (src[4]) must land equally in L & R at 0.5 * HEADROOM,
        //    and side surrounds (src[5], src[6]) use SURROUND_71_MIX (0.5).
        let back_center_61 = [0.0f32, 0.0, 0.0, 0.0, 0.8, 0.0, 0.0];
        let mut out_61 = [0.0f32; 2];
        downmix_to_stereo(&back_center_61, 7, &mut out_61);
        let expected_bc = 0.8 * 0.5 * std::f32::consts::FRAC_1_SQRT_2;
        assert!((out_61[0] - expected_bc).abs() < 1.0e-6);
        assert!((out_61[1] - expected_bc).abs() < 1.0e-6);

        // 4. Stereo (channels <= 2) must remain bit-exact untouched even > 0.92.
        let hot_stereo = [1.5f32, -1.5];
        let mut out_stereo = [0.0f32; 2];
        downmix_to_stereo(&hot_stereo, 2, &mut out_stereo);
        assert_eq!(out_stereo, hot_stereo);
    }

    #[test]
    fn test_downsampling_aa_rejects_aliasing_96k_and_44k1() {
        for (in_r, out_r, freq, min_atten_db) in [
            (96_000u32, 48_000u32, 36_000.0f64, 40.0f64),
            (48_000u32, 44_100u32, 23_000.0f64, 45.0f64),
        ] {
            let mut r = ClockDriftResampler::new();
            r.set_sample_rates(in_r, out_r);
            let n_in = 8192usize;
            let mut input = vec![0.0f32; n_in * 2];
            for i in 0..n_in {
                let v = (std::f64::consts::TAU * freq * (i as f64) / (in_r as f64)).sin() as f32 * 0.5;
                input[i * 2] = v;
                input[i * 2 + 1] = v;
            }
            let mut output = vec![0.0f32; n_in * 2];
            let out_f = r.process(&input, &mut output);
            let alias_rms = (output[1000..out_f * 2]
                .iter()
                .map(|&x| (x as f64).powi(2))
                .sum::<f64>()
                / ((out_f * 2 - 1000) as f64))
                .sqrt();
            let in_rms = 0.5 / std::f64::consts::SQRT_2;
            let atten_db = -20.0 * (alias_rms / in_rms).log10();
            assert!(
                atten_db >= min_atten_db,
                "{in_r}->{out_r} @ {freq} Hz alias rejection {atten_db:.1} dB < {min_atten_db} dB"
            );
        }
    }

    #[test]
    fn test_burst_decoupler_underrun_recovery_fades_in() {
        let ring = BurstDecouplerRing::new();
        let mut out = [0.0f32; 64];
        let mut rng = 42u32;
        assert!(!ring.pop_exact_or_dither(&mut out, &mut rng));
        assert_eq!(ring.push_samples(&[0.5f32; 64]), 64);
        assert!(ring.pop_exact_or_dither(&mut out, &mut rng));
        assert!(out[0].abs() < 1e-6, "recovery must fade in from 0.0, got {}", out[0]);
        assert!((out[32] - 0.5).abs() < 1e-6, "fade-in must finish within 16 frames");
    }

    #[test]
    fn test_burst_decoupler_consecutive_partial_underrun_fades_in_and_out() {
        let ring = BurstDecouplerRing::new();
        let mut out = [0.0f32; 128]; // 64 stereo frames
        let mut rng = 42u32;
        // First: full underrun arms `needs_recovery_fade`.
        assert!(!ring.pop_exact_or_dither(&mut out, &mut rng));
        // Second: partial underrun (40 frames < 64 frames) must BOTH fade in from 0.0
        // and fade out to 0.0 so consecutive underruns never step abruptly from silence.
        assert_eq!(ring.push_samples(&[0.5f32; 80]), 80);
        assert!(!ring.pop_exact_or_dither(&mut out, &mut rng));
        assert!(out[0].abs() < 1e-6, "partial recovery L[0] must start at 0.0, got {}", out[0]);
        assert!(out[1].abs() < 1e-6, "partial recovery R[0] must start at 0.0, got {}", out[1]);
        assert!(
            (out[40] - 0.5).abs() < 1e-6,
            "middle of 40-frame partial recovery should reach full scale, got {}",
            out[40]
        );
        assert!(out[78].abs() < 1e-6, "partial recovery tail L must end at 0.0, got {}", out[78]);
        assert!(out[79].abs() < 1e-6, "partial recovery tail R must end at 0.0, got {}", out[79]);
        assert!(out[80..].iter().all(|&s| s == 0.0), "remainder must be zero-filled");
    }

    #[test]
    fn test_clock_loop_fast_acq_respects_25ppm_step_cap() {
        let mut res = ClockDriftResampler::new();
        res.set_low_jitter_fast_acq(true);
        let mut prev = res.ratio;
        for _ in 0..10 {
            for _ in 0..200 {
                res.update_clock_loop(4.0, 2.0);
            }
            let delta_ppm = ((res.ratio - prev) / res.base_ratio).abs() * 1e6;
            assert!(delta_ppm <= 25.0 + 1e-6, "window step exceeded 25 ppm: {delta_ppm}");
            prev = res.ratio;
        }
    }

    #[test]
    fn test_clock_loop_clamps_extreme_single_window_error() {
        let mut clamped = ClockDriftResampler::new();
        let mut extreme = ClockDriftResampler::new();
        clamped.set_low_jitter_fast_acq(false);
        extreme.set_low_jitter_fast_acq(false);
        for _ in 0..200 {
            clamped.update_clock_loop(16.0, 10.0); // +6.0 sf error
            extreme.update_clock_loop(110.0, 10.0); // +100.0 sf clump error -> clamped to +6.0 sf
        }
        assert!(
            (clamped.ratio - extreme.ratio).abs() < 1e-12,
            "extreme error must clamp identically to +6.0 sf ({} vs {})",
            clamped.ratio,
            extreme.ratio
        );
    }

    #[test]
    fn test_burst_decoupler_request_clear_is_spsc_safe_and_fades_recovery() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;

        let ring = BurstDecouplerRing::new();
        let mut rng = 42u32;

        // 1. Producer pushes stale audio, requests clear, and checks available_samples() == 0.
        assert_eq!(ring.push_samples(&[0.75f32; 240]), 240);
        assert_eq!(ring.available_samples(), 240);
        ring.request_clear();
        assert_eq!(ring.available_samples(), 0);

        // 2. Pushing new audio before the consumer pops leaves only the post-clear
        // audio visible and applies the recovery fade-in on the next pop.
        assert_eq!(ring.push_samples(&[0.25f32; 64]), 64);
        assert_eq!(ring.available_samples(), 64);

        let mut out = [0.0f32; 64];
        assert!(ring.pop_exact_or_dither(&mut out, &mut rng));
        assert!(
            out[0].abs() < 1e-6,
            "post-clear recovery must fade in from 0.0, got {}",
            out[0]
        );
        assert!(
            (out[32] - 0.25).abs() < 1e-6,
            "post-clear pop must read new 0.25 audio, got {}",
            out[32]
        );
        assert_eq!(ring.available_samples(), 0);

        // 3. Concurrent SPSC stress test with repeated request_clear() calls:
        // stereo L/R parity (L == -R) and finite bounds must never break.
        let shared = Arc::new(BurstDecouplerRing::new());
        let done = Arc::new(AtomicBool::new(false));
        let prod_ring = Arc::clone(&shared);
        let prod_done = Arc::clone(&done);
        let producer = std::thread::spawn(move || {
            let mut pkt = [0.0f32; 120];
            for i in 0..60 {
                pkt[i * 2] = 0.5;
                pkt[i * 2 + 1] = -0.5;
            }
            for step in 0..5_000 {
                let _ = prod_ring.push_samples(&pkt);
                if step % 37 == 0 {
                    prod_ring.request_clear();
                    assert!(prod_ring.available_samples() <= FIFO_CAPACITY);
                }
            }
            prod_done.store(true, Ordering::Release);
        });

        let mut cons_rng = 7u32;
        let mut cons_out = [0.0f32; 128];
        while !done.load(Ordering::Acquire) || shared.available_samples() >= 128 {
            if shared.pop_exact_or_dither(&mut cons_out, &mut cons_rng) {
                for frame in 0..64 {
                    let l = cons_out[frame * 2];
                    let r = cons_out[frame * 2 + 1];
                    assert!(
                        (l + r).abs() < 1e-5,
                        "stereo L/R parity corrupted across request_clear: l={l} r={r}"
                    );
                }
            }
        }
        producer.join().expect("producer thread finished cleanly");
    }

    #[test]
    fn test_clock_loop_sustained_excess_drain_requires_two_windows() {
        let mut res = ClockDriftResampler::new();
        res.set_low_jitter_fast_acq(false);
        // Single window with raw_err = +14.0 (> 4.0) stays bounded to <= +600 ppm.
        for _ in 0..200 {
            res.update_clock_loop(24.0, 10.0);
        }
        assert_eq!(res.sustained_excess_windows, 1);
        let first_ppm = ((res.ratio / res.base_ratio) - 1.0) * 1e6;
        assert!(
            first_ppm <= 600.0 * 0.25 + 1e-3,
            "single excess window must remain capped at 600 ppm target: {first_ppm}"
        );

        // Sustained excess across >= 2 consecutive windows unlocks 1100 ppm drain.
        for _ in 0..16 {
            for _ in 0..200 {
                res.update_clock_loop(24.0, 10.0);
            }
        }
        let sustained_ppm = ((res.ratio / res.base_ratio) - 1.0) * 1e6;
        assert!(
            sustained_ppm > 700.0 && sustained_ppm <= 1100.0 + 1e-3,
            "sustained excess drain must exceed 600 ppm and cap at 1100 ppm: {sustained_ppm}"
        );

        res.reset_clock_window();
        assert_eq!(res.sustained_excess_windows, 0);
        res.sustained_excess_windows = 3;
        res.reset_clock_controller();
        assert_eq!(res.sustained_excess_windows, 0);
    }

    #[test]
    fn test_burst_decoupler_single_frame_recovery_not_permanently_muted() {
        let ring = BurstDecouplerRing::new();
        let mut rng = 0x1357_9BDFu32;

        // Trigger underrun to arm needs_recovery_fade (returns false on underrun).
        let mut underrun_buf = [0.0f32; 8];
        assert!(!ring.pop_exact_or_dither(&mut underrun_buf, &mut rng));

        // Push steady 0.5 signal and pull 1 stereo frame (2 floats) first, then 4 frames.
        let src = [0.5f32; 16];
        ring.push_samples(&src);

        let mut one_frame = [0.0f32; 2];
        assert!(ring.pop_exact_or_dither(&mut one_frame, &mut rng));

        let mut next_frames = [0.0f32; 8];
        assert!(ring.pop_exact_or_dither(&mut next_frames, &mut rng));
        assert!(
            next_frames.iter().all(|&s| (s - 0.5).abs() < 1e-5),
            "1-frame recovery pull must clear needs_recovery_fade; got {next_frames:?}"
        );
    }

    #[test]
    fn test_downsampling_aa_survives_f32_max_glitch() {
        let mut res = ClockDriftResampler::new();
        res.set_output_sample_rate(44_100);
        let ring = BurstDecouplerRing::new();
        let mut input = [0.25f32; 256];
        input[20] = f32::MAX;
        input[21] = -f32::MAX;
        ring.push_samples(&input);

        let mut out = [0.0f32; 192];
        let mut rng = 0x2468_ACE1u32;
        res.process_from_ring(&ring, &mut rng, &mut out);
        assert!(
            out.iter().all(|s| s.is_finite()),
            "f32::MAX glitch must not NaN-poison downsampling AA biquads"
        );
    }

    #[test]
    fn test_vu_peak_lr_packed_accuracy_and_nan_inf_safety() {
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&[])), (0, 0));
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&[0.0f32; 240])), (0, 0));

        // Asymmetric stereo peaks including negative full-scale and >1.0 overdrive
        let mut buf = [0.0f32; 240];
        buf[10] = -0.50; // Left = 50%
        buf[11] = 0.25; // Right = 25%
        buf[20] = 0.73; // Left = 73%
        buf[21] = -1.45; // Right clamped to 100%
        let packed = vu_peak_lr_packed(&buf);
        assert_eq!(packed, (73u16 << 8) | 100u16);
        assert_eq!(unpack_vu_lr(packed), (73, 100));

        // NaN, +Inf, -Inf must never poison either channel
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -0.35,
            0.80,
        ];
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&bad)), (35, 80));

        // Pure non-finite input yields (0, 0)
        let all_bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&all_bad)), (0, 0));

        // Odd-length trailing sample updates Left without panicking
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&[0.10, 0.20, -0.60])), (60, 20));
    }

    #[test]
    fn test_audio_snapshot_ring_wav_header_partial_and_wraparound() {
        let mut ring = AudioSnapshotRing::new();
        assert_eq!(ring.capacity_samples(), 48_000 * 30 * 2);
        assert_eq!(ring.len_samples(), 0);

        // 1. Empty export produces a valid 44-byte WAV header with data_bytes = 0
        let mut wav = Vec::new();
        ring.export_wav(&mut wav);
        assert_eq!(wav.len(), 44);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36);
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1); // PCM
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 2); // Stereo
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 192_000);
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 0);

        // 2. Partial fill (2 subframes = 480 samples = 960 PCM bytes) + NaN/Inf sanitization
        let mut sf0 = [0.5f32; crate::SUBFRAME_STEREO_SAMPLES];
        sf0[0] = f32::NAN;
        sf0[1] = f32::INFINITY;
        sf0[2] = 1.5; // clamps to +32767
        sf0[3] = -1.5; // clamps to -32767
        let sf1 = [-0.25f32; crate::SUBFRAME_STEREO_SAMPLES];
        ring.push_subframe(&sf0);
        ring.push_subframe(&sf1);
        assert_eq!(ring.len_samples(), 480);

        ring.export_wav(&mut wav);
        assert_eq!(wav.len(), 44 + 480 * 2);
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + 960);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 960);
        let s0 = i16::from_le_bytes(wav[44..46].try_into().unwrap());
        let s1 = i16::from_le_bytes(wav[46..48].try_into().unwrap());
        let s2 = i16::from_le_bytes(wav[48..50].try_into().unwrap());
        let s3 = i16::from_le_bytes(wav[50..52].try_into().unwrap());
        let s_sf1 = i16::from_le_bytes(wav[44 + 240 * 2..44 + 240 * 2 + 2].try_into().unwrap());
        assert_eq!((s0, s1, s2, s3), (0, 0, 32_767, -32_767));
        assert_eq!(s_sf1, (-0.25f32 * 32_767.0) as i16);

        // 3. Wrap-around past 30 seconds (12_000 subframes + 5 extra subframes)
        ring.clear();
        let total_subframes = SNAPSHOT_RING_SAMPLES / crate::SUBFRAME_STEREO_SAMPLES;
        let extra = 5usize;
        let mut sf = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for idx in 0..(total_subframes + extra) {
            // Encode subframe index monotonically in [-0.9, +0.9]
            let val = ((idx as f32) / ((total_subframes + extra) as f32)) * 0.9;
            sf.fill(val);
            ring.push_subframe(&sf);
        }
        assert_eq!(ring.len_samples(), SNAPSHOT_RING_SAMPLES);
        ring.export_wav(&mut wav);
        let expected_data_bytes = (SNAPSHOT_RING_SAMPLES * 2) as u32;
        assert_eq!(wav.len(), 44 + expected_data_bytes as usize);
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()),
            expected_data_bytes
        );

        // First exported sample must correspond to subframe `extra` (oldest retained),
        // and last exported sample must correspond to `total_subframes + extra - 1`.
        let expected_oldest =
            (((extra as f32) / ((total_subframes + extra) as f32)) * 0.9 * 32_767.0) as i16;
        let expected_newest = ((((total_subframes + extra - 1) as f32)
            / ((total_subframes + extra) as f32))
            * 0.9
            * 32_767.0) as i16;
        let got_oldest = i16::from_le_bytes(wav[44..46].try_into().unwrap());
        let got_newest = i16::from_le_bytes(wav[wav.len() - 2..].try_into().unwrap());
        assert_eq!(got_oldest, expected_oldest);
        assert_eq!(got_newest, expected_newest);
        assert!(got_newest > got_oldest);
    }

    #[test]
    fn bench_studio_dsp_primitives_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut sf = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for i in 0..crate::SUBFRAME_FRAMES {
            let t = i as f32 * std::f32::consts::TAU * 1_000.0 / 48_000.0;
            sf[i * 2] = t.sin() * 0.7;
            sf[i * 2 + 1] = (t * 0.5).cos() * 0.4;
        }

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;

        // Warmup & measure vu_peak_lr_packed
        let mut vu_samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            let mut acc = 0u32;
            for _ in 0..ITERS {
                acc = acc.wrapping_add(vu_peak_lr_packed(black_box(&sf)) as u32);
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(acc);
            vu_samples.push(ns);
        }
        vu_samples.sort_by(|a, b| a.total_cmp(b));
        let vu_median = vu_samples[TRIALS / 2];

        // Warmup & measure AudioSnapshotRing::push_subframe
        let mut ring = AudioSnapshotRing::new();
        let mut ring_samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                black_box(&mut ring).push_subframe(black_box(&sf));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&ring.buf[..]);
            ring_samples.push(ns);
        }
        ring_samples.sort_by(|a, b| a.total_cmp(b));
        let ring_median = ring_samples[TRIALS / 2];

        println!(
            "[BENCH EXP-FEAT-03] vu_peak_lr_packed median = {:.1} ns/sf | AudioSnapshotRing::push_subframe median = {:.1} ns/sf",
            vu_median, ring_median
        );

        #[cfg(not(debug_assertions))]
        {
            assert!(
                vu_median < 150.0,
                "vu_peak_lr_packed exceeded 150 ns/sf budget: {vu_median:.1} ns/sf"
            );
            assert!(
                ring_median < 400.0,
                "AudioSnapshotRing::push_subframe exceeded 400 ns/sf budget: {ring_median:.1} ns/sf"
            );
        }
    }


    #[test]
    fn bh_w3_bug3_burst_ring_odd_1_sample_pop_no_false_underrun() {
        let ring = BurstDecouplerRing::new();
        let input = [0.5f32; 240];
        assert_eq!(ring.push_samples(&input), 240);

        let mut rng = 0x1234_5678u32;
        let mut odd_one = [0.77f32; 1];
        assert!(
            ring.pop_exact_or_dither(&mut odd_one, &mut rng),
            "1-sample pop on non-empty ring must not report underrun"
        );
        assert_eq!(odd_one[0], 0.0, "trailing odd slot must be exact silence, not dither");
        assert_eq!(ring.available_samples(), 240);

        // Next legitimate pop must NOT have a spurious 16-frame fade-from-zero dip.
        let mut next_out = [0.0f32; 32];
        assert!(ring.pop_exact_or_dither(&mut next_out, &mut rng));
        assert!(
            (next_out[0] - 0.5).abs() < 1e-6 && (next_out[1] - 0.5).abs() < 1e-6,
            "next pop was corrupted by spurious recovery fade: got [{}, {}]",
            next_out[0],
            next_out[1]
        );
    }

    #[test]
    fn bh_w3_bug5_clock_loop_f32_overflow_does_not_latch_ratio() {
        let mut res = ClockDriftResampler::new();
        for _ in 0..200 {
            res.update_clock_loop(f32::MAX, -f32::MAX);
            res.update_clock_loop(-f32::MAX, f32::MAX);
        }
        assert!(
            res.ratio.is_finite() && (0.9994..=1.0011).contains(&res.ratio),
            "ratio escaped drift bounds or latched to 1e-9: {}",
            res.ratio
        );
    }

    #[test]
    fn bh_w3_bug6_unity_fast_path_clamps_to_1e6_parity() {
        let ring = BurstDecouplerRing::new();
        let mut input = [0.0f32; 240];
        for frame in input.as_chunks_mut::<2>().0 {
            frame[0] = 1.0e30;
            frame[1] = -1.0e30;
        }
        assert_eq!(ring.push_samples(&input), 240);

        let mut res = ClockDriftResampler::new();
        let mut rng = 0xCAFE_BABEu32;
        let mut out = [0.0f32; 128];
        res.process_from_ring(&ring, &mut rng, &mut out);
        // After the 11-frame sinc delay line, unity fast path must clamp to ±1.0e6.
        assert_eq!(out[22], 1.0e6, "unity path failed to clamp +1e30 to +1e6");
        assert_eq!(out[23], -1.0e6, "unity path failed to clamp -1e30 to -1e6");
    }

    #[test]
    fn test_simd_sanitize_and_sinc_match_scalar() {
        let input = [
            0.0f32,
            -0.0,
            0.25,
            -0.75,
            1.0e6,
            -1.0e6,
            1.0e30,
            -1.0e30,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1.0e-30,
            -999_999.5,
            1_000_000.5,
            0.123_456,
            -0.654_321,
            f32::NAN,
            42.0,
            -42.0,
        ];
        let mut scalar_dst = [0.0f32; 19];
        let mut simd_dst = [0.0f32; 19];
        sanitize_copy_f32_scalar(&input, &mut scalar_dst);
        sanitize_copy_f32(&input, &mut simd_dst);
        for i in 0..input.len() {
            assert_eq!(
                simd_dst[i].to_bits(),
                scalar_dst[i].to_bits(),
                "sanitize_copy_f32 mismatch at index {i} for input {:?}",
                input[i]
            );
        }

        let mut scalar_ip = input;
        let mut simd_ip = input;
        sanitize_in_place_f32_scalar(&mut scalar_ip);
        sanitize_in_place_f32(&mut simd_ip);
        for i in 0..input.len() {
            assert_eq!(
                simd_ip[i].to_bits(),
                scalar_ip[i].to_bits(),
                "sanitize_in_place_f32 mismatch at index {i}"
            );
        }

        // Verify 20-tap stereo windowed-sinc AVX2+FMA matches scalar across phases
        let table = sinc_table();
        let mut hist_l = [0.0f32; SINC_TAPS];
        let mut hist_r = [0.0f32; SINC_TAPS];
        for k in 0..SINC_TAPS {
            hist_l[k] = ((k as f32) * 0.37).sin() * 0.8;
            hist_r[k] = ((k as f32) * 0.53).cos() * 0.7;
        }
        for p in 0..SINC_PHASES {
            let alpha = 0.37f32;
            let one_minus = 1.0 - alpha;
            let (sl, sr) = interpolate_sinc_kernel_scalar(
                &hist_l,
                &hist_r,
                &table[p],
                &table[p + 1],
                one_minus,
                alpha,
            );
            let (dl, dr) = ClockDriftResampler::interpolate_sinc_stereo(
                1.0005,
                (p as f64 + alpha as f64) / (SINC_PHASES as f64),
                &hist_l,
                &hist_r,
                table,
            );
            assert!(
                (dl - sl).abs() < 1e-6 && (dr - sr).abs() < 1e-6,
                "sinc SIMD/scalar mismatch at phase {p}: simd=({dl},{dr}) scalar=({sl},{sr})"
            );
        }

        // Verify 240-float subframe length (exercises AVX-512 32-wide loop, 16-wide, and masked tail)
        let mut long_in = [0.0f32; 240];
        for (i, slot) in long_in.iter_mut().enumerate() {
            *slot = input[i % input.len()];
        }
        let mut long_scalar = [0.0f32; 240];
        let mut long_simd = [0.0f32; 240];
        sanitize_copy_f32_scalar(&long_in, &mut long_scalar);
        sanitize_copy_f32(&long_in, &mut long_simd);
        for i in 0..240 {
            assert_eq!(
                long_simd[i].to_bits(),
                long_scalar[i].to_bits(),
                "long sanitize_copy_f32 mismatch at index {i}"
            );
        }
    }

    #[test]
    fn test_resample_window_simd_direct_parity() {
        let table = sinc_table();
        let in_avail = 128usize;
        let win_len = SINC_TAPS + in_avail;
        let mut buf_l = vec![0.0f32; win_len];
        let mut buf_r = vec![0.0f32; win_len];
        for k in 0..win_len {
            // Mix normal and +20 dBFS rails (10.0) to stress rounding order.
            buf_l[k] = ((k as f32) * 0.23).sin() * 10.0;
            buf_r[k] = ((k as f32) * 0.41).cos() * 10.0;
        }
        let ratios = [1.0f64, 1.0005, 48_000.0 / 44_100.0, 0.9994];
        let out_frames = 120usize;

        for &ratio in &ratios {
            let mut out_scalar = vec![0.0f32; out_frames * 2];
            let mut phase_s = 0.0f64;
            let (cons_s, prod_s) = resample_window_scalar(
                &buf_l,
                &buf_r,
                in_avail,
                &mut out_scalar,
                &mut phase_s,
                ratio,
                table,
            );

            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2")
                    && std::arch::is_x86_feature_detected!("fma")
                {
                    let mut out_avx2 = vec![0.0f32; out_frames * 2];
                    let mut phase_a = 0.0f64;
                    let (cons_a, prod_a) = unsafe {
                        resample_window_avx2_fma(
                            buf_l.as_ptr(),
                            buf_r.as_ptr(),
                            in_avail,
                            &mut out_avx2,
                            &mut phase_a,
                            ratio,
                            table,
                        )
                    };
                    assert_eq!((cons_a, prod_a), (cons_s, prod_s));
                    assert_eq!(phase_a.to_bits(), phase_s.to_bits());
                    for i in 0..(prod_s * 2) {
                        let diff = (out_avx2[i] - out_scalar[i]).abs();
                        assert!(
                            diff < 1e-5,
                            "avx2 mismatch ratio={ratio} i={i}: avx2={} scalar={} diff={diff}",
                            out_avx2[i],
                            out_scalar[i]
                        );
                    }
                }
                if std::arch::is_x86_feature_detected!("avx512f")
                    && std::arch::is_x86_feature_detected!("fma")
                {
                    let mut out_512 = vec![0.0f32; out_frames * 2];
                    let mut phase_5 = 0.0f64;
                    let (cons_5, prod_5) = unsafe {
                        resample_window_avx512_fma(
                            buf_l.as_ptr(),
                            buf_r.as_ptr(),
                            in_avail,
                            &mut out_512,
                            &mut phase_5,
                            ratio,
                            table,
                        )
                    };
                    assert_eq!((cons_5, prod_5), (cons_s, prod_s));
                    assert_eq!(phase_5.to_bits(), phase_s.to_bits());
                    for i in 0..(prod_s * 2) {
                        let diff = (out_512[i] - out_scalar[i]).abs();
                        assert!(
                            diff < 1e-5,
                            "avx512 mismatch ratio={ratio} i={i}: avx512={} scalar={} diff={diff}",
                            out_512[i],
                            out_scalar[i]
                        );
                    }
                }
            }

            #[cfg(target_arch = "aarch64")]
            {
                let mut out_neon = vec![0.0f32; out_frames * 2];
                let mut phase_n = 0.0f64;
                let (cons_n, prod_n) = unsafe {
                    resample_window_neon(
                        buf_l.as_ptr(),
                        buf_r.as_ptr(),
                        in_avail,
                        &mut out_neon,
                        &mut phase_n,
                        ratio,
                        table,
                    )
                };
                assert_eq!((cons_n, prod_n), (cons_s, prod_s));
                assert_eq!(phase_n.to_bits(), phase_s.to_bits());
                for i in 0..(prod_s * 2) {
                    let diff = (out_neon[i] - out_scalar[i]).abs();
                    assert!(
                        diff < 1e-6,
                        "neon mismatch ratio={ratio} i={i}: neon={} scalar={} diff={diff}",
                        out_neon[i],
                        out_scalar[i]
                    );
                }
            }
        }
    }

    #[test]
    fn test_true_peak_limiter_odd_length_slice_inv06() {
        // Steady-state (unity gain) path: odd-length slices with NaN, ±Inf, and > 1.0
        for &poison in &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 5.0, -5.0, f32::MAX] {
            let mut limiter = TruePeakLimiter::new(0.0);
            let mut buf = [0.5f32, 0.5, poison];
            limiter.process_in_place(&mut buf);
            for (idx, &s) in buf.iter().enumerate() {
                assert!(
                    s.is_finite() && s.abs() <= 1.0,
                    "steady-state odd slice failed at {idx} for poison {poison:?}: got {s:?}"
                );
            }
            // Single-element slice
            let mut single = [poison];
            limiter.process_in_place(&mut single);
            assert!(
                single[0].is_finite() && single[0].abs() <= 1.0,
                "steady-state 1-elem slice failed for poison {poison:?}: got {:?}",
                single[0]
            );
        }

        // Gain-ramping path (target != current): odd-length slices with NaN, ±Inf, and > 1.0
        for &poison in &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 5.0, -5.0, f32::MAX] {
            let mut limiter = TruePeakLimiter::new(0.0);
            limiter.set_gain_db(6.0);
            let mut buf = [0.5f32, 0.5, poison];
            limiter.process_in_place(&mut buf);
            for (idx, &s) in buf.iter().enumerate() {
                assert!(
                    s.is_finite() && s.abs() <= 1.0,
                    "ramping odd slice failed at {idx} for poison {poison:?}: got {s:?}"
                );
            }
        }
    }

    #[test]
    fn test_drift_plus200_44k1_96k_resampler_chain_zero_clicks() {
        // Part A regression lock: 44.1 kHz capture -> 48 kHz -> 96 kHz output
        // with +200 ppm clock drift and active clock-loop updates produces zero
        // waveform discontinuities (proving drift_plus200_44k1_96k clicks on
        // WifiModerate originate in ADPCM FEC healing, not ClockDriftResampler).
        let mut cap_resamp = ClockDriftResampler::new();
        cap_resamp.set_sample_rates(44_100, 48_000);
        let mut out_resamp = ClockDriftResampler::new();
        out_resamp.set_sample_rates(48_000, 96_000);
        out_resamp.set_low_jitter_fast_acq(true);

        let mut cap_in = [0.0f32; 220 * 2];
        let mut mid_48k = [0.0f32; 512 * 2];
        let mut out_96k = [0.0f32; 1024 * 2];
        let mut all_out_l = Vec::with_capacity(96_000);
        let mut cap_frame_idx = 0u64;

        for block in 0..200 {
            for i in 0..220 {
                let t = (cap_frame_idx as f64) / 44_100.0;
                let s = (std::f64::consts::TAU * 1_000.0 * t).sin() as f32 * 0.5;
                cap_in[i * 2] = s;
                cap_in[i * 2 + 1] = -s;
                cap_frame_idx += 1;
            }
            let n48 = cap_resamp.process(&cap_in, &mut mid_48k);
            // Simulate +200 ppm drift error into the output clock loop every block
            for _ in 0..2 {
                out_resamp.update_clock_loop(10.0 + (block as f32) * 0.01, 8.0);
            }
            let n96 = out_resamp.process(&mid_48k[..n48 * 2], &mut out_96k);
            for i in 0..n96 {
                all_out_l.push(out_96k[i * 2]);
            }
        }

        // Skip initial 100-frame filter warm-up; a 1 kHz sine at 96 kHz has
        // theoretical max 2nd-difference ~0.00214. Any click produces > 0.015.
        let mut max_d2 = 0.0f32;
        for i in 101..all_out_l.len().saturating_sub(1) {
            let d2 = (all_out_l[i + 1] - 2.0 * all_out_l[i] + all_out_l[i - 1]).abs();
            if d2 > max_d2 {
                max_d2 = d2;
            }
        }
        assert!(
            max_d2 < 0.005,
            "44.1k->48k->96k +200ppm resampler chain produced click: max_d2={max_d2:.5}"
        );
    }

    #[test]
    fn test_avx512_windowed_sinc_matches_scalar_all_modes() {
        for &(in_hz, out_hz, drift_ppm) in &[
            (48_000u32, 96_000u32, 0.0f64),
            (48_000, 44_100, 200.0),
            (44_100, 48_000, -150.0),
            (48_000, 48_000, 200.0),
        ] {
            let mut fast = ClockDriftResampler::new();
            fast.set_sample_rates(in_hz, out_hz);
            fast.ratio = fast.base_ratio * (1.0 + drift_ppm * 1.0e-6);

            let mut scalar = ClockDriftResampler::new();
            scalar.set_sample_rates(in_hz, out_hz);
            scalar.ratio = scalar.base_ratio * (1.0 + drift_ppm * 1.0e-6);
            #[cfg(target_arch = "x86_64")]
            {
                scalar.has_avx512f_fma = false;
                scalar.has_avx2_fma = false;
                scalar.has_avx2 = false;
            }

            let mut input = vec![0.0f32; 320 * 2];
            for i in 0..320 {
                let t = i as f32 * std::f32::consts::TAU * 1_234.0 / (in_hz as f32);
                input[i * 2] = t.sin() * 0.6;
                input[i * 2 + 1] = (t * 0.7).cos() * 0.5;
            }
            let mut out_fast = vec![0.0f32; 700 * 2];
            let mut out_scalar = vec![0.0f32; 700 * 2];

            // Test process() across two chunks (including short output cap)
            let nf1 = fast.process(&input, &mut out_fast[..60]);
            let ns1 = scalar.process(&input, &mut out_scalar[..60]);
            assert_eq!(nf1, ns1, "short process frame count mismatch ({in_hz}->{out_hz})");
            for i in 0..nf1 * 2 {
                assert!(
                    (out_fast[i] - out_scalar[i]).abs() < 1e-5,
                    "short process mismatch at {i} ({in_hz}->{out_hz}): {} vs {}",
                    out_fast[i],
                    out_scalar[i]
                );
            }

            let nf2 = fast.process(&input, &mut out_fast);
            let ns2 = scalar.process(&input, &mut out_scalar);
            assert_eq!(nf2, ns2, "full process frame count mismatch ({in_hz}->{out_hz})");
            for i in 0..nf2 * 2 {
                assert!(
                    (out_fast[i] - out_scalar[i]).abs() < 1e-5,
                    "full process mismatch at {i} ({in_hz}->{out_hz}): {} vs {}",
                    out_fast[i],
                    out_scalar[i]
                );
            }

            // Test process_from_ring() equivalence
            let ring_f = BurstDecouplerRing::new();
            let ring_s = BurstDecouplerRing::new();
            ring_f.push_samples(&input);
            ring_s.push_samples(&input);
            let mut rf_out = [0.0f32; 240];
            let mut rs_out = [0.0f32; 240];
            let mut rng_f = 1u32;
            let mut rng_s = 1u32;
            fast.process_from_ring(&ring_f, &mut rng_f, &mut rf_out);
            scalar.process_from_ring(&ring_s, &mut rng_s, &mut rs_out);
            for i in 0..240 {
                assert!(
                    (rf_out[i] - rs_out[i]).abs() < 1e-5,
                    "process_from_ring mismatch at {i} ({in_hz}->{out_hz}): {} vs {}",
                    rf_out[i],
                    rs_out[i]
                );
            }
        }
    }

    #[test]
    fn test_vu_peak_vrangeps_edge_cases() {
        let mut buf = [0.0f32; 240];
        buf[0] = -0.0;
        buf[1] = -0.0;
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&buf)), (0, 0));

        // Exact 0.5.next_down() boundary (must round to 0, not 1)
        buf[2] = 0.0049999994; // * 100.0 = 0.49999994 -> rounds to 0
        buf[3] = -0.005; // * 100.0 = 0.5 -> rounds to 1
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&buf)), (0, 1));

        // NaN and ±Inf ignored, real peaks preserved
        buf[0] = f32::NAN;
        buf[1] = f32::NEG_INFINITY;
        buf[128] = -0.73;
        buf[129] = 0.41;
        buf[238] = f32::INFINITY;
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&buf)), (73, 41));

        // Odd and non-240 lengths
        for len in [1usize, 7, 15, 16, 17, 63, 64, 65, 239, 241, 300] {
            let mut v = vec![0.0f32; len];
            v[0] = -0.52;
            if len > 1 {
                v[len - 1] = 0.84;
            }
            let (l, r) = unpack_vu_lr(vu_peak_lr_packed(&v));
            let expected_l = if len > 1 && (len - 1) % 2 == 0 { 84 } else { 52 };
            let expected_r = if len > 1 && (len - 1) % 2 == 1 { 84 } else { 0 };
            assert_eq!((l, r), (expected_l, expected_r), "len={len}");
        }
    }


    #[test]
    #[ignore]
    fn bench_c8_limiter_downmix_aa_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;

        let mut sf_unity = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        let mut sf_hot = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for i in 0..crate::SUBFRAME_FRAMES {
            let t = i as f32 * std::f32::consts::TAU * 1_000.0 / 48_000.0;
            sf_unity[i * 2] = t.sin() * 0.5;
            sf_unity[i * 2 + 1] = (t * 0.5).cos() * 0.4;
            sf_hot[i * 2] = t.sin() * 0.7;
            sf_hot[i * 2 + 1] = (t * 0.7).cos() * 0.65;
        }

        let median_of = |mut v: Vec<f64>| {
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };

        let mut lim_u = TruePeakLimiter::new(0.0);
        let mut work = sf_unity;
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                work.copy_from_slice(&sf_unity);
                black_box(&mut lim_u).process_in_place(black_box(&mut work));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(work[0]);
        }
        let lim_unity_ns = median_of(s);

        let mut lim_b = TruePeakLimiter::new(12.0);
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                work.copy_from_slice(&sf_hot);
                black_box(&mut lim_b).process_in_place(black_box(&mut work));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(work[0]);
        }
        let lim_boost_ns = median_of(s);

        let mut in_51 = [0.0f32; crate::SUBFRAME_FRAMES * 6];
        for i in 0..crate::SUBFRAME_FRAMES {
            let t = i as f32 * 0.09;
            in_51[i * 6] = t.sin() * 0.5;
            in_51[i * 6 + 1] = t.cos() * 0.5;
            in_51[i * 6 + 2] = (t * 0.5).sin() * 0.4;
            in_51[i * 6 + 3] = 0.1;
            in_51[i * 6 + 4] = (t * 0.3).sin() * 0.35;
            in_51[i * 6 + 5] = (t * 0.3).cos() * 0.35;
        }
        let mut out_st = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                downmix_to_stereo(black_box(&in_51), 6, black_box(&mut out_st));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(out_st[0]);
        }
        let downmix_51_ns = median_of(s);

        let mut in_71 = [0.0f32; crate::SUBFRAME_FRAMES * 8];
        for i in 0..crate::SUBFRAME_FRAMES {
            let t = i as f32 * 0.09;
            in_71[i * 8] = t.sin() * 0.5;
            in_71[i * 8 + 1] = t.cos() * 0.5;
            in_71[i * 8 + 2] = (t * 0.5).sin() * 0.4;
            in_71[i * 8 + 3] = 0.1;
            in_71[i * 8 + 4] = (t * 0.3).sin() * 0.35;
            in_71[i * 8 + 5] = (t * 0.3).cos() * 0.35;
            in_71[i * 8 + 6] = (t * 0.2).sin() * 0.3;
            in_71[i * 8 + 7] = (t * 0.2).cos() * 0.3;
        }
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                downmix_to_stereo(black_box(&in_71), 8, black_box(&mut out_st));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(out_st[0]);
        }
        let downmix_71_ns = median_of(s);

        let mut resamp_aa = ClockDriftResampler::new();
        resamp_aa.set_sample_rates(48_000, 44_100);
        let mut aa_out = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                let n = black_box(&mut resamp_aa).process(black_box(&sf_unity), black_box(&mut aa_out));
                black_box(n);
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(aa_out[0]);
        }
        let resamp_aa_ns = median_of(s);

        let mut aa_only = ClockDriftResampler::new();
        aa_only.set_sample_rates(48_000, 44_100);
        let mut aa_l = [0.0f32; crate::SUBFRAME_FRAMES];
        let mut aa_r = [0.0f32; crate::SUBFRAME_FRAMES];
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                black_box(&mut aa_only).filter_input_chunk_planar(
                    black_box(&sf_unity),
                    black_box(&mut aa_l),
                    black_box(&mut aa_r),
                );
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box((aa_l[0], aa_r[0]));
        }
        let aa_biquad_ns = median_of(s);

        // Same-host scalar baselines for limiter & AA filter
        let mut lim_u_sc = TruePeakLimiter::new(0.0);
        #[cfg(target_arch = "x86_64")]
        { lim_u_sc.has_avx512f_dq_fma = false; lim_u_sc.has_avx2_fma = false; }
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                work.copy_from_slice(&sf_unity);
                black_box(&mut lim_u_sc).process_in_place(black_box(&mut work));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(work[0]);
        }
        let lim_unity_sc_ns = median_of(s);

        let mut lim_b_sc = TruePeakLimiter::new(12.0);
        #[cfg(target_arch = "x86_64")]
        { lim_b_sc.has_avx512f_dq_fma = false; lim_b_sc.has_avx2_fma = false; }
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                work.copy_from_slice(&sf_hot);
                black_box(&mut lim_b_sc).process_in_place(black_box(&mut work));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(work[0]);
        }
        let lim_boost_sc_ns = median_of(s);

        println!(
            "[BENCH C8-DSP] lim_unity={lim_unity_ns:.1} ns (scalar={lim_unity_sc_ns:.1}) | lim_boost={lim_boost_ns:.1} ns (scalar={lim_boost_sc_ns:.1}) | downmix_51={downmix_51_ns:.1} ns | downmix_71={downmix_71_ns:.1} ns | resamp_48_44k1={resamp_aa_ns:.1} ns | aa_biquad_120f={aa_biquad_ns:.1} ns"
        );
    }

    #[test]
    fn test_c8_simd_true_peak_limiter_matches_scalar_parity() {
        for &gain_db in &[0.0f32, 6.0, 12.0, 20.0] {
            for &len in &[1usize, 3, 15, 16, 17, 31, 32, 33, 239, 240, 241, 300] {
                let mut input = vec![0.0f32; len];
                for (i, slot) in input.iter_mut().enumerate() {
                    let t = i as f32 * 0.17;
                    *slot = match i % 29 {
                        7 => f32::NAN,
                        13 => f32::INFINITY,
                        19 => f32::NEG_INFINITY,
                        23 => 10.0,
                        27 => -10.0,
                        _ => t.sin() * 0.65,
                    };
                }
                let mut simd_buf = input.clone();
                let mut scalar_buf = input;

                let mut lim_simd = TruePeakLimiter::new(gain_db);
                let mut lim_scalar = TruePeakLimiter::new(gain_db);
                #[cfg(target_arch = "x86_64")]
                {
                    lim_scalar.has_avx512f_dq_fma = false;
                    lim_scalar.has_avx2_fma = false;
                }

                lim_simd.process_in_place(&mut simd_buf);
                lim_scalar.process_in_place(&mut scalar_buf);

                for i in 0..len {
                    assert!(
                        simd_buf[i].is_finite() && simd_buf[i].abs() <= 1.0,
                        "limiter non-finite or clipped at i={i}, len={len}, gain={gain_db}: {}",
                        simd_buf[i]
                    );
                    assert!(
                        (simd_buf[i] - scalar_buf[i]).abs() < 1e-5,
                        "limiter SIMD/scalar mismatch at i={i}, len={len}, gain={gain_db}: simd={} scalar={}",
                        simd_buf[i],
                        scalar_buf[i]
                    );
                }
                assert!(
                    (lim_simd.envelope - lim_scalar.envelope).abs() <= 1e-5 * lim_scalar.envelope.abs().max(1.0),
                    "limiter envelope mismatch (len={len}, gain={gain_db}): simd={} scalar={}",
                    lim_simd.envelope,
                    lim_scalar.envelope
                );
            }
        }
    }

    #[test]
    fn test_c8_simd_downmix_51_71_matches_scalar_parity() {
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_71_MIX: f32 = 0.5;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;

        for &ch in &[6usize, 8] {
            for &frames in &[1usize, 7, 8, 9, 15, 16, 17, 119, 120, 121] {
                let mut input = vec![0.0f32; frames * ch];
                for (i, slot) in input.iter_mut().enumerate() {
                    let t = i as f32 * 0.13;
                    *slot = match i % 37 {
                        5 => f32::NAN,
                        11 => f32::INFINITY,
                        17 => f32::NEG_INFINITY,
                        23 => 10.0,
                        29 => -10.0,
                        _ => t.sin() * 0.7,
                    };
                }

                let mut out_simd = vec![0.0f32; frames * 2];
                downmix_to_stereo(&input, ch, &mut out_simd);

                let mut out_scalar = vec![0.0f32; frames * 2];
                for f in 0..frames {
                    let src = &input[f * ch..(f + 1) * ch];
                    let c = src[2] * CENTER_MIX;
                    let (l, r) = if ch == 6 {
                        (
                            (src[0] + c + SURROUND_MIX * src[4]) * HEADROOM,
                            (src[1] + c + SURROUND_MIX * src[5]) * HEADROOM,
                        )
                    } else {
                        (
                            (src[0] + c + SURROUND_71_MIX * (src[4] + src[6])) * HEADROOM,
                            (src[1] + c + SURROUND_71_MIX * (src[5] + src[7])) * HEADROOM,
                        )
                    };
                    out_scalar[f * 2] = downmix_soft_limit_scalar(l);
                    out_scalar[f * 2 + 1] = downmix_soft_limit_scalar(r);
                }

                for i in 0..frames * 2 {
                    assert!(
                        out_simd[i].is_finite() && out_simd[i].abs() <= 1.0,
                        "downmix ch={ch} frames={frames} non-finite/clipped at {i}: {}",
                        out_simd[i]
                    );
                    assert!(
                        (out_simd[i] - out_scalar[i]).abs() < 1e-5,
                        "downmix ch={ch} frames={frames} mismatch at {i}: simd={} scalar={}",
                        out_simd[i],
                        out_scalar[i]
                    );
                }
            }
        }
    }

    #[test]
    fn test_c8_simd_aa_biquad_filter_matches_scalar_parity() {
        for &(in_hz, out_hz) in &[(48_000u32, 44_100u32), (96_000, 48_000), (48_000, 48_000)] {
            for &frames in &[1usize, 2, 7, 8, 9, 15, 16, 120, 257] {
                let mut input = vec![0.0f32; frames * 2];
                for (i, slot) in input.iter_mut().enumerate() {
                    let t = i as f32 * 0.11;
                    *slot = match i % 41 {
                        3 => f32::NAN,
                        9 => f32::INFINITY,
                        15 => f32::NEG_INFINITY,
                        21 => 10.0,
                        27 => -10.0,
                        _ => t.sin() * 0.6,
                    };
                }

                let mut fast = ClockDriftResampler::new();
                fast.set_sample_rates(in_hz, out_hz);
                let mut scalar = ClockDriftResampler::new();
                scalar.set_sample_rates(in_hz, out_hz);
                #[cfg(target_arch = "x86_64")]
                {
                    scalar.has_avx512f_dq = false;
                    scalar.has_avx2 = false;
                    scalar.has_avx2_fma = false;
                    scalar.has_fma = false;
                }

                let mut fl = vec![0.0f32; frames];
                let mut fr = vec![0.0f32; frames];
                let mut sl = vec![0.0f32; frames];
                let mut sr = vec![0.0f32; frames];

                fast.filter_input_chunk_planar(&input, &mut fl, &mut fr);
                scalar.filter_input_chunk_planar(&input, &mut sl, &mut sr);

                for k in 0..frames {
                    assert!(
                        fl[k].is_finite() && fr[k].is_finite(),
                        "AA filter non-finite at k={k} ({in_hz}->{out_hz}, frames={frames})"
                    );
                    assert!(
                        (fl[k] - sl[k]).abs() < 1e-4 && (fr[k] - sr[k]).abs() < 1e-4,
                        "AA filter mismatch at k={k} ({in_hz}->{out_hz}, frames={frames}): fast=({},{}) scalar=({},{})",
                        fl[k],
                        fr[k],
                        sl[k],
                        sr[k]
                    );
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn test_c9_avx2_downmix_51_71_parity_odd_nan_rail() {
        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma"))
        {
            return;
        }
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_71_MIX: f32 = 0.5;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;

        for &ch in &[6usize, 8usize] {
            for &frames in &[1usize, 3, 4, 5, 7, 8, 13, 120, 125] {
                let mut input = vec![0.0f32; frames * ch];
                for (i, s) in input.iter_mut().enumerate() {
                    let t = i as f32 * 0.13;
                    *s = match i % 37 {
                        2 => f32::NAN,
                        7 => f32::INFINITY,
                        13 => f32::NEG_INFINITY,
                        19 => 10.0,   // +20 dBFS rail
                        23 => -10.0,  // -20 dBFS rail
                        _ => t.sin() * 1.4,
                    };
                }
                let mut out_avx2 = vec![0.0f32; frames * 2];
                let mut out_scalar = vec![0.0f32; frames * 2];

                unsafe {
                    if ch == 6 {
                        downmix_51_avx2_fma(&input, &mut out_avx2, frames);
                    } else {
                        downmix_71_avx2_fma(&input, &mut out_avx2, frames);
                    }
                }
                for i in 0..frames {
                    let src = &input[i * ch..(i + 1) * ch];
                    let c = src[2] * CENTER_MIX;
                    let (l, r) = if ch == 6 {
                        (
                            (src[0] + c + SURROUND_MIX * src[4]) * HEADROOM,
                            (src[1] + c + SURROUND_MIX * src[5]) * HEADROOM,
                        )
                    } else {
                        (
                            (src[0] + c + SURROUND_71_MIX * (src[4] + src[6])) * HEADROOM,
                            (src[1] + c + SURROUND_71_MIX * (src[5] + src[7])) * HEADROOM,
                        )
                    };
                    out_scalar[i * 2] = downmix_soft_limit_scalar(l);
                    out_scalar[i * 2 + 1] = downmix_soft_limit_scalar(r);
                }
                for i in 0..frames * 2 {
                    assert!(out_avx2[i].is_finite(), "ch={ch} frames={frames} i={i} non-finite");
                    assert!(
                        (out_avx2[i] - out_scalar[i]).abs() < 1e-6,
                        "downmix ch={ch} frames={frames} i={i}: avx2={} scalar={}",
                        out_avx2[i],
                        out_scalar[i]
                    );
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn test_c9_avx2_limiter_parity_odd_nan_rail() {
        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma"))
        {
            return;
        }
        for &gain_db in &[0.0f32, 6.0, 20.0] {
            for &len in &[1usize, 7, 8, 9, 15, 16, 17, 121, 240, 259] {
                let mut a_buf = vec![0.0f32; len];
                for (i, s) in a_buf.iter_mut().enumerate() {
                    let t = i as f32 * 0.17;
                    *s = match i % 31 {
                        3 => f32::NAN,
                        11 => f32::INFINITY,
                        17 => f32::NEG_INFINITY,
                        23 => 10.0,  // +20 dBFS rail
                        29 => -10.0, // -20 dBFS rail
                        _ => t.sin() * 0.85,
                    };
                }
                let mut s_buf = a_buf.clone();

                let mut lim_avx2 = TruePeakLimiter::new(gain_db);
                lim_avx2.has_avx512f_dq_fma = false;
                let mut lim_scalar = TruePeakLimiter::new(gain_db);
                lim_scalar.has_avx512f_dq_fma = false;
                lim_scalar.has_avx2_fma = false;

                lim_avx2.process_in_place(&mut a_buf);
                lim_scalar.process_in_place(&mut s_buf);

                for i in 0..len {
                    assert!(a_buf[i].is_finite(), "gain={gain_db} len={len} i={i} non-finite");
                    assert!(
                        (a_buf[i] - s_buf[i]).abs() < 1e-6,
                        "limiter gain={gain_db} len={len} i={i}: avx2={} scalar={}",
                        a_buf[i],
                        s_buf[i]
                    );
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn test_c9_avx2_resampler_unity_and_drift_parity_odd_nan_rail() {
        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma"))
        {
            return;
        }
        // 1. Drifting / rate-converted resample_window_avx2_fma + filter_input_chunk_planar (AA off & on)
        for &(in_hz, out_hz, drift) in &[
            (48_000u32, 48_000u32, 1.00045f64),
            (48_000, 44_100, 1.0),
            (96_000, 48_000, 1.0),
        ] {
            for &frames in &[7usize, 15, 64, 120, 133] {
                let mut input = vec![0.0f32; frames * 2];
                for (i, s) in input.iter_mut().enumerate() {
                    let t = i as f32 * 0.09;
                    *s = match i % 43 {
                        5 => f32::NAN,
                        13 => f32::INFINITY,
                        19 => f32::NEG_INFINITY,
                        29 => 10.0,
                        37 => -10.0,
                        _ => t.sin() * 0.7,
                    };
                }
                let mut r_avx2 = ClockDriftResampler::new();
                r_avx2.set_sample_rates(in_hz, out_hz);
                if in_hz == out_hz {
                    r_avx2.ratio = drift;
                }
                r_avx2.has_avx512f_dq = false;
                r_avx2.has_avx512f_fma = false;

                let mut r_scalar = ClockDriftResampler::new();
                r_scalar.set_sample_rates(in_hz, out_hz);
                if in_hz == out_hz {
                    r_scalar.ratio = drift;
                }
                r_scalar.has_avx512f_dq = false;
                r_scalar.has_avx512f_fma = false;
                r_scalar.has_avx2 = false;
                r_scalar.has_avx2_fma = false;
                r_scalar.has_fma = false;

                let mut out_a = vec![0.0f32; frames * 2];
                let mut out_s = vec![0.0f32; frames * 2];
                let pa = r_avx2.process(&input, &mut out_a);
                let ps = r_scalar.process(&input, &mut out_s);
                assert_eq!(pa, ps, "produced mismatch for {in_hz}->{out_hz} frames={frames}");
                let tol = if in_hz > out_hz { 1e-4 } else { 1e-6 };
                for i in 0..pa * 2 {
                    assert!(out_a[i].is_finite());
                    assert!(
                        (out_a[i] - out_s[i]).abs() < tol,
                        "resampler {in_hz}->{out_hz} frames={frames} i={i}: avx2={} scalar={}",
                        out_a[i],
                        out_s[i]
                    );
                }
            }
        }

        // 2. Unity contiguous AVX2 vs scalar via process_from_ring
        for &out_frames in &[24usize, 25, 31, 64, 120, 125] {
            let ring_a = BurstDecouplerRing::new();
            let ring_s = BurstDecouplerRing::new();
            let mut src = vec![0.0f32; out_frames * 4];
            for (i, s) in src.iter_mut().enumerate() {
                *s = match i % 29 {
                    3 => f32::NAN,
                    7 => f32::INFINITY,
                    11 => f32::NEG_INFINITY,
                    17 => 10.0,
                    23 => -10.0,
                    _ => (i as f32 * 0.05).sin() * 0.8,
                };
            }
            ring_a.push_samples(&src);
            ring_s.push_samples(&src);

            let mut ra = ClockDriftResampler::new();
            ra.has_avx512f_dq = false;
            ra.has_avx512f_fma = false;
            let mut rs = ClockDriftResampler::new();
            rs.has_avx512f_dq = false;
            rs.has_avx512f_fma = false;
            rs.has_avx2 = false;
            rs.has_avx2_fma = false;

            let mut da = 1u32;
            let mut ds = 1u32;
            let mut oa = vec![0.0f32; out_frames * 2];
            let mut os = vec![0.0f32; out_frames * 2];
            for _ in 0..2 {
                ra.process_from_ring(&ring_a, &mut da, &mut oa);
                rs.process_from_ring(&ring_s, &mut ds, &mut os);
                for i in 0..oa.len() {
                    assert_eq!(oa[i].to_bits(), os[i].to_bits(), "unity mismatch out_frames={out_frames} i={i}");
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn test_c9_avx2_vu_peak_and_snapshot_parity_odd_nan_rail() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        // 1. vu_peak_lr_packed_avx2 vs scalar across odd lengths, NaN, ±Inf, +20 dBFS rails
        for &len in &[8usize, 9, 15, 16, 17, 31, 32, 33, 239, 240, 241] {
            for mode in 0..4u8 {
                let mut buf = vec![0.0f32; len];
                for (i, s) in buf.iter_mut().enumerate() {
                    *s = match mode {
                        0 => ((i as f32 * 0.11).sin()) * 0.73,
                        1 => if i % 13 == 0 { f32::NAN } else if i % 17 == 0 { f32::INFINITY } else { ((i as f32) * 0.07).cos() * 0.52 },
                        2 => if i % 11 == 0 { f32::NEG_INFINITY } else if i % 5 == 0 { 10.0 } else { -0.4 },
                        _ => if i == len - 1 { 0.875 } else { 0.125 },
                    };
                }
                let avx2_packed = unsafe { vu_peak_lr_packed_avx2(&buf) };
                let (lb, rb) = vu_peak_lr_filtered_cold(&buf);
                let l_pct = (f32::from_bits(lb).min(1.0) * 100.0).round() as u8;
                let r_pct = (f32::from_bits(rb).min(1.0) * 100.0).round() as u8;
                let scalar_packed = ((l_pct as u16) << 8) | (r_pct as u16);
                assert_eq!(
                    avx2_packed, scalar_packed,
                    "vu_peak_lr_packed_avx2 mismatch len={len} mode={mode}"
                );
            }
        }

        // 1b. NaN-only (no ±Inf) peak-preservation regression:
        // x86 VMAXPS returns src2 on NaN; accumulator must be src2 so `0.90 -> NaN -> 0.20`
        // on the same lane preserves 90% instead of silently clobbering to 20%.
        {
            let mut buf = vec![0.0f32; 96];
            buf[0] = 0.90;
            buf[32] = f32::NAN;
            buf[64] = 0.20;
            buf[1] = 0.80;
            buf[33] = f32::NAN;
            buf[65] = 0.15;
            let got = unsafe { vu_peak_lr_packed_avx2(&buf) };
            assert_eq!(unpack_vu_lr(got), (90, 80), "NaN-only sequence clobbered peak in 32-wide loop");

            // Also cover the +16 and +8 remainder branches with NaN after a peak.
            let mut buf_rem = vec![0.0f32; 56]; // 32 + 16 + 8
            buf_rem[0] = 0.85;
            buf_rem[32] = f32::NAN; // +16 branch
            buf_rem[48] = 0.10;     // +8 branch
            buf_rem[1] = 0.75;
            buf_rem[49] = f32::NAN; // +8 branch
            let got_rem = unsafe { vu_peak_lr_packed_avx2(&buf_rem) };
            assert_eq!(unpack_vu_lr(got_rem), (85, 75), "NaN-only sequence clobbered peak in +16/+8 tail");
        }

        // 2. AudioSnapshotRing::push_subframe AVX2 vs scalar with NaN, ±Inf, +20 dBFS rails
        let mut sub = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, s) in sub.iter_mut().enumerate() {
            *s = match i % 23 {
                2 => f32::NAN,
                5 => f32::INFINITY,
                9 => f32::NEG_INFINITY,
                13 => 10.0,
                17 => -10.0,
                _ => (i as f32 * 0.09).sin() * 0.9,
            };
        }
        let mut ring_avx2 = AudioSnapshotRing::new();
        ring_avx2.has_avx512f_dq_bw = false;
        let mut ring_scalar = AudioSnapshotRing::new();
        ring_scalar.has_avx512f_dq_bw = false;
        ring_scalar.has_avx2 = false;

        ring_avx2.push_subframe(&sub);
        ring_scalar.push_subframe(&sub);
        assert_eq!(
            &ring_avx2.as_i16_slice()[..crate::SUBFRAME_STEREO_SAMPLES],
            &ring_scalar.as_i16_slice()[..crate::SUBFRAME_STEREO_SAMPLES]
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore]
    fn bench_c9_dsp_scalar_vs_avx2() {
        use std::hint::black_box;
        use std::time::Instant;

        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma"))
        {
            return;
        }

        let iters = 300_000u32;

        // 1. 5.1 Downmix (120 frames)
        let mut in51 = [0.0f32; 120 * 6];
        for (i, s) in in51.iter_mut().enumerate() {
            *s = (i as f32 * 0.07).sin() * 0.65;
        }
        let mut out_s = [0.0f32; 240];
        let mut out_a = [0.0f32; 240];
        const CENTER_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_MIX: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SURROUND_71_MIX: f32 = 0.5;
        const HEADROOM: f32 = std::f32::consts::FRAC_1_SQRT_2;

        let t0 = Instant::now();
        for _ in 0..iters {
            let src = black_box(&in51);
            let dst = black_box(&mut out_s);
            for i in 0..120 {
                let s = &src[i * 6..(i + 1) * 6];
                let c = s[2] * CENTER_MIX;
                dst[i * 2] = downmix_soft_limit_scalar((s[0] + c + SURROUND_MIX * s[4]) * HEADROOM);
                dst[i * 2 + 1] = downmix_soft_limit_scalar((s[1] + c + SURROUND_MIX * s[5]) * HEADROOM);
            }
        }
        let dm51_s = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            unsafe { downmix_51_avx2_fma(black_box(&in51), black_box(&mut out_a), 120) };
        }
        let dm51_a = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "c9_bench downmix_51         : scalar={dm51_s:6.1} ns | avx2_fma={dm51_a:6.1} ns | speedup={:.2}x",
            dm51_s / dm51_a
        );

        // 2. 7.1 Downmix (120 frames)
        let mut in71 = [0.0f32; 120 * 8];
        for (i, s) in in71.iter_mut().enumerate() {
            *s = (i as f32 * 0.07).sin() * 0.55;
        }
        let t0 = Instant::now();
        for _ in 0..iters {
            let src = black_box(&in71);
            let dst = black_box(&mut out_s);
            for i in 0..120 {
                let s = &src[i * 8..(i + 1) * 8];
                let c = s[2] * CENTER_MIX;
                dst[i * 2] = downmix_soft_limit_scalar((s[0] + c + SURROUND_71_MIX * (s[4] + s[6])) * HEADROOM);
                dst[i * 2 + 1] = downmix_soft_limit_scalar((s[1] + c + SURROUND_71_MIX * (s[5] + s[7])) * HEADROOM);
            }
        }
        let dm71_s = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            unsafe { downmix_71_avx2_fma(black_box(&in71), black_box(&mut out_a), 120) };
        }
        let dm71_a = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "c9_bench downmix_71         : scalar={dm71_s:6.1} ns | avx2_fma={dm71_a:6.1} ns | speedup={:.2}x",
            dm71_s / dm71_a
        );

        // 3. TruePeakLimiter (+6 dB active limiting, 240 samples)
        let mut base_stereo = [0.0f32; 240];
        for (i, s) in base_stereo.iter_mut().enumerate() {
            *s = (i as f32 * 0.11).sin() * 0.75;
        }
        let mut lim_s = TruePeakLimiter::new(6.0);
        lim_s.has_avx512f_dq_fma = false;
        lim_s.has_avx2_fma = false;
        let mut lim_a = TruePeakLimiter::new(6.0);
        lim_a.has_avx512f_dq_fma = false;
        let mut work = base_stereo;

        let t0 = Instant::now();
        for _ in 0..iters {
            work.copy_from_slice(&base_stereo);
            lim_s.process_in_place(black_box(&mut work));
        }
        let lim_sc_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            work.copy_from_slice(&base_stereo);
            lim_a.process_in_place(black_box(&mut work));
        }
        let lim_a2_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "c9_bench limiter_+6dB       : scalar={lim_sc_ns:6.1} ns | avx2_fma={lim_a2_ns:6.1} ns | speedup={:.2}x",
            lim_sc_ns / lim_a2_ns
        );

        // 4. ClockDriftResampler drifting (ratio=1.00045, 240 samples)
        let mut r_s = ClockDriftResampler::new();
        r_s.ratio = 1.00045;
        r_s.has_avx512f_dq = false;
        r_s.has_avx512f_fma = false;
        r_s.has_avx2 = false;
        r_s.has_avx2_fma = false;
        r_s.has_fma = false;
        let mut r_a = ClockDriftResampler::new();
        r_a.ratio = 1.00045;
        r_a.has_avx512f_dq = false;
        r_a.has_avx512f_fma = false;
        let resamp_iters = 100_000u32;

        let t0 = Instant::now();
        for _ in 0..resamp_iters {
            let n = r_s.process(black_box(&base_stereo), black_box(&mut out_s));
            black_box(n);
        }
        let res_s_ns = t0.elapsed().as_nanos() as f64 / resamp_iters as f64;

        let t1 = Instant::now();
        for _ in 0..resamp_iters {
            let n = r_a.process(black_box(&base_stereo), black_box(&mut out_a));
            black_box(n);
        }
        let res_a_ns = t1.elapsed().as_nanos() as f64 / resamp_iters as f64;
        eprintln!(
            "c9_bench resample_drift     : scalar={res_s_ns:6.1} ns | avx2_fma={res_a_ns:6.1} ns | speedup={:.2}x",
            res_s_ns / res_a_ns
        );

        // 5. vu_peak_lr_packed (240 samples)
        let t0 = Instant::now();
        for _ in 0..iters {
            let (lb, rb) = vu_peak_lr_filtered_cold(black_box(&base_stereo));
            let lp = (f32::from_bits(lb).min(1.0) * 100.0).round() as u8;
            let rp = (f32::from_bits(rb).min(1.0) * 100.0).round() as u8;
            black_box(((lp as u16) << 8) | (rp as u16));
        }
        let vu_s_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            let p = unsafe { vu_peak_lr_packed_avx2(black_box(&base_stereo)) };
            black_box(p);
        }
        let vu_a_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "c9_bench vu_peak_lr_packed  : scalar={vu_s_ns:6.1} ns | avx2    ={vu_a_ns:6.1} ns | speedup={:.2}x",
            vu_s_ns / vu_a_ns
        );

        // 6. AudioSnapshotRing::push_subframe (240 samples): scalar vs avx2_aligned vs avx2_nt
        let mut ring_s = AudioSnapshotRing::new();
        ring_s.has_avx512f_dq_bw = false;
        ring_s.has_avx2 = false;
        let mut ring_a = AudioSnapshotRing::new();
        ring_a.has_avx512f_dq_bw = false;

        let t0 = Instant::now();
        for _ in 0..iters {
            ring_s.push_subframe(black_box(&base_stereo));
        }
        let snap_s_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            ring_a.push_subframe(black_box(&base_stereo));
        }
        let snap_a_ns = t1.elapsed().as_nanos() as f64 / iters as f64;

        let mut nt_pos = 0usize;
        let t2 = Instant::now();
        for _ in 0..iters {
            let dst_ptr = unsafe { (ring_a.buf.as_mut_ptr() as *mut i16).add(nt_pos) };
            unsafe { quantize_f32_to_i16_240_avx2_nt(black_box(&base_stereo), dst_ptr) };
            nt_pos += crate::SUBFRAME_STEREO_SAMPLES;
            if nt_pos >= SNAPSHOT_RING_SAMPLES {
                nt_pos = 0;
            }
        }
        let snap_nt_ns = t2.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "c9_bench snapshot_push      : scalar={snap_s_ns:6.1} ns | avx2_aln={snap_a_ns:6.1} ns | avx2_nt={snap_nt_ns:6.1} ns | speedup={:.2}x",
            snap_s_ns / snap_a_ns
        );
    }

    #[test]
    #[ignore]
    fn bench_c10_speed_dsp() {
        use std::hint::black_box;
        use std::time::Instant;


        let mut in_stereo = [0.0f32; 240];
        let mut hot_stereo = [0.0f32; 240];
        for i in 0..120 {
            let t = i as f32 * 0.07;
            in_stereo[i * 2] = (t.sin() * 0.55) + ((t * 2.3).cos() * 0.12);
            in_stereo[i * 2 + 1] = (t.cos() * 0.55) - ((t * 1.7).sin() * 0.12);
            hot_stereo[i * 2] = t.sin() * 1.15;
            hot_stereo[i * 2 + 1] = t.cos() * 1.15;
        }

        fn bench(iters: u32, mut f: impl FnMut()) -> f64 {
            let mut runs = [0.0f64; 3];
            for r in &mut runs {
                let t0 = Instant::now();
                for _ in 0..iters {
                    f();
                }
                *r = t0.elapsed().as_nanos() as f64 / iters as f64;
            }
            runs.sort_by(|a, b| a.total_cmp(b));
            runs[1]
        }

        // S1: sinc resampler scalar vs dispatched
        let mut res_s = ClockDriftResampler::new();
        #[cfg(target_arch = "x86_64")]
        {
            res_s.has_avx512f_fma = false;
            res_s.has_avx2_fma = false;
        }
        res_s.ratio = 1.0005;
        let mut out_s = [0.0f32; 256];
        // True pre-C10 ARM64 scalar path (push_history_pair + serial 20-tap dot product)
        let mut hist_l_ref = [0.0f32; SINC_TAPS];
        let mut hist_r_ref = [0.0f32; SINC_TAPS];
        let mut phase_ref = 0.0f64;
        let table_ref = sinc_table();
        let sinc_old_arm64 = bench(20_000, || {
            let mut in_i = 0usize;
            let mut out_i = 0usize;
            while in_i < 120 && out_i < 128 {
                while phase_ref < 1.0 && out_i < 128 {
                    let frac = (phase_ref as f32).clamp(0.0, 1.0);
                    let scaled = frac * (SINC_PHASES as f32);
                    let idx = (scaled as usize).min(SINC_PHASES - 1);
                    let alpha = scaled - (idx as f32);
                    let om = 1.0 - alpha;
                    let r0 = &table_ref[idx];
                    let r1 = &table_ref[idx + 1];
                    let mut al = 0.0f32;
                    let mut ar = 0.0f32;
                    for k in 0..SINC_TAPS {
                        let w = r0[k] * om + r1[k] * alpha;
                        al += hist_l_ref[k] * w;
                        ar += hist_r_ref[k] * w;
                    }
                    out_s[out_i * 2] = al;
                    out_s[out_i * 2 + 1] = ar;
                    out_i += 1;
                    phase_ref += 1.0005;
                }
                while phase_ref >= 1.0 && in_i < 120 {
                    hist_l_ref.copy_within(1..SINC_TAPS, 0);
                    hist_r_ref.copy_within(1..SINC_TAPS, 0);
                    hist_l_ref[SINC_TAPS - 1] = in_stereo[in_i * 2];
                    hist_r_ref[SINC_TAPS - 1] = in_stereo[in_i * 2 + 1];
                    in_i += 1;
                    phase_ref -= 1.0;
                }
            }
            black_box(out_i);
        });
        eprintln!("C10_BENCH sinc_old_arm64_ref    : {sinc_old_arm64:8.1} ns");

        let sinc_s = bench(20_000, || {
            let n = res_s.process(black_box(&in_stereo), black_box(&mut out_s));
            black_box(n);
        });

        let mut res_d = ClockDriftResampler::new();
        res_d.ratio = 1.0005;
        let sinc_d = bench(20_000, || {
            let n = res_d.process(black_box(&in_stereo), black_box(&mut out_s));
            black_box(n);
        });

        // S3: soft_limit_post_resample quiet & hot
        let mut qbuf = in_stereo;
        let sl_quiet = bench(200_000, || {
            soft_limit_post_resample(black_box(&mut qbuf));
        });
        let mut hbuf = hot_stereo;
        let sl_hot = bench(200_000, || {
            hbuf.copy_from_slice(&hot_stereo);
            soft_limit_post_resample(black_box(&mut hbuf));
        });

        // S3: AudioSnapshotRing portable scalar
        let mut ring_s = AudioSnapshotRing::new();
        #[cfg(target_arch = "x86_64")]
        {
            ring_s.has_avx512f_dq_bw = false;
            ring_s.has_avx2 = false;
        }
        let snap_s = bench(200_000, || {
            ring_s.push_subframe(black_box(&in_stereo));
        });

        // S5: TruePeakLimiter scalar quiet (unity) & hot (+6 dB)
        let mut lim_q = TruePeakLimiter::new(0.0);
        #[cfg(target_arch = "x86_64")]
        {
            lim_q.has_avx512f_dq_fma = false;
            lim_q.has_avx2_fma = false;
        }
        let mut lqbuf = in_stereo;
        let lim_sq = bench(100_000, || {
            lqbuf.copy_from_slice(&in_stereo);
            lim_q.process_in_place(black_box(&mut lqbuf));
        });

        let mut lim_h = TruePeakLimiter::new(6.0);
        #[cfg(target_arch = "x86_64")]
        {
            lim_h.has_avx512f_dq_fma = false;
            lim_h.has_avx2_fma = false;
        }
        let mut lhbuf = in_stereo;
        let lim_sh = bench(100_000, || {
            lhbuf.copy_from_slice(&in_stereo);
            lim_h.process_in_place(black_box(&mut lhbuf));
        });

        eprintln!("C10_BENCH sinc_resampler_scalar : {sinc_s:8.1} ns");
        eprintln!("C10_BENCH sinc_resampler_simd   : {sinc_d:8.1} ns");
        eprintln!("C10_BENCH soft_limit_quiet      : {sl_quiet:8.1} ns");
        eprintln!("C10_BENCH soft_limit_hot        : {sl_hot:8.1} ns");
        eprintln!("C10_BENCH snapshot_push_scalar  : {snap_s:8.1} ns");
        eprintln!("C10_BENCH limiter_scalar_quiet  : {lim_sq:8.1} ns");
        eprintln!("C10_BENCH limiter_scalar_hot    : {lim_sh:8.1} ns");
    }


    #[test]
    fn c10_s1_sinc_scalar_vs_simd_parity() {
        let mut in_stereo = [0.0f32; 480];
        for i in 0..240 {
            let t = i as f32 * 0.07;
            in_stereo[i * 2] = (t.sin() * 0.6) + ((t * 2.3).cos() * 0.15);
            in_stereo[i * 2 + 1] = (t.cos() * 0.6) - ((t * 1.7).sin() * 0.15);
        }
        for &ratio in &[1.0, 1.0005, 0.9993, 44_100.0 / 48_000.0] {
            let mut r_scalar = ClockDriftResampler::new();
            #[cfg(target_arch = "x86_64")]
            {
                r_scalar.has_avx512f_fma = false;
                r_scalar.has_avx2_fma = false;
            }
            #[cfg(target_arch = "aarch64")]
            {
                r_scalar.force_scalar_neon = true;
            }
            let mut r_simd = ClockDriftResampler::new();
            r_scalar.ratio = ratio;
            r_simd.ratio = ratio;

            let mut out_s = [0.0f32; 512];
            let mut out_d = [0.0f32; 512];
            let ns = r_scalar.process(&in_stereo, &mut out_s);
            let nd = r_simd.process(&in_stereo, &mut out_d);
            assert_eq!(ns, nd, "frame count mismatch at ratio={ratio}");
            for i in 0..ns * 2 {
                let diff = (out_s[i] - out_d[i]).abs();
                assert!(
                    diff <= 1.0e-6,
                    "S1 process mismatch at ratio={ratio} i={i}: scalar={} simd={} diff={diff}",
                    out_s[i],
                    out_d[i]
                );
            }

            // Also verify process_from_ring parity
            let ring_s = BurstDecouplerRing::new();
            let ring_d = BurstDecouplerRing::new();
            ring_s.push_samples(&in_stereo);
            ring_d.push_samples(&in_stereo);
            let mut rng_s = 0x1234_5678u32;
            let mut rng_d = 0x1234_5678u32;
            let mut rout_s = [0.0f32; 240];
            let mut rout_d = [0.0f32; 240];
            r_scalar.process_from_ring(&ring_s, &mut rng_s, &mut rout_s);
            r_simd.process_from_ring(&ring_d, &mut rng_d, &mut rout_d);
            for i in 0..240 {
                let diff = (rout_s[i] - rout_d[i]).abs();
                assert!(
                    diff <= 1.0e-6,
                    "S1 process_from_ring mismatch at ratio={ratio} i={i}: scalar={} simd={} diff={diff}",
                    rout_s[i],
                    rout_d[i]
                );
            }
        }
    }

    #[test]
    fn c10_s3_soft_limit_post_resample_parity_and_edges() {
        // Quiet buffer: bit-transparent including -0.0 and exact 0.988
        let quiet = [0.0f32, -0.0, 0.5, -0.5, 0.988, -0.988, 0.12345, -0.9879999,
                     0.0, 0.1, -0.2, 0.3, -0.4, 0.5, -0.6, 0.988, -0.988];
        let mut q_s = quiet;
        let mut q_d = quiet;
        soft_limit_post_resample_scalar(&mut q_s);
        soft_limit_post_resample(&mut q_d);
        for i in 0..quiet.len() {
            assert_eq!(q_s[i].to_bits(), quiet[i].to_bits());
            assert_eq!(q_d[i].to_bits(), quiet[i].to_bits());
        }

        // Hot + non-finite buffer across lengths 7, 15, 17, 240
        for &len in &[7usize, 15, 17, 240] {
            let mut base = vec![0.0f32; len];
            for (i, v) in base.iter_mut().enumerate() {
                *v = match i % 11 {
                    0 => f32::NAN,
                    1 => f32::INFINITY,
                    2 => f32::NEG_INFINITY,
                    3 => 1.5,
                    4 => -1.5,
                    5 => 0.988,
                    6 => -0.988,
                    7 => 0.989,
                    8 => -0.989,
                    9 => -0.0,
                    _ => ((i as f32) * 0.13).sin() * 1.25,
                };
            }
            let mut out_s = base.clone();
            let mut out_d = base.clone();
            soft_limit_post_resample_scalar(&mut out_s);
            soft_limit_post_resample(&mut out_d);
            for i in 0..len {
                assert!(out_s[i].is_finite() && out_d[i].is_finite(), "non-finite at len={len} i={i}");
                assert!(out_s[i].abs() <= 0.999 && out_d[i].abs() <= 0.999);
                let diff = (out_s[i] - out_d[i]).abs();
                assert!(diff <= 1.0e-6, "mismatch at len={len} i={i}: s={} d={}", out_s[i], out_d[i]);
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut out_a2 = base.clone();
                unsafe { soft_limit_post_resample_avx2(&mut out_a2) };
                for i in 0..len {
                    assert!((out_s[i] - out_a2[i]).abs() <= 1.0e-6);
                }
            }
        }
    }

    #[test]
    fn w8_5_soft_limit_post_resample_bit_exact_and_edges() {
        // Empty slice must not panic or touch anything
        let mut empty: [f32; 0] = [];
        soft_limit_post_resample_scalar(&mut empty);
        soft_limit_post_resample(&mut empty);

        // Exhaustive boundary and odd lengths (including every length in 16..=65 for 4x unrolled SIMD tails)
        let mut lengths = vec![1usize, 7, 8, 9, 15, 240, 241];
        lengths.extend(16usize..=65);
        let subnormal = f32::from_bits(1);
        let neg_subnormal = f32::from_bits(0x8000_0001);
        let qnan_neg = f32::from_bits(0xFFC0_0001);
        let snan_bits = f32::from_bits(0x7F80_0001);
        let just_under = 0.988_f32;
        let just_over = f32::from_bits(0.988_f32.to_bits() + 1);

        for &len in &lengths {
            // 1. Clean buffer: strictly bit-exact across all values <= 0.988
            let clean: Vec<f32> = (0..len)
                .map(|i| match i % 10 {
                    0 => 0.0,
                    1 => -0.0,
                    2 => just_under,
                    3 => -just_under,
                    4 => subnormal,
                    5 => neg_subnormal,
                    6 => 0.5,
                    7 => -0.5,
                    8 => f32::from_bits(just_under.to_bits() - 1),
                    _ => -f32::from_bits(just_under.to_bits() - 1),
                })
                .collect();
            let mut c_s = clean.clone();
            let mut c_d = clean.clone();
            soft_limit_post_resample_scalar(&mut c_s);
            soft_limit_post_resample(&mut c_d);
            for i in 0..len {
                assert_eq!(c_s[i].to_bits(), clean[i].to_bits(), "scalar clean len={len} i={i}");
                assert_eq!(c_d[i].to_bits(), clean[i].to_bits(), "dispatch clean len={len} i={i}");
            }

            // 2. Mixed clean + hot + negative + NaN/Inf
            let mixed: Vec<f32> = (0..len)
                .map(|i| match i % 14 {
                    0 => just_over,
                    1 => -just_over,
                    2 => 1.0,
                    3 => -1.0,
                    4 => 1.5,
                    5 => -1.5,
                    6 => f32::NAN,
                    7 => qnan_neg,
                    8 => snan_bits,
                    9 => f32::INFINITY,
                    10 => f32::NEG_INFINITY,
                    11 => -0.0,
                    12 => just_under,
                    _ => -just_under,
                })
                .collect();
            let mut m_s = mixed.clone();
            let mut m_d = mixed.clone();
            soft_limit_post_resample_scalar(&mut m_s);
            soft_limit_post_resample(&mut m_d);
            for i in 0..len {
                let x = mixed[i];
                if x.is_finite() && x.abs() <= just_under {
                    // Clean lanes remain strictly bit-exact even when other lanes are hot
                    assert_eq!(m_s[i].to_bits(), x.to_bits(), "scalar clean-in-mixed len={len} i={i}");
                    assert_eq!(m_d[i].to_bits(), x.to_bits(), "dispatch clean-in-mixed len={len} i={i}");
                } else if !x.is_finite() {
                    assert_eq!(m_s[i].to_bits(), 0.0f32.to_bits(), "scalar non-finite len={len} i={i}");
                    assert_eq!(m_d[i].to_bits(), 0.0f32.to_bits(), "dispatch non-finite len={len} i={i}");
                } else {
                    assert!(m_s[i].is_finite() && m_d[i].is_finite());
                    assert!(m_s[i].abs() <= 0.999 && m_d[i].abs() <= 0.999);
                    assert_eq!(m_s[i].is_sign_negative(), x.is_sign_negative());
                    assert_eq!(m_d[i].is_sign_negative(), x.is_sign_negative());
                    assert!((m_s[i] - m_d[i]).abs() <= 1.0e-6, "mismatch len={len} i={i}: {} vs {}", m_s[i], m_d[i]);
                }
            }

            #[cfg(target_arch = "x86_64")]
            {
                if len >= 8 && std::arch::is_x86_feature_detected!("avx2") {
                    let mut m_a2 = mixed.clone();
                    unsafe { soft_limit_post_resample_avx2(&mut m_a2) };
                    for i in 0..len {
                        let x = mixed[i];
                        if x.is_finite() && x.abs() <= just_under {
                            assert_eq!(m_a2[i].to_bits(), x.to_bits(), "avx2 clean-in-mixed len={len} i={i}");
                        } else if !x.is_finite() {
                            assert_eq!(m_a2[i].to_bits(), 0.0_f32.to_bits(), "avx2 non-finite len={len} i={i}");
                        } else {
                            assert!(m_a2[i].is_finite());
                            assert!((m_s[i] - m_a2[i]).abs() <= 1.0e-6);
                        }
                    }
                }
                if len >= 16 && std::arch::is_x86_feature_detected!("avx512f") {
                    let mut m_a5 = mixed.clone();
                    unsafe { soft_limit_post_resample_avx512f(&mut m_a5) };
                    for i in 0..len {
                        let x = mixed[i];
                        if x.is_finite() && x.abs() <= just_under {
                            assert_eq!(m_a5[i].to_bits(), x.to_bits(), "avx512f clean-in-mixed len={len} i={i}");
                        } else if !x.is_finite() {
                            assert_eq!(m_a5[i].to_bits(), 0.0_f32.to_bits(), "avx512f non-finite len={len} i={i}");
                        } else {
                            assert!(m_a5[i].is_finite());
                            assert!((m_s[i] - m_a5[i]).abs() <= 1.0e-6);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn c10_s3_snapshot_ring_scalar_vs_simd_exact() {
        let mut src = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, v) in src.iter_mut().enumerate() {
            *v = match i % 13 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => f32::NEG_INFINITY,
                3 => 1.5,
                4 => -1.5,
                5 => 1.0,
                6 => -1.0,
                7 => -0.0,
                _ => ((i as f32) * 0.11).sin() * 0.95,
            };
        }
        let mut ring_s = AudioSnapshotRing::new();
        #[cfg(target_arch = "x86_64")]
        {
            ring_s.has_avx512f_dq_bw = false;
            ring_s.has_avx2 = false;
        }
        let mut ring_d = AudioSnapshotRing::new();
        ring_s.push_subframe(&src);
        ring_d.push_subframe(&src);
        assert_eq!(
            &ring_s.as_i16_slice()[..crate::SUBFRAME_STEREO_SAMPLES],
            &ring_d.as_i16_slice()[..crate::SUBFRAME_STEREO_SAMPLES]
        );
    }

    #[test]
    fn c10_s5_limiter_scalar_vs_simd_parity_and_nan() {
        let mut base = [0.0f32; 240];
        for i in 0..120 {
            let t = i as f32 * 0.08;
            base[i * 2] = t.sin() * 0.65;
            base[i * 2 + 1] = t.cos() * 0.65;
        }
        let mut glitch = base;
        glitch[10] = f32::NAN;
        glitch[11] = f32::INFINITY;
        glitch[40] = f32::NEG_INFINITY;
        glitch[41] = 1.0e9;

        for &gain_db in &[0.0f32, -3.0, 6.0] {
            for &buf in &[&base, &glitch] {
                let mut ls = TruePeakLimiter::new(gain_db);
                #[cfg(target_arch = "x86_64")]
                {
                    ls.has_avx512f_dq_fma = false;
                    ls.has_avx2_fma = false;
                }
                let mut ld = TruePeakLimiter::new(gain_db);
                let mut out_s = *buf;
                let mut out_d = *buf;
                ls.process_in_place(&mut out_s);
                ld.process_in_place(&mut out_d);
                for i in 0..240 {
                    assert!(out_s[i].is_finite() && out_d[i].is_finite());
                    let diff = (out_s[i] - out_d[i]).abs();
                    assert!(
                        diff <= 1.0e-5,
                        "limiter mismatch gain={gain_db} i={i}: s={} d={} diff={diff}",
                        out_s[i],
                        out_d[i]
                    );
                }
                assert!((ls.envelope - ld.envelope).abs() <= 1.0e-5 * (1.0 + ld.envelope.abs()));
            }
        }
    }


    #[test]
    fn proto_01_vu_peak_avx512_240_preserves_finite_peak_on_all_nan_lane() {
        // Case 1: all loads into a3 lane 0 (offsets 48, 112, 176) are NaN, while a2 lane 0 has 0.90.
        let mut buf = [0.0f32; 240];
        buf[32] = 0.90;
        buf[48] = f32::NAN;
        buf[112] = f32::NAN;
        buf[176] = f32::NAN;
        assert_eq!(
            unpack_vu_lr(vu_peak_lr_packed(&buf)),
            (90, 0),
            "all-NaN a3 lane must not clobber finite peak in a2"
        );
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512dq")
        {
            assert_eq!(
                unpack_vu_lr(unsafe { vu_peak_lr_packed_avx512(&buf) }),
                (90, 0),
                "vu_peak_lr_packed_avx512 len==240 branch must preserve finite peak"
            );
        }

        // Case 2: all 15 loads of SIMD lane 8 (indices 8, 24, ..., 232) are NaN, while lane 0 has 0.85.
        let mut buf_lane8 = [0.0f32; 240];
        buf_lane8[0] = 0.85;
        let mut idx = 8usize;
        while idx < 240 {
            buf_lane8[idx] = f32::NAN;
            idx += 16;
        }
        assert_eq!(
            unpack_vu_lr(vu_peak_lr_packed(&buf_lane8)),
            (85, 0),
            "all-NaN SIMD lane 8 must not poison horizontal reduction against lane 0"
        );

        // Case 3: mixed NaN + +/-Inf + finite peak (must match vu_peak_lr_filtered_cold).
        let mut buf_mixed = [0.0f32; 240];
        buf_mixed[32] = -0.72;
        buf_mixed[33] = 0.64;
        buf_mixed[48] = f32::NAN;
        buf_mixed[112] = f32::NAN;
        buf_mixed[176] = f32::NAN;
        buf_mixed[64] = f32::INFINITY;
        buf_mixed[65] = f32::NEG_INFINITY;
        let (lb, rb) = vu_peak_lr_filtered_cold(&buf_mixed);
        let expected = (
            (f32::from_bits(lb).min(1.0) * 100.0).round() as u8,
            (f32::from_bits(rb).min(1.0) * 100.0).round() as u8,
        );
        assert_eq!(expected, (72, 64));
        assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&buf_mixed)), expected);
    }

    #[test]
    fn test_true_peak_limiter_unity_below_knee_bit_exact_vs_scalar() {
        for &gain_db in &[0.0f32, -3.0, -60.0] {
            let mut lim_simd = TruePeakLimiter::new(gain_db);
            let mut lim_scalar = TruePeakLimiter::new(gain_db);
            #[cfg(target_arch = "x86_64")]
            {
                lim_scalar.has_avx512f_dq_fma = false;
                lim_scalar.has_avx2_fma = false;
            }

            // Cover silence, denormal boundary, normal below-knee sine, and odd-length tail.
            let blocks: Vec<Vec<f32>> = vec![
                vec![0.0f32; 240],
                (0..240).map(|i| ((i as f32) * 0.13).sin() * 0.45).collect(),
                (0..240).map(|i| ((i as f32) * 0.27).cos() * 0.85).collect(),
                (0..241).map(|i| ((i as f32) * 0.19).sin() * 0.30).collect(),
            ];

            for (b_idx, block) in blocks.iter().enumerate() {
                let mut b_simd = block.clone();
                let mut b_sc = block.clone();
                lim_simd.process_in_place(&mut b_simd);
                lim_scalar.process_in_place(&mut b_sc);
                for (i, (&a, &b)) in b_simd.iter().zip(b_sc.iter()).enumerate() {
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "TruePeakLimiter below-knee mismatch (gain={gain_db}dB, blk={b_idx}, i={i}): simd={a}, scalar={b}"
                    );
                }
                assert_eq!(
                    lim_simd.envelope.to_bits(),
                    lim_scalar.envelope.to_bits(),
                    "TruePeakLimiter envelope mismatch (gain={gain_db}dB, blk={b_idx})"
                );
            }
        }
    }

    #[test]
    fn test_p3_export_wav_bulk_copy_and_dither_bit_exact_parity() {
        // Verify export_wav matches byte-by-byte i16::to_le_bytes on empty, partial, and full-scale extremes.
        let mut ring = AudioSnapshotRing::new();
        let mut wav = Vec::new();
        ring.export_wav(&mut wav);
        assert_eq!(wav.len(), 44);

        let mut subframe = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        subframe[0] = 1.0;
        subframe[1] = -1.0;
        subframe[2] = f32::NAN;
        subframe[3] = f32::INFINITY;
        subframe[4] = f32::NEG_INFINITY;
        for (i, sample) in subframe.iter_mut().enumerate().skip(5) {
            *sample = ((i as f32) / 120.0) - 1.0;
        }
        ring.push_subframe(&subframe);
        ring.export_wav(&mut wav);
        assert_eq!(wav.len(), 44 + crate::SUBFRAME_STEREO_SAMPLES * 2);

        let expected_samples = &ring.as_i16_slice()[..ring.len_samples()];
        let mut ref_bytes = Vec::with_capacity(expected_samples.len() * 2);
        for &s in expected_samples {
            ref_bytes.extend_from_slice(&s.to_le_bytes());
        }
        assert_eq!(&wav[44..], ref_bytes.as_slice());

        // Verify inject_bluetooth_keepalive_dither across empty, odd, and subframe lengths.
        for &len in &[0usize, 1, 7, 16, 240] {
            let mut rng_fast = 0x1234_5678u32;
            let mut out_fast = vec![0.0f32; len];
            inject_bluetooth_keepalive_dither(&mut out_fast, &mut rng_fast);

            let mut rng_ref = 0x1234_5678u32;
            let mut out_ref = vec![0.0f32; len];
            for s in &mut out_ref {
                let mut x = rng_ref;
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                rng_ref = x.max(1);
                let r1 = ((x & 0xFFFF) as f32 / 65535.0) - 0.5;
                let r2 = (((x >> 16) & 0xFFFF) as f32 / 65535.0) - 0.5;
                *s = (r1 + r2) * 0.000_031_62;
            }
            assert_eq!(rng_fast, rng_ref);
            for (a, b) in out_fast.iter().zip(out_ref.iter()) {
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }
    }

    #[test]
    fn test_p8_opt_01_process_bit_exact_parity() {
        // Reference scalar implementation of ClockDriftResampler::process using
        // uncapped needed_input_frames + zero-init planar buffers + resample_window_scalar.
        fn ref_process(r: &mut ClockDriftResampler, in_stereo: &[f32], out_stereo: &mut [f32]) -> usize {
            if r.unity_hist_dirty {
                r.flush_unity_hist_to_planar();
            }
            r.sanitize_phase_and_ratio();
            let in_frames = in_stereo.len() / 2;
            let max_out_frames = out_stereo.len() / 2;
            let mut in_idx = 0usize;
            let mut out_idx = 0usize;
            let default_table = sinc_table();
            if in_frames > 0 && max_out_frames > 0 {
                const CHUNK: usize = 256;
                let mut buf_l = [0.0f32; SINC_TAPS + CHUNK];
                let mut buf_r = [0.0f32; SINC_TAPS + CHUNK];
                while in_idx < in_frames && out_idx < max_out_frames {
                    let rem_in = in_frames - in_idx;
                    let rem_out = max_out_frames - out_idx;
                    let max_shifts = r.needed_input_frames(rem_out);
                    let chunk = rem_in.min(max_shifts).min(CHUNK);
                    buf_l[..SINC_TAPS].copy_from_slice(&r.hist_l);
                    buf_r[..SINC_TAPS].copy_from_slice(&r.hist_r);
                    for k in 0..chunk {
                        let (fl, fr) = r.filter_input_pair(
                            in_stereo[(in_idx + k) * 2],
                            in_stereo[(in_idx + k) * 2 + 1],
                        );
                        buf_l[SINC_TAPS + k] = fl;
                        buf_r[SINC_TAPS + k] = fr;
                    }
                    let table = r.custom_sinc.as_deref().unwrap_or(default_table);
                    let out_slice = &mut out_stereo[out_idx * 2..(out_idx + rem_out) * 2];
                    let (consumed, produced) = {
                        #[cfg(target_arch = "x86_64")]
                        {
                            if r.has_avx2_fma {
                                unsafe {
                                    resample_window_avx2_fma(
                                        buf_l.as_ptr(),
                                        buf_r.as_ptr(),
                                        chunk,
                                        out_slice,
                                        &mut r.phase,
                                        r.ratio,
                                        table,
                                    )
                                }
                            } else if r.has_avx512f_fma {
                                unsafe {
                                    resample_window_avx512_fma(
                                        buf_l.as_ptr(),
                                        buf_r.as_ptr(),
                                        chunk,
                                        out_slice,
                                        &mut r.phase,
                                        r.ratio,
                                        table,
                                    )
                                }
                            } else {
                                resample_window_scalar(
                                    &buf_l,
                                    &buf_r,
                                    chunk,
                                    out_slice,
                                    &mut r.phase,
                                    r.ratio,
                                    table,
                                )
                            }
                        }
                        #[cfg(not(target_arch = "x86_64"))]
                        {
                            resample_window_scalar(
                                &buf_l,
                                &buf_r,
                                chunk,
                                out_slice,
                                &mut r.phase,
                                r.ratio,
                                table,
                            )
                        }
                    };
                    r.hist_l.copy_from_slice(&buf_l[consumed..consumed + SINC_TAPS]);
                    r.hist_r.copy_from_slice(&buf_r[consumed..consumed + SINC_TAPS]);
                    in_idx += consumed;
                    out_idx += produced;
                    if consumed == 0 && produced == 0 {
                        break;
                    }
                }
            }
            out_idx
        }

        let mut raw_120 = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for i in 0..crate::SUBFRAME_FRAMES {
            let t = i as f32 / 48_000.0;
            raw_120[i * 2] = 0.65 * (std::f32::consts::TAU * 440.0 * t).sin();
            raw_120[i * 2 + 1] = 0.55 * (std::f32::consts::TAU * 1320.0 * t).cos();
        }

        let mut dirty_120 = raw_120;
        dirty_120[0] = f32::NAN;
        dirty_120[1] = f32::INFINITY;
        dirty_120[2] = f32::NEG_INFINITY;
        dirty_120[3] = 2.0e6;
        dirty_120[4] = -2.0e6;
        dirty_120[5] = -0.0;
        dirty_120[238] = f32::NAN;
        dirty_120[239] = 5.0e6;

        // 1. Unity (1.0), drifting (1.0 +/- 0.002), and NaN/Inf with large output buffer [0.0; 4096].
        for &ratio in &[1.0f64, 1.002, 0.998] {
            for (tag, inp) in [("clean", &raw_120), ("dirty", &dirty_120)] {
                let mut fast = ClockDriftResampler::new();
                let mut ref_r = ClockDriftResampler::new();
                fast.ratio = ratio;
                ref_r.ratio = ratio;
                for block in 0..4 {
                    let mut out_fast = [0.0f32; 4096];
                    let mut out_ref = [0.0f32; 4096];
                    let n_fast = fast.process(inp, &mut out_fast);
                    let n_ref = ref_process(&mut ref_r, inp, &mut out_ref);
                    assert_eq!(n_fast, n_ref, "frame count mismatch ratio={ratio} {tag} block={block}");
                    for i in 0..n_fast * 2 {
                        assert_eq!(
                            out_fast[i].to_bits(),
                            out_ref[i].to_bits(),
                            "bit mismatch ratio={ratio} {tag} block={block} sample={i}: {} vs {}",
                            out_fast[i],
                            out_ref[i]
                        );
                    }
                    assert_eq!(fast.phase.to_bits(), ref_r.phase.to_bits());
                }
            }
        }

        // 2. Downsampling (48k -> 44.1k, aa_active = true) with large output buffer [0.0; 4096].
        {
            let mut fast = ClockDriftResampler::new();
            let mut ref_r = ClockDriftResampler::new();
            fast.set_sample_rates(48_000, 44_100);
            ref_r.set_sample_rates(48_000, 44_100);
            assert!(fast.aa_active);
            // Force identical scalar AA path for bit-exact comparison if FMA differs by 1 ULP vs scalar ref_process.
            #[cfg(target_arch = "x86_64")]
            {
                fast.has_fma = false;
                ref_r.has_fma = false;
            }
            for block in 0..4 {
                let inp = if block == 2 { &dirty_120 } else { &raw_120 };
                let mut out_fast = [0.0f32; 4096];
                let mut out_ref = [0.0f32; 4096];
                let n_fast = fast.process(inp, &mut out_fast);
                let n_ref = ref_process(&mut ref_r, inp, &mut out_ref);
                assert_eq!(n_fast, n_ref, "44.1k frame count mismatch block={block}");
                for i in 0..n_fast * 2 {
                    assert_eq!(
                        out_fast[i].to_bits(),
                        out_ref[i].to_bits(),
                        "44.1k bit mismatch block={block} sample={i}"
                    );
                }
            }
        }

        // 3. Short/odd output lengths (1..=32 frames) across unity (both clean & dirty) and drifting.
        for &ratio in &[1.0f64, 1.002, 0.998] {
            let mut fast = ClockDriftResampler::new();
            let mut ref_r = ClockDriftResampler::new();
            fast.ratio = ratio;
            ref_r.ratio = ratio;
            for out_frames in 1..=32usize {
                let inp = if out_frames % 3 == 0 { &dirty_120 } else { &raw_120 };
                let mut out_fast = vec![0.0f32; out_frames * 2];
                let mut out_ref = vec![0.0f32; out_frames * 2];
                let n_fast = fast.process(inp, &mut out_fast);
                let n_ref = ref_process(&mut ref_r, inp, &mut out_ref);
                assert_eq!(n_fast, n_ref, "short len={out_frames} ratio={ratio} count mismatch");
                for i in 0..n_fast * 2 {
                    assert_eq!(
                        out_fast[i].to_bits(),
                        out_ref[i].to_bits(),
                        "short len={out_frames} ratio={ratio} sample={i}: {} vs {}",
                        out_fast[i],
                        out_ref[i]
                    );
                }
            }
        }

        // 4. Verify needed_input_frames_capped matches needed_input_frames(n).min(limit).
        let mut r = ClockDriftResampler::new();
        for &ratio in &[0.5f64, 0.998, 1.0, 1.002, 48_000.0 / 44_100.0, 2.0] {
            r.ratio = ratio;
            for &phase in &[0.0f64, 0.25, 0.75, 0.999999] {
                r.phase = phase;
                for &out_f in &[0usize, 1, 2, 15, 120, 256, 2048] {
                    for &lim in &[0usize, 1, 2, 10, 120, 256] {
                        assert_eq!(
                            r.needed_input_frames_capped(out_f, lim),
                            r.needed_input_frames(out_f).min(lim),
                            "capped mismatch ratio={ratio} phase={phase} out_f={out_f} lim={lim}"
                        );
                    }
                }
            }
        }
    }


    #[test]
    fn test_p10_process_pull_unity_flushes_dirty_hist_for_trailing_frame() {
        let mut r_simd = ClockDriftResampler::new();
        let mut r_ref = ClockDriftResampler::new();
        let mut input = vec![0.0f32; 64 * 2];
        for i in 0..64 {
            input[i * 2] = ((i as f32) * 0.13).sin() * 0.7;
            input[i * 2 + 1] = ((i as f32) * 0.21).cos() * 0.6;
        }
        let mut out_simd = vec![0.0f32; 65 * 2];
        let mut out_ref = vec![0.0f32; 65 * 2];
        let n_simd = r_simd.process_pull(&input, &mut out_simd);
        let mut ref_written = 0usize;
        for f in 0..64 {
            let w = r_ref.process(&input[f * 2..(f + 1) * 2], &mut out_ref[ref_written * 2..]);
            ref_written += w;
        }
        let w_tail = r_ref.process_pull(&[], &mut out_ref[ref_written * 2..]);
        let n_ref = ref_written + w_tail;
        assert_eq!(n_simd, 65);
        assert_eq!(n_simd, n_ref);
        for i in 0..(n_simd * 2) {
            assert_eq!(
                out_simd[i].to_bits(),
                out_ref[i].to_bits(),
                "process_pull unity trailing frame mismatch at sample {}: simd={} ref={}",
                i,
                out_simd[i],
                out_ref[i]
            );
        }
        assert_eq!(r_simd.needed_input_frames_capped(120, usize::MAX), r_simd.needed_input_frames(120));
    }

    #[test]
    fn needed_input_frames_terminates_for_extreme_mutated_ratio_or_phase() {
        let mut r = ClockDriftResampler::new();
        r.ratio = 1e18;
        r.phase = 1e18;
        let n = r.needed_input_frames(120);
        assert!(n > 0 && n <= 64 * 121 + 64);
        let c = r.needed_input_frames_capped(120, 500);
        assert_eq!(c, 500);
        r.ratio = 1.0;
        r.phase = 1e18;
        let c2 = r.needed_input_frames_capped(120, usize::MAX);
        assert_eq!(c2, r.needed_input_frames(120));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_sinc_phase_index_bounds_any_finite() {
        let phase: f64 = kani::any();
        kani::assume(phase.is_finite());
        let (idx, alpha) = sinc_phase_index_alpha(phase);
        assert!(idx < SINC_PHASES);
        assert!(idx + 1 <= SINC_PHASES);
        assert!(alpha.is_finite());
        assert!(alpha >= 0.0 && alpha <= 1.0);
    }

    #[cfg(target_arch = "x86_64")]
    #[kani::proof]
    fn verify_sinc_phase_index_unit_equiv_and_bounds() {
        let phase: f64 = kani::any();
        kani::assume(phase.is_finite() && phase >= 0.0 && phase < 1.0);
        let (idx_u, alpha_u) = sinc_phase_index_alpha_unit(phase);
        let (idx_s, alpha_s) = sinc_phase_index_alpha(phase);
        assert!(idx_u < SINC_PHASES);
        assert!(idx_u + 1 <= SINC_PHASES);
        assert_eq!(idx_u, idx_s);
        assert_eq!(alpha_u.to_bits(), alpha_s.to_bits());
    }
}

