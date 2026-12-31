use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use crate::{SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

pub const RING_SLOTS: usize = 256; // 256 * 2.5ms = 640ms capacity (absorbs stock-OS Wi-Fi scan bursts)
const RING_MASK: usize = RING_SLOTS - 1;

pub const STATUS_EMPTY: u32 = 0;
pub const STATUS_PRIMARY_LOSSLESS: u32 = 1;
pub const STATUS_HEALED_BY_FEC: u32 = 2;
const STATUS_BUSY: u32 = 3;

const HISTORY_FRAMES: usize = 720; // 15.0ms pitch search window (down to 80Hz fundamental)
const HISTORY_STEREO_SAMPLES: usize = HISTORY_FRAMES * 2;
const CROSSFADE_FRAMES: usize = 32; // 0.66ms raised-cosine overlap-add crossfade
/// Tick-1 WSOLA onset splice length (0.08 ms): slope-predicted continuation
/// from the last played sample without smearing a 32-frame static-DC flatline.
const PLC_ONSET_SPLICE_FRAMES: usize = 4;
/// Precomputed raised-cosine weights `0.5 * (1 - cos(i * PI / 4))` for tick-1 onset splice.
const PLC_ONSET_COS_LUT: [f32; PLC_ONSET_SPLICE_FRAMES] = [0.0, 0.14644661, 0.5, 0.853_553_4];
/// Precomputed raised-cosine weights `0.5 * (1 - cos(i * PI / 31))` for consecutive PLC crossfade.
const PLC_CONSEC_COS_LUT: [f32; CROSSFADE_FRAMES] = [
    0.0, 0.00256534, 0.01023503, 0.02293037,
    0.04052109, 0.06282669, 0.08961828, 0.12062094,
    0.15551654, 0.19394701, 0.235_518, 0.27980292,
    0.32634737, 0.37467373, 0.424_286_1, 0.47467542,
    0.525_324_6, 0.575_713_9, 0.625_326_3, 0.67365263,
    0.720_197_1, 0.764_482, 0.806_053, 0.84448346,
    0.87937906, 0.91038172, 0.937_173_3, 0.959_478_9,
    0.977_069_6, 0.989_765, 0.997_434_7, 1.0,
];

/// Precomputed raised-cosine fade-in weights `0.5 * (1 - cos(i * PI / 32))` for RT boundary ramps.
const CROSSFADE_32_COS_UP_LUT: [f32; CROSSFADE_FRAMES] = [
    0.0, 0.0024076402, 0.009607375, 0.021529824,
    0.038060248, 0.059039384, 0.0842652, 0.11349478,
    0.14644662, 0.18280336, 0.2222149, 0.26430166,
    0.3086583, 0.35485768, 0.40245488, 0.45099142,
    0.5, 0.5490086, 0.59754515, 0.6451424,
    0.69134176, 0.7356984, 0.7777852, 0.8171966,
    0.8535534, 0.88650525, 0.9157348, 0.94096065,
    0.9619398, 0.9784702, 0.9903927, 0.99759233,
];
/// Precomputed raised-cosine fade-out weights `0.5 * (1 + cos(i * PI / 32))` for RT boundary ramps.
const CROSSFADE_32_COS_DOWN_LUT: [f32; CROSSFADE_FRAMES] = [
    1.0, 0.99759233, 0.9903926, 0.9784702,
    0.96193975, 0.94096065, 0.91573477, 0.88650525,
    0.8535534, 0.8171966, 0.77778506, 0.73569834,
    0.6913417, 0.6451423, 0.59754515, 0.54900855,
    0.49999997, 0.4509914, 0.40245485, 0.35485762,
    0.30865824, 0.2643016, 0.22221482, 0.18280336,
    0.14644662, 0.113494754, 0.08426517, 0.059039325,
    0.03806019, 0.021529824, 0.009607345, 0.0024076402,
];
const DECLICK_ONSET_FRAMES: usize = 8;
/// Precomputed raised-cosine onset weights `0.5 * (1 + cos(i * PI / 8))` for WSOLA declick.
const ONSET_8_COS_DOWN_LUT: [f32; DECLICK_ONSET_FRAMES] = [
    1.0, 0.96193975, 0.8535534, 0.6913417,
    0.49999997, 0.30865824, 0.14644662, 0.03806019,
];
const DC_SPLICE_FRAMES: usize = 48;
/// Precomputed raised-cosine splice weights `0.5 * (1 + cos(i * PI / 48))` for 1.0 ms DC declick.
const SPLICE_48_COS_DOWN_LUT: [f32; DC_SPLICE_FRAMES] = [
    1.0, 0.9989295, 0.9957224, 0.9903926,
    0.9829629, 0.9734651, 0.96193975, 0.9484364,
    0.9330127, 0.91573477, 0.89667666, 0.8759199,
    0.8535534, 0.8296729, 0.8043807, 0.77778506,
    0.75, 0.7211443, 0.6913417, 0.6607197,
    0.62940955, 0.59754515, 0.56526303, 0.53270155,
    0.49999997, 0.46729842, 0.43473685, 0.40245485,
    0.37059048, 0.33928022, 0.30865824, 0.27885568,
    0.24999997, 0.22221482, 0.19561929, 0.17032704,
    0.14644662, 0.12408006, 0.10332325, 0.08426517,
    0.066987306, 0.05156362, 0.03806019, 0.026534915,
    0.017037064, 0.009607345, 0.004277557, 0.0010705292,
];

/// Number of subframes of slack appended to `history_buf` so `append_to_history`
/// only compacts `1,200` floats once every 16 subframes instead of every call.
const HIST_SLACK_SLOTS: usize = 32;
const HISTORY_BUF_LEN: usize = HISTORY_STEREO_SAMPLES + HIST_SLACK_SLOTS * SUBFRAME_STEREO_SAMPLES;

/// Stereo-duplicated `PLC_CONSEC_COS_LUT` (`[w0, w0, w1, w1, ...]`) for direct
/// 16-lane AVX-512 loads without per-lane scalar scatter.
const PLC_CONSEC_COS_LUT_STEREO: [f32; CROSSFADE_FRAMES * 2] = {
    let mut out = [0.0f32; CROSSFADE_FRAMES * 2];
    let mut i = 0usize;
    while i < CROSSFADE_FRAMES {
        out[i * 2] = PLC_CONSEC_COS_LUT[i];
        out[i * 2 + 1] = PLC_CONSEC_COS_LUT[i];
        i += 1;
    }
    out
};
/// Linear correction applied when a lossy FEC reconstruction is followed by a
/// bit-exact primary frame. 8 frames = 0.17 ms at 48 kHz: long enough to hide
/// the accumulated ADPCM error, short enough to leave the transient intact.
const FEC_DECLICK_FRAMES: usize = 8;
/// Bounded spin-wait iterations when `pop_next` collides with an in-flight
/// `push_primary` (`STATUS_BUSY`) write (~200 ns).
const POP_BUSY_SPIN_LIMIT: usize = 64;

/// Precomputed raised-cosine crossfade weights for `sample_wsola_cycle`
/// (`xfade` in `4..=16`, `k` in `0..xfade`), eliminating per-sample `cos()` calls.
#[inline]
fn plc_xfade_cos_lut() -> &'static [[f32; 16]; 17] {
    static LUT: OnceLock<[[f32; 16]; 17]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [[0.0f32; 16]; 17];
        for (xfade, row) in table.iter_mut().enumerate().skip(4) {
            for (k, slot) in row.iter_mut().enumerate().take(xfade) {
                let alpha = (k as f32 + 0.5) / (xfade as f32);
                *slot = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
            }
        }
        table
    })
}

#[inline]
fn plc_xfade_cos_lut_stereo() -> &'static [[f32; 32]; 17] {
    static LUT: OnceLock<[[f32; 32]; 17]> = OnceLock::new();
    LUT.get_or_init(|| {
        let base = plc_xfade_cos_lut();
        let mut table = [[0.0f32; 32]; 17];
        for xfade in 4..=16 {
            for k in 0..xfade {
                let w = base[xfade][k];
                table[xfade][k * 2] = w;
                table[xfade][k * 2 + 1] = w;
            }
        }
        table
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn hsum256_ps(v: core::arch::x86_64::__m256) -> f32 {
    use core::arch::x86_64::*;
    let lo = _mm256_castps256_ps128(v);
    let hi = _mm256_extractf128_ps(v, 1);
    let sum4 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(sum4);
    let sum2 = _mm_add_ps(sum4, shuf);
    let shuf2 = _mm_movehl_ps(sum2, sum2);
    _mm_cvtss_f32(_mm_add_ss(sum2, shuf2))
}

#[inline]
fn eval_lag_direct_scalar(tmpl: &[f32; CROSSFADE_FRAMES * 2], cand: &[f32; CROSSFADE_FRAMES * 2]) -> f32 {
    let mut c0 = 0.0f32;
    let mut c1 = 0.0f32;
    let mut c2 = 0.0f32;
    let mut c3 = 0.0f32;
    let mut e0 = 0.0f32;
    let mut e1 = 0.0f32;
    let mut e2 = 0.0f32;
    let mut e3 = 0.0f32;
    let mut i = 0usize;
    while i < CROSSFADE_FRAMES * 2 {
        let t0 = tmpl[i];
        let t1 = tmpl[i + 1];
        let t2 = tmpl[i + 2];
        let t3 = tmpl[i + 3];
        let x0 = cand[i];
        let x1 = cand[i + 1];
        let x2 = cand[i + 2];
        let x3 = cand[i + 3];
        c0 += t0 * x0;
        c1 += t1 * x1;
        c2 += t2 * x2;
        c3 += t3 * x3;
        e0 += x0 * x0;
        e1 += x1 * x1;
        e2 += x2 * x2;
        e3 += x3 * x3;
        i += 4;
    }
    let corr = (c0 + c1) + (c2 + c3);
    let energy = ((e0 + e1) + (e2 + e3)) + 1e-6f32;
    (corr * corr.abs()) / energy
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn eval_lag_direct_avx2_fma(
    tmpl: &[f32; CROSSFADE_FRAMES * 2],
    cand: &[f32; CROSSFADE_FRAMES * 2],
) -> f32 {
    unsafe {
    use core::arch::x86_64::*;
    // Fixed 64 floats = 8 AVX2 vectors, unrolled 2x to saturate dual FMA ports.
    let tp = tmpl.as_ptr();
    let cp = cand.as_ptr();
    let mut c0 = _mm256_setzero_ps();
    let mut c1 = _mm256_setzero_ps();
    let mut e0 = _mm256_setzero_ps();
    let mut e1 = _mm256_setzero_ps();

    let mut i = 0usize;
    while i < CROSSFADE_FRAMES * 2 {
        let t0 = _mm256_loadu_ps(tp.add(i));
        let x0 = _mm256_loadu_ps(cp.add(i));
        let t1 = _mm256_loadu_ps(tp.add(i + 8));
        let x1 = _mm256_loadu_ps(cp.add(i + 8));
        c0 = _mm256_fmadd_ps(t0, x0, c0);
        e0 = _mm256_fmadd_ps(x0, x0, e0);
        c1 = _mm256_fmadd_ps(t1, x1, c1);
        e1 = _mm256_fmadd_ps(x1, x1, e1);
        i += 16;
    }
    let corr = hsum256_ps(_mm256_add_ps(c0, c1));
    let energy = hsum256_ps(_mm256_add_ps(e0, e1)) + 1e-6f32;
    (corr * corr.abs()) / energy
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn max_abs_f32_avx2(slice: &[f32]) -> f32 {
    unsafe {
    use core::arch::x86_64::*;
    let ptr = slice.as_ptr();
    let len = slice.len();
    let sign_mask = _mm256_set1_ps(-0.0);
    let mut vmax = _mm256_setzero_ps();
    let mut i = 0usize;
    while i + 8 <= len {
        let v = _mm256_andnot_ps(sign_mask, _mm256_loadu_ps(ptr.add(i)));
        vmax = _mm256_max_ps(vmax, v);
        i += 8;
    }
    let lo = _mm256_castps256_ps128(vmax);
    let hi = _mm256_extractf128_ps(vmax, 1);
    let m4 = _mm_max_ps(lo, hi);
    let m2 = _mm_max_ps(m4, _mm_movehdup_ps(m4));
    let mut best = _mm_cvtss_f32(_mm_max_ss(m2, _mm_movehl_ps(m2, m2)));
    while i < len {
        best = best.max((*ptr.add(i)).abs());
        i += 1;
    }
    best
    }
}



#[derive(Clone, Copy)]
struct CoarseCand {
    lag: usize,
    radius: usize,
    score: f32,
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_copy_f32_avx2(
    src: &[f32; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    unsafe {
        use core::arch::x86_64::*;
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        let vmin = _mm256_set1_ps(-1.0e6);
        let vmax = _mm256_set1_ps(1.0e6);
        let sign_mask = _mm256_set1_ps(-0.0);
        let vinf = _mm256_set1_ps(f32::INFINITY);
        // SUBFRAME_STEREO_SAMPLES == 240 == 30 * 8
        let mut i = 0usize;
        while i < SUBFRAME_STEREO_SAMPLES {
            let v = _mm256_loadu_ps(sp.add(i));
            let abs_v = _mm256_andnot_ps(sign_mask, v);
            let finite_mask = _mm256_cmp_ps(abs_v, vinf, _CMP_LT_OQ);
            let clamped = _mm256_min_ps(_mm256_max_ps(v, vmin), vmax);
            let clean = _mm256_and_ps(clamped, finite_mask);
            _mm256_storeu_ps(dp.add(i), clean);
            i += 8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
const SEQ_CPU_INIT: u8 = 0x80;
#[cfg(target_arch = "x86_64")]
const SEQ_CPU_AVX512F_DQ: u8 = 0x01;
#[cfg(target_arch = "x86_64")]
const SEQ_CPU_AVX2: u8 = 0x02;

#[cfg(target_arch = "x86_64")]
static SEQ_CPU_FLAGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn init_seq_cpu_flags() -> u8 {
    let mut flags = SEQ_CPU_INIT;
    if std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512dq")
    {
        flags |= SEQ_CPU_AVX512F_DQ;
    }
    if std::arch::is_x86_feature_detected!("avx2") {
        flags |= SEQ_CPU_AVX2;
    }
    SEQ_CPU_FLAGS.store(flags, std::sync::atomic::Ordering::Relaxed);
    flags
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn seq_cpu_flags() -> u8 {
    let f = SEQ_CPU_FLAGS.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 { f } else { init_seq_cpu_flags() }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn sanitize_in_place_f32_avx512(buf: &mut [f32; SUBFRAME_STEREO_SAMPLES]) {
    unsafe {
        use core::arch::x86_64::*;
        let p = buf.as_mut_ptr();
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);
        let abs_mask = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        // SUBFRAME_STEREO_SAMPLES = 240 = 7 * 32 + 16
        let mut i = 0usize;
        while i + 32 <= SUBFRAME_STEREO_SAMPLES {
            let v0 = _mm512_loadu_ps(p.add(i));
            let v1 = _mm512_loadu_ps(p.add(i + 16));
            let a0 = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(v0), abs_mask));
            let a1 = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(v1), abs_mask));
            let bad0 = _mm512_cmp_ps_mask(a0, pos_lim, _CMP_NLE_UQ);
            let bad1 = _mm512_cmp_ps_mask(a1, pos_lim, _CMP_NLE_UQ);
            if (bad0 | bad1) != 0 {
                if bad0 != 0 {
                    let c0 = _mm512_min_ps(_mm512_max_ps(v0, neg_lim), pos_lim);
                    let nf0 = _mm512_fpclass_ps_mask(v0, 0x99);
                    _mm512_storeu_ps(p.add(i), _mm512_maskz_mov_ps(!nf0, c0));
                }
                if bad1 != 0 {
                    let c1 = _mm512_min_ps(_mm512_max_ps(v1, neg_lim), pos_lim);
                    let nf1 = _mm512_fpclass_ps_mask(v1, 0x99);
                    _mm512_storeu_ps(p.add(i + 16), _mm512_maskz_mov_ps(!nf1, c1));
                }
            }
            i += 32;
        }
        if i + 16 <= SUBFRAME_STEREO_SAMPLES {
            let v = _mm512_loadu_ps(p.add(i));
            let a = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(v), abs_mask));
            if _mm512_cmp_ps_mask(a, pos_lim, _CMP_NLE_UQ) != 0 {
                let c = _mm512_min_ps(_mm512_max_ps(v, neg_lim), pos_lim);
                let nf = _mm512_fpclass_ps_mask(v, 0x99);
                _mm512_storeu_ps(p.add(i), _mm512_maskz_mov_ps(!nf, c));
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_in_place_f32_avx2(buf: &mut [f32; SUBFRAME_STEREO_SAMPLES]) {
    unsafe {
        use core::arch::x86_64::*;
        let p = buf.as_mut_ptr();
        let neg_lim = _mm256_set1_ps(-1.0e6);
        let pos_lim = _mm256_set1_ps(1.0e6);
        let sign_mask = _mm256_set1_ps(-0.0);
        let vinf = _mm256_set1_ps(f32::INFINITY);
        // SUBFRAME_STEREO_SAMPLES = 240 = 15 * 16
        let mut i = 0usize;
        while i + 16 <= SUBFRAME_STEREO_SAMPLES {
            let v0 = _mm256_loadu_ps(p.add(i));
            let v1 = _mm256_loadu_ps(p.add(i + 8));
            let a0 = _mm256_andnot_ps(sign_mask, v0);
            let a1 = _mm256_andnot_ps(sign_mask, v1);
            let bad0 = _mm256_cmp_ps(a0, pos_lim, _CMP_NLE_UQ);
            let bad1 = _mm256_cmp_ps(a1, pos_lim, _CMP_NLE_UQ);
            if _mm256_movemask_ps(_mm256_or_ps(bad0, bad1)) != 0 {
                if _mm256_movemask_ps(bad0) != 0 {
                    let finite0 = _mm256_cmp_ps(a0, vinf, _CMP_LT_OQ);
                    let c0 = _mm256_min_ps(_mm256_max_ps(v0, neg_lim), pos_lim);
                    _mm256_storeu_ps(p.add(i), _mm256_and_ps(c0, finite0));
                }
                if _mm256_movemask_ps(bad1) != 0 {
                    let finite1 = _mm256_cmp_ps(a1, vinf, _CMP_LT_OQ);
                    let c1 = _mm256_min_ps(_mm256_max_ps(v1, neg_lim), pos_lim);
                    _mm256_storeu_ps(p.add(i + 8), _mm256_and_ps(c1, finite1));
                }
            }
            i += 16;
        }
    }
}

#[inline(always)]
fn sanitize_in_place_f32(buf: &mut [f32; SUBFRAME_STEREO_SAMPLES]) {
    #[cfg(target_arch = "x86_64")]
    {
        let f = seq_cpu_flags();
        if (f & SEQ_CPU_AVX512F_DQ) != 0 {
            // SAFETY: Fixed-size [f32; 240] array and gated by cached AVX-512F+DQ detection.
            unsafe { sanitize_in_place_f32_avx512(buf) };
            return;
        }
        if (f & SEQ_CPU_AVX2) != 0 {
            // SAFETY: Fixed-size [f32; 240] array and gated by cached AVX2 detection.
            unsafe { sanitize_in_place_f32_avx2(buf) };
            return;
        }
    }
    for s in buf.iter_mut() {
        *s = ZeroJitterSequencer::sanitize_sample(*s);
    }
}

#[inline(always)]
fn sanitize_copy_f32(
    src: &[f32; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    #[cfg(target_arch = "x86_64")]
    {
        let f = seq_cpu_flags();
        if (f & SEQ_CPU_AVX512F_DQ) != 0 {
            // SAFETY: Fixed-size [f32; 240] arrays and gated by cached AVX-512F+DQ detection.
            unsafe { sanitize_copy_f32_avx512(src, dst) };
            return;
        }
        if (f & SEQ_CPU_AVX2) != 0 {
            // SAFETY: Fixed-size [f32; 240] arrays and gated by cached AVX2 detection.
            unsafe { sanitize_copy_f32_avx2(src, dst) };
            return;
        }
    }
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = ZeroJitterSequencer::sanitize_sample(s);
    }
}

#[inline(always)]
fn parabolic_sub_sample_free(s_m: f32, best_score: f32, s_p: f32) -> f32 {
    if !(s_m.is_finite() && best_score.is_finite() && s_p.is_finite()) {
        return 0.0;
    }
    let denom = 2.0 * (s_m - 2.0 * best_score + s_p);
    if denom.is_finite() && denom.abs() > 1e-9 && s_m < best_score && s_p < best_score {
        let raw = (s_m - s_p) / denom;
        if raw.is_finite() {
            raw.clamp(-0.5, 0.5)
        } else {
            0.0
        }
    } else {
        0.0
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn refine_pitch_period_local_avx2_fma(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    center_lag: usize,
) -> (usize, f32) {
    unsafe {
        use core::arch::x86_64::*;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let h_ptr = history.as_ptr();
        let tp = h_ptr.add(template_start * 2);

        // Load all 64 floats of template into 8 YMM registers ONCE.
        let t0 = _mm256_loadu_ps(tp);
        let t1 = _mm256_loadu_ps(tp.add(8));
        let t2 = _mm256_loadu_ps(tp.add(16));
        let t3 = _mm256_loadu_ps(tp.add(24));
        let t4 = _mm256_loadu_ps(tp.add(32));
        let t5 = _mm256_loadu_ps(tp.add(40));
        let t6 = _mm256_loadu_ps(tp.add(48));
        let t7 = _mm256_loadu_ps(tp.add(56));

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let x0 = _mm256_loadu_ps(cp);
            let x1 = _mm256_loadu_ps(cp.add(8));
            let x2 = _mm256_loadu_ps(cp.add(16));
            let x3 = _mm256_loadu_ps(cp.add(24));
            let x4 = _mm256_loadu_ps(cp.add(32));
            let x5 = _mm256_loadu_ps(cp.add(40));
            let x6 = _mm256_loadu_ps(cp.add(48));
            let x7 = _mm256_loadu_ps(cp.add(56));

            let mut c0 = _mm256_mul_ps(t0, x0);
            let mut c1 = _mm256_mul_ps(t1, x1);
            let mut e0 = _mm256_mul_ps(x0, x0);
            let mut e1 = _mm256_mul_ps(x1, x1);

            c0 = _mm256_fmadd_ps(t2, x2, c0);
            c1 = _mm256_fmadd_ps(t3, x3, c1);
            e0 = _mm256_fmadd_ps(x2, x2, e0);
            e1 = _mm256_fmadd_ps(x3, x3, e1);

            c0 = _mm256_fmadd_ps(t4, x4, c0);
            c1 = _mm256_fmadd_ps(t5, x5, c1);
            e0 = _mm256_fmadd_ps(x4, x4, e0);
            e1 = _mm256_fmadd_ps(x5, x5, e1);

            c0 = _mm256_fmadd_ps(t6, x6, c0);
            c1 = _mm256_fmadd_ps(t7, x7, c1);
            e0 = _mm256_fmadd_ps(x6, x6, e0);
            e1 = _mm256_fmadd_ps(x7, x7, e1);

            let corr = hsum256_ps(_mm256_add_ps(c0, c1));
            let energy = hsum256_ps(_mm256_add_ps(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / energy
        };

        let lo = center_lag.saturating_sub(4).max(16);
        let hi = (center_lag + 4).min(600);
        let mut scores = [0.0f32; 9];
        let mut best_lag = center_lag.clamp(16, 600);
        let mut best_score = f32::MIN;
        let mut best_idx = 0usize;

        for (idx, lag) in (lo..=hi).enumerate() {
            let score = eval_lag(lag);
            scores[idx] = score;
            if score > best_score {
                best_score = score;
                best_lag = lag;
                best_idx = idx;
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = if best_idx > 0 {
                scores[best_idx - 1]
            } else {
                eval_lag(best_lag - 1)
            };
            let s_p = if best_lag < hi {
                scores[best_idx + 1]
            } else {
                eval_lag(best_lag + 1)
            };
            parabolic_sub_sample_free(s_m, best_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn find_best_pitch_period_avx2_fma(
    history: &[f32; HISTORY_STEREO_SAMPLES],
) -> (usize, f32) {
    unsafe {
        use core::arch::x86_64::*;
        const TOP_K: usize = 4;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let mut top = [CoarseCand {
            lag: SUBFRAME_FRAMES,
            radius: 1,
            score: f32::MIN,
        }; TOP_K + 1];
        let top_len = wsola_coarse_scan_avx2_fma(history, &mut top);

        let h_ptr = history.as_ptr();
        let tp = h_ptr.add(template_start * 2);
        let t0 = _mm256_loadu_ps(tp);
        let t1 = _mm256_loadu_ps(tp.add(8));
        let t2 = _mm256_loadu_ps(tp.add(16));
        let t3 = _mm256_loadu_ps(tp.add(24));
        let t4 = _mm256_loadu_ps(tp.add(32));
        let t5 = _mm256_loadu_ps(tp.add(40));
        let t6 = _mm256_loadu_ps(tp.add(48));
        let t7 = _mm256_loadu_ps(tp.add(56));

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let x0 = _mm256_loadu_ps(cp);
            let x1 = _mm256_loadu_ps(cp.add(8));
            let x2 = _mm256_loadu_ps(cp.add(16));
            let x3 = _mm256_loadu_ps(cp.add(24));
            let x4 = _mm256_loadu_ps(cp.add(32));
            let x5 = _mm256_loadu_ps(cp.add(40));
            let x6 = _mm256_loadu_ps(cp.add(48));
            let x7 = _mm256_loadu_ps(cp.add(56));

            let mut c0 = _mm256_mul_ps(t0, x0);
            let mut c1 = _mm256_mul_ps(t1, x1);
            let mut e0 = _mm256_mul_ps(x0, x0);
            let mut e1 = _mm256_mul_ps(x1, x1);

            c0 = _mm256_fmadd_ps(t2, x2, c0);
            c1 = _mm256_fmadd_ps(t3, x3, c1);
            e0 = _mm256_fmadd_ps(x2, x2, e0);
            e1 = _mm256_fmadd_ps(x3, x3, e1);

            c0 = _mm256_fmadd_ps(t4, x4, c0);
            c1 = _mm256_fmadd_ps(t5, x5, c1);
            e0 = _mm256_fmadd_ps(x4, x4, e0);
            e1 = _mm256_fmadd_ps(x5, x5, e1);

            c0 = _mm256_fmadd_ps(t6, x6, c0);
            c1 = _mm256_fmadd_ps(t7, x7, c1);
            e0 = _mm256_fmadd_ps(x6, x6, e0);
            e1 = _mm256_fmadd_ps(x7, x7, e1);

            let corr = hsum256_ps(_mm256_add_ps(c0, c1));
            let energy = hsum256_ps(_mm256_add_ps(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / energy
        };

        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_center_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        for cand in top.iter().take(top_len) {
            let lo = cand.lag.saturating_sub(cand.radius).max(16);
            let hi = (cand.lag + cand.radius).min(600);
            let mut local_scores = [0.0f32; 5];
            let mut local_lag = cand.lag;
            let mut local_score = f32::MIN;
            let mut local_idx = 0usize;

            for (idx, lag) in (lo..=hi).enumerate() {
                let score = eval_lag(lag);
                local_scores[idx] = score;
                if score > local_score {
                    local_score = score;
                    local_lag = lag;
                    local_idx = idx;
                }
            }

            let mut cmp_score = local_score;
            if local_idx > 0 && local_lag < hi {
                let s_m = local_scores[local_idx - 1];
                let s_p = local_scores[local_idx + 1];
                let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                    let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                    cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                }
            }
            let threshold = if best_score == f32::MIN {
                f32::MIN
            } else {
                best_score + best_score.abs() * 0.002
            };
            if cmp_score > threshold {
                best_score = cmp_score;
                best_center_score = local_score;
                best_lag = local_lag;
                best_sm = if local_idx > 0 {
                    Some(local_scores[local_idx - 1])
                } else {
                    None
                };
                best_sp = if local_lag < hi {
                    Some(local_scores[local_idx + 1])
                } else {
                    None
                };
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = best_sm.unwrap_or_else(|| eval_lag(best_lag - 1));
            let s_p = best_sp.unwrap_or_else(|| eval_lag(best_lag + 1));
            parabolic_sub_sample_free(s_m, best_center_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn wsola_coarse_scan_avx2_fma(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    top: &mut [CoarseCand; 5],
) -> usize {
    unsafe {
        use core::arch::x86_64::*;
        let h_ptr = history.as_ptr();

        let mut e_mid = 0.0f32;
        let mut e_side = 0.0f32;
        let mut k = 688usize;
        while k < HISTORY_FRAMES {
            let l = *h_ptr.add(k * 2);
            let r = *h_ptr.add(k * 2 + 1);
            let m = l + r;
            let s = l - r;
            e_mid += m * m;
            e_side += s * s;
            k += 1;
        }
        let r_sign = if e_side > e_mid { -1.0f32 } else { 1.0f32 };

        let mut m2 = [0.0f32; 84];
        let mut e2_pref = [0.0f32; 85];
        let mut run2 = 0.0f32;
        for i in 0..76usize {
            let p = (568 + i * 2) * 2;
            let v = (*h_ptr.add(p) + r_sign * *h_ptr.add(p + 1))
                + (*h_ptr.add(p + 2) + r_sign * *h_ptr.add(p + 3));
            m2[i] = v;
            run2 += v * v;
            e2_pref[i + 1] = run2;
        }

        let mut m4 = [0.0f32; 168];
        let mut e4_pref = [0.0f32; 169];
        let mut run4 = 0.0f32;
        for q in 0..120usize {
            let p = (88 + q * 4) * 2;
            let v = (*h_ptr.add(p) + r_sign * *h_ptr.add(p + 1))
                + (*h_ptr.add(p + 2) + r_sign * *h_ptr.add(p + 3))
                + (*h_ptr.add(p + 4) + r_sign * *h_ptr.add(p + 5))
                + (*h_ptr.add(p + 6) + r_sign * *h_ptr.add(p + 7));
            m4[q] = v;
            run4 += v * v;
            e4_pref[q + 1] = run4;
        }
        for q in 0..38usize {
            let v = m2[q * 2] + m2[q * 2 + 1];
            m4[120 + q] = v;
            run4 += v * v;
            e4_pref[120 + q + 1] = run4;
        }

        let abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
        let mut zones = [CoarseCand { lag: SUBFRAME_FRAMES, radius: 1, score: f32::MIN }; 5];

        {
            let mp = m2.as_ptr();
            let ep = e2_pref.as_ptr();
            let eps2 = _mm256_set1_ps(4e-6f32);
            let mut tb = [_mm256_setzero_ps(); 16];
            for (i, slot) in tb.iter_mut().enumerate() {
                *slot = _mm256_set1_ps(*mp.add(60 + i));
            }
            let mut eval_z2x = |z: usize, b: usize, lane_count: usize| {
                let mut a0 = _mm256_mul_ps(tb[0], _mm256_loadu_ps(mp.add(b)));
                let mut a1 = _mm256_mul_ps(tb[1], _mm256_loadu_ps(mp.add(b + 1)));
                for j in (2..16).step_by(2) {
                    a0 = _mm256_fmadd_ps(tb[j], _mm256_loadu_ps(mp.add(b + j)), a0);
                    a1 = _mm256_fmadd_ps(tb[j + 1], _mm256_loadu_ps(mp.add(b + j + 1)), a1);
                }
                let corr8 = _mm256_add_ps(a0, a1);
                let ener8 = _mm256_add_ps(
                    _mm256_sub_ps(_mm256_loadu_ps(ep.add(b + 16)), _mm256_loadu_ps(ep.add(b))),
                    eps2,
                );
                let r8 = _mm256_rcp_ps(ener8);
        let r8 = _mm256_mul_ps(r8, _mm256_sub_ps(_mm256_set1_ps(2.0f32), _mm256_mul_ps(ener8, r8)));
        let score8 = _mm256_mul_ps(_mm256_mul_ps(corr8, _mm256_and_ps(corr8, abs_mask)), r8);
                let mut sc = [0.0f32; 8];
                _mm256_storeu_ps(sc.as_mut_ptr(), score8);
                for lane in (0..lane_count).rev() {
                    let s = sc[lane];
                    if s > zones[z].score {
                        zones[z] = CoarseCand { lag: 120 - 2 * (b + lane), radius: 1, score: s };
                    }
                }
            };
            eval_z2x(0, 48, 5);
            eval_z2x(0, 40, 8);
            eval_z2x(0, 32, 8);
            for b in [24usize, 16, 8, 0] {
                eval_z2x(1, b, 8);
            }
        }

        {
            let mp = m4.as_ptr();
            let ep = e4_pref.as_ptr();
            let eps4 = _mm256_set1_ps(16e-6f32);
            let mut tb = [_mm256_setzero_ps(); 8];
            for (i, slot) in tb.iter_mut().enumerate() {
                *slot = _mm256_set1_ps(*mp.add(150 + i));
            }
            let mut eval_z4x = |z: usize, q: usize| {
                let mut a0 = _mm256_mul_ps(tb[0], _mm256_loadu_ps(mp.add(q)));
                let mut a1 = _mm256_mul_ps(tb[1], _mm256_loadu_ps(mp.add(q + 1)));
                a0 = _mm256_fmadd_ps(tb[2], _mm256_loadu_ps(mp.add(q + 2)), a0);
                a1 = _mm256_fmadd_ps(tb[3], _mm256_loadu_ps(mp.add(q + 3)), a1);
                a0 = _mm256_fmadd_ps(tb[4], _mm256_loadu_ps(mp.add(q + 4)), a0);
                a1 = _mm256_fmadd_ps(tb[5], _mm256_loadu_ps(mp.add(q + 5)), a1);
                a0 = _mm256_fmadd_ps(tb[6], _mm256_loadu_ps(mp.add(q + 6)), a0);
                a1 = _mm256_fmadd_ps(tb[7], _mm256_loadu_ps(mp.add(q + 7)), a1);
                let corr8 = _mm256_add_ps(a0, a1);
                let ener8 = _mm256_add_ps(
                    _mm256_sub_ps(_mm256_loadu_ps(ep.add(q + 8)), _mm256_loadu_ps(ep.add(q))),
                    eps4,
                );
                let score8 = _mm256_div_ps(_mm256_mul_ps(corr8, _mm256_and_ps(corr8, abs_mask)), ener8);
                let mut sc = [0.0f32; 8];
                _mm256_storeu_ps(sc.as_mut_ptr(), score8);
                for lane in (0..8).rev() {
                    let s = sc[lane];
                    if s > zones[z].score {
                        zones[z] = CoarseCand { lag: 600 - 4 * (q + lane), radius: 2, score: s };
                    }
                }
            };
            for q in [112usize, 104, 96, 88] { eval_z4x(2, q); }
            for q in [80usize, 72, 64, 56] { eval_z4x(3, q); }
            for q in [48usize, 40, 32, 24, 16, 8, 0] { eval_z4x(4, q); }
        }

        *top = zones;
        5
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn hsum4_512_ps(
    c0: core::arch::x86_64::__m512,
    c1: core::arch::x86_64::__m512,
    c2: core::arch::x86_64::__m512,
    c3: core::arch::x86_64::__m512,
) -> core::arch::x86_64::__m128 {
    use core::arch::x86_64::*;
    let y0 = _mm256_add_ps(
        _mm512_castps512_ps256(c0),
        _mm256_castpd_ps(_mm512_extractf64x4_pd(_mm512_castps_pd(c0), 1)),
    );
    let y1 = _mm256_add_ps(
        _mm512_castps512_ps256(c1),
        _mm256_castpd_ps(_mm512_extractf64x4_pd(_mm512_castps_pd(c1), 1)),
    );
    let y2 = _mm256_add_ps(
        _mm512_castps512_ps256(c2),
        _mm256_castpd_ps(_mm512_extractf64x4_pd(_mm512_castps_pd(c2), 1)),
    );
    let y3 = _mm256_add_ps(
        _mm512_castps512_ps256(c3),
        _mm256_castpd_ps(_mm512_extractf64x4_pd(_mm512_castps_pd(c3), 1)),
    );
    let x0 = _mm_add_ps(_mm256_castps256_ps128(y0), _mm256_extractf128_ps(y0, 1));
    let x1 = _mm_add_ps(_mm256_castps256_ps128(y1), _mm256_extractf128_ps(y1, 1));
    let x2 = _mm_add_ps(_mm256_castps256_ps128(y2), _mm256_extractf128_ps(y2, 1));
    let x3 = _mm_add_ps(_mm256_castps256_ps128(y3), _mm256_extractf128_ps(y3, 1));
    let t0 = _mm_unpacklo_ps(x0, x1);
    let t1 = _mm_unpackhi_ps(x0, x1);
    let t2 = _mm_unpacklo_ps(x2, x3);
    let t3 = _mm_unpackhi_ps(x2, x3);
    let s0 = _mm_add_ps(t0, t1);
    let s1 = _mm_add_ps(t2, t3);
    _mm_add_ps(_mm_movelh_ps(s0, s1), _mm_movehl_ps(s1, s0))
}

#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn hsum8_512_ps(
    c0: core::arch::x86_64::__m512,
    c1: core::arch::x86_64::__m512,
    c2: core::arch::x86_64::__m512,
    c3: core::arch::x86_64::__m512,
    c4: core::arch::x86_64::__m512,
    c5: core::arch::x86_64::__m512,
    c6: core::arch::x86_64::__m512,
    c7: core::arch::x86_64::__m512,
) -> core::arch::x86_64::__m256 {
    unsafe {
        use core::arch::x86_64::*;
        let lo = hsum4_512_ps(c0, c1, c2, c3);
        let hi = hsum4_512_ps(c4, c5, c6, c7);
        _mm256_insertf128_ps(_mm256_castps128_ps256(lo), hi, 1)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn max_abs_f32_avx512(slice: &[f32]) -> f32 {
    unsafe {
        use core::arch::x86_64::*;
        let ptr = slice.as_ptr();
        let len = slice.len();
        let abs_mask = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        let mut m0 = _mm512_setzero_ps();
        let mut m1 = _mm512_setzero_ps();
        let mut m2 = _mm512_setzero_ps();
        let mut m3 = _mm512_setzero_ps();
        let mut i = 0usize;
        while i + 64 <= len {
            let v0 = _mm512_castsi512_ps(_mm512_and_si512(
                _mm512_castps_si512(_mm512_loadu_ps(ptr.add(i))),
                abs_mask,
            ));
            let v1 = _mm512_castsi512_ps(_mm512_and_si512(
                _mm512_castps_si512(_mm512_loadu_ps(ptr.add(i + 16))),
                abs_mask,
            ));
            let v2 = _mm512_castsi512_ps(_mm512_and_si512(
                _mm512_castps_si512(_mm512_loadu_ps(ptr.add(i + 32))),
                abs_mask,
            ));
            let v3 = _mm512_castsi512_ps(_mm512_and_si512(
                _mm512_castps_si512(_mm512_loadu_ps(ptr.add(i + 48))),
                abs_mask,
            ));
            m0 = _mm512_max_ps(m0, v0);
            m1 = _mm512_max_ps(m1, v1);
            m2 = _mm512_max_ps(m2, v2);
            m3 = _mm512_max_ps(m3, v3);
            i += 64;
        }
        while i + 16 <= len {
            let v = _mm512_castsi512_ps(_mm512_and_si512(
                _mm512_castps_si512(_mm512_loadu_ps(ptr.add(i))),
                abs_mask,
            ));
            m0 = _mm512_max_ps(m0, v);
            i += 16;
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let v = _mm512_castsi512_ps(_mm512_and_si512(
                _mm512_castps_si512(_mm512_maskz_loadu_ps(mask, ptr.add(i))),
                abs_mask,
            ));
            m0 = _mm512_max_ps(m0, v);
        }
        let m01 = _mm512_max_ps(m0, m1);
        let m23 = _mm512_max_ps(m2, m3);
        _mm512_reduce_max_ps(_mm512_max_ps(m01, m23))
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn sanitize_copy_f32_avx512(
    src: &[f32; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    unsafe {
        use core::arch::x86_64::*;
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        let neg_lim = _mm512_set1_ps(-1.0e6);
        let pos_lim = _mm512_set1_ps(1.0e6);
        // SUBFRAME_STEREO_SAMPLES = 240 = 7 * 32 + 16
        let mut i = 0usize;
        while i + 32 <= SUBFRAME_STEREO_SAMPLES {
            let v0 = _mm512_loadu_ps(sp.add(i));
            let v1 = _mm512_loadu_ps(sp.add(i + 16));
            let c0 = _mm512_min_ps(_mm512_max_ps(v0, neg_lim), pos_lim);
            let c1 = _mm512_min_ps(_mm512_max_ps(v1, neg_lim), pos_lim);
            let nf0 = _mm512_fpclass_ps_mask(v0, 0x99);
            let nf1 = _mm512_fpclass_ps_mask(v1, 0x99);
            _mm512_storeu_ps(dp.add(i), _mm512_maskz_mov_ps(!nf0, c0));
            _mm512_storeu_ps(dp.add(i + 16), _mm512_maskz_mov_ps(!nf1, c1));
            i += 32;
        }
        if i + 16 <= SUBFRAME_STEREO_SAMPLES {
            let v = _mm512_loadu_ps(sp.add(i));
            let c = _mm512_min_ps(_mm512_max_ps(v, neg_lim), pos_lim);
            let nf = _mm512_fpclass_ps_mask(v, 0x99);
            _mm512_storeu_ps(dp.add(i), _mm512_maskz_mov_ps(!nf, c));
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn fast_copy_240_avx512(src: *const f32, dst: *mut f32) {
    unsafe {
        use core::arch::x86_64::*;
        let mut j = 0usize;
        while j + 64 <= SUBFRAME_STEREO_SAMPLES {
            let v0 = _mm512_loadu_ps(src.add(j));
            let v1 = _mm512_loadu_ps(src.add(j + 16));
            let v2 = _mm512_loadu_ps(src.add(j + 32));
            let v3 = _mm512_loadu_ps(src.add(j + 48));
            _mm512_storeu_ps(dst.add(j), v0);
            _mm512_storeu_ps(dst.add(j + 16), v1);
            _mm512_storeu_ps(dst.add(j + 32), v2);
            _mm512_storeu_ps(dst.add(j + 48), v3);
            j += 64;
        }
        while j + 16 <= SUBFRAME_STEREO_SAMPLES {
            _mm512_storeu_ps(dst.add(j), _mm512_loadu_ps(src.add(j)));
            j += 16;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn compact_history_1200_avx512(src: *const f32, dst: *mut f32) {
    unsafe {
        use core::arch::x86_64::*;
        const KEEP: usize = HISTORY_STEREO_SAMPLES - SUBFRAME_STEREO_SAMPLES; // 1200
        let mut i = 0usize;
        while i + 64 <= KEEP {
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
        while i + 16 <= KEEP {
            _mm512_storeu_ps(dst.add(i), _mm512_loadu_ps(src.add(i)));
            i += 16;
        }
    }
}

/// In-register AVX-512 inclusive prefix scan of 16 `f32` lanes + running offset.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn prefix_scan_16_f32_avx512(
    vals: core::arch::x86_64::__m512,
    running_acc: core::arch::x86_64::__m512,
) -> (core::arch::x86_64::__m512, core::arch::x86_64::__m512) {
    use core::arch::x86_64::*;
    let zero = _mm512_setzero_si512();
    let v0 = _mm512_castps_si512(vals);
    let s1 = _mm512_alignr_epi32(v0, zero, 15);
    let p1 = _mm512_add_ps(vals, _mm512_castsi512_ps(s1));
    let s2 = _mm512_alignr_epi32(_mm512_castps_si512(p1), zero, 14);
    let p2 = _mm512_add_ps(p1, _mm512_castsi512_ps(s2));
    let s4 = _mm512_alignr_epi32(_mm512_castps_si512(p2), zero, 12);
    let p4 = _mm512_add_ps(p2, _mm512_castsi512_ps(s4));
    let s8 = _mm512_alignr_epi32(_mm512_castps_si512(p4), zero, 8);
    let p8 = _mm512_add_ps(p4, _mm512_castsi512_ps(s8));
    let out = _mm512_add_ps(p8, running_acc);
    let idx15 = _mm512_set1_epi32(15);
    let block_sum = _mm512_permutexvar_ps(idx15, p8);
    let next_acc = _mm512_add_ps(running_acc, block_sum);
    (out, next_acc)
}

/// Compute dominant Mid (L+R) vs Side (L-R) sign (`+1.0` or `-1.0`) on the 32-frame template.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn wsola_mid_side_sign_avx512(
    tv0: core::arch::x86_64::__m512,
    tv1: core::arch::x86_64::__m512,
    tv2: core::arch::x86_64::__m512,
    tv3: core::arch::x86_64::__m512,
) -> f32 {
    use core::arch::x86_64::*;
    let tl0 = _mm512_shuffle_ps(tv0, tv1, 0x88);
    let tr0 = _mm512_shuffle_ps(tv0, tv1, 0xDD);
    let tl1 = _mm512_shuffle_ps(tv2, tv3, 0x88);
    let tr1 = _mm512_shuffle_ps(tv2, tv3, 0xDD);
    let tm0 = _mm512_add_ps(tl0, tr0);
    let ts0 = _mm512_sub_ps(tl0, tr0);
    let tm1 = _mm512_add_ps(tl1, tr1);
    let ts1 = _mm512_sub_ps(tl1, tr1);
    let e_mid = _mm512_reduce_add_ps(_mm512_fmadd_ps(tm1, tm1, _mm512_mul_ps(tm0, tm0)));
    let e_side = _mm512_reduce_add_ps(_mm512_fmadd_ps(ts1, ts1, _mm512_mul_ps(ts0, ts0)));
    if e_side > e_mid * 4.0 { -1.0f32 } else { 1.0f32 }
}

/// Short-lag coarse scan (Zones 0 & 1: lags `16..=120`, 400..3000 Hz) using 2x box-averaged Mid/Side.
/// Only touches frames `568..720` (5 ZMM blocks) and returns `(zone0, zone1, [m2_0..m2_4])` so the
/// long-lag 4x scan can reuse those 5 blocks without re-reading `history[568..720]`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn wsola_coarse_scan_short_avx512(
    h_ptr: *const f32,
    r_sign: f32,
) -> (CoarseCand, CoarseCand, [core::arch::x86_64::__m512; 5]) {
    unsafe {
        use core::arch::x86_64::*;
        use std::mem::MaybeUninit;
        let v_r_sign = _mm512_set1_ps(r_sign);
        let deint = _mm512_setr_epi32(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15);

        macro_rules! load_16_m2 {
            ($frame_base:expr) => {{
                let p = h_ptr.add(($frame_base) * 2);
                let v0 = _mm512_loadu_ps(p);
                let v1 = _mm512_loadu_ps(p.add(16));
                let v2 = _mm512_loadu_ps(p.add(32));
                let v3 = _mm512_loadu_ps(p.add(48));
                let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
                let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
                let pair_sum = _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD));
                _mm512_permutexvar_ps(deint, pair_sum)
            }};
        }

        let m2_0 = load_16_m2!(568);
        let m2_1 = load_16_m2!(600);
        let m2_2 = load_16_m2!(632);
        let m2_3 = load_16_m2!(664);
        let m2_4 = {
            let p = h_ptr.add(696 * 2);
            let v0 = _mm512_loadu_ps(p);
            let v1 = _mm512_loadu_ps(p.add(16));
            let v2 = _mm512_loadu_ps(p.add(32));
            let v3 = _mm512_setzero_ps();
            let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
            let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
            let pair_sum = _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD));
            _mm512_permutexvar_ps(deint, pair_sum)
        };

        let mut m2_buf = MaybeUninit::<[f32; 80]>::uninit();
        let mut e2_pref = MaybeUninit::<[f32; 96]>::uninit();
        let mp2 = m2_buf.as_mut_ptr() as *mut f32;
        let ep2 = e2_pref.as_mut_ptr() as *mut f32;
        let mut e2_acc = _mm512_setzero_ps();
        *ep2 = 0.0;
        for (idx, mv) in [(0usize, m2_0), (16, m2_1), (32, m2_2), (48, m2_3), (64, m2_4)] {
            _mm512_storeu_ps(mp2.add(idx), mv);
            let (scan, next) = prefix_scan_16_f32_avx512(_mm512_mul_ps(mv, mv), e2_acc);
            _mm512_storeu_ps(ep2.add(idx + 1), scan);
            e2_acc = next;
        }

        let tb0 = _mm512_set1_ps(*mp2.add(60));
        let tb1 = _mm512_set1_ps(*mp2.add(61));
        let tb2 = _mm512_set1_ps(*mp2.add(62));
        let tb3 = _mm512_set1_ps(*mp2.add(63));
        let tb4 = _mm512_set1_ps(*mp2.add(64));
        let tb5 = _mm512_set1_ps(*mp2.add(65));
        let tb6 = _mm512_set1_ps(*mp2.add(66));
        let tb7 = _mm512_set1_ps(*mp2.add(67));
        let tb8 = _mm512_set1_ps(*mp2.add(68));
        let tb9 = _mm512_set1_ps(*mp2.add(69));
        let tb10 = _mm512_set1_ps(*mp2.add(70));
        let tb11 = _mm512_set1_ps(*mp2.add(71));
        let tb12 = _mm512_set1_ps(*mp2.add(72));
        let tb13 = _mm512_set1_ps(*mp2.add(73));
        let tb14 = _mm512_set1_ps(*mp2.add(74));
        let tb15 = _mm512_set1_ps(*mp2.add(75));
        let eps2 = _mm512_set1_ps(4e-6f32);
        let two512 = _mm512_set1_ps(2.0f32);
        let abs_mask512 = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        let lane_off2 = _mm512_setr_epi32(0, -2, -4, -6, -8, -10, -12, -14, -16, -18, -20, -22, -24, -26, -28, -30);

        macro_rules! eval_2x {
            ($b:expr) => {{
                let b: usize = $b;
                let mut a0 = _mm512_mul_ps(tb0, _mm512_loadu_ps(mp2.add(b)));
                let mut a1 = _mm512_mul_ps(tb1, _mm512_loadu_ps(mp2.add(b + 1)));
                a0 = _mm512_fmadd_ps(tb2, _mm512_loadu_ps(mp2.add(b + 2)), a0);
                a1 = _mm512_fmadd_ps(tb3, _mm512_loadu_ps(mp2.add(b + 3)), a1);
                a0 = _mm512_fmadd_ps(tb4, _mm512_loadu_ps(mp2.add(b + 4)), a0);
                a1 = _mm512_fmadd_ps(tb5, _mm512_loadu_ps(mp2.add(b + 5)), a1);
                a0 = _mm512_fmadd_ps(tb6, _mm512_loadu_ps(mp2.add(b + 6)), a0);
                a1 = _mm512_fmadd_ps(tb7, _mm512_loadu_ps(mp2.add(b + 7)), a1);
                a0 = _mm512_fmadd_ps(tb8, _mm512_loadu_ps(mp2.add(b + 8)), a0);
                a1 = _mm512_fmadd_ps(tb9, _mm512_loadu_ps(mp2.add(b + 9)), a1);
                a0 = _mm512_fmadd_ps(tb10, _mm512_loadu_ps(mp2.add(b + 10)), a0);
                a1 = _mm512_fmadd_ps(tb11, _mm512_loadu_ps(mp2.add(b + 11)), a1);
                a0 = _mm512_fmadd_ps(tb12, _mm512_loadu_ps(mp2.add(b + 12)), a0);
                a1 = _mm512_fmadd_ps(tb13, _mm512_loadu_ps(mp2.add(b + 13)), a1);
                a0 = _mm512_fmadd_ps(tb14, _mm512_loadu_ps(mp2.add(b + 14)), a0);
                a1 = _mm512_fmadd_ps(tb15, _mm512_loadu_ps(mp2.add(b + 15)), a1);
                let corr16 = _mm512_add_ps(a0, a1);
                let ener16 = _mm512_add_ps(
                    _mm512_sub_ps(_mm512_loadu_ps(ep2.add(b + 16)), _mm512_loadu_ps(ep2.add(b))),
                    eps2,
                );
                let r = _mm512_rcp14_ps(ener16);
                let r = _mm512_mul_ps(r, _mm512_fnmadd_ps(ener16, r, two512));
                let abs_c = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(corr16), abs_mask512));
                _mm512_mul_ps(_mm512_mul_ps(corr16, abs_c), r)
            }};
        }

        let neg_inf = _mm512_set1_ps(f32::MIN);

        macro_rules! scrub_nan {
            ($v:expr) => {{
                let v = $v;
                _mm512_mask_mov_ps(neg_inf, _mm512_cmp_ps_mask(v, v, _CMP_ORD_Q), v)
            }};
        }

        macro_rules! finish_zone {
            ($best_sc:expr, $best_lg:expr) => {{
                let clean_sc = scrub_nan!($best_sc);
                let max_s = _mm512_reduce_max_ps(clean_sc);
                let eq_mask = _mm512_cmp_ps_mask(clean_sc, _mm512_set1_ps(max_s), _CMP_EQ_OQ) as u32;
                let lane = if eq_mask == 0 { 0usize } else { (31 - eq_mask.leading_zeros()) as usize };
                let mut lg_arr = [0i32; 16];
                _mm512_storeu_si512(lg_arr.as_mut_ptr() as *mut __m512i, $best_lg);
                CoarseCand {
                    lag: lg_arr[lane] as usize,
                    radius: 1,
                    score: if eq_mask == 0 { f32::MIN } else { max_s },
                }
            }};
        }

        let sc_32 = scrub_nan!(eval_2x!(32));
        let mut best_sc = sc_32;
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(56), lane_off2);
        let sc_48 = eval_2x!(48);
        let lg_48 = _mm512_add_epi32(_mm512_set1_epi32(24), lane_off2);
        let gt = _mm512_mask_cmp_ps_mask(0x001F, sc_48, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_48);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_48);
        let z0 = finish_zone!(best_sc, best_lg);

        let mut best_sc = scrub_nan!(eval_2x!(16));
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(88), lane_off2);
        let sc_0 = eval_2x!(0);
        let lg_0 = _mm512_add_epi32(_mm512_set1_epi32(120), lane_off2);
        let gt = _mm512_cmp_ps_mask(sc_0, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_0);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_0);
        let z1 = finish_zone!(best_sc, best_lg);

        (z0, z1, [m2_0, m2_1, m2_2, m2_3, m2_4])
    }
}

/// Long-lag coarse scan (Zones 2, 3, 4: lags `124..=600`, 80..387 Hz) using 4x box-averaged Mid/Side.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline(never)]
unsafe fn wsola_coarse_scan_long_avx512(
    h_ptr: *const f32,
    r_sign: f32,
    m2_tail: [core::arch::x86_64::__m512; 5],
) -> [CoarseCand; 3] {
    unsafe {
        use core::arch::x86_64::*;
        use std::mem::MaybeUninit;
        let v_r_sign = _mm512_set1_ps(r_sign);
        let deint = _mm512_setr_epi32(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15);
        let ev32 = _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30);
        let od32 = _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31);
        let q_ev = _mm512_setr_epi32(0, 8, 1, 9, 2, 10, 3, 11, 16, 24, 17, 25, 18, 26, 19, 27);
        let q_od = _mm512_setr_epi32(4, 12, 5, 13, 6, 14, 7, 15, 20, 28, 21, 29, 22, 30, 23, 31);

        macro_rules! load_16_m2_raw {
            ($frame_base:expr) => {{
                let p = h_ptr.add(($frame_base) * 2);
                let v0 = _mm512_loadu_ps(p);
                let v1 = _mm512_loadu_ps(p.add(16));
                let v2 = _mm512_loadu_ps(p.add(32));
                let v3 = _mm512_loadu_ps(p.add(48));
                let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
                let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
                _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD))
            }};
        }

        let mut m4_buf = MaybeUninit::<[f32; 176]>::uninit();
        let mut e4_pref = MaybeUninit::<[f32; 192]>::uninit();
        let mp4 = m4_buf.as_mut_ptr() as *mut f32;
        let ep4 = e4_pref.as_mut_ptr() as *mut f32;

        let mut e4_acc = _mm512_setzero_ps();
        *ep4 = 0.0;
        let mut q = 0usize;
        while q < 112 {
            let fbase = 88 + q * 4;
            let ra = load_16_m2_raw!(fbase);
            let rb = load_16_m2_raw!(fbase + 32);
            let m4v = _mm512_add_ps(_mm512_permutex2var_ps(ra, q_ev, rb), _mm512_permutex2var_ps(ra, q_od, rb));
            _mm512_storeu_ps(mp4.add(q), m4v);
            let (scan, next) = prefix_scan_16_f32_avx512(_mm512_mul_ps(m4v, m4v), e4_acc);
            _mm512_storeu_ps(ep4.add(q + 1), scan);
            e4_acc = next;
            q += 16;
        }
        let ma_pre = _mm512_permutexvar_ps(deint, load_16_m2_raw!(536));
        for (q_off, (ma, mb)) in [
            (112usize, (ma_pre, m2_tail[0])),
            (128, (m2_tail[1], m2_tail[2])),
            (144, (m2_tail[3], m2_tail[4])),
        ] {
            let m4v = _mm512_add_ps(_mm512_permutex2var_ps(ma, ev32, mb), _mm512_permutex2var_ps(ma, od32, mb));
            _mm512_storeu_ps(mp4.add(q_off), m4v);
            let (scan, next) = prefix_scan_16_f32_avx512(_mm512_mul_ps(m4v, m4v), e4_acc);
            _mm512_storeu_ps(ep4.add(q_off + 1), scan);
            e4_acc = next;
        }

        let tb0 = _mm512_set1_ps(*mp4.add(150));
        let tb1 = _mm512_set1_ps(*mp4.add(151));
        let tb2 = _mm512_set1_ps(*mp4.add(152));
        let tb3 = _mm512_set1_ps(*mp4.add(153));
        let tb4 = _mm512_set1_ps(*mp4.add(154));
        let tb5 = _mm512_set1_ps(*mp4.add(155));
        let tb6 = _mm512_set1_ps(*mp4.add(156));
        let tb7 = _mm512_set1_ps(*mp4.add(157));
        let eps4 = _mm512_set1_ps(16e-6f32);
        let two512 = _mm512_set1_ps(2.0f32);
        let neg_inf = _mm512_set1_ps(f32::MIN);
        let abs_mask512 = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        let lane_off4 = _mm512_setr_epi32(0, -4, -8, -12, -16, -20, -24, -28, -32, -36, -40, -44, -48, -52, -56, -60);

        macro_rules! eval_4x {
            ($q:expr) => {{
                let q: usize = $q;
                let mut a0 = _mm512_mul_ps(tb0, _mm512_loadu_ps(mp4.add(q)));
                let mut a1 = _mm512_mul_ps(tb1, _mm512_loadu_ps(mp4.add(q + 1)));
                a0 = _mm512_fmadd_ps(tb2, _mm512_loadu_ps(mp4.add(q + 2)), a0);
                a1 = _mm512_fmadd_ps(tb3, _mm512_loadu_ps(mp4.add(q + 3)), a1);
                a0 = _mm512_fmadd_ps(tb4, _mm512_loadu_ps(mp4.add(q + 4)), a0);
                a1 = _mm512_fmadd_ps(tb5, _mm512_loadu_ps(mp4.add(q + 5)), a1);
                a0 = _mm512_fmadd_ps(tb6, _mm512_loadu_ps(mp4.add(q + 6)), a0);
                a1 = _mm512_fmadd_ps(tb7, _mm512_loadu_ps(mp4.add(q + 7)), a1);
                let corr16 = _mm512_add_ps(a0, a1);
                let ener16 = _mm512_add_ps(
                    _mm512_sub_ps(_mm512_loadu_ps(ep4.add(q + 8)), _mm512_loadu_ps(ep4.add(q))),
                    eps4,
                );
                let r = _mm512_rcp14_ps(ener16);
                let r = _mm512_mul_ps(r, _mm512_fnmadd_ps(ener16, r, two512));
                let abs_c = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(corr16), abs_mask512));
                _mm512_mul_ps(_mm512_mul_ps(corr16, abs_c), r)
            }};
        }

        macro_rules! scrub_nan {
            ($v:expr) => {{
                let v = $v;
                _mm512_mask_mov_ps(neg_inf, _mm512_cmp_ps_mask(v, v, _CMP_ORD_Q), v)
            }};
        }

        macro_rules! finish_zone {
            ($best_sc:expr, $best_lg:expr) => {{
                let clean_sc = scrub_nan!($best_sc);
                let max_s = _mm512_reduce_max_ps(clean_sc);
                let eq_mask = _mm512_cmp_ps_mask(clean_sc, _mm512_set1_ps(max_s), _CMP_EQ_OQ) as u32;
                let lane = if eq_mask == 0 { 0usize } else { (31 - eq_mask.leading_zeros()) as usize };
                let mut lg_arr = [0i32; 16];
                _mm512_storeu_si512(lg_arr.as_mut_ptr() as *mut __m512i, $best_lg);
                CoarseCand {
                    lag: lg_arr[lane] as usize,
                    radius: 2,
                    score: if eq_mask == 0 { f32::MIN } else { max_s },
                }
            }};
        }

        let mut best_sc = scrub_nan!(eval_4x!(104));
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(184), lane_off4);
        let sc_88 = eval_4x!(88);
        let lg_88 = _mm512_add_epi32(_mm512_set1_epi32(248), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_88, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_88);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_88);
        let z2 = finish_zone!(best_sc, best_lg);

        let mut best_sc = scrub_nan!(eval_4x!(72));
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(312), lane_off4);
        let sc_56 = eval_4x!(56);
        let lg_56 = _mm512_add_epi32(_mm512_set1_epi32(376), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_56, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_56);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_56);
        let z3 = finish_zone!(best_sc, best_lg);

        let mut best_sc = scrub_nan!(eval_4x!(40));
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(440), lane_off4);
        for q in [24usize, 8] {
            let sc = eval_4x!(q);
            let lg = _mm512_add_epi32(_mm512_set1_epi32((600 - 4 * q) as i32), lane_off4);
            let gt = _mm512_cmp_ps_mask(sc, best_sc, _CMP_GT_OQ);
            best_sc = _mm512_mask_mov_ps(best_sc, gt, sc);
            best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg);
        }
        let sc_0 = _mm512_mask_mov_ps(neg_inf, 0x00FF, eval_4x!(0));
        let lg_0 = _mm512_add_epi32(_mm512_set1_epi32(600), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_0, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_0);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_0);
        let z4 = finish_zone!(best_sc, best_lg);

        [z2, z3, z4]
    }
}


const M2_SUBFRAME_LEN: usize = SUBFRAME_FRAMES / 2; // 60
const M4_SUBFRAME_LEN: usize = SUBFRAME_FRAMES / 4; // 30
const M2_HISTORY_LEN: usize = HISTORY_FRAMES / 2; // 360
const M4_HISTORY_LEN: usize = HISTORY_FRAMES / 4; // 180
const M2_BUF_LEN: usize = M2_HISTORY_LEN + HIST_SLACK_SLOTS * M2_SUBFRAME_LEN + 16;
const M4_BUF_LEN: usize = M4_HISTORY_LEN + HIST_SLACK_SLOTS * M4_SUBFRAME_LEN + 16;

/// Persistent incremental 2x/4x Mid & Side downsampled history cache aligned with `history_buf`.
/// Both real packets (`append_to_history`) and PLC ticks update 6-bit dirty masks lazily so 0%-loss streaming never touches the cache.
struct CoarseHistoryCache {
    m2_mid: [f32; M2_BUF_LEN],
    m2_side: [f32; M2_BUF_LEN],
    m4_mid: [f32; M4_BUF_LEN],
    m4_side: [f32; M4_BUF_LEN],
    dirty_mid_mask: u8,
    dirty_side_mask: u8,
}

impl CoarseHistoryCache {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            m2_mid: [0.0; M2_BUF_LEN],
            m2_side: [0.0; M2_BUF_LEN],
            m4_mid: [0.0; M4_BUF_LEN],
            m4_side: [0.0; M4_BUF_LEN],
            dirty_mid_mask: 0,
            dirty_side_mask: 0,
        })
    }

    fn reset(&mut self) {
        self.m2_mid.fill(0.0);
        self.m2_side.fill(0.0);
        self.m4_mid.fill(0.0);
        self.m4_side.fill(0.0);
        self.dirty_mid_mask = 0;
        self.dirty_side_mask = 0;
    }
}

/// Downsample 120 stereo frames into 60 m2 + 30 m4 for a single chosen `r_sign` (+1.0 Mid or -1.0 Side).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn downsample_subframe_signed_avx512(
    src: *const f32,
    r_sign: f32,
    m2_dst: *mut f32,
    m4_dst: *mut f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let v_r_sign = _mm512_set1_ps(r_sign);
        let deint = _mm512_setr_epi32(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15);
        let ev32 = _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30);
        let od32 = _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31);

        macro_rules! load_16_m2 {
            ($off:expr) => {{
                let p = src.add($off);
                let v0 = _mm512_loadu_ps(p);
                let v1 = _mm512_loadu_ps(p.add(16));
                let v2 = _mm512_loadu_ps(p.add(32));
                let v3 = _mm512_loadu_ps(p.add(48));
                let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
                let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
                _mm512_permutexvar_ps(
                    deint,
                    _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD)),
                )
            }};
        }

        let m0 = load_16_m2!(0);
        let m1 = load_16_m2!(64);
        let m2 = load_16_m2!(128);
        let p3 = src.add(192);
        let v0 = _mm512_loadu_ps(p3);
        let v1 = _mm512_loadu_ps(p3.add(16));
        let v2 = _mm512_loadu_ps(p3.add(32));
        let v3 = _mm512_setzero_ps();
        let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
        let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
        let m3 = _mm512_permutexvar_ps(
            deint,
            _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD)),
        );

        _mm512_storeu_ps(m2_dst, m0);
        _mm512_storeu_ps(m2_dst.add(16), m1);
        _mm512_storeu_ps(m2_dst.add(32), m2);
        _mm512_mask_storeu_ps(m2_dst.add(48), 0x0FFF, m3);

        let q0 = _mm512_add_ps(_mm512_permutex2var_ps(m0, ev32, m1), _mm512_permutex2var_ps(m0, od32, m1));
        let q1 = _mm512_add_ps(_mm512_permutex2var_ps(m2, ev32, m3), _mm512_permutex2var_ps(m2, od32, m3));
        _mm512_storeu_ps(m4_dst, q0);
        _mm512_mask_storeu_ps(m4_dst.add(16), 0x3FFF, q1);
    }
}

/// Downsample 120 stereo frames into 30 m4 samples only (skips `deint` + m2 stores).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn downsample_subframe_m4_only_avx512(
    src: *const f32,
    r_sign: f32,
    m4_dst: *mut f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let v_r_sign = _mm512_set1_ps(r_sign);
        let q_ev = _mm512_setr_epi32(0, 8, 1, 9, 2, 10, 3, 11, 16, 24, 17, 25, 18, 26, 19, 27);
        let q_od = _mm512_setr_epi32(4, 12, 5, 13, 6, 14, 7, 15, 20, 28, 21, 29, 22, 30, 23, 31);

        macro_rules! load_16_m2_raw {
            ($off:expr) => {{
                let p = src.add($off);
                let v0 = _mm512_loadu_ps(p);
                let v1 = _mm512_loadu_ps(p.add(16));
                let v2 = _mm512_loadu_ps(p.add(32));
                let v3 = _mm512_loadu_ps(p.add(48));
                let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
                let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
                _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD))
            }};
        }

        let r0 = load_16_m2_raw!(0);
        let r1 = load_16_m2_raw!(64);
        let r2 = load_16_m2_raw!(128);
        let p3 = src.add(192);
        let v0 = _mm512_loadu_ps(p3);
        let v1 = _mm512_loadu_ps(p3.add(16));
        let v2 = _mm512_loadu_ps(p3.add(32));
        let v3 = _mm512_setzero_ps();
        let s01 = _mm512_fmadd_ps(_mm512_shuffle_ps(v0, v1, 0xDD), v_r_sign, _mm512_shuffle_ps(v0, v1, 0x88));
        let s23 = _mm512_fmadd_ps(_mm512_shuffle_ps(v2, v3, 0xDD), v_r_sign, _mm512_shuffle_ps(v2, v3, 0x88));
        let r3 = _mm512_add_ps(_mm512_shuffle_ps(s01, s23, 0x88), _mm512_shuffle_ps(s01, s23, 0xDD));

        let q0 = _mm512_add_ps(_mm512_permutex2var_ps(r0, q_ev, r1), _mm512_permutex2var_ps(r0, q_od, r1));
        let q1 = _mm512_add_ps(_mm512_permutex2var_ps(r2, q_ev, r3), _mm512_permutex2var_ps(r2, q_od, r3));
        _mm512_storeu_ps(m4_dst, q0);
        _mm512_mask_storeu_ps(m4_dst.add(16), 0x3FFF, q1);
    }
}

/// Zero-prefix-scan, zero-stack-buffer short-lag coarse scan (Zones 0 & 1: lags `16..=120`)
/// reading directly from `CoarseHistoryCache` with fused correlation + energy FMA loops.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn wsola_coarse_scan_short_cached_avx512(m2_hist_ptr: *const f32) -> (CoarseCand, CoarseCand) {
    unsafe {
        use core::arch::x86_64::*;
        let mp2 = m2_hist_ptr.add(284); // frame 568 / 2 = 284; 76 valid floats (284..360)

        let tb0 = _mm512_set1_ps(*mp2.add(60));
        let v48 = _mm512_loadu_ps(mp2.add(48));
        let v32 = _mm512_loadu_ps(mp2.add(32));
        let v16 = _mm512_loadu_ps(mp2.add(16));
        let v0 = _mm512_loadu_ps(mp2);
        let mut c48 = _mm512_mul_ps(tb0, v48);
        let mut e48 = _mm512_mul_ps(v48, v48);
        let mut c32 = _mm512_mul_ps(tb0, v32);
        let mut e32 = _mm512_mul_ps(v32, v32);
        let mut c16 = _mm512_mul_ps(tb0, v16);
        let mut e16 = _mm512_mul_ps(v16, v16);
        let mut c0 = _mm512_mul_ps(tb0, v0);
        let mut e0 = _mm512_mul_ps(v0, v0);

        for k in 1..16usize {
            let tb = _mm512_set1_ps(*mp2.add(60 + k));
            let v48 = _mm512_loadu_ps(mp2.add(48 + k));
            let v32 = _mm512_loadu_ps(mp2.add(32 + k));
            let v16 = _mm512_loadu_ps(mp2.add(16 + k));
            let v0 = _mm512_loadu_ps(mp2.add(k));
            c48 = _mm512_fmadd_ps(tb, v48, c48);
            e48 = _mm512_fmadd_ps(v48, v48, e48);
            c32 = _mm512_fmadd_ps(tb, v32, c32);
            e32 = _mm512_fmadd_ps(v32, v32, e32);
            c16 = _mm512_fmadd_ps(tb, v16, c16);
            e16 = _mm512_fmadd_ps(v16, v16, e16);
            c0 = _mm512_fmadd_ps(tb, v0, c0);
            e0 = _mm512_fmadd_ps(v0, v0, e0);
        }

        let eps2 = _mm512_set1_ps(4e-6f32);
        let abs_mask512 = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        let lane_off2 = _mm512_setr_epi32(0, -2, -4, -6, -8, -10, -12, -14, -16, -18, -20, -22, -24, -26, -28, -30);

        macro_rules! score_2x {
            ($corr16:expr, $e16:expr) => {{
                let ener16 = _mm512_add_ps($e16, eps2);
                let r = _mm512_rcp14_ps(ener16);
                let abs_c = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512($corr16), abs_mask512));
                _mm512_mul_ps(_mm512_mul_ps($corr16, abs_c), r)
            }};
        }

        let neg_inf = _mm512_set1_ps(f32::MIN);

        macro_rules! scrub_nan {
            ($v:expr) => {{
                let v = $v;
                _mm512_mask_mov_ps(neg_inf, _mm512_cmp_ps_mask(v, v, _CMP_ORD_Q), v)
            }};
        }

        macro_rules! finish_zone {
            ($best_sc:expr, $best_lg:expr) => {{
                let clean_sc = scrub_nan!($best_sc);
                let max_s = _mm512_reduce_max_ps(clean_sc);
                let eq = _mm512_cmp_ps_mask(clean_sc, _mm512_set1_ps(max_s), _CMP_EQ_OQ) as u32;
                let lane = if eq == 0 { 0i32 } else { (31 - eq.leading_zeros()) as i32 };
                let lag_i32 = _mm_cvtsi128_si32(_mm512_castsi512_si128(
                    _mm512_permutexvar_epi32(_mm512_set1_epi32(lane), $best_lg),
                ));
                CoarseCand {
                    lag: lag_i32 as usize,
                    radius: 1,
                    score: if eq == 0 { f32::MIN } else { max_s },
                }
            }};
        }

        let sc_32 = scrub_nan!(score_2x!(c32, e32));
        let mut best_sc = sc_32;
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(56), lane_off2);
        let sc_48 = score_2x!(c48, e48);
        let lg_48 = _mm512_add_epi32(_mm512_set1_epi32(24), lane_off2);
        let gt = _mm512_mask_cmp_ps_mask(0x001F, sc_48, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_48);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_48);
        let z0 = finish_zone!(best_sc, best_lg);

        let mut best_sc = scrub_nan!(score_2x!(c16, e16));
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(88), lane_off2);
        let sc_0 = score_2x!(c0, e0);
        let lg_0 = _mm512_add_epi32(_mm512_set1_epi32(120), lane_off2);
        let gt = _mm512_cmp_ps_mask(sc_0, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_0);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_0);
        let z1 = finish_zone!(best_sc, best_lg);

        (z0, z1)
    }
}

/// Zero-prefix-scan long-lag coarse scan (Zones 2, 3, 4: lags `124..=600`)
/// reading directly from `CoarseHistoryCache` with fused correlation + energy FMA loops
/// and 4x neighbor-guided narrowing (`radius = 1`, 3 lags per zone instead of 5).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn wsola_coarse_scan_long_cached_avx512(m4_hist_ptr: *const f32) -> [CoarseCand; 3] {
    unsafe {
        use core::arch::x86_64::*;
        let mp4 = m4_hist_ptr.add(22); // frame 88 / 4 = 22; 158 valid floats (22..180)

        let tb0 = _mm512_set1_ps(*mp4.add(150));
        let v104 = _mm512_loadu_ps(mp4.add(104));
        let v88 = _mm512_loadu_ps(mp4.add(88));
        let v72 = _mm512_loadu_ps(mp4.add(72));
        let v56 = _mm512_loadu_ps(mp4.add(56));
        let v40 = _mm512_loadu_ps(mp4.add(40));
        let v24 = _mm512_loadu_ps(mp4.add(24));
        let v8 = _mm512_loadu_ps(mp4.add(8));
        let v0 = _mm512_loadu_ps(mp4);

        let mut c104 = _mm512_mul_ps(tb0, v104);
        let mut e104 = _mm512_mul_ps(v104, v104);
        let mut c88 = _mm512_mul_ps(tb0, v88);
        let mut e88 = _mm512_mul_ps(v88, v88);
        let mut c72 = _mm512_mul_ps(tb0, v72);
        let mut e72 = _mm512_mul_ps(v72, v72);
        let mut c56 = _mm512_mul_ps(tb0, v56);
        let mut e56 = _mm512_mul_ps(v56, v56);
        let mut c40 = _mm512_mul_ps(tb0, v40);
        let mut e40 = _mm512_mul_ps(v40, v40);
        let mut c24 = _mm512_mul_ps(tb0, v24);
        let mut e24 = _mm512_mul_ps(v24, v24);
        let mut c8 = _mm512_mul_ps(tb0, v8);
        let mut e8 = _mm512_mul_ps(v8, v8);
        let mut c0 = _mm512_mul_ps(tb0, v0);
        let mut e0 = _mm512_mul_ps(v0, v0);

        for k in 1..8usize {
            let tb = _mm512_set1_ps(*mp4.add(150 + k));
            let v104 = _mm512_loadu_ps(mp4.add(104 + k));
            let v88 = _mm512_loadu_ps(mp4.add(88 + k));
            let v72 = _mm512_loadu_ps(mp4.add(72 + k));
            let v56 = _mm512_loadu_ps(mp4.add(56 + k));
            let v40 = _mm512_loadu_ps(mp4.add(40 + k));
            let v24 = _mm512_loadu_ps(mp4.add(24 + k));
            let v8 = _mm512_loadu_ps(mp4.add(8 + k));
            let v0 = _mm512_loadu_ps(mp4.add(k));
            c104 = _mm512_fmadd_ps(tb, v104, c104);
            e104 = _mm512_fmadd_ps(v104, v104, e104);
            c88 = _mm512_fmadd_ps(tb, v88, c88);
            e88 = _mm512_fmadd_ps(v88, v88, e88);
            c72 = _mm512_fmadd_ps(tb, v72, c72);
            e72 = _mm512_fmadd_ps(v72, v72, e72);
            c56 = _mm512_fmadd_ps(tb, v56, c56);
            e56 = _mm512_fmadd_ps(v56, v56, e56);
            c40 = _mm512_fmadd_ps(tb, v40, c40);
            e40 = _mm512_fmadd_ps(v40, v40, e40);
            c24 = _mm512_fmadd_ps(tb, v24, c24);
            e24 = _mm512_fmadd_ps(v24, v24, e24);
            c8 = _mm512_fmadd_ps(tb, v8, c8);
            e8 = _mm512_fmadd_ps(v8, v8, e8);
            c0 = _mm512_fmadd_ps(tb, v0, c0);
            e0 = _mm512_fmadd_ps(v0, v0, e0);
        }

        let eps4 = _mm512_set1_ps(16e-6f32);
        let neg_inf = _mm512_set1_ps(f32::MIN);
        let abs_mask512 = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        let lane_off4 = _mm512_setr_epi32(0, -4, -8, -12, -16, -20, -24, -28, -32, -36, -40, -44, -48, -52, -56, -60);

        macro_rules! score_4x {
            ($corr16:expr, $e16:expr) => {{
                let ener16 = _mm512_add_ps($e16, eps4);
                let r = _mm512_rcp14_ps(ener16);
                let abs_c = _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512($corr16), abs_mask512));
                _mm512_mul_ps(_mm512_mul_ps($corr16, abs_c), r)
            }};
        }

        let sc_0 = _mm512_mask_mov_ps(neg_inf, 0x00FF, score_4x!(c0, e0));
        let sc_8 = score_4x!(c8, e8);
        let sc_24 = score_4x!(c24, e24);
        let sc_40 = score_4x!(c40, e40);
        let sc_56 = score_4x!(c56, e56);
        let sc_72 = score_4x!(c72, e72);
        let sc_88 = score_4x!(c88, e88);
        let sc_104 = score_4x!(c104, e104);

        let mut sc_tbl = [f32::MIN; 128];
        let sp = sc_tbl.as_mut_ptr();
        _mm512_storeu_ps(sp, sc_0);
        _mm512_storeu_ps(sp.add(8), sc_8);
        _mm512_storeu_ps(sp.add(24), sc_24);
        _mm512_storeu_ps(sp.add(40), sc_40);
        _mm512_storeu_ps(sp.add(56), sc_56);
        _mm512_storeu_ps(sp.add(72), sc_72);
        _mm512_storeu_ps(sp.add(88), sc_88);
        _mm512_storeu_ps(sp.add(104), sc_104);

        macro_rules! scrub_nan {
            ($v:expr) => {{
                let v = $v;
                _mm512_mask_mov_ps(neg_inf, _mm512_cmp_ps_mask(v, v, _CMP_ORD_Q), v)
            }};
        }

        macro_rules! finish_zone {
            ($best_sc:expr, $best_lg:expr, $default_lag:expr) => {{
                let clean_sc = scrub_nan!($best_sc);
                let max_s = _mm512_reduce_max_ps(clean_sc);
                if max_s <= f32::MIN {
                    CoarseCand {
                        lag: $default_lag,
                        radius: 2,
                        score: f32::MIN,
                    }
                } else {
                    let eq = _mm512_cmp_ps_mask(clean_sc, _mm512_set1_ps(max_s), _CMP_EQ_OQ) as u32;
                    let lane = if eq == 0 { 0i32 } else { (31 - eq.leading_zeros()) as i32 };
                    let lag_i32 = _mm_cvtsi128_si32(_mm512_castsi512_si128(
                        _mm512_permutexvar_epi32(_mm512_set1_epi32(lane), $best_lg),
                    ));
                    let raw_lag = lag_i32 as usize;
                    let (narrow_lag, radius) = if eq != 0 && (124..=600).contains(&raw_lag) {
                        let idx = (600 - raw_lag) / 4;
                        let s_hi = if idx > 0 { *sp.add(idx - 1) } else { f32::MIN };
                        let s_lo = if idx + 1 < 120 { *sp.add(idx + 1) } else { f32::MIN };
                        if s_lo > s_hi {
                            (raw_lag - 1, 1usize)
                        } else {
                            ((raw_lag + 1).min(600), 1usize)
                        }
                    } else {
                        ($default_lag, 2usize)
                    };
                    CoarseCand {
                        lag: narrow_lag,
                        radius,
                        score: if eq == 0 { f32::MIN } else { max_s },
                    }
                }
            }};
        }

        let mut best_sc = scrub_nan!(sc_104);
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(184), lane_off4);
        let lg_88 = _mm512_add_epi32(_mm512_set1_epi32(248), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_88, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_88);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_88);
        let z2 = finish_zone!(best_sc, best_lg, 152);

        let mut best_sc = scrub_nan!(sc_72);
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(312), lane_off4);
        let lg_56 = _mm512_add_epi32(_mm512_set1_epi32(376), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_56, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_56);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_56);
        let z3 = finish_zone!(best_sc, best_lg, 280);

        let mut best_sc = scrub_nan!(sc_40);
        let mut best_lg = _mm512_add_epi32(_mm512_set1_epi32(440), lane_off4);
        let lg_24 = _mm512_add_epi32(_mm512_set1_epi32(504), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_24, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_24);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_24);

        let lg_8 = _mm512_add_epi32(_mm512_set1_epi32(568), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_8, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_8);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_8);

        let lg_0 = _mm512_add_epi32(_mm512_set1_epi32(600), lane_off4);
        let gt = _mm512_cmp_ps_mask(sc_0, best_sc, _CMP_GT_OQ);
        best_sc = _mm512_mask_mov_ps(best_sc, gt, sc_0);
        best_lg = _mm512_mask_mov_epi32(best_lg, gt, lg_0);
        let z4 = finish_zone!(best_sc, best_lg, 408);

        [z2, z3, z4]
    }
}

/// Cached AVX-512F pitch period finder: lazily syncs only dirty subframes of `CoarseHistoryCache`
/// for the chosen Mid/Side sign, reusing already-loaded template vectors `t0..t3`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn find_best_pitch_period_cached_avx512(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    t0: core::arch::x86_64::__m512,
    t1: core::arch::x86_64::__m512,
    t2: core::arch::x86_64::__m512,
    t3: core::arch::x86_64::__m512,
) -> (usize, f32) {
    unsafe {
        use core::arch::x86_64::*;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let h_ptr = history.as_ptr();

        let tmpl_energy = _mm512_reduce_add_ps(_mm512_add_ps(
            _mm512_fmadd_ps(t2, t2, _mm512_mul_ps(t0, t0)),
            _mm512_fmadd_ps(t3, t3, _mm512_mul_ps(t1, t1)),
        ));
        let early_exit_thresh = tmpl_energy * 0.998004;

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let x0 = _mm512_loadu_ps(cp);
            let x1 = _mm512_loadu_ps(cp.add(16));
            let x2 = _mm512_loadu_ps(cp.add(32));
            let x3 = _mm512_loadu_ps(cp.add(48));
            let c0 = _mm512_fmadd_ps(t2, x2, _mm512_mul_ps(t0, x0));
            let c1 = _mm512_fmadd_ps(t3, x3, _mm512_mul_ps(t1, x1));
            let e0 = _mm512_fmadd_ps(x2, x2, _mm512_mul_ps(x0, x0));
            let e1 = _mm512_fmadd_ps(x3, x3, _mm512_mul_ps(x1, x1));
            let corr = _mm512_reduce_add_ps(_mm512_add_ps(c0, c1));
            let energy = _mm512_reduce_add_ps(_mm512_add_ps(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / energy
        };

        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_center_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        macro_rules! refine_cand {
            ($cand:expr) => {{
                let cand: CoarseCand = $cand;
                let lo = cand.lag.saturating_sub(cand.radius).max(16);
                let hi = (cand.lag + cand.radius).min(600);
                let count = hi - lo + 1;
                let mut local_scores = [0.0f32; 5];
                if count == 3 {
                    let s3 = eval_3_consec_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, lo);
                    local_scores[0..3].copy_from_slice(&s3);
                } else if count == 4 {
                    let s4 = eval_4_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, [lo, lo + 1, lo + 2, lo + 3]);
                    local_scores[0..4].copy_from_slice(&s4);
                } else {
                    for (idx, lag) in (lo..=hi).enumerate() {
                        local_scores[idx] = eval_lag(lag);
                    }
                }
                let mut local_lag = cand.lag;
                let mut local_score = f32::MIN;
                let mut local_idx = 0usize;
                for (idx, &score) in local_scores.iter().enumerate().take(count) {
                    if score > local_score {
                        local_score = score;
                        local_lag = lo + idx;
                        local_idx = idx;
                    }
                }
                let mut cmp_score = local_score;
                if local_idx > 0 && local_lag < hi {
                    let s_m = local_scores[local_idx - 1];
                    let s_p = local_scores[local_idx + 1];
                    let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                    if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                        let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                        cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                    }
                }
                let threshold = if best_score == f32::MIN {
                    f32::MIN
                } else {
                    best_score + best_score.abs() * 0.002
                };
                if cmp_score > threshold {
                    best_score = cmp_score;
                    best_center_score = local_score;
                    best_lag = local_lag;
                    best_sm = if local_idx > 0 { Some(local_scores[local_idx - 1]) } else { None };
                    best_sp = if local_lag < hi { Some(local_scores[local_idx + 1]) } else { None };
                }
            }};
        }

        let r_sign = wsola_mid_side_sign_avx512(t0, t1, t2, t3);
        let m2_head = hist_head / 4;
        let m4_head = hist_head / 8;
        let (m2_ptr, m4_ptr, dirty_mask) = if r_sign > 0.0 {
            (
                coarse.m2_mid.as_mut_ptr().add(m2_head),
                coarse.m4_mid.as_mut_ptr().add(m4_head),
                &mut coarse.dirty_mid_mask,
            )
        } else {
            (
                coarse.m2_side.as_mut_ptr().add(m2_head),
                coarse.m4_side.as_mut_ptr().add(m4_head),
                &mut coarse.dirty_side_mask,
            )
        };

        // Stage 1A: sync only bits 0..2 (subframes 4 & 5, frames 480..720) if dirty.
        let short_dirty = *dirty_mask & 0x03;
        if short_dirty != 0 {
            if (short_dirty & 0x01) != 0 {
                downsample_subframe_signed_avx512(
                    h_ptr.add(5 * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m2_ptr.add(5 * M2_SUBFRAME_LEN),
                    m4_ptr.add(5 * M4_SUBFRAME_LEN),
                );
            }
            if (short_dirty & 0x02) != 0 {
                downsample_subframe_signed_avx512(
                    h_ptr.add(4 * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m2_ptr.add(4 * M2_SUBFRAME_LEN),
                    m4_ptr.add(4 * M4_SUBFRAME_LEN),
                );
            }
            *dirty_mask &= !0x03;
        }

        let (z0, z1) = wsola_coarse_scan_short_cached_avx512(m2_ptr);
        let short_max = z0.score.max(z1.score);
        if z0.score >= short_max * 0.85 || z0.score <= 0.0 {
            refine_cand!(z0);
        }
        if best_center_score < early_exit_thresh && (z1.score >= short_max * 0.85 || z1.score <= 0.0) {
            refine_cand!(z1);
        }

        // Stage 1B + 2B: sync any remaining dirty subframes (bits 2..6) only if short scan didn't early-exit.
        if best_center_score < early_exit_thresh {
            let mut rem = *dirty_mask & 0x3F;
            while rem != 0 {
                let b = rem.trailing_zeros() as usize;
                rem &= rem - 1;
                let s = 5 - b;
                downsample_subframe_m4_only_avx512(
                    h_ptr.add(s * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m4_ptr.add(s * M4_SUBFRAME_LEN),
                );
            }
            *dirty_mask = 0;

            let [z2, z3, z4] = wsola_coarse_scan_long_cached_avx512(m4_ptr);
            let long_max = z2.score.max(z3.score).max(z4.score);
            let mut refined_coarse = f32::MIN;
            for z in [z2, z3, z4] {
                if best_center_score >= early_exit_thresh {
                    break;
                }
                if (z.score >= long_max * 0.90 && z.score > refined_coarse * 1.02) || z.score <= 0.0 {
                    refine_cand!(z);
                    if z.score > refined_coarse {
                        refined_coarse = z.score;
                    }
                }
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = best_sm.unwrap_or_else(|| eval_lag(best_lag - 1));
            let s_p = best_sp.unwrap_or_else(|| eval_lag(best_lag + 1));
            parabolic_sub_sample_free(s_m, best_center_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

/// Hybrid 2x/4x anti-aliased Mid/Side vertical 16-lag AVX-512F coarse pitch scan across all 5 zones.
#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
unsafe fn wsola_coarse_scan_avx512(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    top: &mut [CoarseCand; 5],
) -> usize {
    unsafe {
        let h_ptr = history.as_ptr();
        use core::arch::x86_64::_mm512_loadu_ps;
        let tp = h_ptr.add(688 * 2);
        let r_sign = wsola_mid_side_sign_avx512(
            _mm512_loadu_ps(tp),
            _mm512_loadu_ps(tp.add(16)),
            _mm512_loadu_ps(tp.add(32)),
            _mm512_loadu_ps(tp.add(48)),
        );
        let (z0, z1, m2_tail) = wsola_coarse_scan_short_avx512(h_ptr, r_sign);
        let [z2, z3, z4] = wsola_coarse_scan_long_avx512(h_ptr, r_sign, m2_tail);
        *top = [z0, z1, z2, z3, z4];
        5
    }
}

/// Evaluate 3 consecutive lags `[lo, lo+1, lo+2]` at full 32-frame stereo resolution using
/// O(1) sliding-window energy (only 1 energy accumulation + 2 scalar updates instead of 4 full energy sums).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn eval_3_consec_lags_full_avx512(
    h_ptr: *const f32,
    template_start: usize,
    t0: core::arch::x86_64::__m512,
    t1: core::arch::x86_64::__m512,
    t2: core::arch::x86_64::__m512,
    t3: core::arch::x86_64::__m512,
    lo: usize,
) -> [f32; 3] {
    unsafe {
        use core::arch::x86_64::*;
        let p0 = h_ptr.add((template_start - lo) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);

        let x00 = _mm512_loadu_ps(p0);
        let mut c0 = _mm512_mul_ps(t0, x00);
        let mut e0 = _mm512_mul_ps(x00, x00);
        let mut c1 = _mm512_mul_ps(t0, _mm512_loadu_ps(p1));
        let mut c2 = _mm512_mul_ps(t0, _mm512_loadu_ps(p2));

        let x01 = _mm512_loadu_ps(p0.add(16));
        c0 = _mm512_fmadd_ps(t1, x01, c0);
        e0 = _mm512_fmadd_ps(x01, x01, e0);
        c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), c1);
        c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), c2);

        let x02 = _mm512_loadu_ps(p0.add(32));
        c0 = _mm512_fmadd_ps(t2, x02, c0);
        let mut e1 = _mm512_mul_ps(x02, x02);
        c1 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p1.add(32)), c1);
        c2 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p2.add(32)), c2);

        let x03 = _mm512_loadu_ps(p0.add(48));
        c0 = _mm512_fmadd_ps(t3, x03, c0);
        e1 = _mm512_fmadd_ps(x03, x03, e1);
        c1 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p1.add(48)), c1);
        c2 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p2.add(48)), c2);

        let corr4 = hsum4_512_ps(c0, c1, c2, _mm512_add_ps(e0, e1));
        let mut ca = [0.0f32; 4];
        _mm_storeu_ps(ca.as_mut_ptr(), corr4);

        let en0 = ca[3];
        let a1l = *p0.sub(2);
        let a1r = *p0.sub(1);
        let s1l = *p0.add(62);
        let s1r = *p0.add(63);
        let en1 = (en0 + (a1l * a1l + a1r * a1r) - (s1l * s1l + s1r * s1r)).max(0.0);
        let a2l = *p0.sub(4);
        let a2r = *p0.sub(3);
        let s2l = *p0.add(60);
        let s2r = *p0.add(61);
        let en2 = (en1 + (a2l * a2l + a2r * a2r) - (s2l * s2l + s2r * s2r)).max(0.0);

        let c_v = _mm_setr_ps(ca[0], ca[1], ca[2], 0.0);
        let e_v = _mm_setr_ps(en0 + 1e-6f32, en1 + 1e-6f32, en2 + 1e-6f32, 1.0f32);
        let r_v = _mm_rcp_ps(e_v);
        let r_v = _mm_mul_ps(r_v, _mm_sub_ps(_mm_set1_ps(2.0f32), _mm_mul_ps(e_v, r_v)));
        let abs_m = _mm_castsi128_ps(_mm_set1_epi32(0x7FFF_FFFFu32 as i32));
        let sc = _mm_mul_ps(_mm_mul_ps(c_v, _mm_and_ps(c_v, abs_m)), r_v);
        let mut out = [0.0f32; 4];
        _mm_storeu_ps(out.as_mut_ptr(), sc);
        [out[0], out[1], out[2]]
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn eval_4_lags_full_avx512(
    h_ptr: *const f32,
    template_start: usize,
    t0: core::arch::x86_64::__m512,
    t1: core::arch::x86_64::__m512,
    t2: core::arch::x86_64::__m512,
    t3: core::arch::x86_64::__m512,
    lags: [usize; 4],
) -> [f32; 4] {
    unsafe {
        use core::arch::x86_64::*;
        let p0 = h_ptr.add((template_start - lags[0]) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);
        let p3 = p0.sub(6);

        let x00 = _mm512_loadu_ps(p0);
        let mut c0 = _mm512_mul_ps(t0, x00);
        let mut e0 = _mm512_mul_ps(x00, x00);
        let mut c1 = _mm512_mul_ps(t0, _mm512_loadu_ps(p1));
        let mut c2 = _mm512_mul_ps(t0, _mm512_loadu_ps(p2));
        let mut c3 = _mm512_mul_ps(t0, _mm512_loadu_ps(p3));

        let x01 = _mm512_loadu_ps(p0.add(16));
        c0 = _mm512_fmadd_ps(t1, x01, c0);
        e0 = _mm512_fmadd_ps(x01, x01, e0);
        c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), c1);
        c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), c2);
        c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), c3);

        let x02 = _mm512_loadu_ps(p0.add(32));
        c0 = _mm512_fmadd_ps(t2, x02, c0);
        let mut e1 = _mm512_mul_ps(x02, x02);
        c1 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p1.add(32)), c1);
        c2 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p2.add(32)), c2);
        c3 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p3.add(32)), c3);

        let x03 = _mm512_loadu_ps(p0.add(48));
        c0 = _mm512_fmadd_ps(t3, x03, c0);
        e1 = _mm512_fmadd_ps(x03, x03, e1);
        c1 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p1.add(48)), c1);
        c2 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p2.add(48)), c2);
        c3 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p3.add(48)), c3);

        let corr4 = hsum4_512_ps(c0, c1, c2, c3);
        let mut e_acc = _mm512_reduce_add_ps(_mm512_add_ps(e0, e1)) as f64;
        let en0 = (e_acc.max(0.0) as f32) + 1e-6f32;
        let mut step_e = |k: usize| -> f32 {
            let add_p = p0.sub(k * 2);
            let sub_p = p0.add(64 - k * 2);
            let al = *add_p as f64;
            let ar = *add_p.add(1) as f64;
            let sl = *sub_p as f64;
            let sr = *sub_p.add(1) as f64;
            e_acc += (al * al + ar * ar) - (sl * sl + sr * sr);
            (e_acc.max(0.0) as f32) + 1e-6f32
        };
        let ener4 = _mm_setr_ps(en0, step_e(1), step_e(2), step_e(3));
        let abs_mask = _mm_castsi128_ps(_mm_set1_epi32(0x7FFF_FFFFu32 as i32));
        let r4 = _mm_rcp_ps(ener4);
        let r4 = _mm_mul_ps(r4, _mm_sub_ps(_mm_set1_ps(2.0f32), _mm_mul_ps(ener4, r4)));
        let score4 = _mm_mul_ps(_mm_mul_ps(corr4, _mm_and_ps(corr4, abs_mask)), r4);
        let mut out = [0.0f32; 4];
        _mm_storeu_ps(out.as_mut_ptr(), score4);
        out
    }
}

/// Evaluate 8 consecutive full 32-frame (64-float) lags `[lo..lo+8]` with AVX-512F
/// and O(1) sliding window energy (saturates both 512-bit FMA ports, saves 28 ZMM energy FMAs).
#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn eval_8_consec_lags_full_avx512(
    h_ptr: *const f32,
    template_start: usize,
    t0: core::arch::x86_64::__m512,
    t1: core::arch::x86_64::__m512,
    t2: core::arch::x86_64::__m512,
    t3: core::arch::x86_64::__m512,
    lo: usize,
) -> ([f32; 8], f64) {
    unsafe {
        use core::arch::x86_64::*;
        let p0 = h_ptr.add((template_start - lo) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);
        let p3 = p0.sub(6);
        let p4 = p0.sub(8);
        let p5 = p0.sub(10);
        let p6 = p0.sub(12);
        let p7 = p0.sub(14);

        let x00 = _mm512_loadu_ps(p0);
        let mut c0 = _mm512_mul_ps(t0, x00);
        let mut e0 = _mm512_mul_ps(x00, x00);
        let mut c1 = _mm512_mul_ps(t0, _mm512_loadu_ps(p1));
        let mut c2 = _mm512_mul_ps(t0, _mm512_loadu_ps(p2));
        let mut c3 = _mm512_mul_ps(t0, _mm512_loadu_ps(p3));
        let mut c4 = _mm512_mul_ps(t0, _mm512_loadu_ps(p4));
        let mut c5 = _mm512_mul_ps(t0, _mm512_loadu_ps(p5));
        let mut c6 = _mm512_mul_ps(t0, _mm512_loadu_ps(p6));
        let mut c7 = _mm512_mul_ps(t0, _mm512_loadu_ps(p7));

        let x01 = _mm512_loadu_ps(p0.add(16));
        c0 = _mm512_fmadd_ps(t1, x01, c0);
        e0 = _mm512_fmadd_ps(x01, x01, e0);
        c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), c1);
        c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), c2);
        c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), c3);
        c4 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p4.add(16)), c4);
        c5 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p5.add(16)), c5);
        c6 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p6.add(16)), c6);
        c7 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p7.add(16)), c7);

        let x02 = _mm512_loadu_ps(p0.add(32));
        c0 = _mm512_fmadd_ps(t2, x02, c0);
        let mut e1 = _mm512_mul_ps(x02, x02);
        c1 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p1.add(32)), c1);
        c2 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p2.add(32)), c2);
        c3 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p3.add(32)), c3);
        c4 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p4.add(32)), c4);
        c5 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p5.add(32)), c5);
        c6 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p6.add(32)), c6);
        c7 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(p7.add(32)), c7);

        let x03 = _mm512_loadu_ps(p0.add(48));
        c0 = _mm512_fmadd_ps(t3, x03, c0);
        e1 = _mm512_fmadd_ps(x03, x03, e1);
        c1 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p1.add(48)), c1);
        c2 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p2.add(48)), c2);
        c3 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p3.add(48)), c3);
        c4 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p4.add(48)), c4);
        c5 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p5.add(48)), c5);
        c6 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p6.add(48)), c6);
        c7 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(p7.add(48)), c7);

        let corr8 = hsum8_512_ps(c0, c1, c2, c3, c4, c5, c6, c7);
        let e_base = _mm512_reduce_add_ps(_mm512_add_ps(e0, e1));
        let add_v = _mm512_loadu_ps(p0.sub(16));
        let sub_v = _mm512_loadu_ps(p0.add(48));
        let diff_sq = _mm512_fmsub_ps(add_v, add_v, _mm512_mul_ps(sub_v, sub_v));
        let lo_h = _mm512_castps512_ps256(diff_sq);
        let hi_h = _mm256_castpd_ps(_mm512_extractf64x4_pd(_mm512_castps_pd(diff_sq), 1));
        let pair = _mm256_hadd_ps(lo_h, hi_h);
        let d_ord = _mm256_permutevar8x32_ps(pair, _mm256_setr_epi32(0, 7, 6, 3, 2, 5, 4, 1));
        let z256 = _mm256_setzero_ps();
        let d_zero0 = _mm256_blend_ps(d_ord, z256, 0x01);
        let s1 = _mm256_add_ps(d_zero0, _mm256_castsi256_ps(_mm256_slli_si256(_mm256_castps_si256(d_zero0), 4)));
        let s2 = _mm256_add_ps(s1, _mm256_castsi256_ps(_mm256_slli_si256(_mm256_castps_si256(s1), 8)));
        let hi_carry = _mm256_permute2f128_ps(z256, _mm256_permute_ps(s2, 0xFF), 0x20);
        let pref = _mm256_add_ps(s2, hi_carry);
        let e_raw8 = _mm256_add_ps(_mm256_set1_ps(e_base), pref);
        let ener8 = _mm256_add_ps(_mm256_max_ps(e_raw8, z256), _mm256_set1_ps(1e-6f32));
        let abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
        let score8 = _mm256_div_ps(_mm256_mul_ps(corr8, _mm256_and_ps(corr8, abs_mask)), ener8);
        let mut out = [0.0f32; 8];
        _mm256_storeu_ps(out.as_mut_ptr(), score8);
        let hi128 = _mm256_extractf128_ps(e_raw8, 1);
        let e_acc = _mm_cvtss_f32(_mm_shuffle_ps(hi128, hi128, 0xFF)) as f64;
        (out, e_acc)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn find_best_pitch_period_avx512(
    history: &[f32; HISTORY_STEREO_SAMPLES],
) -> (usize, f32) {
    unsafe {
        use core::arch::x86_64::*;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let h_ptr = history.as_ptr();
        let tp = h_ptr.add(template_start * 2);
        let t0 = _mm512_loadu_ps(tp);
        let t1 = _mm512_loadu_ps(tp.add(16));
        let t2 = _mm512_loadu_ps(tp.add(32));
        let t3 = _mm512_loadu_ps(tp.add(48));

        // Exact full-template energy ||T||^2 for Cauchy-Schwarz branch-and-bound early exit:
        // by Cauchy-Schwarz, no lag can exceed ||T||^2, so once a shorter lag satisfies
        // `best_center_score * 1.002 >= tmpl_energy`, no longer lag can ever beat the 0.2% anti-harmonic margin
        // (since `best_score >= best_center_score` for every accepted parabolic peak).
        let tmpl_energy = _mm512_reduce_add_ps(_mm512_add_ps(
            _mm512_fmadd_ps(t2, t2, _mm512_mul_ps(t0, t0)),
            _mm512_fmadd_ps(t3, t3, _mm512_mul_ps(t1, t1)),
        ));
        let early_exit_thresh = tmpl_energy * 0.998004;

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let x0 = _mm512_loadu_ps(cp);
            let x1 = _mm512_loadu_ps(cp.add(16));
            let x2 = _mm512_loadu_ps(cp.add(32));
            let x3 = _mm512_loadu_ps(cp.add(48));
            let c0 = _mm512_fmadd_ps(t2, x2, _mm512_mul_ps(t0, x0));
            let c1 = _mm512_fmadd_ps(t3, x3, _mm512_mul_ps(t1, x1));
            let e0 = _mm512_fmadd_ps(x2, x2, _mm512_mul_ps(x0, x0));
            let e1 = _mm512_fmadd_ps(x3, x3, _mm512_mul_ps(x1, x1));
            let corr = _mm512_reduce_add_ps(_mm512_add_ps(c0, c1));
            let energy = _mm512_reduce_add_ps(_mm512_add_ps(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / energy
        };

        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_center_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        macro_rules! refine_cand {
            ($cand:expr) => {{
                let cand: CoarseCand = $cand;
                let lo = cand.lag.saturating_sub(cand.radius).max(16);
                let hi = (cand.lag + cand.radius).min(600);
                let count = hi - lo + 1;
                let mut local_scores = [0.0f32; 5];
                if count >= 4 {
                    let s4 = eval_4_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, [lo, lo + 1, lo + 2, lo + 3]);
                    local_scores[0..4].copy_from_slice(&s4);
                    if count == 5 {
                        local_scores[4] = eval_lag(lo + 4);
                    }
                } else if count == 3 {
                    let s3 = eval_3_consec_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, lo);
                    local_scores[0..3].copy_from_slice(&s3);
                } else {
                    for (idx, lag) in (lo..=hi).enumerate() {
                        local_scores[idx] = eval_lag(lag);
                    }
                }
                let mut local_lag = cand.lag;
                let mut local_score = f32::MIN;
                let mut local_idx = 0usize;
                for (idx, &score) in local_scores.iter().enumerate().take(count) {
                    if score > local_score {
                        local_score = score;
                        local_lag = lo + idx;
                        local_idx = idx;
                    }
                }
                let mut cmp_score = local_score;
                if local_idx > 0 && local_lag < hi {
                    let s_m = local_scores[local_idx - 1];
                    let s_p = local_scores[local_idx + 1];
                    let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                    if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                        let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                        cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                    }
                }
                let threshold = if best_score == f32::MIN {
                    f32::MIN
                } else {
                    best_score + best_score.abs() * 0.002
                };
                if cmp_score > threshold {
                    best_score = cmp_score;
                    best_center_score = local_score;
                    best_lag = local_lag;
                    best_sm = if local_idx > 0 { Some(local_scores[local_idx - 1]) } else { None };
                    best_sp = if local_lag < hi { Some(local_scores[local_idx + 1]) } else { None };
                }
            }};
        }

        // Stage 1A + 2A: Short-lag scan (Zones 0 & 1: lags 16..=120, only 5 ZMM blocks!).
        let r_sign = wsola_mid_side_sign_avx512(t0, t1, t2, t3);
        let (z0, z1, m2_tail) = wsola_coarse_scan_short_avx512(h_ptr, r_sign);
        let short_max = z0.score.max(z1.score);
        if z0.score >= short_max * 0.70 || z0.score <= 0.0 {
            refine_cand!(z0);
        }
        if best_center_score < early_exit_thresh && (z1.score >= short_max * 0.70 || z1.score <= 0.0) {
            refine_cand!(z1);
        }

        // Stage 1B + 2B: Only scan long lags (124..=600) if short lags did not prove Cauchy-Schwarz optimality!
        if best_center_score < early_exit_thresh {
            let [z2, z3, z4] = wsola_coarse_scan_long_avx512(h_ptr, r_sign, m2_tail);
            for z in [z2, z3, z4] {
                if best_center_score >= early_exit_thresh {
                    break;
                }
                refine_cand!(z);
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = best_sm.unwrap_or_else(|| eval_lag(best_lag - 1));
            let s_p = best_sp.unwrap_or_else(|| eval_lag(best_lag + 1));
            parabolic_sub_sample_free(s_m, best_center_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
unsafe fn refine_pitch_period_local_avx512(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    center_lag: usize,
) -> (usize, f32) {
    unsafe {
        use core::arch::x86_64::*;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let h_ptr = history.as_ptr();
        let tp = h_ptr.add(template_start * 2);
        let t0 = _mm512_loadu_ps(tp);
        let t1 = _mm512_loadu_ps(tp.add(16));
        let t2 = _mm512_loadu_ps(tp.add(32));
        let t3 = _mm512_loadu_ps(tp.add(48));

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let x0 = _mm512_loadu_ps(cp);
            let x1 = _mm512_loadu_ps(cp.add(16));
            let x2 = _mm512_loadu_ps(cp.add(32));
            let x3 = _mm512_loadu_ps(cp.add(48));
            let c0 = _mm512_fmadd_ps(t2, x2, _mm512_mul_ps(t0, x0));
            let c1 = _mm512_fmadd_ps(t3, x3, _mm512_mul_ps(t1, x1));
            let e0 = _mm512_fmadd_ps(x2, x2, _mm512_mul_ps(x0, x0));
            let e1 = _mm512_fmadd_ps(x3, x3, _mm512_mul_ps(x1, x1));
            let corr = _mm512_reduce_add_ps(_mm512_add_ps(c0, c1));
            let energy = _mm512_reduce_add_ps(_mm512_add_ps(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / energy
        };

        let clamped_center = center_lag.clamp(16, 600);
        // Fast path: evaluate [center-1, center, center+1] in a single 4-lag batch.
        // If the center lag already achieves >= 99.6% of template energy (r >= 0.998) and is a
        // local maximum vs ±1, Cauchy-Schwarz guarantees no significant improvement in ±2..±4.
        if clamped_center > 16 && clamped_center < 600 {
            let tmpl_energy = _mm512_reduce_add_ps(_mm512_add_ps(
                _mm512_fmadd_ps(t2, t2, _mm512_mul_ps(t0, t0)),
                _mm512_fmadd_ps(t3, t3, _mm512_mul_ps(t1, t1)),
            ));
            let [s_m, s_0, s_p] = eval_3_consec_lags_full_avx512(
                h_ptr,
                template_start,
                t0,
                t1,
                t2,
                t3,
                clamped_center - 1,
            );
            if s_0 >= s_m && s_0 >= s_p {
                let frac = parabolic_sub_sample_free(s_m, s_0, s_p);
                if s_0 >= tmpl_energy * 0.996004 {
                    return (clamped_center, frac);
                }
            }
        }

        let lo = center_lag.saturating_sub(4).max(16);
        let hi = (center_lag + 4).min(600);
        let count = hi - lo + 1;
        let mut scores = [0.0f32; 9];
        if count >= 8 {
            let (s8, _) = eval_8_consec_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, lo);
            scores[0..8].copy_from_slice(&s8);
            if count == 9 {
                scores[8] = eval_lag(lo + 8);
            }
        } else {
            for (idx, lag) in (lo..=hi).enumerate() {
                scores[idx] = eval_lag(lag);
            }
        }

        let mut best_lag = clamped_center;
        let mut best_score = f32::MIN;
        let mut best_idx = 0usize;
        for (idx, &score) in scores.iter().enumerate().take(count) {
            if score > best_score {
                best_score = score;
                best_lag = lo + idx;
                best_idx = idx;
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = if best_idx > 0 {
                scores[best_idx - 1]
            } else {
                eval_lag(best_lag - 1)
            };
            let s_p = if best_lag < hi {
                scores[best_idx + 1]
            } else {
                eval_lag(best_lag + 1)
            };
            parabolic_sub_sample_free(s_m, best_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn lerp_stereo_chunk_avx512(
    hist_ptr: *const f32,
    dst_ptr: *mut f32,
    frames: usize,
    a1: f32,
    scale: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let len = frames * 2;
        let v_a1 = _mm512_set1_ps(a1);
        let v_scale = _mm512_set1_ps(scale);
        let mut i = 0usize;
        if a1 == 0.0 {
            if scale == 1.0 {
                while i + 16 <= len {
                    _mm512_storeu_ps(dst_ptr.add(i), _mm512_loadu_ps(hist_ptr.add(i)));
                    i += 16;
                }
            } else {
                while i + 16 <= len {
                    _mm512_storeu_ps(dst_ptr.add(i), _mm512_mul_ps(_mm512_loadu_ps(hist_ptr.add(i)), v_scale));
                    i += 16;
                }
            }
        } else {
            while i + 16 <= len {
                let h0 = _mm512_loadu_ps(hist_ptr.add(i));
                let h1 = _mm512_loadu_ps(hist_ptr.add(i + 2));
                let out = _mm512_mul_ps(_mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0), v_scale);
                _mm512_storeu_ps(dst_ptr.add(i), out);
                i += 16;
            }
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let h0 = _mm512_maskz_loadu_ps(mask, hist_ptr.add(i));
            let h1 = _mm512_maskz_loadu_ps(mask, hist_ptr.add(i + 2));
            let out = _mm512_mul_ps(_mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0), v_scale);
            _mm512_mask_storeu_ps(dst_ptr.add(i), mask, out);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn lerp_xfade_chunk_avx512(
    base_ptr: *const f32,
    next_ptr: *const f32,
    w_ptr: *const f32,
    dst_ptr: *mut f32,
    frames: usize,
    a1: f32,
    a2: f32,
    scale: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let len = frames * 2;
        let v_a1 = _mm512_set1_ps(a1);
        let v_a2 = _mm512_set1_ps(a2);
        let v_scale = _mm512_set1_ps(scale);
        let mut i = 0usize;
        while i + 16 <= len {
            let b0 = _mm512_loadu_ps(base_ptr.add(i));
            let b1 = _mm512_loadu_ps(base_ptr.add(i + 2));
            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
            let n0 = _mm512_loadu_ps(next_ptr.add(i));
            let n1 = _mm512_loadu_ps(next_ptr.add(i + 2));
            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
            let w = _mm512_loadu_ps(w_ptr.add(i));
            let out = _mm512_mul_ps(_mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0), v_scale);
            _mm512_storeu_ps(dst_ptr.add(i), out);
            i += 16;
        }
        let rem = len - i;
        if rem > 0 {
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let b0 = _mm512_maskz_loadu_ps(mask, base_ptr.add(i));
            let b1 = _mm512_maskz_loadu_ps(mask, base_ptr.add(i + 2));
            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
            let n0 = _mm512_maskz_loadu_ps(mask, next_ptr.add(i));
            let n1 = _mm512_maskz_loadu_ps(mask, next_ptr.add(i + 2));
            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
            let w = _mm512_maskz_loadu_ps(mask, w_ptr.add(i));
            let out = _mm512_mul_ps(_mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0), v_scale);
            _mm512_mask_storeu_ps(dst_ptr.add(i), mask, out);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn apply_plc_atten_and_xfade_avx512(
    raw_plc: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &[f32; CROSSFADE_FRAMES * 2],
    start_attenuation: f32,
    target_attenuation: f32,
    is_tick1: bool,
    last_l: f32,
    last_r: f32,
    slope_l: f32,
    slope_r: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let rp = raw_plc.as_mut_ptr();
        let op = out.as_mut_ptr();
        if start_attenuation == target_attenuation {
            let v_att = _mm512_set1_ps(start_attenuation);
            if !is_tick1 {
                let tp = plc_recovery_tail.as_ptr();
                let wp = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
                let ones = _mm512_set1_ps(1.0);
                for blk in 0..4usize {
                    let off = blk * 16;
                    let w_in = _mm512_loadu_ps(wp.add(off));
                    let w_tail = _mm512_sub_ps(ones, w_in);
                    let cur = _mm512_mul_ps(_mm512_loadu_ps(rp.add(off)), v_att);
                    let tail = _mm512_loadu_ps(tp.add(off));
                    _mm512_storeu_ps(op.add(off), _mm512_fmadd_ps(cur, w_in, _mm512_mul_ps(tail, w_tail)));
                }
                let mut i = 64usize;
                while i + 32 <= SUBFRAME_STEREO_SAMPLES {
                    _mm512_storeu_ps(op.add(i), _mm512_mul_ps(_mm512_loadu_ps(rp.add(i)), v_att));
                    _mm512_storeu_ps(op.add(i + 16), _mm512_mul_ps(_mm512_loadu_ps(rp.add(i + 16)), v_att));
                    i += 32;
                }
                if i + 16 <= SUBFRAME_STEREO_SAMPLES {
                    _mm512_storeu_ps(op.add(i), _mm512_mul_ps(_mm512_loadu_ps(rp.add(i)), v_att));
                }
                return;
            }
            let mut i = 0usize;
            while i + 32 <= SUBFRAME_STEREO_SAMPLES {
                _mm512_storeu_ps(op.add(i), _mm512_mul_ps(_mm512_loadu_ps(rp.add(i)), v_att));
                _mm512_storeu_ps(
                    op.add(i + 16),
                    _mm512_mul_ps(_mm512_loadu_ps(rp.add(i + 16)), v_att),
                );
                i += 32;
            }
            if i + 16 <= SUBFRAME_STEREO_SAMPLES {
                _mm512_storeu_ps(op.add(i), _mm512_mul_ps(_mm512_loadu_ps(rp.add(i)), v_att));
            }
        } else {
            let step = (target_attenuation - start_attenuation) / ((SUBFRAME_FRAMES - 1) as f32);
            let mut v_att = _mm512_setr_ps(
                start_attenuation,
                start_attenuation,
                start_attenuation + step,
                start_attenuation + step,
                start_attenuation + step * 2.0,
                start_attenuation + step * 2.0,
                start_attenuation + step * 3.0,
                start_attenuation + step * 3.0,
                start_attenuation + step * 4.0,
                start_attenuation + step * 4.0,
                start_attenuation + step * 5.0,
                start_attenuation + step * 5.0,
                start_attenuation + step * 6.0,
                start_attenuation + step * 6.0,
                start_attenuation + step * 7.0,
                start_attenuation + step * 7.0,
            );
            let v_inc = _mm512_set1_ps(step * 8.0);
            let mut i = 0usize;
            while i < SUBFRAME_STEREO_SAMPLES {
                _mm512_storeu_ps(op.add(i), _mm512_mul_ps(_mm512_loadu_ps(rp.add(i)), v_att));
                v_att = _mm512_add_ps(v_att, v_inc);
                i += 16;
            }
        }

        if is_tick1 {
            for (i, &w_in) in PLC_ONSET_COS_LUT.iter().enumerate().take(PLC_ONSET_SPLICE_FRAMES) {
                let pred_l = (last_l + slope_l * ((i + 1) as f32)).clamp(-1.0, 1.0);
                let pred_r = (last_r + slope_r * ((i + 1) as f32)).clamp(-1.0, 1.0);
                let raw_l = *rp.add(i * 2);
                let raw_r = *rp.add(i * 2 + 1);
                *rp.add(i * 2) = pred_l * (1.0 - w_in) + raw_l * w_in;
                *rp.add(i * 2 + 1) = pred_r * (1.0 - w_in) + raw_r * w_in;
                let l = *op.add(i * 2);
                let r = *op.add(i * 2 + 1);
                *op.add(i * 2) = pred_l * (1.0 - w_in) + l * w_in;
                *op.add(i * 2 + 1) = pred_r * (1.0 - w_in) + r * w_in;
            }
        } else {
            // 32 stereo frames = 64 floats = 4 ZMMs using pre-duplicated stereo LUT
            let tp = plc_recovery_tail.as_ptr();
            let wp = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
            let ones = _mm512_set1_ps(1.0);
            for blk in 0..4usize {
                let off = blk * 16;
                let w_in = _mm512_loadu_ps(wp.add(off));
                let w_tail = _mm512_sub_ps(ones, w_in);
                let cur = _mm512_loadu_ps(op.add(off));
                let tail = _mm512_loadu_ps(tp.add(off));
                _mm512_storeu_ps(op.add(off), _mm512_fmadd_ps(cur, w_in, _mm512_mul_ps(tail, w_tail)));
            }
        }
    }
}

/// Straight-line consecutive PLC fast path (pitch_lag >= 120, constant attenuation):
/// Uses `valignd` to form `h[i+2]` from already-loaded `h[i]` and `h[i+16]` (halves history loads).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_consec_fast_avx512(
    hist_ptr: *const f32,
    raw_ptr: *mut f32,
    out_ptr: *mut f32,
    tail_ptr: *mut f32,
    pitch_lag: usize,
    base_start: usize,
    safe_limit: usize,
    a1: f32,
    att_val: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let wp_consec = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
        let hp = hist_ptr.add(base_start * 2);
        let v_a1 = _mm512_set1_ps(a1);
        let v_att = _mm512_set1_ps(att_val);

        if a1 == 0.0 {
            for blk in 0..4usize {
                let i = blk * 16;
                let raw = _mm512_loadu_ps(hp.add(i));
                _mm512_storeu_ps(raw_ptr.add(i), raw);
                let att = _mm512_mul_ps(raw, v_att);
                let w_in = _mm512_loadu_ps(wp_consec.add(i));
                let tail = _mm512_loadu_ps(tail_ptr.add(i));
                _mm512_storeu_ps(out_ptr.add(i), _mm512_fmadd_ps(_mm512_sub_ps(att, tail), w_in, tail));
            }
            let mut i = 64usize;
            while i + 32 <= SUBFRAME_STEREO_SAMPLES {
                let raw0 = _mm512_loadu_ps(hp.add(i));
                let raw1 = _mm512_loadu_ps(hp.add(i + 16));
                _mm512_storeu_ps(raw_ptr.add(i), raw0);
                _mm512_storeu_ps(raw_ptr.add(i + 16), raw1);
                _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw0, v_att));
                _mm512_storeu_ps(out_ptr.add(i + 16), _mm512_mul_ps(raw1, v_att));
                i += 32;
            }
            if i < SUBFRAME_STEREO_SAMPLES {
                let raw = _mm512_loadu_ps(hp.add(i));
                _mm512_storeu_ps(raw_ptr.add(i), raw);
                _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw, v_att));
            }
            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                for blk in 0..4usize {
                    let j = blk * 16;
                    _mm512_storeu_ps(tail_ptr.add(j), _mm512_mul_ps(_mm512_loadu_ps(thp.add(j)), v_att));
                }
                return;
            }
        } else {
            // Sliding load with valignd(next, cur, 2): 16 loads total for 15 ZMMs instead of 30!
            let mut cur = _mm512_loadu_ps(hp);
            for blk in 0..4usize {
                let i = blk * 16;
                let nxt = _mm512_loadu_ps(hp.add(i + 16));
                let h1 = _mm512_castsi512_ps(_mm512_alignr_epi32(
                    _mm512_castps_si512(nxt),
                    _mm512_castps_si512(cur),
                    2,
                ));
                let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, cur), v_a1, cur);
                _mm512_storeu_ps(raw_ptr.add(i), raw);
                let att = _mm512_mul_ps(raw, v_att);
                let w_in = _mm512_loadu_ps(wp_consec.add(i));
                let tail = _mm512_loadu_ps(tail_ptr.add(i));
                _mm512_storeu_ps(out_ptr.add(i), _mm512_fmadd_ps(_mm512_sub_ps(att, tail), w_in, tail));
                cur = nxt;
            }
            let mut i = 64usize;
            while i + 16 < SUBFRAME_STEREO_SAMPLES {
                let nxt = _mm512_loadu_ps(hp.add(i + 16));
                let h1 = _mm512_castsi512_ps(_mm512_alignr_epi32(
                    _mm512_castps_si512(nxt),
                    _mm512_castps_si512(cur),
                    2,
                ));
                let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, cur), v_a1, cur);
                _mm512_storeu_ps(raw_ptr.add(i), raw);
                _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw, v_att));
                cur = nxt;
                i += 16;
            }
            // Final ZMM (i = 224..240): h1 needs hp[226..242], guaranteed in bounds since safe_limit >= 120.
            let h1_last = _mm512_loadu_ps(hp.add(i + 2));
            let raw_last = _mm512_fmadd_ps(_mm512_sub_ps(h1_last, cur), v_a1, cur);
            _mm512_storeu_ps(raw_ptr.add(i), raw_last);
            _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw_last, v_att));

            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                let mut tcur = _mm512_loadu_ps(thp);
                for blk in 0..3usize {
                    let j = blk * 16;
                    let tnxt = _mm512_loadu_ps(thp.add(j + 16));
                    let th1 = _mm512_castsi512_ps(_mm512_alignr_epi32(
                        _mm512_castps_si512(tnxt),
                        _mm512_castps_si512(tcur),
                        2,
                    ));
                    let traw = _mm512_fmadd_ps(_mm512_sub_ps(th1, tcur), v_a1, tcur);
                    _mm512_storeu_ps(tail_ptr.add(j), _mm512_mul_ps(traw, v_att));
                    tcur = tnxt;
                }
                let th1_last = _mm512_loadu_ps(thp.add(50));
                let traw_last = _mm512_fmadd_ps(_mm512_sub_ps(th1_last, tcur), v_a1, tcur);
                _mm512_storeu_ps(tail_ptr.add(48), _mm512_mul_ps(traw_last, v_att));
                return;
            }
        }
        let mut cycle_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
        let mut tpos = 0usize;
        while tpos < CROSSFADE_FRAMES {
            if cycle_off < safe_limit {
                let chunk = (safe_limit - cycle_off).min(CROSSFADE_FRAMES - tpos);
                lerp_stereo_chunk_avx512(
                    hist_ptr.add((base_start + cycle_off) * 2),
                    tail_ptr.add(tpos * 2),
                    chunk,
                    a1,
                    att_val,
                );
                tpos += chunk;
                cycle_off += chunk;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else {
                let idx = base_start + cycle_off;
                let (rl, rr) = if idx >= HISTORY_FRAMES - 1 {
                    (*hist_ptr.add((HISTORY_FRAMES - 1) * 2), *hist_ptr.add((HISTORY_FRAMES - 1) * 2 + 1))
                } else {
                    let p = idx * 2;
                    let hl0 = *hist_ptr.add(p);
                    let hr0 = *hist_ptr.add(p + 1);
                    (hl0 + (*hist_ptr.add(p + 2) - hl0) * a1, hr0 + (*hist_ptr.add(p + 3) - hr0) * a1)
                };
                *tail_ptr.add(tpos * 2) = rl * att_val;
                *tail_ptr.add(tpos * 2 + 1) = rr * att_val;
                tpos += 1;
                cycle_off += 1;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            }
        }
    }
}

/// Periodic consecutive PLC fast path for `60 <= pitch_lag < 120`:
/// computes one period [0..pitch_lag] once, then copy-wraps [pitch_lag..120] and tail from `raw_dst`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_consec_wrap_fast_avx512(
    hist_ptr: *const f32,
    raw_ptr: *mut f32,
    out_ptr: *mut f32,
    tail_ptr: *mut f32,
    pitch_lag: usize,
    base_start: usize,
    a1: f32,
    clamp_last: bool,
    xfade_start: usize,
    xfade_row: &[f32; 16],
    xfade_stereo_row: &[f32; 32],
    next_start: usize,
    a2: f32,
    att_val: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let wp_consec = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
        let hp = hist_ptr.add(base_start * 2);
        let v_a1 = _mm512_set1_ps(a1);
        let v_a2 = _mm512_set1_ps(a2);
        let v_att = _mm512_set1_ps(att_val);

        for blk in 0..4usize {
            let i = blk * 16;
            let h0 = _mm512_loadu_ps(hp.add(i));
            let h1 = _mm512_loadu_ps(hp.add(i + 2));
            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
            _mm512_storeu_ps(raw_ptr.add(i), raw);
            let att = _mm512_mul_ps(raw, v_att);
            let w_in = _mm512_loadu_ps(wp_consec.add(i));
            let tail = _mm512_loadu_ps(tail_ptr.add(i));
            _mm512_storeu_ps(out_ptr.add(i), _mm512_fmadd_ps(_mm512_sub_ps(att, tail), w_in, tail));
        }

        let mid_end = xfade_start * 2;
        let mut i = 64usize;
        while i + 16 <= mid_end {
            let h0 = _mm512_loadu_ps(hp.add(i));
            let h1 = _mm512_loadu_ps(hp.add(i + 2));
            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
            _mm512_storeu_ps(raw_ptr.add(i), raw);
            _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw, v_att));
            i += 16;
        }
        if i < mid_end {
            let rem = mid_end - i;
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let h0 = _mm512_maskz_loadu_ps(mask, hp.add(i));
            let h1 = _mm512_maskz_loadu_ps(mask, hp.add(i + 2));
            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
            _mm512_mask_storeu_ps(raw_ptr.add(i), mask, raw);
            _mm512_mask_storeu_ps(out_ptr.add(i), mask, _mm512_mul_ps(raw, v_att));
        }

        let xfade_frames = pitch_lag - xfade_start;
        let simd_frames = if clamp_last { xfade_frames - 1 } else { xfade_frames };
        let bp = hist_ptr.add((base_start + xfade_start) * 2);
        let np = hist_ptr.add((next_start + xfade_start) * 2);
        let wp = xfade_stereo_row.as_ptr();
        let rp_x = raw_ptr.add(xfade_start * 2);
        let op_x = out_ptr.add(xfade_start * 2);
        let xlen = simd_frames * 2;
        let mut xi = 0usize;
        while xi + 16 <= xlen {
            let b0 = _mm512_loadu_ps(bp.add(xi));
            let b1 = _mm512_loadu_ps(bp.add(xi + 2));
            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
            let n0 = _mm512_loadu_ps(np.add(xi));
            let n1 = _mm512_loadu_ps(np.add(xi + 2));
            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
            let w = _mm512_loadu_ps(wp.add(xi));
            let raw = _mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0);
            _mm512_storeu_ps(rp_x.add(xi), raw);
            _mm512_storeu_ps(op_x.add(xi), _mm512_mul_ps(raw, v_att));
            xi += 16;
        }
        if xi < xlen {
            let rem = xlen - xi;
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let b0 = _mm512_maskz_loadu_ps(mask, bp.add(xi));
            let b1 = _mm512_maskz_loadu_ps(mask, bp.add(xi + 2));
            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
            let n0 = _mm512_maskz_loadu_ps(mask, np.add(xi));
            let n1 = _mm512_maskz_loadu_ps(mask, np.add(xi + 2));
            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
            let w = _mm512_maskz_loadu_ps(mask, wp.add(xi));
            let raw = _mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0);
            _mm512_mask_storeu_ps(rp_x.add(xi), mask, raw);
            _mm512_mask_storeu_ps(op_x.add(xi), mask, _mm512_mul_ps(raw, v_att));
        }
        if clamp_last {
            let off = pitch_lag - 1;
            let k = off - xfade_start;
            let w_in = xfade_row[k];
            let l0 = *hist_ptr.add((HISTORY_FRAMES - 1) * 2);
            let r0 = *hist_ptr.add((HISTORY_FRAMES - 1) * 2 + 1);
            let p2 = (next_start + off) * 2;
            let n_l0 = *hist_ptr.add(p2);
            let n_r0 = *hist_ptr.add(p2 + 1);
            let l1 = n_l0 + (*hist_ptr.add(p2 + 2) - n_l0) * a2;
            let r1 = n_r0 + (*hist_ptr.add(p2 + 3) - n_r0) * a2;
            let rl = l0 + (l1 - l0) * w_in;
            let rr = r0 + (r1 - r0) * w_in;
            *raw_ptr.add(off * 2) = rl;
            *raw_ptr.add(off * 2 + 1) = rr;
            *out_ptr.add(off * 2) = rl * att_val;
            *out_ptr.add(off * 2 + 1) = rr * att_val;
        }

        let wrap_len = (SUBFRAME_FRAMES - pitch_lag) * 2;
        let rp_w = raw_ptr.add(pitch_lag * 2);
        let op_w = out_ptr.add(pitch_lag * 2);
        let mut wi = 0usize;
        while wi + 16 <= wrap_len {
            let raw = _mm512_loadu_ps(raw_ptr.add(wi));
            _mm512_storeu_ps(rp_w.add(wi), raw);
            _mm512_storeu_ps(op_w.add(wi), _mm512_mul_ps(raw, v_att));
            wi += 16;
        }
        if wi < wrap_len {
            let rem = wrap_len - wi;
            let mask = ((1u32 << rem) - 1) as __mmask16;
            let raw = _mm512_maskz_loadu_ps(mask, raw_ptr.add(wi));
            _mm512_mask_storeu_ps(rp_w.add(wi), mask, raw);
            _mm512_mask_storeu_ps(op_w.add(wi), mask, _mm512_mul_ps(raw, v_att));
        }

        let tail_off = SUBFRAME_FRAMES - pitch_lag;
        if tail_off + CROSSFADE_FRAMES <= pitch_lag {
            let trp = raw_ptr.add(tail_off * 2);
            for blk in 0..4usize {
                let j = blk * 16;
                _mm512_storeu_ps(tail_ptr.add(j), _mm512_mul_ps(_mm512_loadu_ps(trp.add(j)), v_att));
            }
        } else {
            let first = (pitch_lag - tail_off) * 2;
            let second = CROSSFADE_FRAMES * 2 - first;
            let trp1 = raw_ptr.add(tail_off * 2);
            let mut j = 0usize;
            while j + 16 <= first {
                _mm512_storeu_ps(tail_ptr.add(j), _mm512_mul_ps(_mm512_loadu_ps(trp1.add(j)), v_att));
                j += 16;
            }
            if j < first {
                let rem = first - j;
                let mask = ((1u32 << rem) - 1) as __mmask16;
                _mm512_mask_storeu_ps(tail_ptr.add(j), mask, _mm512_mul_ps(_mm512_maskz_loadu_ps(mask, trp1.add(j)), v_att));
            }
            let tp2 = tail_ptr.add(first);
            let mut k = 0usize;
            while k + 16 <= second {
                _mm512_storeu_ps(tp2.add(k), _mm512_mul_ps(_mm512_loadu_ps(raw_ptr.add(k)), v_att));
                k += 16;
            }
            if k < second {
                let rem = second - k;
                let mask = ((1u32 << rem) - 1) as __mmask16;
                _mm512_mask_storeu_ps(tp2.add(k), mask, _mm512_mul_ps(_mm512_maskz_loadu_ps(mask, raw_ptr.add(k)), v_att));
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_avx512(
    hist: &[f32],
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    pitch_lag: usize,
    base_start: usize,
    a1: f32,
    clamp_last: bool,
    use_xfade: bool,
    xfade_start: usize,
    xfade_row: &[f32; 16],
    xfade_stereo_row: &[f32; 32],
    next_start: usize,
    a2: f32,
    start_attenuation: f32,
    target_attenuation: f32,
    is_tick1: bool,
    last_l: f32,
    last_r: f32,
    slope_l: f32,
    slope_r: f32,
) {
    unsafe {
        let hist_ptr = hist.as_ptr();
        let raw_ptr = raw_dst.as_mut_ptr();
        let safe_limit = if use_xfade {
            xfade_start
        } else if clamp_last {
            (HISTORY_FRAMES - 1).saturating_sub(base_start).min(pitch_lag)
        } else {
            pitch_lag
        };
        let xfade_safe_end = if use_xfade {
            if clamp_last {
                (HISTORY_FRAMES - 1).saturating_sub(base_start).min(pitch_lag)
            } else {
                pitch_lag
            }
        } else {
            0
        };

        let sample_scalar = |off: usize| -> (f32, f32) {
            let idx = base_start + off;
            let (l0, r0) = if clamp_last && idx >= HISTORY_FRAMES - 1 {
                (*hist_ptr.add((HISTORY_FRAMES - 1) * 2), *hist_ptr.add((HISTORY_FRAMES - 1) * 2 + 1))
            } else {
                let p = idx * 2;
                let hl0 = *hist_ptr.add(p);
                let hr0 = *hist_ptr.add(p + 1);
                (hl0 + (*hist_ptr.add(p + 2) - hl0) * a1, hr0 + (*hist_ptr.add(p + 3) - hr0) * a1)
            };
            if use_xfade && off >= xfade_start {
                let k = off - xfade_start;
                let w_in = xfade_row[k];
                let p2 = (next_start + off) * 2;
                let n_l0 = *hist_ptr.add(p2);
                let n_r0 = *hist_ptr.add(p2 + 1);
                let l1 = n_l0 + (*hist_ptr.add(p2 + 2) - n_l0) * a2;
                let r1 = n_r0 + (*hist_ptr.add(p2 + 3) - n_r0) * a2;
                (l0 + (l1 - l0) * w_in, r0 + (r1 - r0) * w_in)
            } else {
                (l0, r0)
            }
        };

        if is_tick1 && !use_xfade && safe_limit >= SUBFRAME_FRAMES {
            use core::arch::x86_64::*;
            let out_ptr = out.as_mut_ptr();
            let tail_ptr = plc_recovery_tail.as_mut_ptr();
            let hp = hist_ptr.add(base_start * 2);
            let v_a1 = _mm512_set1_ps(a1);
            let step = (target_attenuation - start_attenuation) / ((SUBFRAME_FRAMES - 1) as f32);
            let mut v_att = _mm512_setr_ps(
                start_attenuation, start_attenuation,
                start_attenuation + step, start_attenuation + step,
                start_attenuation + step * 2.0, start_attenuation + step * 2.0,
                start_attenuation + step * 3.0, start_attenuation + step * 3.0,
                start_attenuation + step * 4.0, start_attenuation + step * 4.0,
                start_attenuation + step * 5.0, start_attenuation + step * 5.0,
                start_attenuation + step * 6.0, start_attenuation + step * 6.0,
                start_attenuation + step * 7.0, start_attenuation + step * 7.0,
            );
            let v_inc = _mm512_set1_ps(step * 8.0);
            let mut cur = _mm512_loadu_ps(hp);
            let mut i = 0usize;
            while i + 16 < SUBFRAME_STEREO_SAMPLES {
                let nxt = _mm512_loadu_ps(hp.add(i + 16));
                let h1 = _mm512_castsi512_ps(_mm512_alignr_epi32(
                    _mm512_castps_si512(nxt),
                    _mm512_castps_si512(cur),
                    2,
                ));
                let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, cur), v_a1, cur);
                _mm512_storeu_ps(raw_ptr.add(i), raw);
                _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw, v_att));
                v_att = _mm512_add_ps(v_att, v_inc);
                cur = nxt;
                i += 16;
            }
            let h1_last = _mm512_loadu_ps(hp.add(i + 2));
            let raw_last = _mm512_fmadd_ps(_mm512_sub_ps(h1_last, cur), v_a1, cur);
            _mm512_storeu_ps(raw_ptr.add(i), raw_last);
            _mm512_storeu_ps(out_ptr.add(i), _mm512_mul_ps(raw_last, v_att));

            for (k, &w_in) in PLC_ONSET_COS_LUT.iter().enumerate().take(PLC_ONSET_SPLICE_FRAMES) {
                let pred_l = (last_l + slope_l * ((k + 1) as f32)).clamp(-1.0, 1.0);
                let pred_r = (last_r + slope_r * ((k + 1) as f32)).clamp(-1.0, 1.0);
                let raw_l = *raw_ptr.add(k * 2);
                let raw_r = *raw_ptr.add(k * 2 + 1);
                *raw_ptr.add(k * 2) = pred_l * (1.0 - w_in) + raw_l * w_in;
                *raw_ptr.add(k * 2 + 1) = pred_r * (1.0 - w_in) + raw_r * w_in;
                let l = *out_ptr.add(k * 2);
                let r = *out_ptr.add(k * 2 + 1);
                *out_ptr.add(k * 2) = pred_l * (1.0 - w_in) + l * w_in;
                *out_ptr.add(k * 2 + 1) = pred_r * (1.0 - w_in) + r * w_in;
            }
            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            let v_tatt = _mm512_set1_ps(target_attenuation);
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                for blk in 0..4usize {
                    let j = blk * 16;
                    let h0 = _mm512_loadu_ps(thp.add(j));
                    let h1 = _mm512_loadu_ps(thp.add(j + 2));
                    let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
                    _mm512_storeu_ps(tail_ptr.add(j), _mm512_mul_ps(raw, v_tatt));
                }
                return;
            }
            let mut cycle_off = tail_off;
            let mut tpos = 0usize;
            while tpos < CROSSFADE_FRAMES {
                if cycle_off < safe_limit {
                    let chunk = (safe_limit - cycle_off).min(CROSSFADE_FRAMES - tpos);
                    lerp_stereo_chunk_avx512(
                        hist_ptr.add((base_start + cycle_off) * 2),
                        tail_ptr.add(tpos * 2),
                        chunk,
                        a1,
                        target_attenuation,
                    );
                    tpos += chunk;
                    cycle_off += chunk;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                } else {
                    let (rl, rr) = sample_scalar(cycle_off);
                    *tail_ptr.add(tpos * 2) = rl * target_attenuation;
                    *tail_ptr.add(tpos * 2 + 1) = rr * target_attenuation;
                    tpos += 1;
                    cycle_off += 1;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                }
            }
            return;
        }

        let mut cycle_off = 0usize;
        let mut pos = 0usize;
        if !is_tick1 && start_attenuation == target_attenuation {
            // Fused single-pass synthesis + attenuation + recovery-tail crossfade:
            // writes `raw_dst` and `out` from registers without reloading `raw_dst` (zero STLF stalls).
            use core::arch::x86_64::*;
            let out_ptr = out.as_mut_ptr();
            let tail_ptr = plc_recovery_tail.as_ptr();
            let wp_consec = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
            let v_a1 = _mm512_set1_ps(a1);
            let v_a2 = _mm512_set1_ps(a2);
            let v_att = _mm512_set1_ps(start_attenuation);
            let v_ones = _mm512_set1_ps(1.0f32);
            while pos < SUBFRAME_FRAMES {
                let in_head = pos < CROSSFADE_FRAMES;
                let region_end = if in_head { CROSSFADE_FRAMES } else { SUBFRAME_FRAMES };
                if cycle_off < safe_limit {
                    let chunk = (safe_limit - cycle_off).min(region_end - pos);
                    let hp = hist_ptr.add((base_start + cycle_off) * 2);
                    let rp = raw_ptr.add(pos * 2);
                    let op = out_ptr.add(pos * 2);
                    let len = chunk * 2;
                    let mut i = 0usize;
                    if in_head {
                        let w_head = wp_consec.add(pos * 2);
                        let t_head = tail_ptr.add(pos * 2);
                        while i + 16 <= len {
                            let h0 = _mm512_loadu_ps(hp.add(i));
                            let h1 = _mm512_loadu_ps(hp.add(i + 2));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
                            _mm512_storeu_ps(rp.add(i), raw);
                            let att = _mm512_mul_ps(raw, v_att);
                            let w_in = _mm512_loadu_ps(w_head.add(i));
                            let tail = _mm512_loadu_ps(t_head.add(i));
                            let blended = _mm512_fmadd_ps(att, w_in, _mm512_mul_ps(tail, _mm512_sub_ps(v_ones, w_in)));
                            _mm512_storeu_ps(op.add(i), blended);
                            i += 16;
                        }
                        let rem = len - i;
                        if rem > 0 {
                            let mask = ((1u32 << rem) - 1) as __mmask16;
                            let h0 = _mm512_maskz_loadu_ps(mask, hp.add(i));
                            let h1 = _mm512_maskz_loadu_ps(mask, hp.add(i + 2));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
                            _mm512_mask_storeu_ps(rp.add(i), mask, raw);
                            let att = _mm512_mul_ps(raw, v_att);
                            let w_in = _mm512_maskz_loadu_ps(mask, w_head.add(i));
                            let tail = _mm512_maskz_loadu_ps(mask, t_head.add(i));
                            let blended = _mm512_fmadd_ps(att, w_in, _mm512_mul_ps(tail, _mm512_sub_ps(v_ones, w_in)));
                            _mm512_mask_storeu_ps(op.add(i), mask, blended);
                        }
                    } else {
                        while i + 16 <= len {
                            let h0 = _mm512_loadu_ps(hp.add(i));
                            let h1 = _mm512_loadu_ps(hp.add(i + 2));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
                            _mm512_storeu_ps(rp.add(i), raw);
                            _mm512_storeu_ps(op.add(i), _mm512_mul_ps(raw, v_att));
                            i += 16;
                        }
                        let rem = len - i;
                        if rem > 0 {
                            let mask = ((1u32 << rem) - 1) as __mmask16;
                            let h0 = _mm512_maskz_loadu_ps(mask, hp.add(i));
                            let h1 = _mm512_maskz_loadu_ps(mask, hp.add(i + 2));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0);
                            _mm512_mask_storeu_ps(rp.add(i), mask, raw);
                            _mm512_mask_storeu_ps(op.add(i), mask, _mm512_mul_ps(raw, v_att));
                        }
                    }
                    pos += chunk;
                    cycle_off += chunk;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                } else if use_xfade && cycle_off < xfade_safe_end {
                    let chunk = (xfade_safe_end - cycle_off).min(region_end - pos);
                    let k = cycle_off - xfade_start;
                    let bp = hist_ptr.add((base_start + cycle_off) * 2);
                    let np = hist_ptr.add((next_start + cycle_off) * 2);
                    let wp = xfade_stereo_row.as_ptr().add(k * 2);
                    let rp = raw_ptr.add(pos * 2);
                    let op = out_ptr.add(pos * 2);
                    let len = chunk * 2;
                    let mut i = 0usize;
                    if in_head {
                        let w_head = wp_consec.add(pos * 2);
                        let t_head = tail_ptr.add(pos * 2);
                        while i + 16 <= len {
                            let b0 = _mm512_loadu_ps(bp.add(i));
                            let b1 = _mm512_loadu_ps(bp.add(i + 2));
                            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
                            let n0 = _mm512_loadu_ps(np.add(i));
                            let n1 = _mm512_loadu_ps(np.add(i + 2));
                            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
                            let w = _mm512_loadu_ps(wp.add(i));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0);
                            _mm512_storeu_ps(rp.add(i), raw);
                            let att = _mm512_mul_ps(raw, v_att);
                            let w_in = _mm512_loadu_ps(w_head.add(i));
                            let tail = _mm512_loadu_ps(t_head.add(i));
                            let blended = _mm512_fmadd_ps(att, w_in, _mm512_mul_ps(tail, _mm512_sub_ps(v_ones, w_in)));
                            _mm512_storeu_ps(op.add(i), blended);
                            i += 16;
                        }
                        let rem = len - i;
                        if rem > 0 {
                            let mask = ((1u32 << rem) - 1) as __mmask16;
                            let b0 = _mm512_maskz_loadu_ps(mask, bp.add(i));
                            let b1 = _mm512_maskz_loadu_ps(mask, bp.add(i + 2));
                            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
                            let n0 = _mm512_maskz_loadu_ps(mask, np.add(i));
                            let n1 = _mm512_maskz_loadu_ps(mask, np.add(i + 2));
                            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
                            let w = _mm512_maskz_loadu_ps(mask, wp.add(i));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0);
                            _mm512_mask_storeu_ps(rp.add(i), mask, raw);
                            let att = _mm512_mul_ps(raw, v_att);
                            let w_in = _mm512_maskz_loadu_ps(mask, w_head.add(i));
                            let tail = _mm512_maskz_loadu_ps(mask, t_head.add(i));
                            let blended = _mm512_fmadd_ps(att, w_in, _mm512_mul_ps(tail, _mm512_sub_ps(v_ones, w_in)));
                            _mm512_mask_storeu_ps(op.add(i), mask, blended);
                        }
                    } else {
                        while i + 16 <= len {
                            let b0 = _mm512_loadu_ps(bp.add(i));
                            let b1 = _mm512_loadu_ps(bp.add(i + 2));
                            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
                            let n0 = _mm512_loadu_ps(np.add(i));
                            let n1 = _mm512_loadu_ps(np.add(i + 2));
                            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
                            let w = _mm512_loadu_ps(wp.add(i));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0);
                            _mm512_storeu_ps(rp.add(i), raw);
                            _mm512_storeu_ps(op.add(i), _mm512_mul_ps(raw, v_att));
                            i += 16;
                        }
                        let rem = len - i;
                        if rem > 0 {
                            let mask = ((1u32 << rem) - 1) as __mmask16;
                            let b0 = _mm512_maskz_loadu_ps(mask, bp.add(i));
                            let b1 = _mm512_maskz_loadu_ps(mask, bp.add(i + 2));
                            let s0 = _mm512_fmadd_ps(_mm512_sub_ps(b1, b0), v_a1, b0);
                            let n0 = _mm512_maskz_loadu_ps(mask, np.add(i));
                            let n1 = _mm512_maskz_loadu_ps(mask, np.add(i + 2));
                            let s1 = _mm512_fmadd_ps(_mm512_sub_ps(n1, n0), v_a2, n0);
                            let w = _mm512_maskz_loadu_ps(mask, wp.add(i));
                            let raw = _mm512_fmadd_ps(_mm512_sub_ps(s1, s0), w, s0);
                            _mm512_mask_storeu_ps(rp.add(i), mask, raw);
                            _mm512_mask_storeu_ps(op.add(i), mask, _mm512_mul_ps(raw, v_att));
                        }
                    }
                    pos += chunk;
                    cycle_off += chunk;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                } else {
                    let (raw_l, raw_r) = sample_scalar(cycle_off);
                    *raw_ptr.add(pos * 2) = raw_l;
                    *raw_ptr.add(pos * 2 + 1) = raw_r;
                    let al = raw_l * start_attenuation;
                    let ar = raw_r * start_attenuation;
                    if pos < CROSSFADE_FRAMES {
                        let w_in = *wp_consec.add(pos * 2);
                        let w_t = 1.0 - w_in;
                        *out_ptr.add(pos * 2) = al * w_in + *tail_ptr.add(pos * 2) * w_t;
                        *out_ptr.add(pos * 2 + 1) = ar * w_in + *tail_ptr.add(pos * 2 + 1) * w_t;
                    } else {
                        *out_ptr.add(pos * 2) = al;
                        *out_ptr.add(pos * 2 + 1) = ar;
                    }
                    pos += 1;
                    cycle_off += 1;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                }
            }
        } else {
            while pos < SUBFRAME_FRAMES {
                if cycle_off < safe_limit {
                    let chunk = (safe_limit - cycle_off).min(SUBFRAME_FRAMES - pos);
                    lerp_stereo_chunk_avx512(
                        hist_ptr.add((base_start + cycle_off) * 2),
                        raw_ptr.add(pos * 2),
                        chunk,
                        a1,
                        1.0,
                    );
                    pos += chunk;
                    cycle_off += chunk;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                } else if use_xfade && cycle_off < xfade_safe_end {
                    let chunk = (xfade_safe_end - cycle_off).min(SUBFRAME_FRAMES - pos);
                    let k = cycle_off - xfade_start;
                    lerp_xfade_chunk_avx512(
                        hist_ptr.add((base_start + cycle_off) * 2),
                        hist_ptr.add((next_start + cycle_off) * 2),
                        xfade_stereo_row.as_ptr().add(k * 2),
                        raw_ptr.add(pos * 2),
                        chunk,
                        a1,
                        a2,
                        1.0,
                    );
                    pos += chunk;
                    cycle_off += chunk;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                } else {
                    let (raw_l, raw_r) = sample_scalar(cycle_off);
                    *raw_ptr.add(pos * 2) = raw_l;
                    *raw_ptr.add(pos * 2 + 1) = raw_r;
                    pos += 1;
                    cycle_off += 1;
                    if cycle_off == pitch_lag {
                        cycle_off = 0;
                    }
                }
            }

            apply_plc_atten_and_xfade_avx512(
                raw_dst,
                out,
                plc_recovery_tail,
                start_attenuation,
                target_attenuation,
                is_tick1,
                last_l,
                last_r,
                slope_l,
                slope_r,
            );
        }

        let mut tpos = 0usize;
        while tpos < CROSSFADE_FRAMES {
            if cycle_off < safe_limit {
                let chunk = (safe_limit - cycle_off).min(CROSSFADE_FRAMES - tpos);
                lerp_stereo_chunk_avx512(
                    hist_ptr.add((base_start + cycle_off) * 2),
                    plc_recovery_tail.as_mut_ptr().add(tpos * 2),
                    chunk,
                    a1,
                    target_attenuation,
                );
                tpos += chunk;
                cycle_off += chunk;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else if use_xfade && cycle_off < xfade_safe_end {
                let chunk = (xfade_safe_end - cycle_off).min(CROSSFADE_FRAMES - tpos);
                let k = cycle_off - xfade_start;
                lerp_xfade_chunk_avx512(
                    hist_ptr.add((base_start + cycle_off) * 2),
                    hist_ptr.add((next_start + cycle_off) * 2),
                    xfade_stereo_row.as_ptr().add(k * 2),
                    plc_recovery_tail.as_mut_ptr().add(tpos * 2),
                    chunk,
                    a1,
                    a2,
                    target_attenuation,
                );
                tpos += chunk;
                cycle_off += chunk;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else {
                let (rl, rr) = sample_scalar(cycle_off);
                plc_recovery_tail[tpos * 2] = rl * target_attenuation;
                plc_recovery_tail[tpos * 2 + 1] = rr * target_attenuation;
                tpos += 1;
                cycle_off += 1;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            }
        }
    }
}


/// Single-entry fused AVX-512F WSOLA PLC tick: recent-peak check + pitch search/refinement +
/// synthesis + attenuation/crossfade + continuation tail inside ONE `#[target_feature(enable = "avx512f")]`
/// boundary (eliminates 2-3 `vzeroupper`s and repeated feature/LUT checks per PLC tick).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[allow(clippy::too_many_arguments)]
unsafe fn plc_step_avx512(
    hist: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    consecutive_plc_count: u32,
    last_pitch_lag: Option<usize>,
    last_pitch_frac: f32,
    last_l: f32,
    last_r: f32,
    xfade_lut: &[[f32; 16]; 17],
    xfade_stereo_lut: &[[f32; 32]; 17],
) -> Option<(usize, f32)> {
    unsafe {
        use core::arch::x86_64::*;
        let tp = hist.as_ptr().add((HISTORY_FRAMES - CROSSFADE_FRAMES) * 2);
        let abs_mask = _mm512_set1_epi32(0x7FFF_FFFFu32 as i32);
        let tv0 = _mm512_loadu_ps(tp);
        let tv1 = _mm512_loadu_ps(tp.add(16));
        let tv2 = _mm512_loadu_ps(tp.add(32));
        let tv3 = _mm512_loadu_ps(tp.add(48));
        let m01 = _mm512_max_ps(
            _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(tv0), abs_mask)),
            _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(tv1), abs_mask)),
        );
        let m23 = _mm512_max_ps(
            _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(tv2), abs_mask)),
            _mm512_castsi512_ps(_mm512_and_si512(_mm512_castps_si512(tv3), abs_mask)),
        );
        if _mm512_reduce_max_ps(_mm512_max_ps(m01, m23)) < 0.0015
            && max_abs_f32_avx512(
                &hist[(HISTORY_FRAMES - SUBFRAME_FRAMES) * 2..(HISTORY_FRAMES - CROSSFADE_FRAMES) * 2],
            ) < 0.0015
        {
            return None;
        }
        if consecutive_plc_count > 1 && consecutive_plc_count <= 16 {
            if let Some(prev_lag) = last_pitch_lag {
                if prev_lag >= SUBFRAME_FRAMES {
                    let (base_start, a1, clamp_last) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - prev_lag - 1, 1.0 - last_pitch_frac, false)
                    } else {
                        (HISTORY_FRAMES - prev_lag, -last_pitch_frac, true)
                    };
                    let safe_limit = if clamp_last {
                        (HISTORY_FRAMES - 1).saturating_sub(base_start).min(prev_lag)
                    } else {
                        prev_lag
                    };
                    if safe_limit >= SUBFRAME_FRAMES {
                        synthesize_wsola_consec_fast_avx512(
                            hist.as_ptr(),
                            raw_dst.as_mut_ptr(),
                            out.as_mut_ptr(),
                            plc_recovery_tail.as_mut_ptr(),
                            prev_lag,
                            base_start,
                            safe_limit,
                            a1,
                            0.85f32,
                        );
                        return Some((prev_lag, last_pitch_frac));
                    }
                } else if prev_lag >= 60 {
                    let (base_start, a1, clamp_last) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - prev_lag - 1, 1.0 - last_pitch_frac, false)
                    } else {
                        (HISTORY_FRAMES - prev_lag, -last_pitch_frac, true)
                    };
                    let xfade = (prev_lag / 3).clamp(4, 16);
                    let xfade_start = prev_lag - xfade;
                    let (next_start, a2) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - 2 * prev_lag - 1, 1.0 - 2.0 * last_pitch_frac)
                    } else {
                        (HISTORY_FRAMES - 2 * prev_lag, -2.0 * last_pitch_frac)
                    };
                    synthesize_wsola_consec_wrap_fast_avx512(
                        hist.as_ptr(),
                        raw_dst.as_mut_ptr(),
                        out.as_mut_ptr(),
                        plc_recovery_tail.as_mut_ptr(),
                        prev_lag,
                        base_start,
                        a1,
                        clamp_last,
                        xfade_start,
                        &xfade_lut[xfade],
                        &xfade_stereo_lut[xfade],
                        next_start,
                        a2,
                        0.85f32,
                    );
                    return Some((prev_lag, last_pitch_frac));
                }
            }
        }
        let (start_attenuation, target_attenuation) = if consecutive_plc_count == 1 {
            (1.0f32, 0.90f32)
        } else if consecutive_plc_count <= 16 {
            (0.85f32, 0.85f32)
        } else if consecutive_plc_count <= 24 {
            let prev_frac = ((consecutive_plc_count - 17) as f32) / 8.0;
            let next_frac = ((consecutive_plc_count - 16) as f32) / 8.0;
            ((1.0 - prev_frac) * 0.85, (1.0 - next_frac) * 0.85)
        } else {
            (0.0f32, 0.0f32)
        };
        let (pitch_lag, pitch_frac) = if consecutive_plc_count > 1 {
            if let Some(prev_lag) = last_pitch_lag {
                (prev_lag, last_pitch_frac)
            } else {
                find_best_pitch_period_cached_avx512(hist, hist_head, coarse, tv0, tv1, tv2, tv3)
            }
        } else {
            find_best_pitch_period_cached_avx512(hist, hist_head, coarse, tv0, tv1, tv2, tv3)
        };
        let (slope_l, slope_r) = if consecutive_plc_count == 1 {
            let prev_l = hist[(HISTORY_FRAMES - 2) * 2];
            let prev_r = hist[(HISTORY_FRAMES - 2) * 2 + 1];
            (last_l - prev_l, last_r - prev_r)
        } else {
            (0.0f32, 0.0f32)
        };
        let (base_start, a1, clamp_last) = if pitch_frac > 0.0 {
            (HISTORY_FRAMES - pitch_lag - 1, 1.0 - pitch_frac, false)
        } else {
            (HISTORY_FRAMES - pitch_lag, -pitch_frac, true)
        };
        let use_xfade = pitch_lag < SUBFRAME_FRAMES && HISTORY_FRAMES >= 2 * pitch_lag;
        let xfade = if use_xfade {
            (pitch_lag / 3).clamp(4, 16)
        } else {
            0
        };
        let xfade_start = pitch_lag - xfade;
        let xfade_row = if use_xfade {
            &xfade_lut[xfade]
        } else {
            &[0.0f32; 16]
        };
        let xfade_stereo_row = if use_xfade {
            &xfade_stereo_lut[xfade]
        } else {
            &[0.0f32; 32]
        };
        let (next_start, a2) = if use_xfade {
            if pitch_frac > 0.0 {
                (HISTORY_FRAMES - 2 * pitch_lag - 1, 1.0 - 2.0 * pitch_frac)
            } else {
                (HISTORY_FRAMES - 2 * pitch_lag, -2.0 * pitch_frac)
            }
        } else {
            (0usize, 0.0f32)
        };
        synthesize_wsola_avx512(
            hist,
            raw_dst,
            out,
            plc_recovery_tail,
            pitch_lag,
            base_start,
            a1,
            clamp_last,
            use_xfade,
            xfade_start,
            xfade_row,
            xfade_stereo_row,
            next_start,
            a2,
            start_attenuation,
            target_attenuation,
            consecutive_plc_count == 1,
            last_l,
            last_r,
            slope_l,
            slope_r,
        );
        Some((pitch_lag, pitch_frac))
    }
}

// ============================================================================
// Cycle 9: Cached WSOLA PLC for AVX2+FMA (Ryzen 5000 / Intel 12th-14th Gen)
//          and Portable Scalar (Android ARM64 NEON auto-vectorizable)
// ============================================================================

/// Downsample 120 stereo frames into 60 m2 and 30 m4 samples for one sign (`r_sign = ±1.0`) via AVX2+FMA.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn downsample_subframe_signed_avx2_fma(
    src: *const f32,
    r_sign: f32,
    m2_dst: *mut f32,
    m4_dst: *mut f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let deint = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
        let sgn = _mm256_set1_ps(r_sign);
        for blk in 0..7usize {
            let p = src.add(blk * 32);
            let v0 = _mm256_loadu_ps(p);
            let v1 = _mm256_loadu_ps(p.add(8));
            let v2 = _mm256_loadu_ps(p.add(16));
            let v3 = _mm256_loadu_ps(p.add(24));
            let l01 = _mm256_shuffle_ps(v0, v1, 0x88);
            let r01 = _mm256_shuffle_ps(v0, v1, 0xDD);
            let l23 = _mm256_shuffle_ps(v2, v3, 0x88);
            let r23 = _mm256_shuffle_ps(v2, v3, 0xDD);
            let m01 = _mm256_fmadd_ps(r01, sgn, l01);
            let m23 = _mm256_fmadd_ps(r23, sgn, l23);
            let sum = _mm256_add_ps(_mm256_shuffle_ps(m01, m23, 0x88), _mm256_shuffle_ps(m01, m23, 0xDD));
            _mm256_storeu_ps(m2_dst.add(blk * 8), _mm256_permutevar8x32_ps(sum, deint));
            let m4 = _mm_add_ps(_mm256_castps256_ps128(sum), _mm256_extractf128_ps(sum, 1));
            _mm_storeu_ps(m4_dst.add(blk * 4), m4);
        }
        let p = src.add(224);
        let v0 = _mm256_loadu_ps(p);
        let v1 = _mm256_loadu_ps(p.add(8));
        let z = _mm256_setzero_ps();
        let l01 = _mm256_shuffle_ps(v0, v1, 0x88);
        let r01 = _mm256_shuffle_ps(v0, v1, 0xDD);
        let m01 = _mm256_fmadd_ps(r01, sgn, l01);
        let sum = _mm256_add_ps(_mm256_shuffle_ps(m01, z, 0x88), _mm256_shuffle_ps(m01, z, 0xDD));
        _mm_storeu_ps(m2_dst.add(56), _mm256_castps256_ps128(_mm256_permutevar8x32_ps(sum, deint)));
        let m4 = _mm_add_ps(_mm256_castps256_ps128(sum), _mm256_extractf128_ps(sum, 1));
        _mm_storel_epi64(m4_dst.add(28) as *mut __m128i, _mm_castps_si128(m4));
    }
}

/// Downsample 120 stereo frames into 30 m4 samples only for one sign via AVX2+FMA.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn downsample_subframe_m4_only_avx2_fma(src: *const f32, r_sign: f32, m4_dst: *mut f32) {
    unsafe {
        use core::arch::x86_64::*;
        let sgn = _mm256_set1_ps(r_sign);
        for blk in 0..7usize {
            let p = src.add(blk * 32);
            let v0 = _mm256_loadu_ps(p);
            let v1 = _mm256_loadu_ps(p.add(8));
            let v2 = _mm256_loadu_ps(p.add(16));
            let v3 = _mm256_loadu_ps(p.add(24));
            let l01 = _mm256_shuffle_ps(v0, v1, 0x88);
            let r01 = _mm256_shuffle_ps(v0, v1, 0xDD);
            let l23 = _mm256_shuffle_ps(v2, v3, 0x88);
            let r23 = _mm256_shuffle_ps(v2, v3, 0xDD);
            let m01 = _mm256_fmadd_ps(r01, sgn, l01);
            let m23 = _mm256_fmadd_ps(r23, sgn, l23);
            let sum = _mm256_add_ps(_mm256_shuffle_ps(m01, m23, 0x88), _mm256_shuffle_ps(m01, m23, 0xDD));
            let m4 = _mm_add_ps(_mm256_castps256_ps128(sum), _mm256_extractf128_ps(sum, 1));
            _mm_storeu_ps(m4_dst.add(blk * 4), m4);
        }
        let p = src.add(224);
        let v0 = _mm256_loadu_ps(p);
        let v1 = _mm256_loadu_ps(p.add(8));
        let z = _mm256_setzero_ps();
        let l01 = _mm256_shuffle_ps(v0, v1, 0x88);
        let r01 = _mm256_shuffle_ps(v0, v1, 0xDD);
        let m01 = _mm256_fmadd_ps(r01, sgn, l01);
        let sum = _mm256_add_ps(_mm256_shuffle_ps(m01, z, 0x88), _mm256_shuffle_ps(m01, z, 0xDD));
        let m4 = _mm_add_ps(_mm256_castps256_ps128(sum), _mm256_extractf128_ps(sum, 1));
        _mm_storel_epi64(m4_dst.add(28) as *mut __m128i, _mm_castps_si128(m4));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn hmax256_ps(v: core::arch::x86_64::__m256) -> f32 {
    use core::arch::x86_64::*;
    let lo = _mm256_castps256_ps128(v);
    let hi = _mm256_extractf128_ps(v, 1);
    let m = _mm_max_ps(lo, hi);
    let m = _mm_max_ps(m, _mm_movehl_ps(m, m));
    let m = _mm_max_ss(m, _mm_shuffle_ps(m, m, 1));
    _mm_cvtss_f32(m)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn wsola_mid_side_sign_avx2_fma(
    t: &[core::arch::x86_64::__m256; 8],
) -> f32 {
    unsafe {
        use core::arch::x86_64::*;
        let mut em = _mm256_setzero_ps();
        let mut es = _mm256_setzero_ps();
        for blk in 0..4usize {
            let v0 = t[blk * 2];
            let v1 = t[blk * 2 + 1];
            let l = _mm256_shuffle_ps(v0, v1, 0x88);
            let r = _mm256_shuffle_ps(v0, v1, 0xDD);
            let m = _mm256_add_ps(l, r);
            let s = _mm256_sub_ps(l, r);
            em = _mm256_fmadd_ps(m, m, em);
            es = _mm256_fmadd_ps(s, s, es);
        }
        let e_mid = hsum256_ps(em);
        let e_side = hsum256_ps(es);
        if e_side > e_mid * 4.0 { -1.0 } else { 1.0 }
    }
}

/// Zero-prefix-scan short-lag cached coarse scan (Zones 0 & 1: lags `16..=120`, 2x step) via AVX2+FMA.
/// NaN-safe zone reduction ensures NaN inputs never corrupt lag indices.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn wsola_coarse_scan_short_cached_avx2_fma(m2_hist_ptr: *const f32) -> (CoarseCand, CoarseCand) {
    unsafe {
        use core::arch::x86_64::*;
        let mp2 = m2_hist_ptr.add(284);
        let eps2 = _mm256_set1_ps(4e-6f32);
        let two = _mm256_set1_ps(2.0f32);
        let neg_inf = _mm256_set1_ps(f32::MIN);
        let abs_mask = _mm256_set1_epi32(0x7FFF_FFFFu32 as i32);
        let lane_off2 = _mm256_setr_epi32(0, -2, -4, -6, -8, -10, -12, -14);

        macro_rules! score_2x {
            ($c:expr, $e:expr) => {{
                let ener = _mm256_add_ps($e, eps2);
                let r0 = _mm256_rcp_ps(ener);
                let r = _mm256_mul_ps(r0, _mm256_fnmadd_ps(ener, r0, two));
                let abs_c = _mm256_castsi256_ps(_mm256_and_si256(_mm256_castps_si256($c), abs_mask));
                _mm256_mul_ps(_mm256_mul_ps($c, abs_c), r)
            }};
        }

        macro_rules! finish_zone_avx2 {
            ($best_sc:expr, $best_lg:expr) => {{
                let is_ord = _mm256_cmp_ps($best_sc, $best_sc, _CMP_ORD_Q);
                let clean_sc = _mm256_blendv_ps(neg_inf, $best_sc, is_ord);
                let max_s = hmax256_ps(clean_sc);
                let eq = _mm256_movemask_ps(_mm256_and_ps(
                    is_ord,
                    _mm256_cmp_ps(clean_sc, _mm256_set1_ps(max_s), _CMP_EQ_OQ),
                )) as u32;
                let mut lgs = [0i32; 8];
                _mm256_storeu_si256(lgs.as_mut_ptr() as *mut __m256i, $best_lg);
                let lane = if eq == 0 { 0usize } else { (31 - eq.leading_zeros()) as usize };
                CoarseCand {
                    lag: lgs[lane] as usize,
                    radius: 1,
                    score: if eq == 0 { f32::MIN } else { max_s },
                }
            }};
        }

        // Zone 0: lags 16..=56 (offsets 48 [5 valid lanes], 40, 32).
        let tb0 = _mm256_set1_ps(*mp2.add(60));
        let v48 = _mm256_loadu_ps(mp2.add(48));
        let v40 = _mm256_loadu_ps(mp2.add(40));
        let v32 = _mm256_loadu_ps(mp2.add(32));
        let mut c48 = _mm256_mul_ps(tb0, v48);
        let mut e48 = _mm256_mul_ps(v48, v48);
        let mut c40 = _mm256_mul_ps(tb0, v40);
        let mut e40 = _mm256_mul_ps(v40, v40);
        let mut c32 = _mm256_mul_ps(tb0, v32);
        let mut e32 = _mm256_mul_ps(v32, v32);
        for k in 1..16usize {
            let tb = _mm256_set1_ps(*mp2.add(60 + k));
            let v48 = _mm256_loadu_ps(mp2.add(48 + k));
            let v40 = _mm256_loadu_ps(mp2.add(40 + k));
            let v32 = _mm256_loadu_ps(mp2.add(32 + k));
            c48 = _mm256_fmadd_ps(tb, v48, c48);
            e48 = _mm256_fmadd_ps(v48, v48, e48);
            c40 = _mm256_fmadd_ps(tb, v40, c40);
            e40 = _mm256_fmadd_ps(v40, v40, e40);
            c32 = _mm256_fmadd_ps(tb, v32, c32);
            e32 = _mm256_fmadd_ps(v32, v32, e32);
        }
        let mask5 = _mm256_castsi256_ps(_mm256_setr_epi32(-1, -1, -1, -1, -1, 0, 0, 0));
        let sc48 = _mm256_blendv_ps(neg_inf, score_2x!(c48, e48), mask5);
        let sc40 = score_2x!(c40, e40);
        let sc32 = score_2x!(c32, e32);

        let mut best_sc = _mm256_blendv_ps(neg_inf, sc32, _mm256_cmp_ps(sc32, sc32, _CMP_EQ_OQ));
        let mut best_lg = _mm256_add_epi32(_mm256_set1_epi32(56), lane_off2);
        let lg40 = _mm256_add_epi32(_mm256_set1_epi32(40), lane_off2);
        let gt = _mm256_cmp_ps(sc40, best_sc, _CMP_GT_OQ);
        best_sc = _mm256_blendv_ps(best_sc, sc40, gt);
        best_lg = _mm256_blendv_epi8(best_lg, lg40, _mm256_castps_si256(gt));
        let lg48 = _mm256_add_epi32(_mm256_set1_epi32(24), lane_off2);
        let gt = _mm256_cmp_ps(sc48, best_sc, _CMP_GT_OQ);
        best_sc = _mm256_blendv_ps(best_sc, sc48, gt);
        best_lg = _mm256_blendv_epi8(best_lg, lg48, _mm256_castps_si256(gt));
        let z0 = finish_zone_avx2!(best_sc, best_lg);

        // Zone 1: lags 58..=120 (offsets 24, 16, 8, 0).
        let v24 = _mm256_loadu_ps(mp2.add(24));
        let v16 = _mm256_loadu_ps(mp2.add(16));
        let v8 = _mm256_loadu_ps(mp2.add(8));
        let v0 = _mm256_loadu_ps(mp2);
        let mut c24 = _mm256_mul_ps(tb0, v24);
        let mut e24 = _mm256_mul_ps(v24, v24);
        let mut c16 = _mm256_mul_ps(tb0, v16);
        let mut e16 = _mm256_mul_ps(v16, v16);
        let mut c8 = _mm256_mul_ps(tb0, v8);
        let mut e8 = _mm256_mul_ps(v8, v8);
        let mut c0 = _mm256_mul_ps(tb0, v0);
        let mut e0 = _mm256_mul_ps(v0, v0);
        for k in 1..16usize {
            let tb = _mm256_set1_ps(*mp2.add(60 + k));
            let v24 = _mm256_loadu_ps(mp2.add(24 + k));
            let v16 = _mm256_loadu_ps(mp2.add(16 + k));
            let v8 = _mm256_loadu_ps(mp2.add(8 + k));
            let v0 = _mm256_loadu_ps(mp2.add(k));
            c24 = _mm256_fmadd_ps(tb, v24, c24);
            e24 = _mm256_fmadd_ps(v24, v24, e24);
            c16 = _mm256_fmadd_ps(tb, v16, c16);
            e16 = _mm256_fmadd_ps(v16, v16, e16);
            c8 = _mm256_fmadd_ps(tb, v8, c8);
            e8 = _mm256_fmadd_ps(v8, v8, e8);
            c0 = _mm256_fmadd_ps(tb, v0, c0);
            e0 = _mm256_fmadd_ps(v0, v0, e0);
        }
        let sc24 = score_2x!(c24, e24);
        let sc16 = score_2x!(c16, e16);
        let sc8 = score_2x!(c8, e8);
        let sc0 = score_2x!(c0, e0);

        let mut best_sc = _mm256_blendv_ps(neg_inf, sc24, _mm256_cmp_ps(sc24, sc24, _CMP_EQ_OQ));
        let mut best_lg = _mm256_add_epi32(_mm256_set1_epi32(72), lane_off2);
        let lg16 = _mm256_add_epi32(_mm256_set1_epi32(88), lane_off2);
        let gt = _mm256_cmp_ps(sc16, best_sc, _CMP_GT_OQ);
        best_sc = _mm256_blendv_ps(best_sc, sc16, gt);
        best_lg = _mm256_blendv_epi8(best_lg, lg16, _mm256_castps_si256(gt));
        let lg8 = _mm256_add_epi32(_mm256_set1_epi32(104), lane_off2);
        let gt = _mm256_cmp_ps(sc8, best_sc, _CMP_GT_OQ);
        best_sc = _mm256_blendv_ps(best_sc, sc8, gt);
        best_lg = _mm256_blendv_epi8(best_lg, lg8, _mm256_castps_si256(gt));
        let lg0 = _mm256_add_epi32(_mm256_set1_epi32(120), lane_off2);
        let gt = _mm256_cmp_ps(sc0, best_sc, _CMP_GT_OQ);
        best_sc = _mm256_blendv_ps(best_sc, sc0, gt);
        best_lg = _mm256_blendv_epi8(best_lg, lg0, _mm256_castps_si256(gt));
        let z1 = finish_zone_avx2!(best_sc, best_lg);

        (z0, z1)
    }
}

/// Zero-prefix-scan long-lag cached coarse scan (Zones 2, 3, 4: lags `124..=600`, 4x step) via AVX2+FMA
/// with 4x neighbor-guided narrowing (`radius = 1`) and NaN-safe zone reduction.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn wsola_coarse_scan_long_cached_avx2_fma(m4_hist_ptr: *const f32) -> [CoarseCand; 3] {
    unsafe {
        use core::arch::x86_64::*;
        let mp4 = m4_hist_ptr.add(22);
        let eps4 = _mm256_set1_ps(16e-6f32);
        let two = _mm256_set1_ps(2.0f32);
        let neg_inf = _mm256_set1_ps(f32::MIN);
        let abs_mask = _mm256_set1_epi32(0x7FFF_FFFFu32 as i32);
        let lane_off4 = _mm256_setr_epi32(0, -4, -8, -12, -16, -20, -24, -28);

        macro_rules! score_4x {
            ($c:expr, $e:expr) => {{
                let ener = _mm256_add_ps($e, eps4);
                let r0 = _mm256_rcp_ps(ener);
                let r = _mm256_mul_ps(r0, _mm256_fnmadd_ps(ener, r0, two));
                let abs_c = _mm256_castsi256_ps(_mm256_and_si256(_mm256_castps_si256($c), abs_mask));
                _mm256_mul_ps(_mm256_mul_ps($c, abs_c), r)
            }};
        }

        macro_rules! scan_4vecs {
            ($o0:expr, $o1:expr, $o2:expr, $o3:expr) => {{
                let tb0 = _mm256_set1_ps(*mp4.add(150));
                let v0 = _mm256_loadu_ps(mp4.add($o0));
                let v1 = _mm256_loadu_ps(mp4.add($o1));
                let v2 = _mm256_loadu_ps(mp4.add($o2));
                let v3 = _mm256_loadu_ps(mp4.add($o3));
                let mut c0 = _mm256_mul_ps(tb0, v0);
                let mut e0 = _mm256_mul_ps(v0, v0);
                let mut c1 = _mm256_mul_ps(tb0, v1);
                let mut e1 = _mm256_mul_ps(v1, v1);
                let mut c2 = _mm256_mul_ps(tb0, v2);
                let mut e2 = _mm256_mul_ps(v2, v2);
                let mut c3 = _mm256_mul_ps(tb0, v3);
                let mut e3 = _mm256_mul_ps(v3, v3);
                for k in 1..8usize {
                    let tb = _mm256_set1_ps(*mp4.add(150 + k));
                    let v0 = _mm256_loadu_ps(mp4.add($o0 + k));
                    let v1 = _mm256_loadu_ps(mp4.add($o1 + k));
                    let v2 = _mm256_loadu_ps(mp4.add($o2 + k));
                    let v3 = _mm256_loadu_ps(mp4.add($o3 + k));
                    c0 = _mm256_fmadd_ps(tb, v0, c0);
                    e0 = _mm256_fmadd_ps(v0, v0, e0);
                    c1 = _mm256_fmadd_ps(tb, v1, c1);
                    e1 = _mm256_fmadd_ps(v1, v1, e1);
                    c2 = _mm256_fmadd_ps(tb, v2, c2);
                    e2 = _mm256_fmadd_ps(v2, v2, e2);
                    c3 = _mm256_fmadd_ps(tb, v3, c3);
                    e3 = _mm256_fmadd_ps(v3, v3, e3);
                }
                (score_4x!(c0, e0), score_4x!(c1, e1), score_4x!(c2, e2), score_4x!(c3, e3))
            }};
        }

        let mut sc_tbl = [f32::MIN; 120];
        let sp = sc_tbl.as_mut_ptr();

        // Zone 2: offsets 112, 104, 96, 88 (lags 124..=248)
        let (sc112, sc104, sc96, sc88) = scan_4vecs!(112, 104, 96, 88);
        _mm256_storeu_ps(sp.add(112), sc112);
        _mm256_storeu_ps(sp.add(104), sc104);
        _mm256_storeu_ps(sp.add(96), sc96);
        _mm256_storeu_ps(sp.add(88), sc88);

        // Zone 3: offsets 80, 72, 64, 56 (lags 252..=376)
        let (sc80, sc72, sc64, sc56) = scan_4vecs!(80, 72, 64, 56);
        _mm256_storeu_ps(sp.add(80), sc80);
        _mm256_storeu_ps(sp.add(72), sc72);
        _mm256_storeu_ps(sp.add(64), sc64);
        _mm256_storeu_ps(sp.add(56), sc56);

        // Zone 4: offsets 48, 40, 32, 24 and 16, 8, 0 (lags 380..=600)
        let (sc48, sc40, sc32, sc24) = scan_4vecs!(48, 40, 32, 24);
        _mm256_storeu_ps(sp.add(48), sc48);
        _mm256_storeu_ps(sp.add(40), sc40);
        _mm256_storeu_ps(sp.add(32), sc32);
        _mm256_storeu_ps(sp.add(24), sc24);

        let tb0 = _mm256_set1_ps(*mp4.add(150));
        let v16 = _mm256_loadu_ps(mp4.add(16));
        let v8 = _mm256_loadu_ps(mp4.add(8));
        let v0 = _mm256_loadu_ps(mp4);
        let mut c16 = _mm256_mul_ps(tb0, v16);
        let mut e16 = _mm256_mul_ps(v16, v16);
        let mut c8 = _mm256_mul_ps(tb0, v8);
        let mut e8 = _mm256_mul_ps(v8, v8);
        let mut c0 = _mm256_mul_ps(tb0, v0);
        let mut e0 = _mm256_mul_ps(v0, v0);
        for k in 1..8usize {
            let tb = _mm256_set1_ps(*mp4.add(150 + k));
            let v16 = _mm256_loadu_ps(mp4.add(16 + k));
            let v8 = _mm256_loadu_ps(mp4.add(8 + k));
            let v0 = _mm256_loadu_ps(mp4.add(k));
            c16 = _mm256_fmadd_ps(tb, v16, c16);
            e16 = _mm256_fmadd_ps(v16, v16, e16);
            c8 = _mm256_fmadd_ps(tb, v8, c8);
            e8 = _mm256_fmadd_ps(v8, v8, e8);
            c0 = _mm256_fmadd_ps(tb, v0, c0);
            e0 = _mm256_fmadd_ps(v0, v0, e0);
        }
        let sc16 = score_4x!(c16, e16);
        let sc8 = score_4x!(c8, e8);
        let sc0 = score_4x!(c0, e0);
        _mm256_storeu_ps(sp.add(16), sc16);
        _mm256_storeu_ps(sp.add(8), sc8);
        _mm256_storeu_ps(sp, sc0);

        macro_rules! finish_zone_long_avx2 {
            ($best_sc:expr, $best_lg:expr, $default_lag:expr) => {{
                let is_ord = _mm256_cmp_ps($best_sc, $best_sc, _CMP_ORD_Q);
                let clean_sc = _mm256_blendv_ps(neg_inf, $best_sc, is_ord);
                let max_s = hmax256_ps(clean_sc);
                if max_s <= f32::MIN {
                    CoarseCand {
                        lag: $default_lag,
                        radius: 2,
                        score: f32::MIN,
                    }
                } else {
                    let eq = _mm256_movemask_ps(_mm256_and_ps(
                        is_ord,
                        _mm256_cmp_ps(clean_sc, _mm256_set1_ps(max_s), _CMP_EQ_OQ),
                    )) as u32;
                    let mut lgs = [0i32; 8];
                    _mm256_storeu_si256(lgs.as_mut_ptr() as *mut __m256i, $best_lg);
                    let lane = if eq == 0 { 0usize } else { (31 - eq.leading_zeros()) as usize };
                    let raw_lag = lgs[lane] as usize;
                    let (narrow_lag, radius) = if eq != 0 && (124..=600).contains(&raw_lag) {
                        let idx = (600 - raw_lag) / 4;
                        let s_hi = if idx > 0 { *sp.add(idx - 1) } else { f32::MIN };
                        let s_lo = if idx + 1 < 120 { *sp.add(idx + 1) } else { f32::MIN };
                        if s_lo > s_hi {
                            (raw_lag - 1, 1usize)
                        } else {
                            ((raw_lag + 1).min(600), 1usize)
                        }
                    } else {
                        ($default_lag, 2usize)
                    };
                    CoarseCand {
                        lag: narrow_lag,
                        radius,
                        score: if eq == 0 { f32::MIN } else { max_s },
                    }
                }
            }};
        }

        macro_rules! merge_vec {
            ($best_sc:expr, $best_lg:expr, $sc:expr, $base_lag:expr) => {{
                let lg = _mm256_add_epi32(_mm256_set1_epi32($base_lag), lane_off4);
                let gt = _mm256_cmp_ps($sc, $best_sc, _CMP_GT_OQ);
                $best_sc = _mm256_blendv_ps($best_sc, $sc, gt);
                $best_lg = _mm256_blendv_epi8($best_lg, lg, _mm256_castps_si256(gt));
            }};
        }

        // Zone 2: 112 (152..124), 104 (184..156), 96 (216..188), 88 (248..220)
        let mut best_sc = _mm256_blendv_ps(neg_inf, sc112, _mm256_cmp_ps(sc112, sc112, _CMP_EQ_OQ));
        let mut best_lg = _mm256_add_epi32(_mm256_set1_epi32(152), lane_off4);
        merge_vec!(best_sc, best_lg, sc104, 184);
        merge_vec!(best_sc, best_lg, sc96, 216);
        merge_vec!(best_sc, best_lg, sc88, 248);
        let z2 = finish_zone_long_avx2!(best_sc, best_lg, 152);

        // Zone 3: 80 (280..252), 72 (312..284), 64 (344..316), 56 (376..348)
        let mut best_sc = _mm256_blendv_ps(neg_inf, sc80, _mm256_cmp_ps(sc80, sc80, _CMP_EQ_OQ));
        let mut best_lg = _mm256_add_epi32(_mm256_set1_epi32(280), lane_off4);
        merge_vec!(best_sc, best_lg, sc72, 312);
        merge_vec!(best_sc, best_lg, sc64, 344);
        merge_vec!(best_sc, best_lg, sc56, 376);
        let z3 = finish_zone_long_avx2!(best_sc, best_lg, 280);

        // Zone 4: 48 (408..380) .. 0 (600..572)
        let mut best_sc = _mm256_blendv_ps(neg_inf, sc48, _mm256_cmp_ps(sc48, sc48, _CMP_EQ_OQ));
        let mut best_lg = _mm256_add_epi32(_mm256_set1_epi32(408), lane_off4);
        merge_vec!(best_sc, best_lg, sc40, 440);
        merge_vec!(best_sc, best_lg, sc32, 472);
        merge_vec!(best_sc, best_lg, sc24, 504);
        merge_vec!(best_sc, best_lg, sc16, 536);
        merge_vec!(best_sc, best_lg, sc8, 568);
        merge_vec!(best_sc, best_lg, sc0, 600);
        let z4 = finish_zone_long_avx2!(best_sc, best_lg, 408);

        [z2, z3, z4]
    }
}

/// Evaluate 3 consecutive lags `[lo, lo+1, lo+2]` at full 32-frame stereo resolution via AVX2+FMA
/// with O(1) sliding-window energy.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn eval_3_consec_lags_full_avx2_fma(
    h_ptr: *const f32,
    template_start: usize,
    t: &[core::arch::x86_64::__m256; 8],
    lo: usize,
) -> [f32; 3] {
    unsafe {
        use core::arch::x86_64::*;
        let p0 = h_ptr.add((template_start - lo) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);

        let mut c0 = _mm256_setzero_ps();
        let mut c1 = _mm256_setzero_ps();
        let mut c2 = _mm256_setzero_ps();
        let mut e0 = _mm256_setzero_ps();
        for (blk, &tv) in t.iter().enumerate() {
            let off = blk * 8;
            let x0 = _mm256_loadu_ps(p0.add(off));
            let x1 = _mm256_loadu_ps(p1.add(off));
            let x2 = _mm256_loadu_ps(p2.add(off));
            c0 = _mm256_fmadd_ps(tv, x0, c0);
            c1 = _mm256_fmadd_ps(tv, x1, c1);
            c2 = _mm256_fmadd_ps(tv, x2, c2);
            e0 = _mm256_fmadd_ps(x0, x0, e0);
        }

        let corr0 = hsum256_ps(c0);
        let corr1 = hsum256_ps(c1);
        let corr2 = hsum256_ps(c2);
        let ener0 = hsum256_ps(e0);

        let a1_l = *p1;
        let a1_r = *p1.add(1);
        let d1_l = *p0.add(62);
        let d1_r = *p0.add(63);
        let ener1 = (ener0 + (a1_l * a1_l + a1_r * a1_r) - (d1_l * d1_l + d1_r * d1_r)).max(0.0);

        let a2_l = *p2;
        let a2_r = *p2.add(1);
        let d2_l = *p0.add(60);
        let d2_r = *p0.add(61);
        let ener2 = (ener1 + (a2_l * a2_l + a2_r * a2_r) - (d2_l * d2_l + d2_r * d2_r)).max(0.0);

        let c_v = _mm_setr_ps(corr0, corr1, corr2, 0.0);
        let e_v = _mm_setr_ps(ener0 + 1e-6f32, ener1 + 1e-6f32, ener2 + 1e-6f32, 1.0f32);
        let r_v = _mm_rcp_ps(e_v);
        let r_v = _mm_mul_ps(r_v, _mm_sub_ps(_mm_set1_ps(2.0f32), _mm_mul_ps(e_v, r_v)));
        let abs_m = _mm_castsi128_ps(_mm_set1_epi32(0x7FFF_FFFFu32 as i32));
        let sc = _mm_mul_ps(_mm_mul_ps(c_v, _mm_and_ps(c_v, abs_m)), r_v);
        let mut out = [0.0f32; 4];
        _mm_storeu_ps(out.as_mut_ptr(), sc);
        [out[0], out[1], out[2]]
    }
}

/// Evaluate 4 consecutive lags `[lo, lo+1, lo+2, lo+3]` at full 32-frame stereo resolution
/// via single-pass AVX2+FMA with O(1) sliding-window energy and 4-wide `_mm_rcp_ps` + NR.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn eval_4_lags_full_avx2_fma(
    h_ptr: *const f32,
    template_start: usize,
    t: &[core::arch::x86_64::__m256; 8],
    lags: [usize; 4],
) -> [f32; 4] {
    debug_assert_eq!(lags, [lags[0], lags[0] + 1, lags[0] + 2, lags[0] + 3]);
    unsafe {
        use core::arch::x86_64::*;
        let p0 = h_ptr.add((template_start - lags[0]) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);
        let p3 = p0.sub(6);

        let mut c0 = _mm256_setzero_ps();
        let mut c1 = _mm256_setzero_ps();
        let mut c2 = _mm256_setzero_ps();
        let mut c3 = _mm256_setzero_ps();
        let mut e0 = _mm256_setzero_ps();
        for (blk, &tv) in t.iter().enumerate() {
            let off = blk * 8;
            let x0 = _mm256_loadu_ps(p0.add(off));
            let x1 = _mm256_loadu_ps(p1.add(off));
            let x2 = _mm256_loadu_ps(p2.add(off));
            let x3 = _mm256_loadu_ps(p3.add(off));
            c0 = _mm256_fmadd_ps(tv, x0, c0);
            c1 = _mm256_fmadd_ps(tv, x1, c1);
            c2 = _mm256_fmadd_ps(tv, x2, c2);
            c3 = _mm256_fmadd_ps(tv, x3, c3);
            e0 = _mm256_fmadd_ps(x0, x0, e0);
        }

        let corr4 = _mm_setr_ps(hsum256_ps(c0), hsum256_ps(c1), hsum256_ps(c2), hsum256_ps(c3));
        let mut e_acc = hsum256_ps(e0) as f64;
        let en0 = (e_acc.max(0.0) as f32) + 1e-6f32;
        let mut step_e = |k: usize| -> f32 {
            let add_p = p0.sub(k * 2);
            let sub_p = p0.add(64 - k * 2);
            let al = *add_p as f64;
            let ar = *add_p.add(1) as f64;
            let sl = *sub_p as f64;
            let sr = *sub_p.add(1) as f64;
            e_acc += (al * al + ar * ar) - (sl * sl + sr * sr);
            (e_acc.max(0.0) as f32) + 1e-6f32
        };
        let ener4 = _mm_setr_ps(en0, step_e(1), step_e(2), step_e(3));
        let abs_mask = _mm_castsi128_ps(_mm_set1_epi32(0x7FFF_FFFFu32 as i32));
        let r4 = _mm_rcp_ps(ener4);
        let r4 = _mm_mul_ps(r4, _mm_sub_ps(_mm_set1_ps(2.0f32), _mm_mul_ps(ener4, r4)));
        let score4 = _mm_mul_ps(_mm_mul_ps(corr4, _mm_and_ps(corr4, abs_mask)), r4);
        let mut out = [0.0f32; 4];
        _mm_storeu_ps(out.as_mut_ptr(), score4);
        out
    }
}

/// Cached AVX2+FMA pitch period finder: lazily syncs only dirty subframes of `CoarseHistoryCache`
/// for the chosen Mid/Side sign, reusing already-loaded template vectors `t[0..8]`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline(never)]
unsafe fn find_best_pitch_period_cached_avx2_fma(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    t: &[core::arch::x86_64::__m256; 8],
) -> (usize, f32) {
    unsafe {
        use core::arch::x86_64::*;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let h_ptr = history.as_ptr();

        let mut te0 = _mm256_mul_ps(t[0], t[0]);
        let mut te1 = _mm256_mul_ps(t[1], t[1]);
        te0 = _mm256_fmadd_ps(t[2], t[2], te0);
        te1 = _mm256_fmadd_ps(t[3], t[3], te1);
        te0 = _mm256_fmadd_ps(t[4], t[4], te0);
        te1 = _mm256_fmadd_ps(t[5], t[5], te1);
        te0 = _mm256_fmadd_ps(t[6], t[6], te0);
        te1 = _mm256_fmadd_ps(t[7], t[7], te1);
        let tmpl_energy = hsum256_ps(_mm256_add_ps(te0, te1));
        let early_exit_thresh = tmpl_energy * 0.998004;

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let mut c0 = _mm256_setzero_ps();
            let mut c1 = _mm256_setzero_ps();
            let mut e0 = _mm256_setzero_ps();
            let mut e1 = _mm256_setzero_ps();
            for blk in 0..4usize {
                let x0 = _mm256_loadu_ps(cp.add(blk * 16));
                let x1 = _mm256_loadu_ps(cp.add(blk * 16 + 8));
                c0 = _mm256_fmadd_ps(t[blk * 2], x0, c0);
                c1 = _mm256_fmadd_ps(t[blk * 2 + 1], x1, c1);
                e0 = _mm256_fmadd_ps(x0, x0, e0);
                e1 = _mm256_fmadd_ps(x1, x1, e1);
            }
            let corr = hsum256_ps(_mm256_add_ps(c0, c1));
            let ener = hsum256_ps(_mm256_add_ps(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / ener
        };

        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_center_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        macro_rules! refine_cand {
            ($cand:expr) => {{
                let cand: CoarseCand = $cand;
                let lo = cand.lag.saturating_sub(cand.radius).max(16);
                let hi = (cand.lag + cand.radius).min(600);
                let count = hi - lo + 1;
                let mut local_scores = [0.0f32; 5];
                if count == 3 {
                    let s3 = eval_3_consec_lags_full_avx2_fma(h_ptr, template_start, t, lo);
                    local_scores[0..3].copy_from_slice(&s3);
                } else if count == 4 {
                    let s4 = eval_4_lags_full_avx2_fma(h_ptr, template_start, t, [lo, lo + 1, lo + 2, lo + 3]);
                    local_scores[0..4].copy_from_slice(&s4);
                } else {
                    for (idx, lag) in (lo..=hi).enumerate() {
                        local_scores[idx] = eval_lag(lag);
                    }
                }
                let mut local_lag = cand.lag;
                let mut local_score = f32::MIN;
                let mut local_idx = 0usize;
                for (idx, &score) in local_scores.iter().enumerate().take(count) {
                    if score > local_score {
                        local_score = score;
                        local_lag = lo + idx;
                        local_idx = idx;
                    }
                }
                let mut cmp_score = local_score;
                if local_idx > 0 && local_lag < hi {
                    let s_m = local_scores[local_idx - 1];
                    let s_p = local_scores[local_idx + 1];
                    let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                    if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                        let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                        cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                    }
                }
                let threshold = if best_score == f32::MIN {
                    f32::MIN
                } else {
                    best_score + best_score.abs() * 0.002
                };
                if cmp_score > threshold {
                    best_score = cmp_score;
                    best_center_score = local_score;
                    best_lag = local_lag;
                    best_sm = if local_idx > 0 { Some(local_scores[local_idx - 1]) } else { None };
                    best_sp = if local_lag < hi { Some(local_scores[local_idx + 1]) } else { None };
                }
            }};
        }

        let r_sign = wsola_mid_side_sign_avx2_fma(t);
        let m2_head = hist_head / 4;
        let m4_head = hist_head / 8;
        let (m2_ptr, m4_ptr, dirty_mask) = if r_sign > 0.0 {
            (
                coarse.m2_mid.as_mut_ptr().add(m2_head),
                coarse.m4_mid.as_mut_ptr().add(m4_head),
                &mut coarse.dirty_mid_mask,
            )
        } else {
            (
                coarse.m2_side.as_mut_ptr().add(m2_head),
                coarse.m4_side.as_mut_ptr().add(m4_head),
                &mut coarse.dirty_side_mask,
            )
        };

        let short_dirty = *dirty_mask & 0x03;
        if short_dirty != 0 {
            if (short_dirty & 0x01) != 0 {
                downsample_subframe_signed_avx2_fma(
                    h_ptr.add(5 * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m2_ptr.add(5 * M2_SUBFRAME_LEN),
                    m4_ptr.add(5 * M4_SUBFRAME_LEN),
                );
            }
            if (short_dirty & 0x02) != 0 {
                downsample_subframe_signed_avx2_fma(
                    h_ptr.add(4 * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m2_ptr.add(4 * M2_SUBFRAME_LEN),
                    m4_ptr.add(4 * M4_SUBFRAME_LEN),
                );
            }
            *dirty_mask &= !0x03;
        }

        let (z0, z1) = wsola_coarse_scan_short_cached_avx2_fma(m2_ptr);
        let short_max = z0.score.max(z1.score);
        if z0.score >= short_max * 0.85 || z0.score <= 0.0 {
            refine_cand!(z0);
        }
        if best_center_score < early_exit_thresh && (z1.score >= short_max * 0.85 || z1.score <= 0.0) {
            refine_cand!(z1);
        }

        if best_center_score < early_exit_thresh {
            let mut rem = *dirty_mask & 0x3F;
            while rem != 0 {
                let b = rem.trailing_zeros() as usize;
                rem &= rem - 1;
                let s = 5 - b;
                downsample_subframe_m4_only_avx2_fma(
                    h_ptr.add(s * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m4_ptr.add(s * M4_SUBFRAME_LEN),
                );
            }
            *dirty_mask = 0;

            let [z2, z3, z4] = wsola_coarse_scan_long_cached_avx2_fma(m4_ptr);
            let long_max = z2.score.max(z3.score).max(z4.score);
            let mut refined_coarse = f32::MIN;
            for z in [z2, z3, z4] {
                if best_center_score >= early_exit_thresh {
                    break;
                }
                if (z.score >= long_max * 0.90 && z.score > refined_coarse * 1.02) || z.score <= 0.0 {
                    refine_cand!(z);
                    if z.score > refined_coarse {
                        refined_coarse = z.score;
                    }
                }
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = best_sm.unwrap_or_else(|| eval_lag(best_lag - 1));
            let s_p = best_sp.unwrap_or_else(|| eval_lag(best_lag + 1));
            parabolic_sub_sample_free(s_m, best_center_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

/// Vectorized AVX2+FMA stereo linear interpolation for `n_frames` frames (`n_frames * 2` floats).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
unsafe fn lerp_stereo_chunk_avx2_fma(
    src_ptr: *const f32,
    dst_ptr: *mut f32,
    n_frames: usize,
    a1: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let n_floats = n_frames * 2;
        if a1 == 0.0 {
            std::ptr::copy_nonoverlapping(src_ptr, dst_ptr, n_floats);
            return;
        }
        let va = _mm256_set1_ps(a1);
        let mut i = 0usize;
        while i + 8 <= n_floats {
            let h0 = _mm256_loadu_ps(src_ptr.add(i));
            let h1 = _mm256_loadu_ps(src_ptr.add(i + 2));
            _mm256_storeu_ps(dst_ptr.add(i), _mm256_fmadd_ps(_mm256_sub_ps(h1, h0), va, h0));
            i += 8;
        }
        while i < n_floats {
            let h0 = *src_ptr.add(i);
            *dst_ptr.add(i) = h0 + (*src_ptr.add(i + 2) - h0) * a1;
            i += 1;
        }
    }
}

/// Vectorized AVX2+FMA crossfade blend of two interpolated stereo segments.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn lerp_xfade_chunk_avx2_fma(
    src0_ptr: *const f32,
    src1_ptr: *const f32,
    w_ptr: *const f32,
    dst_ptr: *mut f32,
    n_frames: usize,
    a1: f32,
    a2: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let n_floats = n_frames * 2;
        let va1 = _mm256_set1_ps(a1);
        let va2 = _mm256_set1_ps(a2);
        let mut i = 0usize;
        while i + 8 <= n_floats {
            let b0 = _mm256_loadu_ps(src0_ptr.add(i));
            let b1 = _mm256_loadu_ps(src0_ptr.add(i + 2));
            let v0 = _mm256_fmadd_ps(_mm256_sub_ps(b1, b0), va1, b0);
            let n0 = _mm256_loadu_ps(src1_ptr.add(i));
            let n1 = _mm256_loadu_ps(src1_ptr.add(i + 2));
            let v1 = _mm256_fmadd_ps(_mm256_sub_ps(n1, n0), va2, n0);
            let w = _mm256_loadu_ps(w_ptr.add(i));
            _mm256_storeu_ps(dst_ptr.add(i), _mm256_fmadd_ps(_mm256_sub_ps(v1, v0), w, v0));
            i += 8;
        }
        while i < n_floats {
            let b0 = *src0_ptr.add(i);
            let v0 = b0 + (*src0_ptr.add(i + 2) - b0) * a1;
            let n0 = *src1_ptr.add(i);
            let v1 = n0 + (*src1_ptr.add(i + 2) - n0) * a2;
            let w = *w_ptr.add(i);
            *dst_ptr.add(i) = v0 + (v1 - v0) * w;
            i += 1;
        }
    }
}

/// Straight-line consecutive PLC fast path for AVX2+FMA (`pitch_lag >= 120`, constant attenuation).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_consec_fast_avx2_fma(
    hist_ptr: *const f32,
    raw_ptr: *mut f32,
    out_ptr: *mut f32,
    tail_ptr: *mut f32,
    pitch_lag: usize,
    base_start: usize,
    safe_limit: usize,
    a1: f32,
    att_val: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let wp_consec = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
        let hp = hist_ptr.add(base_start * 2);
        let v_a1 = _mm256_set1_ps(a1);
        let v_att = _mm256_set1_ps(att_val);

        if a1 == 0.0 {
            for blk in 0..8usize {
                let i = blk * 8;
                let raw = _mm256_loadu_ps(hp.add(i));
                _mm256_storeu_ps(raw_ptr.add(i), raw);
                let att = _mm256_mul_ps(raw, v_att);
                let w_in = _mm256_loadu_ps(wp_consec.add(i));
                let tail = _mm256_loadu_ps(tail_ptr.add(i));
                _mm256_storeu_ps(out_ptr.add(i), _mm256_fmadd_ps(_mm256_sub_ps(att, tail), w_in, tail));
            }
            let mut i = 64usize;
            while i < SUBFRAME_STEREO_SAMPLES {
                let raw = _mm256_loadu_ps(hp.add(i));
                _mm256_storeu_ps(raw_ptr.add(i), raw);
                _mm256_storeu_ps(out_ptr.add(i), _mm256_mul_ps(raw, v_att));
                i += 8;
            }
            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                for blk in 0..8usize {
                    let j = blk * 8;
                    _mm256_storeu_ps(tail_ptr.add(j), _mm256_mul_ps(_mm256_loadu_ps(thp.add(j)), v_att));
                }
                return;
            }
        } else {
            for blk in 0..8usize {
                let i = blk * 8;
                let h0 = _mm256_loadu_ps(hp.add(i));
                let h1 = _mm256_loadu_ps(hp.add(i + 2));
                let raw = _mm256_fmadd_ps(_mm256_sub_ps(h1, h0), v_a1, h0);
                _mm256_storeu_ps(raw_ptr.add(i), raw);
                let att = _mm256_mul_ps(raw, v_att);
                let w_in = _mm256_loadu_ps(wp_consec.add(i));
                let tail = _mm256_loadu_ps(tail_ptr.add(i));
                _mm256_storeu_ps(out_ptr.add(i), _mm256_fmadd_ps(_mm256_sub_ps(att, tail), w_in, tail));
            }
            let mut i = 64usize;
            while i < SUBFRAME_STEREO_SAMPLES {
                let h0 = _mm256_loadu_ps(hp.add(i));
                let h1 = _mm256_loadu_ps(hp.add(i + 2));
                let raw = _mm256_fmadd_ps(_mm256_sub_ps(h1, h0), v_a1, h0);
                _mm256_storeu_ps(raw_ptr.add(i), raw);
                _mm256_storeu_ps(out_ptr.add(i), _mm256_mul_ps(raw, v_att));
                i += 8;
            }
            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                for blk in 0..8usize {
                    let j = blk * 8;
                    let h0 = _mm256_loadu_ps(thp.add(j));
                    let h1 = _mm256_loadu_ps(thp.add(j + 2));
                    let raw = _mm256_fmadd_ps(_mm256_sub_ps(h1, h0), v_a1, h0);
                    _mm256_storeu_ps(tail_ptr.add(j), _mm256_mul_ps(raw, v_att));
                }
                return;
            }
        }

        // Tail wraps across pitch_lag or hits end of history: scalar fallback for the 32-frame tail.
        let mut cycle_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
        for i in 0..CROSSFADE_FRAMES {
            let idx = base_start + cycle_off;
            let (rl, rr) = if idx >= HISTORY_FRAMES - 1 {
                (*hist_ptr.add((HISTORY_FRAMES - 1) * 2), *hist_ptr.add((HISTORY_FRAMES - 1) * 2 + 1))
            } else {
                let p = idx * 2;
                let hl0 = *hist_ptr.add(p);
                let hr0 = *hist_ptr.add(p + 1);
                (
                    hl0 + (*hist_ptr.add(p + 2) - hl0) * a1,
                    hr0 + (*hist_ptr.add(p + 3) - hr0) * a1,
                )
            };
            *tail_ptr.add(i * 2) = rl * att_val;
            *tail_ptr.add(i * 2 + 1) = rr * att_val;
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        }
    }
}

/// Periodic consecutive PLC fast path for AVX2+FMA (`60 <= pitch_lag < 120`, constant attenuation):
/// computes one period `[0..pitch_lag]` once, then copy-wraps `[pitch_lag..120]` and tail from `raw_dst`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_consec_wrap_fast_avx2_fma(
    hist_ptr: *const f32,
    raw_ptr: *mut f32,
    out_ptr: *mut f32,
    tail_ptr: *mut f32,
    pitch_lag: usize,
    base_start: usize,
    a1: f32,
    clamp_last: bool,
    xfade_start: usize,
    xfade_row: &[f32; 16],
    xfade_stereo_row: &[f32; 32],
    next_start: usize,
    a2: f32,
    att_val: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let wp_consec = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
        let hp = hist_ptr.add(base_start * 2);
        let v_a1 = _mm256_set1_ps(a1);
        let v_a2 = _mm256_set1_ps(a2);
        let v_att = _mm256_set1_ps(att_val);

        for blk in 0..8usize {
            let i = blk * 8;
            let h0 = _mm256_loadu_ps(hp.add(i));
            let h1 = _mm256_loadu_ps(hp.add(i + 2));
            let raw = _mm256_fmadd_ps(_mm256_sub_ps(h1, h0), v_a1, h0);
            _mm256_storeu_ps(raw_ptr.add(i), raw);
            let att = _mm256_mul_ps(raw, v_att);
            let w_in = _mm256_loadu_ps(wp_consec.add(i));
            let tail = _mm256_loadu_ps(tail_ptr.add(i));
            _mm256_storeu_ps(out_ptr.add(i), _mm256_fmadd_ps(_mm256_sub_ps(att, tail), w_in, tail));
        }

        let mid_end = xfade_start * 2;
        let mut i = 64usize;
        while i + 8 <= mid_end {
            let h0 = _mm256_loadu_ps(hp.add(i));
            let h1 = _mm256_loadu_ps(hp.add(i + 2));
            let raw = _mm256_fmadd_ps(_mm256_sub_ps(h1, h0), v_a1, h0);
            _mm256_storeu_ps(raw_ptr.add(i), raw);
            _mm256_storeu_ps(out_ptr.add(i), _mm256_mul_ps(raw, v_att));
            i += 8;
        }
        while i < mid_end {
            let h0 = *hp.add(i);
            let raw = h0 + (*hp.add(i + 2) - h0) * a1;
            *raw_ptr.add(i) = raw;
            *out_ptr.add(i) = raw * att_val;
            i += 1;
        }

        let xfade_frames = pitch_lag - xfade_start;
        let simd_frames = if clamp_last { xfade_frames - 1 } else { xfade_frames };
        let bp = hist_ptr.add((base_start + xfade_start) * 2);
        let np = hist_ptr.add((next_start + xfade_start) * 2);
        let wp = xfade_stereo_row.as_ptr();
        let rp_x = raw_ptr.add(xfade_start * 2);
        let op_x = out_ptr.add(xfade_start * 2);
        let xlen = simd_frames * 2;
        let mut xi = 0usize;
        while xi + 8 <= xlen {
            let b0 = _mm256_loadu_ps(bp.add(xi));
            let b1 = _mm256_loadu_ps(bp.add(xi + 2));
            let s0 = _mm256_fmadd_ps(_mm256_sub_ps(b1, b0), v_a1, b0);
            let n0 = _mm256_loadu_ps(np.add(xi));
            let n1 = _mm256_loadu_ps(np.add(xi + 2));
            let s1 = _mm256_fmadd_ps(_mm256_sub_ps(n1, n0), v_a2, n0);
            let w = _mm256_loadu_ps(wp.add(xi));
            let raw = _mm256_fmadd_ps(_mm256_sub_ps(s1, s0), w, s0);
            _mm256_storeu_ps(rp_x.add(xi), raw);
            _mm256_storeu_ps(op_x.add(xi), _mm256_mul_ps(raw, v_att));
            xi += 8;
        }
        while xi < xlen {
            let b0 = *bp.add(xi);
            let s0 = b0 + (*bp.add(xi + 2) - b0) * a1;
            let n0 = *np.add(xi);
            let s1 = n0 + (*np.add(xi + 2) - n0) * a2;
            let raw = s0 + (s1 - s0) * *wp.add(xi);
            *rp_x.add(xi) = raw;
            *op_x.add(xi) = raw * att_val;
            xi += 1;
        }
        if clamp_last {
            let off = pitch_lag - 1;
            let k = off - xfade_start;
            let w_in = xfade_row[k];
            let l0 = *hist_ptr.add((HISTORY_FRAMES - 1) * 2);
            let r0 = *hist_ptr.add((HISTORY_FRAMES - 1) * 2 + 1);
            let p2 = (next_start + off) * 2;
            let n_l0 = *hist_ptr.add(p2);
            let n_r0 = *hist_ptr.add(p2 + 1);
            let l1 = n_l0 + (*hist_ptr.add(p2 + 2) - n_l0) * a2;
            let r1 = n_r0 + (*hist_ptr.add(p2 + 3) - n_r0) * a2;
            let rl = l0 + (l1 - l0) * w_in;
            let rr = r0 + (r1 - r0) * w_in;
            *raw_ptr.add(off * 2) = rl;
            *raw_ptr.add(off * 2 + 1) = rr;
            *out_ptr.add(off * 2) = rl * att_val;
            *out_ptr.add(off * 2 + 1) = rr * att_val;
        }

        let wrap_len = (SUBFRAME_FRAMES - pitch_lag) * 2;
        let rp_w = raw_ptr.add(pitch_lag * 2);
        let op_w = out_ptr.add(pitch_lag * 2);
        let mut wi = 0usize;
        while wi + 8 <= wrap_len {
            let raw = _mm256_loadu_ps(raw_ptr.add(wi));
            _mm256_storeu_ps(rp_w.add(wi), raw);
            _mm256_storeu_ps(op_w.add(wi), _mm256_mul_ps(raw, v_att));
            wi += 8;
        }
        while wi < wrap_len {
            let raw = *raw_ptr.add(wi);
            *rp_w.add(wi) = raw;
            *op_w.add(wi) = raw * att_val;
            wi += 1;
        }

        let tail_off = SUBFRAME_FRAMES - pitch_lag;
        if tail_off + CROSSFADE_FRAMES <= pitch_lag {
            let trp = raw_ptr.add(tail_off * 2);
            for blk in 0..8usize {
                let j = blk * 8;
                _mm256_storeu_ps(tail_ptr.add(j), _mm256_mul_ps(_mm256_loadu_ps(trp.add(j)), v_att));
            }
        } else {
            let first = (pitch_lag - tail_off) * 2;
            let second = CROSSFADE_FRAMES * 2 - first;
            let trp1 = raw_ptr.add(tail_off * 2);
            let mut j = 0usize;
            while j + 8 <= first {
                _mm256_storeu_ps(tail_ptr.add(j), _mm256_mul_ps(_mm256_loadu_ps(trp1.add(j)), v_att));
                j += 8;
            }
            while j < first {
                *tail_ptr.add(j) = *trp1.add(j) * att_val;
                j += 1;
            }
            let tp2 = tail_ptr.add(first);
            let mut k = 0usize;
            while k + 8 <= second {
                _mm256_storeu_ps(tp2.add(k), _mm256_mul_ps(_mm256_loadu_ps(raw_ptr.add(k)), v_att));
                k += 8;
            }
            while k < second {
                *tp2.add(k) = *raw_ptr.add(k) * att_val;
                k += 1;
            }
        }
    }
}

/// General AVX2+FMA WSOLA synthesizer (tick-1, wrap, fade-out) with tick-1 onset splice applied
/// to BOTH `raw_dst` AND `out` so tick-3 history never inherits an unspliced step.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_avx2_fma(
    hist: &[f32; HISTORY_STEREO_SAMPLES],
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    pitch_lag: usize,
    base_start: usize,
    a1: f32,
    clamp_last: bool,
    use_xfade: bool,
    xfade_start: usize,
    xfade_row: &[f32; 16],
    xfade_stereo_row: &[f32; 32],
    next_start: usize,
    a2: f32,
    start_attenuation: f32,
    target_attenuation: f32,
    is_tick1: bool,
    last_l: f32,
    last_r: f32,
    slope_l: f32,
    slope_r: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let h_ptr = hist.as_ptr();
        let raw_ptr = raw_dst.as_mut_ptr();
        let out_ptr = out.as_mut_ptr();
        let tail_ptr = plc_recovery_tail.as_mut_ptr();

        let safe_limit = if clamp_last {
            (HISTORY_FRAMES - 1).saturating_sub(base_start).min(pitch_lag)
        } else {
            pitch_lag
        };

        // 1. Fill raw_dst[0..240] using vectorized contiguous chunks.
        let mut written = 0usize;
        let mut cycle_off = 0usize;
        while written < SUBFRAME_FRAMES {
            let rem = SUBFRAME_FRAMES - written;
            if !use_xfade && cycle_off < safe_limit {
                let n = rem.min(safe_limit - cycle_off);
                lerp_stereo_chunk_avx2_fma(
                    h_ptr.add((base_start + cycle_off) * 2),
                    raw_ptr.add(written * 2),
                    n,
                    a1,
                );
                written += n;
                cycle_off += n;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else if use_xfade && cycle_off < xfade_start && cycle_off < safe_limit {
                let n = rem.min(xfade_start - cycle_off).min(safe_limit - cycle_off);
                lerp_stereo_chunk_avx2_fma(
                    h_ptr.add((base_start + cycle_off) * 2),
                    raw_ptr.add(written * 2),
                    n,
                    a1,
                );
                written += n;
                cycle_off += n;
            } else if use_xfade && cycle_off >= xfade_start && cycle_off < safe_limit {
                let n = rem.min(safe_limit - cycle_off);
                let k0 = cycle_off - xfade_start;
                lerp_xfade_chunk_avx2_fma(
                    h_ptr.add((base_start + cycle_off) * 2),
                    h_ptr.add((next_start + cycle_off) * 2),
                    xfade_stereo_row.as_ptr().add(k0 * 2),
                    raw_ptr.add(written * 2),
                    n,
                    a1,
                    a2,
                );
                written += n;
                cycle_off += n;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else {
                // Single clamped frame at end of history.
                let idx = base_start + cycle_off;
                let (l0, r0) = if clamp_last && idx >= HISTORY_FRAMES - 1 {
                    (*h_ptr.add((HISTORY_FRAMES - 1) * 2), *h_ptr.add((HISTORY_FRAMES - 1) * 2 + 1))
                } else {
                    let p = idx * 2;
                    let hl0 = *h_ptr.add(p);
                    let hr0 = *h_ptr.add(p + 1);
                    (
                        hl0 + (*h_ptr.add(p + 2) - hl0) * a1,
                        hr0 + (*h_ptr.add(p + 3) - hr0) * a1,
                    )
                };
                let (rl, rr) = if use_xfade && cycle_off >= xfade_start {
                    let w_in = xfade_row[cycle_off - xfade_start];
                    let p2 = (next_start + cycle_off) * 2;
                    let nl0 = *h_ptr.add(p2);
                    let nr0 = *h_ptr.add(p2 + 1);
                    let l1 = nl0 + (*h_ptr.add(p2 + 2) - nl0) * a2;
                    let r1 = nr0 + (*h_ptr.add(p2 + 3) - nr0) * a2;
                    (l0 + (l1 - l0) * w_in, r0 + (r1 - r0) * w_in)
                } else {
                    (l0, r0)
                };
                *raw_ptr.add(written * 2) = rl;
                *raw_ptr.add(written * 2 + 1) = rr;
                written += 1;
                cycle_off += 1;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            }
        }

        // 2. Apply attenuation ramp + tick-1 onset splice OR consecutive crossfade (reads old tail).
        let atten_step = (target_attenuation - start_attenuation) / ((SUBFRAME_FRAMES - 1) as f32);
        let v_step8 = _mm256_set1_ps(atten_step * 4.0);
        let mut v_att = _mm256_add_ps(
            _mm256_set1_ps(start_attenuation),
            _mm256_mul_ps(
                _mm256_set1_ps(atten_step),
                _mm256_setr_ps(0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0),
            ),
        );
        if is_tick1 {
            for blk in 0..30usize {
                let i = blk * 8;
                let raw = _mm256_loadu_ps(raw_ptr.add(i));
                _mm256_storeu_ps(out_ptr.add(i), _mm256_mul_ps(raw, v_att));
                v_att = _mm256_add_ps(v_att, v_step8);
            }
            for (k, &w_in) in PLC_ONSET_COS_LUT.iter().enumerate().take(PLC_ONSET_SPLICE_FRAMES) {
                let pred_l = (last_l + slope_l * ((k + 1) as f32)).clamp(-1.0, 1.0);
                let pred_r = (last_r + slope_r * ((k + 1) as f32)).clamp(-1.0, 1.0);
                let rl = *raw_ptr.add(k * 2);
                let rr = *raw_ptr.add(k * 2 + 1);
                let ol = *out_ptr.add(k * 2);
                let or = *out_ptr.add(k * 2 + 1);
                *raw_ptr.add(k * 2) = pred_l * (1.0 - w_in) + rl * w_in;
                *raw_ptr.add(k * 2 + 1) = pred_r * (1.0 - w_in) + rr * w_in;
                *out_ptr.add(k * 2) = pred_l * (1.0 - w_in) + ol * w_in;
                *out_ptr.add(k * 2 + 1) = pred_r * (1.0 - w_in) + or * w_in;
            }
        } else {
            let wp = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
            for blk in 0..8usize {
                let i = blk * 8;
                let raw = _mm256_loadu_ps(raw_ptr.add(i));
                let att = _mm256_mul_ps(raw, v_att);
                let w_in = _mm256_loadu_ps(wp.add(i));
                let tail = _mm256_loadu_ps(tail_ptr.add(i));
                _mm256_storeu_ps(out_ptr.add(i), _mm256_fmadd_ps(_mm256_sub_ps(att, tail), w_in, tail));
                v_att = _mm256_add_ps(v_att, v_step8);
            }
            for blk in 8..30usize {
                let i = blk * 8;
                let raw = _mm256_loadu_ps(raw_ptr.add(i));
                _mm256_storeu_ps(out_ptr.add(i), _mm256_mul_ps(raw, v_att));
                v_att = _mm256_add_ps(v_att, v_step8);
            }
        }

        // 3. Populate new continuation tail (32 frames * target_attenuation).
        let mut tw = 0usize;
        while tw < CROSSFADE_FRAMES {
            let rem = CROSSFADE_FRAMES - tw;
            if !use_xfade && cycle_off < safe_limit {
                let n = rem.min(safe_limit - cycle_off);
                lerp_stereo_chunk_avx2_fma(
                    h_ptr.add((base_start + cycle_off) * 2),
                    tail_ptr.add(tw * 2),
                    n,
                    a1,
                );
                tw += n;
                cycle_off += n;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else if use_xfade && cycle_off < xfade_start && cycle_off < safe_limit {
                let n = rem.min(xfade_start - cycle_off).min(safe_limit - cycle_off);
                lerp_stereo_chunk_avx2_fma(
                    h_ptr.add((base_start + cycle_off) * 2),
                    tail_ptr.add(tw * 2),
                    n,
                    a1,
                );
                tw += n;
                cycle_off += n;
            } else if use_xfade && cycle_off >= xfade_start && cycle_off < safe_limit {
                let n = rem.min(safe_limit - cycle_off);
                let k0 = cycle_off - xfade_start;
                lerp_xfade_chunk_avx2_fma(
                    h_ptr.add((base_start + cycle_off) * 2),
                    h_ptr.add((next_start + cycle_off) * 2),
                    xfade_stereo_row.as_ptr().add(k0 * 2),
                    tail_ptr.add(tw * 2),
                    n,
                    a1,
                    a2,
                );
                tw += n;
                cycle_off += n;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            } else {
                let idx = base_start + cycle_off;
                let (l0, r0) = if clamp_last && idx >= HISTORY_FRAMES - 1 {
                    (*h_ptr.add((HISTORY_FRAMES - 1) * 2), *h_ptr.add((HISTORY_FRAMES - 1) * 2 + 1))
                } else {
                    let p = idx * 2;
                    let hl0 = *h_ptr.add(p);
                    let hr0 = *h_ptr.add(p + 1);
                    (
                        hl0 + (*h_ptr.add(p + 2) - hl0) * a1,
                        hr0 + (*h_ptr.add(p + 3) - hr0) * a1,
                    )
                };
                let (rl, rr) = if use_xfade && cycle_off >= xfade_start {
                    let w_in = xfade_row[cycle_off - xfade_start];
                    let p2 = (next_start + cycle_off) * 2;
                    let nl0 = *h_ptr.add(p2);
                    let nr0 = *h_ptr.add(p2 + 1);
                    let l1 = nl0 + (*h_ptr.add(p2 + 2) - nl0) * a2;
                    let r1 = nr0 + (*h_ptr.add(p2 + 3) - nr0) * a2;
                    (l0 + (l1 - l0) * w_in, r0 + (r1 - r0) * w_in)
                } else {
                    (l0, r0)
                };
                *tail_ptr.add(tw * 2) = rl;
                *tail_ptr.add(tw * 2 + 1) = rr;
                tw += 1;
                cycle_off += 1;
                if cycle_off == pitch_lag {
                    cycle_off = 0;
                }
            }
        }
        let v_tgt = _mm256_set1_ps(target_attenuation);
        for blk in 0..8usize {
            let j = blk * 8;
            _mm256_storeu_ps(tail_ptr.add(j), _mm256_mul_ps(_mm256_loadu_ps(tail_ptr.add(j)), v_tgt));
        }
    }
}

/// Single-entry fused AVX2+FMA WSOLA PLC tick (strictly `avx2,fma`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn plc_step_avx2_fma(
    hist: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    consecutive_plc_count: u32,
    last_pitch_lag: Option<usize>,
    last_pitch_frac: f32,
    last_l: f32,
    last_r: f32,
    xfade_lut: &[[f32; 16]; 17],
    xfade_stereo_lut: &[[f32; 32]; 17],
) -> Option<(usize, f32)> {
    unsafe {
        use core::arch::x86_64::*;
        let tp = hist.as_ptr().add((HISTORY_FRAMES - CROSSFADE_FRAMES) * 2);
        let abs_mask = _mm256_set1_epi32(0x7FFF_FFFFu32 as i32);
        let t = [
            _mm256_loadu_ps(tp),
            _mm256_loadu_ps(tp.add(8)),
            _mm256_loadu_ps(tp.add(16)),
            _mm256_loadu_ps(tp.add(24)),
            _mm256_loadu_ps(tp.add(32)),
            _mm256_loadu_ps(tp.add(40)),
            _mm256_loadu_ps(tp.add(48)),
            _mm256_loadu_ps(tp.add(56)),
        ];
        let mut m0 = _mm256_setzero_ps();
        let mut m1 = _mm256_setzero_ps();
        for blk in 0..4usize {
            let a0 = _mm256_castsi256_ps(_mm256_and_si256(_mm256_castps_si256(t[blk * 2]), abs_mask));
            let a1 = _mm256_castsi256_ps(_mm256_and_si256(_mm256_castps_si256(t[blk * 2 + 1]), abs_mask));
            m0 = _mm256_max_ps(m0, a0);
            m1 = _mm256_max_ps(m1, a1);
        }
        if hmax256_ps(_mm256_max_ps(m0, m1)) < 0.0015 {
            let p_rem = hist.as_ptr().add((HISTORY_FRAMES - SUBFRAME_FRAMES) * 2);
            let mut mr = _mm256_setzero_ps();
            let mut i = 0usize;
            while i < (SUBFRAME_FRAMES - CROSSFADE_FRAMES) * 2 {
                let v = _mm256_loadu_ps(p_rem.add(i));
                mr = _mm256_max_ps(mr, _mm256_castsi256_ps(_mm256_and_si256(_mm256_castps_si256(v), abs_mask)));
                i += 8;
            }
            if hmax256_ps(mr) < 0.0015 {
                return None;
            }
        }

        if consecutive_plc_count > 1 && consecutive_plc_count <= 16 {
            if let Some(prev_lag) = last_pitch_lag {
                if prev_lag >= SUBFRAME_FRAMES {
                    let (base_start, a1, clamp_last) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - prev_lag - 1, 1.0 - last_pitch_frac, false)
                    } else {
                        (HISTORY_FRAMES - prev_lag, -last_pitch_frac, true)
                    };
                    let safe_limit = if clamp_last {
                        (HISTORY_FRAMES - 1).saturating_sub(base_start).min(prev_lag)
                    } else {
                        prev_lag
                    };
                    if safe_limit >= SUBFRAME_FRAMES {
                        synthesize_wsola_consec_fast_avx2_fma(
                            hist.as_ptr(),
                            raw_dst.as_mut_ptr(),
                            out.as_mut_ptr(),
                            plc_recovery_tail.as_mut_ptr(),
                            prev_lag,
                            base_start,
                            safe_limit,
                            a1,
                            0.85f32,
                        );
                        return Some((prev_lag, last_pitch_frac));
                    }
                } else if prev_lag >= 60 {
                    let (base_start, a1, clamp_last) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - prev_lag - 1, 1.0 - last_pitch_frac, false)
                    } else {
                        (HISTORY_FRAMES - prev_lag, -last_pitch_frac, true)
                    };
                    let xfade = (prev_lag / 3).clamp(4, 16);
                    let xfade_start = prev_lag - xfade;
                    let (next_start, a2) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - 2 * prev_lag - 1, 1.0 - 2.0 * last_pitch_frac)
                    } else {
                        (HISTORY_FRAMES - 2 * prev_lag, -2.0 * last_pitch_frac)
                    };
                    synthesize_wsola_consec_wrap_fast_avx2_fma(
                        hist.as_ptr(),
                        raw_dst.as_mut_ptr(),
                        out.as_mut_ptr(),
                        plc_recovery_tail.as_mut_ptr(),
                        prev_lag,
                        base_start,
                        a1,
                        clamp_last,
                        xfade_start,
                        &xfade_lut[xfade],
                        &xfade_stereo_lut[xfade],
                        next_start,
                        a2,
                        0.85f32,
                    );
                    return Some((prev_lag, last_pitch_frac));
                }
            }
        }

        let (start_attenuation, target_attenuation) = if consecutive_plc_count == 1 {
            (1.0f32, 0.90f32)
        } else if consecutive_plc_count <= 16 {
            (0.85f32, 0.85f32)
        } else if consecutive_plc_count <= 24 {
            let prev_frac = ((consecutive_plc_count - 17) as f32) / 8.0;
            let next_frac = ((consecutive_plc_count - 16) as f32) / 8.0;
            ((1.0 - prev_frac) * 0.85, (1.0 - next_frac) * 0.85)
        } else {
            (0.0f32, 0.0f32)
        };
        let (pitch_lag, pitch_frac) = if consecutive_plc_count > 1 {
            if let Some(prev_lag) = last_pitch_lag {
                (prev_lag, last_pitch_frac)
            } else {
                find_best_pitch_period_cached_avx2_fma(hist, hist_head, coarse, &t)
            }
        } else {
            find_best_pitch_period_cached_avx2_fma(hist, hist_head, coarse, &t)
        };
        let (slope_l, slope_r) = if consecutive_plc_count == 1 {
            let prev_l = hist[(HISTORY_FRAMES - 2) * 2];
            let prev_r = hist[(HISTORY_FRAMES - 2) * 2 + 1];
            (last_l - prev_l, last_r - prev_r)
        } else {
            (0.0f32, 0.0f32)
        };
        let (base_start, a1, clamp_last) = if pitch_frac > 0.0 {
            (HISTORY_FRAMES - pitch_lag - 1, 1.0 - pitch_frac, false)
        } else {
            (HISTORY_FRAMES - pitch_lag, -pitch_frac, true)
        };
        let use_xfade = pitch_lag < SUBFRAME_FRAMES && HISTORY_FRAMES >= 2 * pitch_lag;
        let xfade = if use_xfade { (pitch_lag / 3).clamp(4, 16) } else { 0 };
        let xfade_start = pitch_lag - xfade;
        let xfade_row = if use_xfade { &xfade_lut[xfade] } else { &[0.0f32; 16] };
        let xfade_stereo_row = if use_xfade { &xfade_stereo_lut[xfade] } else { &[0.0f32; 32] };
        let (next_start, a2) = if use_xfade {
            if pitch_frac > 0.0 {
                (HISTORY_FRAMES - 2 * pitch_lag - 1, 1.0 - 2.0 * pitch_frac)
            } else {
                (HISTORY_FRAMES - 2 * pitch_lag, -2.0 * pitch_frac)
            }
        } else {
            (0usize, 0.0f32)
        };
        synthesize_wsola_avx2_fma(
            hist,
            raw_dst,
            out,
            plc_recovery_tail,
            pitch_lag,
            base_start,
            a1,
            clamp_last,
            use_xfade,
            xfade_start,
            xfade_row,
            xfade_stereo_row,
            next_start,
            a2,
            start_attenuation,
            target_attenuation,
            consecutive_plc_count == 1,
            last_l,
            last_r,
            slope_l,
            slope_r,
        );
        Some((pitch_lag, pitch_frac))
    }
}

// ----------------------------------------------------------------------------
// AArch64 NEON Cached WSOLA PLC
// ----------------------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn downsample_subframe_signed_neon(
    src: *const f32,
    r_sign: f32,
    m2_dst: *mut f32,
    m4_dst: *mut f32,
) {
    unsafe {
        use core::arch::aarch64::*;
        let v_sign = vdupq_n_f32(r_sign);
        for k in 0..M4_SUBFRAME_LEN {
            let lr = vld2q_f32(src.add(k * 8));
            let s = vfmaq_f32(lr.0, lr.1, v_sign);
            let m2 = vpaddq_f32(s, s);
            vst1_f32(m2_dst.add(k * 2), vget_low_f32(m2));
            *m4_dst.add(k) = vaddvq_f32(s);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn downsample_subframe_m4_only_neon(src: *const f32, r_sign: f32, m4_dst: *mut f32) {
    unsafe {
        use core::arch::aarch64::*;
        let v_sign = vdupq_n_f32(r_sign);
        for k in 0..M4_SUBFRAME_LEN {
            let lr = vld2q_f32(src.add(k * 8));
            let s = vfmaq_f32(lr.0, lr.1, v_sign);
            *m4_dst.add(k) = vaddvq_f32(s);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn wsola_mid_side_sign_neon(tp: *const f32) -> f32 {
    unsafe {
        use core::arch::aarch64::*;
        let mut em = vdupq_n_f32(0.0);
        let mut es = vdupq_n_f32(0.0);
        for blk in 0..8usize {
            let lr = vld2q_f32(tp.add(blk * 8));
            let m = vaddq_f32(lr.0, lr.1);
            let s = vsubq_f32(lr.0, lr.1);
            em = vfmaq_f32(em, m, m);
            es = vfmaq_f32(es, s, s);
        }
        let e_mid = vaddvq_f32(em);
        let e_side = vaddvq_f32(es);
        if e_side > e_mid * 4.0 { -1.0 } else { 1.0 }
    }
}

/// Zero-prefix-scan short-lag cached coarse scan (Zones 0 & 1: lags `16..=120`, 2x step) via NEON.
/// Uses 2x4-lag dual accumulators and NaN-safe zone reduction.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn wsola_coarse_scan_short_cached_neon(m2_hist_ptr: *const f32) -> (CoarseCand, CoarseCand) {
    unsafe {
        use core::arch::aarch64::*;
        let mp2 = m2_hist_ptr.add(284);
        let eps2 = vdupq_n_f32(4e-6f32);
        let neg_inf = vdupq_n_f32(f32::MIN);
        let off2_lo_arr: [i32; 4] = [0, -2, -4, -6];
        let off2_hi_arr: [i32; 4] = [-8, -10, -12, -14];
        let mask1_arr: [u32; 4] = [u32::MAX, 0, 0, 0];
        let off2_lo = vld1q_s32(off2_lo_arr.as_ptr());
        let off2_hi = vld1q_s32(off2_hi_arr.as_ptr());
        let mask1 = vld1q_u32(mask1_arr.as_ptr());

        macro_rules! score_2x_neon {
            ($c:expr, $e:expr) => {{
                let ener = vaddq_f32($e, eps2);
                let r0 = vrecpeq_f32(ener);
                let r = vmulq_f32(r0, vrecpsq_f32(ener, r0));
                vmulq_f32(vmulq_f32($c, vabsq_f32($c)), r)
            }};
        }

        macro_rules! scan_blk8_neon {
            ($off:expr) => {{
                let tb0 = vdupq_n_f32(*mp2.add(60));
                let a0 = vld1q_f32(mp2.add($off));
                let b0 = vld1q_f32(mp2.add($off + 4));
                let mut c0 = vmulq_f32(tb0, a0);
                let mut e0 = vmulq_f32(a0, a0);
                let mut c1 = vmulq_f32(tb0, b0);
                let mut e1 = vmulq_f32(b0, b0);
                for k in 1..16usize {
                    let tb = vdupq_n_f32(*mp2.add(60 + k));
                    let a = vld1q_f32(mp2.add($off + k));
                    let b = vld1q_f32(mp2.add($off + 4 + k));
                    c0 = vfmaq_f32(c0, tb, a);
                    e0 = vfmaq_f32(e0, a, a);
                    c1 = vfmaq_f32(c1, tb, b);
                    e1 = vfmaq_f32(e1, b, b);
                }
                (score_2x_neon!(c0, e0), score_2x_neon!(c1, e1))
            }};
        }

        macro_rules! finish_zone_neon {
            ($best_sc:expr, $best_lg:expr) => {{
                let is_ord = vceqq_f32($best_sc, $best_sc);
                let clean = vbslq_f32(is_ord, $best_sc, neg_inf);
                let max_s = vmaxvq_f32(clean);
                let mut sc_arr = [0.0f32; 4];
                let mut lg_arr = [0i32; 4];
                vst1q_f32(sc_arr.as_mut_ptr(), clean);
                vst1q_s32(lg_arr.as_mut_ptr(), $best_lg);
                let mut found = false;
                let mut best_lag = lg_arr[0] as usize;
                for lane in 0..4usize {
                    if sc_arr[lane] == max_s {
                        best_lag = lg_arr[lane] as usize;
                        found = true;
                        break;
                    }
                }
                CoarseCand {
                    lag: best_lag,
                    radius: 1,
                    score: if found { max_s } else { f32::MIN },
                }
            }};
        }

        // Zone 0: lags 16..=56 (off=32: 56..=42, off=40: 40..=26, off=48: 24..=16 [5 lanes]).
        let (s32a, s32b) = scan_blk8_neon!(32);
        let (s40a, s40b) = scan_blk8_neon!(40);
        let (s48a, s48b_raw) = scan_blk8_neon!(48);
        let s48b = vbslq_f32(mask1, s48b_raw, neg_inf);

        let mut best_sc = vbslq_f32(vceqq_f32(s32a, s32a), s32a, neg_inf);
        let mut best_lg = vaddq_s32(vdupq_n_s32(56), off2_lo);
        macro_rules! merge_z {
            ($sc:expr, $lg:expr) => {{
                let ord = vceqq_f32($sc, $sc);
                let cln = vbslq_f32(ord, $sc, neg_inf);
                let gt = vcgtq_f32(cln, best_sc);
                best_sc = vbslq_f32(gt, cln, best_sc);
                best_lg = vbslq_s32(gt, $lg, best_lg);
            }};
        }
        merge_z!(s32b, vaddq_s32(vdupq_n_s32(56), off2_hi));
        merge_z!(s40a, vaddq_s32(vdupq_n_s32(40), off2_lo));
        merge_z!(s40b, vaddq_s32(vdupq_n_s32(40), off2_hi));
        merge_z!(s48a, vaddq_s32(vdupq_n_s32(24), off2_lo));
        merge_z!(s48b, vaddq_s32(vdupq_n_s32(24), off2_hi));
        let z0 = finish_zone_neon!(best_sc, best_lg);

        // Zone 1: lags 58..=120 (off=24, 16, 8, 0).
        let (s24a, s24b) = scan_blk8_neon!(24);
        let (s16a, s16b) = scan_blk8_neon!(16);
        let (s8a, s8b) = scan_blk8_neon!(8);
        let (s0a, s0b) = scan_blk8_neon!(0);

        best_sc = vbslq_f32(vceqq_f32(s24a, s24a), s24a, neg_inf);
        best_lg = vaddq_s32(vdupq_n_s32(72), off2_lo);
        merge_z!(s24b, vaddq_s32(vdupq_n_s32(72), off2_hi));
        merge_z!(s16a, vaddq_s32(vdupq_n_s32(88), off2_lo));
        merge_z!(s16b, vaddq_s32(vdupq_n_s32(88), off2_hi));
        merge_z!(s8a, vaddq_s32(vdupq_n_s32(104), off2_lo));
        merge_z!(s8b, vaddq_s32(vdupq_n_s32(104), off2_hi));
        merge_z!(s0a, vaddq_s32(vdupq_n_s32(120), off2_lo));
        merge_z!(s0b, vaddq_s32(vdupq_n_s32(120), off2_hi));
        let z1 = finish_zone_neon!(best_sc, best_lg);

        (z0, z1)
    }
}

/// Zero-prefix-scan long-lag cached coarse scan (Zones 2, 3, 4: lags `124..=600`, 4x step) via NEON.
/// Uses 2x4-lag dual accumulators, NaN-safe zone reduction, and 4x neighbor-guided narrowing.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn wsola_coarse_scan_long_cached_neon(m4_hist_ptr: *const f32) -> [CoarseCand; 3] {
    unsafe {
        use core::arch::aarch64::*;
        let mp4 = m4_hist_ptr.add(22);
        let eps4 = vdupq_n_f32(16e-6f32);
        let neg_inf = vdupq_n_f32(f32::MIN);
        let off4_lo_arr: [i32; 4] = [0, -4, -8, -12];
        let off4_hi_arr: [i32; 4] = [-16, -20, -24, -28];
        let off4_lo = vld1q_s32(off4_lo_arr.as_ptr());
        let off4_hi = vld1q_s32(off4_hi_arr.as_ptr());

        let mut sc_tbl = [f32::MIN; 120];
        let sp = sc_tbl.as_mut_ptr();

        for blk in 0..15usize {
            let off = blk * 8;
            let tb0 = vdupq_n_f32(*mp4.add(150));
            let a0 = vld1q_f32(mp4.add(off));
            let b0 = vld1q_f32(mp4.add(off + 4));
            let mut c0 = vmulq_f32(tb0, a0);
            let mut e0 = vmulq_f32(a0, a0);
            let mut c1 = vmulq_f32(tb0, b0);
            let mut e1 = vmulq_f32(b0, b0);
            for k in 1..8usize {
                let tb = vdupq_n_f32(*mp4.add(150 + k));
                let a = vld1q_f32(mp4.add(off + k));
                let b = vld1q_f32(mp4.add(off + 4 + k));
                c0 = vfmaq_f32(c0, tb, a);
                e0 = vfmaq_f32(e0, a, a);
                c1 = vfmaq_f32(c1, tb, b);
                e1 = vfmaq_f32(e1, b, b);
            }
            let en0 = vaddq_f32(e0, eps4);
            let r0 = vrecpeq_f32(en0);
            let r0 = vmulq_f32(r0, vrecpsq_f32(en0, r0));
            let sc0 = vmulq_f32(vmulq_f32(c0, vabsq_f32(c0)), r0);

            let en1 = vaddq_f32(e1, eps4);
            let r1 = vrecpeq_f32(en1);
            let r1 = vmulq_f32(r1, vrecpsq_f32(en1, r1));
            let sc1 = vmulq_f32(vmulq_f32(c1, vabsq_f32(c1)), r1);

            vst1q_f32(sp.add(off), sc0);
            vst1q_f32(sp.add(off + 4), sc1);
        }

        let reduce_zone = |off_start: usize, num_blks: usize, default_lag: usize| -> CoarseCand {
            let mut best_sc = neg_inf;
            let mut best_lg = vdupq_n_s32(default_lag as i32);
            for b in 0..num_blks {
                let off = off_start + b * 8;
                let base_lag = (600 - off * 4) as i32;
                let sa = vld1q_f32(sp.add(off));
                let sb = vld1q_f32(sp.add(off + 4));
                let cln_a = vbslq_f32(vceqq_f32(sa, sa), sa, neg_inf);
                let cln_b = vbslq_f32(vceqq_f32(sb, sb), sb, neg_inf);
                let gt_a = vcgtq_f32(cln_a, best_sc);
                best_sc = vbslq_f32(gt_a, cln_a, best_sc);
                best_lg = vbslq_s32(gt_a, vaddq_s32(vdupq_n_s32(base_lag), off4_lo), best_lg);
                let gt_b = vcgtq_f32(cln_b, best_sc);
                best_sc = vbslq_f32(gt_b, cln_b, best_sc);
                best_lg = vbslq_s32(gt_b, vaddq_s32(vdupq_n_s32(base_lag), off4_hi), best_lg);
            }
            let max_s = vmaxvq_f32(best_sc);
            if max_s <= f32::MIN {
                return CoarseCand {
                    lag: default_lag,
                    radius: 2,
                    score: f32::MIN,
                };
            }
            let mut sc_arr = [0.0f32; 4];
            let mut lg_arr = [0i32; 4];
            vst1q_f32(sc_arr.as_mut_ptr(), best_sc);
            vst1q_s32(lg_arr.as_mut_ptr(), best_lg);
            let mut raw_lag = default_lag;
            let mut found = false;
            for lane in 0..4usize {
                if sc_arr[lane] == max_s {
                    raw_lag = lg_arr[lane] as usize;
                    found = true;
                    break;
                }
            }
            let (narrow_lag, radius) = if found && (124..=600).contains(&raw_lag) {
                let idx = (600 - raw_lag) / 4;
                let s_hi = if idx > 0 { *sp.add(idx - 1) } else { f32::MIN };
                let s_lo = if idx + 1 < 120 { *sp.add(idx + 1) } else { f32::MIN };
                if s_lo > s_hi {
                    (raw_lag - 1, 1usize)
                } else {
                    ((raw_lag + 1).min(600), 1usize)
                }
            } else {
                (default_lag, 2usize)
            };
            CoarseCand {
                lag: narrow_lag,
                radius,
                score: if found { max_s } else { f32::MIN },
            }
        };

        let z2 = reduce_zone(88, 4, 152);
        let z3 = reduce_zone(56, 4, 280);
        let z4 = reduce_zone(0, 7, 408);
        [z2, z3, z4]
    }
}

/// Evaluate 3 consecutive lags `[lo, lo+1, lo+2]` at full 32-frame stereo resolution via NEON
/// with O(1) sliding-window energy and 4-wide `vrecpeq_f32` + `vrecpsq_f32`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn eval_3_consec_lags_full_neon(
    h_ptr: *const f32,
    template_start: usize,
    t: &[core::arch::aarch64::float32x4_t; 16],
    lo: usize,
) -> [f32; 3] {
    unsafe {
        use core::arch::aarch64::*;
        let p0 = h_ptr.add((template_start - lo) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);

        let mut c0 = vdupq_n_f32(0.0);
        let mut c1 = vdupq_n_f32(0.0);
        let mut c2 = vdupq_n_f32(0.0);
        let mut e0 = vdupq_n_f32(0.0);
        for (blk, &tv) in t.iter().enumerate() {
            let off = blk * 4;
            let x0 = vld1q_f32(p0.add(off));
            let x1 = vld1q_f32(p1.add(off));
            let x2 = vld1q_f32(p2.add(off));
            c0 = vfmaq_f32(c0, tv, x0);
            c1 = vfmaq_f32(c1, tv, x1);
            c2 = vfmaq_f32(c2, tv, x2);
            e0 = vfmaq_f32(e0, x0, x0);
        }

        let corr0 = vaddvq_f32(c0);
        let corr1 = vaddvq_f32(c1);
        let corr2 = vaddvq_f32(c2);
        let ener0 = vaddvq_f32(e0);

        let a1_l = *p1;
        let a1_r = *p1.add(1);
        let d1_l = *p0.add(62);
        let d1_r = *p0.add(63);
        let ener1 = (ener0 + (a1_l * a1_l + a1_r * a1_r) - (d1_l * d1_l + d1_r * d1_r)).max(0.0);

        let a2_l = *p2;
        let a2_r = *p2.add(1);
        let d2_l = *p0.add(60);
        let d2_r = *p0.add(61);
        let ener2 = (ener1 + (a2_l * a2_l + a2_r * a2_r) - (d2_l * d2_l + d2_r * d2_r)).max(0.0);

        let c_arr = [corr0, corr1, corr2, 0.0f32];
        let e_arr = [ener0 + 1e-6f32, ener1 + 1e-6f32, ener2 + 1e-6f32, 1.0f32];
        let c_v = vld1q_f32(c_arr.as_ptr());
        let e_v = vld1q_f32(e_arr.as_ptr());
        let r0 = vrecpeq_f32(e_v);
        let r_v = vmulq_f32(r0, vrecpsq_f32(e_v, r0));
        let sc = vmulq_f32(vmulq_f32(c_v, vabsq_f32(c_v)), r_v);
        let mut out = [0.0f32; 4];
        vst1q_f32(out.as_mut_ptr(), sc);
        [out[0], out[1], out[2]]
    }
}

/// Evaluate 4 consecutive lags `[lo, lo+1, lo+2, lo+3]` at full 32-frame stereo resolution
/// via single-pass NEON with O(1) `f64` sliding-window energy and `vrecpeq_f32` + `vrecpsq_f32`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn eval_4_lags_full_neon(
    h_ptr: *const f32,
    template_start: usize,
    t: &[core::arch::aarch64::float32x4_t; 16],
    lags: [usize; 4],
) -> [f32; 4] {
    debug_assert_eq!(lags, [lags[0], lags[0] + 1, lags[0] + 2, lags[0] + 3]);
    unsafe {
        use core::arch::aarch64::*;
        let p0 = h_ptr.add((template_start - lags[0]) * 2);
        let p1 = p0.sub(2);
        let p2 = p0.sub(4);
        let p3 = p0.sub(6);

        let mut c0 = vdupq_n_f32(0.0);
        let mut c1 = vdupq_n_f32(0.0);
        let mut c2 = vdupq_n_f32(0.0);
        let mut c3 = vdupq_n_f32(0.0);
        let mut e0 = vdupq_n_f32(0.0);
        for (blk, &tv) in t.iter().enumerate() {
            let off = blk * 4;
            let x0 = vld1q_f32(p0.add(off));
            let x1 = vld1q_f32(p1.add(off));
            let x2 = vld1q_f32(p2.add(off));
            let x3 = vld1q_f32(p3.add(off));
            c0 = vfmaq_f32(c0, tv, x0);
            c1 = vfmaq_f32(c1, tv, x1);
            c2 = vfmaq_f32(c2, tv, x2);
            c3 = vfmaq_f32(c3, tv, x3);
            e0 = vfmaq_f32(e0, x0, x0);
        }

        let corr_arr = [vaddvq_f32(c0), vaddvq_f32(c1), vaddvq_f32(c2), vaddvq_f32(c3)];
        let mut e_acc = vaddvq_f32(e0) as f64;
        let en0 = (e_acc.max(0.0) as f32) + 1e-6f32;
        let mut step_e = |k: usize| -> f32 {
            let add_p = p0.sub(k * 2);
            let sub_p = p0.add(64 - k * 2);
            let al = *add_p as f64;
            let ar = *add_p.add(1) as f64;
            let sl = *sub_p as f64;
            let sr = *sub_p.add(1) as f64;
            e_acc += (al * al + ar * ar) - (sl * sl + sr * sr);
            (e_acc.max(0.0) as f32) + 1e-6f32
        };
        let ener_arr = [en0, step_e(1), step_e(2), step_e(3)];
        let c_v = vld1q_f32(corr_arr.as_ptr());
        let e_v = vld1q_f32(ener_arr.as_ptr());
        let r0 = vrecpeq_f32(e_v);
        let r_v = vmulq_f32(r0, vrecpsq_f32(e_v, r0));
        let sc = vmulq_f32(vmulq_f32(c_v, vabsq_f32(c_v)), r_v);
        let mut out = [0.0f32; 4];
        vst1q_f32(out.as_mut_ptr(), sc);
        out
    }
}

/// Cached AArch64 NEON pitch period finder: lazily syncs only dirty subframes of `CoarseHistoryCache`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline(never)]
unsafe fn find_best_pitch_period_cached_neon(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    t: &[core::arch::aarch64::float32x4_t; 16],
) -> (usize, f32) {
    unsafe {
        use core::arch::aarch64::*;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let h_ptr = history.as_ptr();

        let mut te0 = vdupq_n_f32(0.0);
        let mut te1 = vdupq_n_f32(0.0);
        for blk in 0..8usize {
            te0 = vfmaq_f32(te0, t[blk * 2], t[blk * 2]);
            te1 = vfmaq_f32(te1, t[blk * 2 + 1], t[blk * 2 + 1]);
        }
        let tmpl_energy = vaddvq_f32(vaddq_f32(te0, te1));
        let early_exit_thresh = tmpl_energy * 0.998004;

        let eval_lag = |lag: usize| -> f32 {
            let cp = h_ptr.add((template_start - lag) * 2);
            let mut c0 = vdupq_n_f32(0.0);
            let mut c1 = vdupq_n_f32(0.0);
            let mut e0 = vdupq_n_f32(0.0);
            let mut e1 = vdupq_n_f32(0.0);
            for blk in 0..8usize {
                let x0 = vld1q_f32(cp.add(blk * 8));
                let x1 = vld1q_f32(cp.add(blk * 8 + 4));
                c0 = vfmaq_f32(c0, t[blk * 2], x0);
                c1 = vfmaq_f32(c1, t[blk * 2 + 1], x1);
                e0 = vfmaq_f32(e0, x0, x0);
                e1 = vfmaq_f32(e1, x1, x1);
            }
            let corr = vaddvq_f32(vaddq_f32(c0, c1));
            let ener = vaddvq_f32(vaddq_f32(e0, e1)) + 1e-6f32;
            (corr * corr.abs()) / ener
        };

        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_center_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        macro_rules! refine_cand {
            ($cand:expr) => {{
                let cand: CoarseCand = $cand;
                let lo = cand.lag.saturating_sub(cand.radius).max(16);
                let hi = (cand.lag + cand.radius).min(600);
                let count = hi - lo + 1;
                let mut local_scores = [0.0f32; 5];
                if count == 3 {
                    let s3 = eval_3_consec_lags_full_neon(h_ptr, template_start, t, lo);
                    local_scores[0..3].copy_from_slice(&s3);
                } else if count == 4 {
                    let s4 = eval_4_lags_full_neon(h_ptr, template_start, t, [lo, lo + 1, lo + 2, lo + 3]);
                    local_scores[0..4].copy_from_slice(&s4);
                } else {
                    for (idx, lag) in (lo..=hi).enumerate() {
                        local_scores[idx] = eval_lag(lag);
                    }
                }
                let mut local_lag = cand.lag;
                let mut local_score = f32::MIN;
                let mut local_idx = 0usize;
                for (idx, &score) in local_scores.iter().enumerate().take(count) {
                    if score > local_score {
                        local_score = score;
                        local_lag = lo + idx;
                        local_idx = idx;
                    }
                }
                let mut cmp_score = local_score;
                if local_idx > 0 && local_lag < hi {
                    let s_m = local_scores[local_idx - 1];
                    let s_p = local_scores[local_idx + 1];
                    let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                    if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                        let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                        cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                    }
                }
                let threshold = if best_score == f32::MIN {
                    f32::MIN
                } else {
                    best_score + best_score.abs() * 0.002
                };
                if cmp_score > threshold {
                    best_score = cmp_score;
                    best_center_score = local_score;
                    best_lag = local_lag;
                    best_sm = if local_idx > 0 { Some(local_scores[local_idx - 1]) } else { None };
                    best_sp = if local_lag < hi { Some(local_scores[local_idx + 1]) } else { None };
                }
            }};
        }

        let r_sign = wsola_mid_side_sign_neon(h_ptr.add(template_start * 2));
        let m2_head = hist_head / 4;
        let m4_head = hist_head / 8;
        let (m2_ptr, m4_ptr, dirty_mask) = if r_sign > 0.0 {
            (
                coarse.m2_mid.as_mut_ptr().add(m2_head),
                coarse.m4_mid.as_mut_ptr().add(m4_head),
                &mut coarse.dirty_mid_mask,
            )
        } else {
            (
                coarse.m2_side.as_mut_ptr().add(m2_head),
                coarse.m4_side.as_mut_ptr().add(m4_head),
                &mut coarse.dirty_side_mask,
            )
        };

        let short_dirty = *dirty_mask & 0x03;
        if short_dirty != 0 {
            if (short_dirty & 0x01) != 0 {
                downsample_subframe_signed_neon(
                    h_ptr.add(5 * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m2_ptr.add(5 * M2_SUBFRAME_LEN),
                    m4_ptr.add(5 * M4_SUBFRAME_LEN),
                );
            }
            if (short_dirty & 0x02) != 0 {
                downsample_subframe_signed_neon(
                    h_ptr.add(4 * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m2_ptr.add(4 * M2_SUBFRAME_LEN),
                    m4_ptr.add(4 * M4_SUBFRAME_LEN),
                );
            }
            *dirty_mask &= !0x03;
        }

        let (z0, z1) = wsola_coarse_scan_short_cached_neon(m2_ptr);
        let short_max = z0.score.max(z1.score);
        if z0.score >= short_max * 0.85 || z0.score <= 0.0 {
            refine_cand!(z0);
        }
        if best_center_score < early_exit_thresh && (z1.score >= short_max * 0.85 || z1.score <= 0.0) {
            refine_cand!(z1);
        }

        if best_center_score < early_exit_thresh {
            let mut rem = *dirty_mask & 0x3F;
            while rem != 0 {
                let b = rem.trailing_zeros() as usize;
                rem &= rem - 1;
                let s = 5 - b;
                downsample_subframe_m4_only_neon(
                    h_ptr.add(s * SUBFRAME_STEREO_SAMPLES),
                    r_sign,
                    m4_ptr.add(s * M4_SUBFRAME_LEN),
                );
            }
            *dirty_mask = 0;

            let [z2, z3, z4] = wsola_coarse_scan_long_cached_neon(m4_ptr);
            let long_max = z2.score.max(z3.score).max(z4.score);
            let mut refined_coarse = f32::MIN;
            for z in [z2, z3, z4] {
                if best_center_score >= early_exit_thresh {
                    break;
                }
                if (z.score >= long_max * 0.90 && z.score > refined_coarse * 1.02) || z.score <= 0.0 {
                    refine_cand!(z);
                    if z.score > refined_coarse {
                        refined_coarse = z.score;
                    }
                }
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = best_sm.unwrap_or_else(|| eval_lag(best_lag - 1));
            let s_p = best_sp.unwrap_or_else(|| eval_lag(best_lag + 1));
            parabolic_sub_sample_free(s_m, best_center_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

/// Straight-line consecutive PLC fast path for AArch64 NEON (`pitch_lag >= 120`, constant attenuation).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn synthesize_wsola_consec_fast_neon(
    hist_ptr: *const f32,
    raw_ptr: *mut f32,
    out_ptr: *mut f32,
    tail_ptr: *mut f32,
    pitch_lag: usize,
    base_start: usize,
    safe_limit: usize,
    a1: f32,
    att_val: f32,
) {
    unsafe {
        use core::arch::aarch64::*;
        let wp_consec = PLC_CONSEC_COS_LUT_STEREO.as_ptr();
        let hp = hist_ptr.add(base_start * 2);
        let v_a1 = vdupq_n_f32(a1);
        let v_att = vdupq_n_f32(att_val);

        if a1 == 0.0 {
            for blk in 0..16usize {
                let i = blk * 4;
                let raw = vld1q_f32(hp.add(i));
                vst1q_f32(raw_ptr.add(i), raw);
                let att = vmulq_f32(raw, v_att);
                let w_in = vld1q_f32(wp_consec.add(i));
                let tail = vld1q_f32(tail_ptr.add(i));
                vst1q_f32(out_ptr.add(i), vfmaq_f32(tail, vsubq_f32(att, tail), w_in));
            }
            let mut i = 64usize;
            while i < SUBFRAME_STEREO_SAMPLES {
                let raw = vld1q_f32(hp.add(i));
                vst1q_f32(raw_ptr.add(i), raw);
                vst1q_f32(out_ptr.add(i), vmulq_f32(raw, v_att));
                i += 4;
            }
            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                for blk in 0..16usize {
                    let j = blk * 4;
                    vst1q_f32(tail_ptr.add(j), vmulq_f32(vld1q_f32(thp.add(j)), v_att));
                }
                return;
            }
        } else {
            for blk in 0..16usize {
                let i = blk * 4;
                let h0 = vld1q_f32(hp.add(i));
                let h1 = vld1q_f32(hp.add(i + 2));
                let raw = vfmaq_f32(h0, vsubq_f32(h1, h0), v_a1);
                vst1q_f32(raw_ptr.add(i), raw);
                let att = vmulq_f32(raw, v_att);
                let w_in = vld1q_f32(wp_consec.add(i));
                let tail = vld1q_f32(tail_ptr.add(i));
                vst1q_f32(out_ptr.add(i), vfmaq_f32(tail, vsubq_f32(att, tail), w_in));
            }
            let mut i = 64usize;
            while i < SUBFRAME_STEREO_SAMPLES {
                let h0 = vld1q_f32(hp.add(i));
                let h1 = vld1q_f32(hp.add(i + 2));
                let raw = vfmaq_f32(h0, vsubq_f32(h1, h0), v_a1);
                vst1q_f32(raw_ptr.add(i), raw);
                vst1q_f32(out_ptr.add(i), vmulq_f32(raw, v_att));
                i += 4;
            }
            let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
            if tail_off + CROSSFADE_FRAMES <= safe_limit {
                let thp = hist_ptr.add((base_start + tail_off) * 2);
                for blk in 0..16usize {
                    let j = blk * 4;
                    let h0 = vld1q_f32(thp.add(j));
                    let h1 = vld1q_f32(thp.add(j + 2));
                    let raw = vfmaq_f32(h0, vsubq_f32(h1, h0), v_a1);
                    vst1q_f32(tail_ptr.add(j), vmulq_f32(raw, v_att));
                }
                return;
            }
        }

        // Tail wraps across pitch_lag or hits end of history: scalar fallback for the 32-frame tail.
        let mut cycle_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
        for i in 0..CROSSFADE_FRAMES {
            let idx = base_start + cycle_off;
            let (rl, rr) = if idx >= HISTORY_FRAMES - 1 {
                (*hist_ptr.add((HISTORY_FRAMES - 1) * 2), *hist_ptr.add((HISTORY_FRAMES - 1) * 2 + 1))
            } else {
                let p = idx * 2;
                let hl0 = *hist_ptr.add(p);
                let hr0 = *hist_ptr.add(p + 1);
                (
                    hl0 + (*hist_ptr.add(p + 2) - hl0) * a1,
                    hr0 + (*hist_ptr.add(p + 3) - hr0) * a1,
                )
            };
            *tail_ptr.add(i * 2) = rl * att_val;
            *tail_ptr.add(i * 2 + 1) = rr * att_val;
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        }
    }
}

/// Single-entry fused AArch64 NEON WSOLA PLC tick (falls back to scalar synthesis for tick-1/wrap).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn plc_step_neon(
    hist: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    consecutive_plc_count: u32,
    last_pitch_lag: Option<usize>,
    last_pitch_frac: f32,
    last_l: f32,
    last_r: f32,
    xfade_lut: &[[f32; 16]; 17],
    xfade_stereo_lut: &[[f32; 32]; 17],
) -> Option<(usize, f32)> {
    unsafe {
        use core::arch::aarch64::*;
        let tp = hist.as_ptr().add((HISTORY_FRAMES - CROSSFADE_FRAMES) * 2);
        let t = [
            vld1q_f32(tp),
            vld1q_f32(tp.add(4)),
            vld1q_f32(tp.add(8)),
            vld1q_f32(tp.add(12)),
            vld1q_f32(tp.add(16)),
            vld1q_f32(tp.add(20)),
            vld1q_f32(tp.add(24)),
            vld1q_f32(tp.add(28)),
            vld1q_f32(tp.add(32)),
            vld1q_f32(tp.add(36)),
            vld1q_f32(tp.add(40)),
            vld1q_f32(tp.add(44)),
            vld1q_f32(tp.add(48)),
            vld1q_f32(tp.add(52)),
            vld1q_f32(tp.add(56)),
            vld1q_f32(tp.add(60)),
        ];
        let mut m0 = vdupq_n_f32(0.0);
        let mut m1 = vdupq_n_f32(0.0);
        for blk in 0..8usize {
            m0 = vmaxq_f32(m0, vabsq_f32(t[blk * 2]));
            m1 = vmaxq_f32(m1, vabsq_f32(t[blk * 2 + 1]));
        }
        if vmaxvq_f32(vmaxq_f32(m0, m1)) < 0.0015 {
            let p_rem = hist.as_ptr().add((HISTORY_FRAMES - SUBFRAME_FRAMES) * 2);
            let mut mr = vdupq_n_f32(0.0);
            let mut i = 0usize;
            while i < (SUBFRAME_FRAMES - CROSSFADE_FRAMES) * 2 {
                mr = vmaxq_f32(mr, vabsq_f32(vld1q_f32(p_rem.add(i))));
                i += 4;
            }
            if vmaxvq_f32(mr) < 0.0015 {
                return None;
            }
        }

        if consecutive_plc_count > 1 && consecutive_plc_count <= 16 {
            if let Some(prev_lag) = last_pitch_lag {
                if prev_lag >= SUBFRAME_FRAMES {
                    let (base_start, a1, clamp_last) = if last_pitch_frac > 0.0 {
                        (HISTORY_FRAMES - prev_lag - 1, 1.0 - last_pitch_frac, false)
                    } else {
                        (HISTORY_FRAMES - prev_lag, -last_pitch_frac, true)
                    };
                    let safe_limit = if clamp_last {
                        (HISTORY_FRAMES - 1).saturating_sub(base_start).min(prev_lag)
                    } else {
                        prev_lag
                    };
                    if safe_limit >= SUBFRAME_FRAMES {
                        synthesize_wsola_consec_fast_neon(
                            hist.as_ptr(),
                            raw_dst.as_mut_ptr(),
                            out.as_mut_ptr(),
                            plc_recovery_tail.as_mut_ptr(),
                            prev_lag,
                            base_start,
                            safe_limit,
                            a1,
                            0.85f32,
                        );
                        return Some((prev_lag, last_pitch_frac));
                    }
                }
            }
        }

        let (start_attenuation, target_attenuation) = if consecutive_plc_count == 1 {
            (1.0f32, 0.90f32)
        } else if consecutive_plc_count <= 16 {
            (0.85f32, 0.85f32)
        } else if consecutive_plc_count <= 24 {
            let prev_frac = ((consecutive_plc_count - 17) as f32) / 8.0;
            let next_frac = ((consecutive_plc_count - 16) as f32) / 8.0;
            ((1.0 - prev_frac) * 0.85, (1.0 - next_frac) * 0.85)
        } else {
            (0.0f32, 0.0f32)
        };
        let (pitch_lag, pitch_frac) = if consecutive_plc_count > 1 {
            if let Some(prev_lag) = last_pitch_lag {
                (prev_lag, last_pitch_frac)
            } else {
                find_best_pitch_period_cached_neon(hist, hist_head, coarse, &t)
            }
        } else {
            find_best_pitch_period_cached_neon(hist, hist_head, coarse, &t)
        };
        let (slope_l, slope_r) = if consecutive_plc_count == 1 {
            let prev_l = hist[(HISTORY_FRAMES - 2) * 2];
            let prev_r = hist[(HISTORY_FRAMES - 2) * 2 + 1];
            (last_l - prev_l, last_r - prev_r)
        } else {
            (0.0f32, 0.0f32)
        };
        let (base_start, a1, clamp_last) = if pitch_frac > 0.0 {
            (HISTORY_FRAMES - pitch_lag - 1, 1.0 - pitch_frac, false)
        } else {
            (HISTORY_FRAMES - pitch_lag, -pitch_frac, true)
        };
        let use_xfade = pitch_lag < SUBFRAME_FRAMES && HISTORY_FRAMES >= 2 * pitch_lag;
        let xfade = if use_xfade { (pitch_lag / 3).clamp(4, 16) } else { 0 };
        let xfade_start = pitch_lag - xfade;
        let xfade_row = if use_xfade { &xfade_lut[xfade] } else { &[0.0f32; 16] };
        let xfade_stereo_row = if use_xfade { &xfade_stereo_lut[xfade] } else { &[0.0f32; 32] };
        let (next_start, a2) = if use_xfade {
            if pitch_frac > 0.0 {
                (HISTORY_FRAMES - 2 * pitch_lag - 1, 1.0 - 2.0 * pitch_frac)
            } else {
                (HISTORY_FRAMES - 2 * pitch_lag, -2.0 * pitch_frac)
            }
        } else {
            (0usize, 0.0f32)
        };
        synthesize_wsola_scalar(
            hist,
            raw_dst,
            out,
            plc_recovery_tail,
            pitch_lag,
            base_start,
            a1,
            clamp_last,
            use_xfade,
            xfade_start,
            xfade_row,
            xfade_stereo_row,
            next_start,
            a2,
            start_attenuation,
            target_attenuation,
            consecutive_plc_count == 1,
            last_l,
            last_r,
            slope_l,
            slope_r,
        );
        Some((pitch_lag, pitch_frac))
    }
}

// ----------------------------------------------------------------------------
// Portable Scalar Cached WSOLA PLC (zero `unsafe`, auto-vectorizable to NEON)
// ----------------------------------------------------------------------------

#[inline]
fn downsample_subframe_signed_scalar(
    src: &[f32],
    r_sign: f32,
    m2_dst: &mut [f32],
    m4_dst: &mut [f32],
) {
    for k in 0..M4_SUBFRAME_LEN {
        let base = k * 8;
        let m0 = (src[base] + src[base + 1] * r_sign) + (src[base + 2] + src[base + 3] * r_sign);
        let m1 = (src[base + 4] + src[base + 5] * r_sign) + (src[base + 6] + src[base + 7] * r_sign);
        m2_dst[k * 2] = m0;
        m2_dst[k * 2 + 1] = m1;
        m4_dst[k] = m0 + m1;
    }
}

#[inline]
fn downsample_subframe_m4_only_scalar(src: &[f32], r_sign: f32, m4_dst: &mut [f32]) {
    for (k, dst) in m4_dst.iter_mut().enumerate().take(M4_SUBFRAME_LEN) {
        let base = k * 8;
        let m0 = (src[base] + src[base + 1] * r_sign) + (src[base + 2] + src[base + 3] * r_sign);
        let m1 = (src[base + 4] + src[base + 5] * r_sign) + (src[base + 6] + src[base + 7] * r_sign);
        *dst = m0 + m1;
    }
}

#[inline]
fn wsola_mid_side_sign_scalar(tmpl: &[f32]) -> f32 {
    let mut e_mid = 0.0f32;
    let mut e_side = 0.0f32;
    for i in 0..CROSSFADE_FRAMES {
        let l = tmpl[i * 2];
        let r = tmpl[i * 2 + 1];
        let m = l + r;
        let s = l - r;
        e_mid += m * m;
        e_side += s * s;
    }
    if e_side > e_mid * 4.0 { -1.0 } else { 1.0 }
}

/// Auto-vectorizable portable scalar short-lag cached coarse scan (Zones 0 & 1: lags `16..=120`).
#[inline]
fn wsola_coarse_scan_short_cached_scalar(m2_hist: &[f32]) -> (CoarseCand, CoarseCand) {
    let mp2 = &m2_hist[284..360];
    let tmpl = &mp2[60..76];

    // Evaluate 8 consecutive m2 offsets at a time so LLVM emits 2x4-wide NEON FMA on ARM64.
    let eval_blk8 = |off: usize| -> [f32; 8] {
        let mut corr = [0.0f32; 8];
        let mut ener = [0.0f32; 8];
        for (k, &tb) in tmpl.iter().enumerate() {
            let row = &mp2[off + k..off + k + 8];
            for j in 0..8 {
                let v = row[j];
                corr[j] += tb * v;
                ener[j] += v * v;
            }
        }
        let mut sc = [0.0f32; 8];
        for j in 0..8 {
            let c = corr[j];
            sc[j] = (c * c.abs()) / (ener[j] + 4e-6f32);
        }
        sc
    };

    // Zone 0: lags 16..=56 (off=32: 56..=42, off=40: 40..=26, off=48: 24..=16 [5 lanes]).
    let mut z0_best_s = f32::MIN;
    let mut z0_best_lag = 56usize;
    for (off, base_lag, valid) in [(32usize, 56usize, 8usize), (40, 40, 8), (48, 24, 5)] {
        let sc = eval_blk8(off);
        for (j, &s) in sc.iter().enumerate().take(valid) {
            if s > z0_best_s {
                z0_best_s = s;
                z0_best_lag = base_lag - j * 2;
            }
        }
    }
    let z0 = CoarseCand { lag: z0_best_lag, radius: 1, score: z0_best_s };

    // Zone 1: lags 58..=120 (off=24, 16, 8, 0).
    let mut z1_best_s = f32::MIN;
    let mut z1_best_lag = 72usize;
    for (off, base_lag) in [(24usize, 72usize), (16, 88), (8, 104), (0, 120)] {
        let sc = eval_blk8(off);
        for (j, &s) in sc.iter().enumerate() {
            if s > z1_best_s {
                z1_best_s = s;
                z1_best_lag = base_lag - j * 2;
            }
        }
    }
    let z1 = CoarseCand { lag: z1_best_lag, radius: 1, score: z1_best_s };
    (z0, z1)
}

/// Auto-vectorizable portable scalar long-lag cached coarse scan (Zones 2, 3, 4: lags `124..=600`).
#[inline]
fn wsola_coarse_scan_long_cached_scalar(m4_hist: &[f32]) -> [CoarseCand; 3] {
    let mp4 = &m4_hist[22..180];
    let tmpl = &mp4[150..158];
    let mut sc_tbl = [f32::MIN; 120];

    for blk in 0..15usize {
        let off = blk * 8;
        let mut corr = [0.0f32; 8];
        let mut ener = [0.0f32; 8];
        for (k, &tb) in tmpl.iter().enumerate() {
            let row = &mp4[off + k..off + k + 8];
            for j in 0..8 {
                let v = row[j];
                corr[j] += tb * v;
                ener[j] += v * v;
            }
        }
        for j in 0..8 {
            let c = corr[j];
            sc_tbl[off + j] = (c * c.abs()) / (ener[j] + 16e-6f32);
        }
    }

    let finish_zone = |idx_start: usize, idx_end: usize, default_lag: usize| -> CoarseCand {
        let mut best_s = f32::MIN;
        let mut best_idx = None;
        for (idx, &s) in sc_tbl.iter().enumerate().take(idx_end).skip(idx_start) {
            if s > best_s {
                best_s = s;
                best_idx = Some(idx);
            }
        }
        if let Some(idx) = best_idx {
            let raw_lag = 600 - idx * 4;
            let s_hi = if idx > 0 { sc_tbl[idx - 1] } else { f32::MIN };
            let s_lo = if idx + 1 < 120 { sc_tbl[idx + 1] } else { f32::MIN };
            let narrow_lag = if s_lo > s_hi {
                raw_lag - 1
            } else {
                (raw_lag + 1).min(600)
            };
            CoarseCand { lag: narrow_lag, radius: 1, score: best_s }
        } else {
            CoarseCand { lag: default_lag, radius: 2, score: f32::MIN }
        }
    };

    // idx = (600 - lag) / 4:
    // Zone 2: lags 124..=248 -> idx 88..120
    // Zone 3: lags 252..=376 -> idx 56..88
    // Zone 4: lags 380..=600 -> idx 0..56
    let z2 = finish_zone(88, 120, 152);
    let z3 = finish_zone(56, 88, 280);
    let z4 = finish_zone(0, 56, 408);
    [z2, z3, z4]
}

/// Auto-vectorizable portable scalar 3-consecutive-lag full evaluator with O(1) sliding energy.
#[inline]
fn eval_3_consec_lags_full_scalar(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    template_start: usize,
    tmpl: &[f32],
    lo: usize,
) -> [f32; 3] {
    let base0 = (template_start - lo) * 2;
    let s0 = &history[base0..base0 + CROSSFADE_FRAMES * 2];
    let s1 = &history[base0 - 2..base0 - 2 + CROSSFADE_FRAMES * 2];
    let s2 = &history[base0 - 4..base0 - 4 + CROSSFADE_FRAMES * 2];
    let mut c0 = 0.0f32;
    let mut c1 = 0.0f32;
    let mut c2 = 0.0f32;
    let mut e0 = 0.0f32;
    for i in 0..(CROSSFADE_FRAMES * 2) {
        let tv = tmpl[i];
        let x0 = s0[i];
        c0 += tv * x0;
        c1 += tv * s1[i];
        c2 += tv * s2[i];
        e0 += x0 * x0;
    }
    let ener1 = (e0 + (s1[0] * s1[0] + s1[1] * s1[1]) - (s0[62] * s0[62] + s0[63] * s0[63])).max(0.0);
    let ener2 = (ener1 + (s2[0] * s2[0] + s2[1] * s2[1]) - (s0[60] * s0[60] + s0[61] * s0[61])).max(0.0);
    [
        (c0 * c0.abs()) / (e0 + 1e-6f32),
        (c1 * c1.abs()) / (ener1 + 1e-6f32),
        (c2 * c2.abs()) / (ener2 + 1e-6f32),
    ]
}

#[inline]
fn eval_lag_full_scalar(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    template_start: usize,
    tmpl: &[f32],
    lag: usize,
) -> f32 {
    let base = (template_start - lag) * 2;
    let s = &history[base..base + CROSSFADE_FRAMES * 2];
    let mut corr = 0.0f32;
    let mut ener = 0.0f32;
    for i in 0..(CROSSFADE_FRAMES * 2) {
        let x = s[i];
        corr += tmpl[i] * x;
        ener += x * x;
    }
    (corr * corr.abs()) / (ener + 1e-6f32)
}

/// Cached portable scalar pitch period finder (zero `unsafe`).
#[inline(never)]
fn find_best_pitch_period_cached_scalar(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
) -> (usize, f32) {
    let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
    let tmpl = &history[template_start * 2..HISTORY_STEREO_SAMPLES];

    let mut tmpl_energy = 0.0f32;
    for &v in tmpl {
        tmpl_energy += v * v;
    }
    let early_exit_thresh = tmpl_energy * 0.998004;

    let mut best_lag = SUBFRAME_FRAMES;
    let mut best_score = f32::MIN;
    let mut best_center_score = f32::MIN;
    let mut best_sm: Option<f32> = None;
    let mut best_sp: Option<f32> = None;

    macro_rules! refine_cand {
        ($cand:expr) => {{
            let cand: CoarseCand = $cand;
            let lo = cand.lag.saturating_sub(cand.radius).max(16);
            let hi = (cand.lag + cand.radius).min(600);
            let count = hi - lo + 1;
            let mut local_scores = [0.0f32; 5];
            if count == 3 {
                let s3 = eval_3_consec_lags_full_scalar(history, template_start, tmpl, lo);
                local_scores[0..3].copy_from_slice(&s3);
            } else {
                for (idx, lag) in (lo..=hi).enumerate() {
                    local_scores[idx] = eval_lag_full_scalar(history, template_start, tmpl, lag);
                }
            }
            let mut local_lag = cand.lag;
            let mut local_score = f32::MIN;
            let mut local_idx = 0usize;
            for (idx, &score) in local_scores.iter().enumerate().take(count) {
                if score > local_score {
                    local_score = score;
                    local_lag = lo + idx;
                    local_idx = idx;
                }
            }
            let mut cmp_score = local_score;
            if local_idx > 0 && local_lag < hi {
                let s_m = local_scores[local_idx - 1];
                let s_p = local_scores[local_idx + 1];
                let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                    let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                    cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                }
            }
            let threshold = if best_score == f32::MIN {
                f32::MIN
            } else {
                best_score + best_score.abs() * 0.002
            };
            if cmp_score > threshold {
                best_score = cmp_score;
                best_center_score = local_score;
                best_lag = local_lag;
                best_sm = if local_idx > 0 { Some(local_scores[local_idx - 1]) } else { None };
                best_sp = if local_lag < hi { Some(local_scores[local_idx + 1]) } else { None };
            }
        }};
    }

    let r_sign = wsola_mid_side_sign_scalar(tmpl);
    let m2_head = hist_head / 4;
    let m4_head = hist_head / 8;
    let (m2_slice, m4_slice, dirty_mask) = if r_sign > 0.0 {
        (
            &mut coarse.m2_mid[m2_head..m2_head + M2_HISTORY_LEN],
            &mut coarse.m4_mid[m4_head..m4_head + M4_HISTORY_LEN],
            &mut coarse.dirty_mid_mask,
        )
    } else {
        (
            &mut coarse.m2_side[m2_head..m2_head + M2_HISTORY_LEN],
            &mut coarse.m4_side[m4_head..m4_head + M4_HISTORY_LEN],
            &mut coarse.dirty_side_mask,
        )
    };

    let short_dirty = *dirty_mask & 0x03;
    if short_dirty != 0 {
        if (short_dirty & 0x01) != 0 {
            downsample_subframe_signed_scalar(
                &history[5 * SUBFRAME_STEREO_SAMPLES..6 * SUBFRAME_STEREO_SAMPLES],
                r_sign,
                &mut m2_slice[5 * M2_SUBFRAME_LEN..6 * M2_SUBFRAME_LEN],
                &mut m4_slice[5 * M4_SUBFRAME_LEN..6 * M4_SUBFRAME_LEN],
            );
        }
        if (short_dirty & 0x02) != 0 {
            downsample_subframe_signed_scalar(
                &history[4 * SUBFRAME_STEREO_SAMPLES..5 * SUBFRAME_STEREO_SAMPLES],
                r_sign,
                &mut m2_slice[4 * M2_SUBFRAME_LEN..5 * M2_SUBFRAME_LEN],
                &mut m4_slice[4 * M4_SUBFRAME_LEN..5 * M4_SUBFRAME_LEN],
            );
        }
        *dirty_mask &= !0x03;
    }

    let (z0, z1) = wsola_coarse_scan_short_cached_scalar(m2_slice);
    let short_max = z0.score.max(z1.score);
    if z0.score >= short_max * 0.85 || z0.score <= 0.0 {
        refine_cand!(z0);
    }
    if best_center_score < early_exit_thresh && (z1.score >= short_max * 0.85 || z1.score <= 0.0) {
        refine_cand!(z1);
    }

    if best_center_score < early_exit_thresh {
        let mut rem = *dirty_mask & 0x3F;
        while rem != 0 {
            let b = rem.trailing_zeros() as usize;
            rem &= rem - 1;
            let s = 5 - b;
            downsample_subframe_m4_only_scalar(
                &history[s * SUBFRAME_STEREO_SAMPLES..(s + 1) * SUBFRAME_STEREO_SAMPLES],
                r_sign,
                &mut m4_slice[s * M4_SUBFRAME_LEN..(s + 1) * M4_SUBFRAME_LEN],
            );
        }
        *dirty_mask = 0;

        let [z2, z3, z4] = wsola_coarse_scan_long_cached_scalar(m4_slice);
        let long_max = z2.score.max(z3.score).max(z4.score);
        let mut refined_coarse = f32::MIN;
        for z in [z2, z3, z4] {
            if best_center_score >= early_exit_thresh {
                break;
            }
            if (z.score >= long_max * 0.90 && z.score > refined_coarse * 1.02) || z.score <= 0.0 {
                refine_cand!(z);
                if z.score > refined_coarse {
                    refined_coarse = z.score;
                }
            }
        }
    }

    let frac = if best_lag > 16 && best_lag < 600 {
        let s_m = best_sm.unwrap_or_else(|| eval_lag_full_scalar(history, template_start, tmpl, best_lag - 1));
        let s_p = best_sp.unwrap_or_else(|| eval_lag_full_scalar(history, template_start, tmpl, best_lag + 1));
        parabolic_sub_sample_free(s_m, best_center_score, s_p)
    } else {
        0.0
    };
    (best_lag, frac)
}

#[inline]
fn lerp_stereo_chunk_scalar(src: &[f32], dst: &mut [f32], a1: f32) {
    let n = dst.len();
    if a1 == 0.0 {
        dst.copy_from_slice(&src[..n]);
        return;
    }
    let s0 = &src[..n];
    let s1 = &src[2..n + 2];
    for i in 0..n {
        let h0 = s0[i];
        dst[i] = h0 + (s1[i] - h0) * a1;
    }
}

#[inline]
fn lerp_xfade_chunk_scalar(src0: &[f32], src1: &[f32], w: &[f32], dst: &mut [f32], a1: f32, a2: f32) {
    let n = dst.len();
    let b0 = &src0[..n];
    let b1 = &src0[2..n + 2];
    let n0 = &src1[..n];
    let n1 = &src1[2..n + 2];
    for i in 0..n {
        let v0 = b0[i] + (b1[i] - b0[i]) * a1;
        let v1 = n0[i] + (n1[i] - n0[i]) * a2;
        dst[i] = v0 + (v1 - v0) * w[i];
    }
}

/// Portable scalar WSOLA synthesizer (zero `unsafe`, auto-vectorizable to NEON on ARM64).
#[inline]
#[allow(clippy::too_many_arguments)]
fn synthesize_wsola_scalar(
    hist: &[f32; HISTORY_STEREO_SAMPLES],
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    pitch_lag: usize,
    base_start: usize,
    a1: f32,
    clamp_last: bool,
    use_xfade: bool,
    xfade_start: usize,
    xfade_row: &[f32; 16],
    xfade_stereo_row: &[f32; 32],
    next_start: usize,
    a2: f32,
    start_attenuation: f32,
    target_attenuation: f32,
    is_tick1: bool,
    last_l: f32,
    last_r: f32,
    slope_l: f32,
    slope_r: f32,
) {
    let safe_limit = if clamp_last {
        (HISTORY_FRAMES - 1).saturating_sub(base_start).min(pitch_lag)
    } else {
        pitch_lag
    };

    // Fast straight-line consecutive path (pitch_lag >= 120, constant attenuation, no wrap).
    if !is_tick1 && !use_xfade && safe_limit >= SUBFRAME_FRAMES && start_attenuation == target_attenuation {
        let hp = &hist[base_start * 2..];
        lerp_stereo_chunk_scalar(hp, raw_dst, a1);
        for i in 0..(CROSSFADE_FRAMES * 2) {
            let att = raw_dst[i] * target_attenuation;
            let tail = plc_recovery_tail[i];
            out[i] = tail + (att - tail) * PLC_CONSEC_COS_LUT_STEREO[i];
        }
        for i in (CROSSFADE_FRAMES * 2)..SUBFRAME_STEREO_SAMPLES {
            out[i] = raw_dst[i] * target_attenuation;
        }
        let tail_off = if SUBFRAME_FRAMES == pitch_lag { 0 } else { SUBFRAME_FRAMES };
        if tail_off + CROSSFADE_FRAMES <= safe_limit {
            let thp = &hist[(base_start + tail_off) * 2..];
            lerp_stereo_chunk_scalar(thp, plc_recovery_tail, a1);
            for v in plc_recovery_tail.iter_mut() {
                *v *= target_attenuation;
            }
            return;
        }
        let mut cycle_off = tail_off;
        for i in 0..CROSSFADE_FRAMES {
            let idx = base_start + cycle_off;
            let (rl, rr) = if idx >= HISTORY_FRAMES - 1 {
                (hist[(HISTORY_FRAMES - 1) * 2], hist[(HISTORY_FRAMES - 1) * 2 + 1])
            } else {
                let p = idx * 2;
                let hl0 = hist[p];
                let hr0 = hist[p + 1];
                (hl0 + (hist[p + 2] - hl0) * a1, hr0 + (hist[p + 3] - hr0) * a1)
            };
            plc_recovery_tail[i * 2] = rl * target_attenuation;
            plc_recovery_tail[i * 2 + 1] = rr * target_attenuation;
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        }
        return;
    }

    // 1. Fill raw_dst in contiguous auto-vectorizable chunks.
    let mut written = 0usize;
    let mut cycle_off = 0usize;
    while written < SUBFRAME_FRAMES {
        let rem = SUBFRAME_FRAMES - written;
        if !use_xfade && cycle_off < safe_limit {
            let n = rem.min(safe_limit - cycle_off);
            lerp_stereo_chunk_scalar(
                &hist[(base_start + cycle_off) * 2..],
                &mut raw_dst[written * 2..(written + n) * 2],
                a1,
            );
            written += n;
            cycle_off += n;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        } else if use_xfade && cycle_off < xfade_start && cycle_off < safe_limit {
            let n = rem.min(xfade_start - cycle_off).min(safe_limit - cycle_off);
            lerp_stereo_chunk_scalar(
                &hist[(base_start + cycle_off) * 2..],
                &mut raw_dst[written * 2..(written + n) * 2],
                a1,
            );
            written += n;
            cycle_off += n;
        } else if use_xfade && cycle_off >= xfade_start && cycle_off < safe_limit {
            let n = rem.min(safe_limit - cycle_off);
            let k0 = cycle_off - xfade_start;
            lerp_xfade_chunk_scalar(
                &hist[(base_start + cycle_off) * 2..],
                &hist[(next_start + cycle_off) * 2..],
                &xfade_stereo_row[k0 * 2..(k0 + n) * 2],
                &mut raw_dst[written * 2..(written + n) * 2],
                a1,
                a2,
            );
            written += n;
            cycle_off += n;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        } else {
            let idx = base_start + cycle_off;
            let (l0, r0) = if clamp_last && idx >= HISTORY_FRAMES - 1 {
                (hist[(HISTORY_FRAMES - 1) * 2], hist[(HISTORY_FRAMES - 1) * 2 + 1])
            } else {
                let p = idx * 2;
                let hl0 = hist[p];
                let hr0 = hist[p + 1];
                (hl0 + (hist[p + 2] - hl0) * a1, hr0 + (hist[p + 3] - hr0) * a1)
            };
            let (rl, rr) = if use_xfade && cycle_off >= xfade_start {
                let w_in = xfade_row[cycle_off - xfade_start];
                let p2 = (next_start + cycle_off) * 2;
                let nl0 = hist[p2];
                let nr0 = hist[p2 + 1];
                let l1 = nl0 + (hist[p2 + 2] - nl0) * a2;
                let r1 = nr0 + (hist[p2 + 3] - nr0) * a2;
                (l0 + (l1 - l0) * w_in, r0 + (r1 - r0) * w_in)
            } else {
                (l0, r0)
            };
            raw_dst[written * 2] = rl;
            raw_dst[written * 2 + 1] = rr;
            written += 1;
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        }
    }

    // 2. Apply attenuation ramp + tick-1 onset splice (to BOTH raw_dst and out) OR consecutive crossfade.
    let atten_step = (target_attenuation - start_attenuation) / ((SUBFRAME_FRAMES - 1) as f32);
    if is_tick1 {
        for i in 0..SUBFRAME_FRAMES {
            let att = start_attenuation + atten_step * (i as f32);
            out[i * 2] = raw_dst[i * 2] * att;
            out[i * 2 + 1] = raw_dst[i * 2 + 1] * att;
        }
        for (k, &w_in) in PLC_ONSET_COS_LUT.iter().enumerate().take(PLC_ONSET_SPLICE_FRAMES) {
            let pred_l = (last_l + slope_l * ((k + 1) as f32)).clamp(-1.0, 1.0);
            let pred_r = (last_r + slope_r * ((k + 1) as f32)).clamp(-1.0, 1.0);
            raw_dst[k * 2] = pred_l * (1.0 - w_in) + raw_dst[k * 2] * w_in;
            raw_dst[k * 2 + 1] = pred_r * (1.0 - w_in) + raw_dst[k * 2 + 1] * w_in;
            out[k * 2] = pred_l * (1.0 - w_in) + out[k * 2] * w_in;
            out[k * 2 + 1] = pred_r * (1.0 - w_in) + out[k * 2 + 1] * w_in;
        }
    } else {
        for i in 0..CROSSFADE_FRAMES {
            let att = start_attenuation + atten_step * (i as f32);
            let w_in = PLC_CONSEC_COS_LUT[i];
            let tl = plc_recovery_tail[i * 2];
            let tr = plc_recovery_tail[i * 2 + 1];
            out[i * 2] = tl + (raw_dst[i * 2] * att - tl) * w_in;
            out[i * 2 + 1] = tr + (raw_dst[i * 2 + 1] * att - tr) * w_in;
        }
        for i in CROSSFADE_FRAMES..SUBFRAME_FRAMES {
            let att = start_attenuation + atten_step * (i as f32);
            out[i * 2] = raw_dst[i * 2] * att;
            out[i * 2 + 1] = raw_dst[i * 2 + 1] * att;
        }
    }

    // 3. Populate new continuation tail (32 frames * target_attenuation).
    let mut tw = 0usize;
    while tw < CROSSFADE_FRAMES {
        let rem = CROSSFADE_FRAMES - tw;
        if !use_xfade && cycle_off < safe_limit {
            let n = rem.min(safe_limit - cycle_off);
            lerp_stereo_chunk_scalar(
                &hist[(base_start + cycle_off) * 2..],
                &mut plc_recovery_tail[tw * 2..(tw + n) * 2],
                a1,
            );
            tw += n;
            cycle_off += n;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        } else if use_xfade && cycle_off < xfade_start && cycle_off < safe_limit {
            let n = rem.min(xfade_start - cycle_off).min(safe_limit - cycle_off);
            lerp_stereo_chunk_scalar(
                &hist[(base_start + cycle_off) * 2..],
                &mut plc_recovery_tail[tw * 2..(tw + n) * 2],
                a1,
            );
            tw += n;
            cycle_off += n;
        } else if use_xfade && cycle_off >= xfade_start && cycle_off < safe_limit {
            let n = rem.min(safe_limit - cycle_off);
            let k0 = cycle_off - xfade_start;
            lerp_xfade_chunk_scalar(
                &hist[(base_start + cycle_off) * 2..],
                &hist[(next_start + cycle_off) * 2..],
                &xfade_stereo_row[k0 * 2..(k0 + n) * 2],
                &mut plc_recovery_tail[tw * 2..(tw + n) * 2],
                a1,
                a2,
            );
            tw += n;
            cycle_off += n;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        } else {
            let idx = base_start + cycle_off;
            let (l0, r0) = if clamp_last && idx >= HISTORY_FRAMES - 1 {
                (hist[(HISTORY_FRAMES - 1) * 2], hist[(HISTORY_FRAMES - 1) * 2 + 1])
            } else {
                let p = idx * 2;
                let hl0 = hist[p];
                let hr0 = hist[p + 1];
                (hl0 + (hist[p + 2] - hl0) * a1, hr0 + (hist[p + 3] - hr0) * a1)
            };
            let (rl, rr) = if use_xfade && cycle_off >= xfade_start {
                let w_in = xfade_row[cycle_off - xfade_start];
                let p2 = (next_start + cycle_off) * 2;
                let nl0 = hist[p2];
                let nr0 = hist[p2 + 1];
                let l1 = nl0 + (hist[p2 + 2] - nl0) * a2;
                let r1 = nr0 + (hist[p2 + 3] - nr0) * a2;
                (l0 + (l1 - l0) * w_in, r0 + (r1 - r0) * w_in)
            } else {
                (l0, r0)
            };
            plc_recovery_tail[tw * 2] = rl;
            plc_recovery_tail[tw * 2 + 1] = rr;
            tw += 1;
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
        }
    }
    for v in plc_recovery_tail.iter_mut() {
        *v *= target_attenuation;
    }
}

/// Single-entry fused portable scalar WSOLA PLC tick (zero `unsafe`).
#[allow(clippy::too_many_arguments)]
fn plc_step_scalar(
    hist: &[f32; HISTORY_STEREO_SAMPLES],
    hist_head: usize,
    coarse: &mut CoarseHistoryCache,
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    consecutive_plc_count: u32,
    last_pitch_lag: Option<usize>,
    last_pitch_frac: f32,
    last_l: f32,
    last_r: f32,
    xfade_lut: &[[f32; 16]; 17],
    xfade_stereo_lut: &[[f32; 32]; 17],
) -> Option<(usize, f32)> {
    let mut peak = 0.0f32;
    for &v in &hist[(HISTORY_FRAMES - SUBFRAME_FRAMES) * 2..HISTORY_STEREO_SAMPLES] {
        let a = v.abs();
        if a > peak {
            peak = a;
        }
    }
    if peak < 0.0015 {
        return None;
    }

    let (start_attenuation, target_attenuation) = if consecutive_plc_count == 1 {
        (1.0f32, 0.90f32)
    } else if consecutive_plc_count <= 16 {
        (0.85f32, 0.85f32)
    } else if consecutive_plc_count <= 24 {
        let prev_frac = ((consecutive_plc_count - 17) as f32) / 8.0;
        let next_frac = ((consecutive_plc_count - 16) as f32) / 8.0;
        ((1.0 - prev_frac) * 0.85, (1.0 - next_frac) * 0.85)
    } else {
        (0.0f32, 0.0f32)
    };
    let (pitch_lag, pitch_frac) = if consecutive_plc_count > 1 {
        if let Some(prev_lag) = last_pitch_lag {
            (prev_lag, last_pitch_frac)
        } else {
            find_best_pitch_period_cached_scalar(hist, hist_head, coarse)
        }
    } else {
        find_best_pitch_period_cached_scalar(hist, hist_head, coarse)
    };
    let (slope_l, slope_r) = if consecutive_plc_count == 1 {
        let prev_l = hist[(HISTORY_FRAMES - 2) * 2];
        let prev_r = hist[(HISTORY_FRAMES - 2) * 2 + 1];
        (last_l - prev_l, last_r - prev_r)
    } else {
        (0.0f32, 0.0f32)
    };
    let (base_start, a1, clamp_last) = if pitch_frac > 0.0 {
        (HISTORY_FRAMES - pitch_lag - 1, 1.0 - pitch_frac, false)
    } else {
        (HISTORY_FRAMES - pitch_lag, -pitch_frac, true)
    };
    let use_xfade = pitch_lag < SUBFRAME_FRAMES && HISTORY_FRAMES >= 2 * pitch_lag;
    let xfade = if use_xfade { (pitch_lag / 3).clamp(4, 16) } else { 0 };
    let xfade_start = pitch_lag - xfade;
    let xfade_row = if use_xfade { &xfade_lut[xfade] } else { &[0.0f32; 16] };
    let xfade_stereo_row = if use_xfade { &xfade_stereo_lut[xfade] } else { &[0.0f32; 32] };
    let (next_start, a2) = if use_xfade {
        if pitch_frac > 0.0 {
            (HISTORY_FRAMES - 2 * pitch_lag - 1, 1.0 - 2.0 * pitch_frac)
        } else {
            (HISTORY_FRAMES - 2 * pitch_lag, -2.0 * pitch_frac)
        }
    } else {
        (0usize, 0.0f32)
    };
    synthesize_wsola_scalar(
        hist,
        raw_dst,
        out,
        plc_recovery_tail,
        pitch_lag,
        base_start,
        a1,
        clamp_last,
        use_xfade,
        xfade_start,
        xfade_row,
        xfade_stereo_row,
        next_start,
        a2,
        start_attenuation,
        target_attenuation,
        consecutive_plc_count == 1,
        last_l,
        last_r,
        slope_l,
        slope_r,
    );
    Some((pitch_lag, pitch_frac))
}

#[repr(align(64))]
pub struct SequencerSlot {
    state: AtomicU32,
    samples: UnsafeCell<[f32; SUBFRAME_STEREO_SAMPLES]>,
}

unsafe impl Sync for SequencerSlot {}

pub struct ZeroJitterSequencer {
    // Heap-allocated once: an inline [SequencerSlot; 128] is ~128 KB (each
    // align(64) slot pads to 1024 bytes) and was returned by value on the
    // stack, risking overflow on Android worker threads.
    slots: Box<[SequencerSlot]>,
    /// Rolling 15.0ms unattenuated stereo history with 16-subframe slack so
    /// `append_to_history` avoids 4.8 KB memmove on 15 out of 16 subframes.
    history_buf: [f32; HISTORY_BUF_LEN],
    hist_head: usize,
    /// Exact last stereo sample rendered to `out`, used for boundary declicking
    /// even while `history` holds unattenuated WSOLA waveforms.
    last_played: [f32; 2],
    /// Continuation tail for smooth overlap-add when real packets resume after PLC
    plc_recovery_tail: [f32; CROSSFADE_FRAMES * 2],
    consecutive_plc_count: u32,
    consecutive_external_plc_count: u32,
    /// Remaining non-PLC external subframes after a PLC recovery in which to
    /// guard against delayed intra-frame CELT/MDCT seam jumps.
    post_plc_guard_frames: u8,
    /// Next LUT index (1..CROSSFADE_FRAMES) when a post-PLC raised-cosine
    /// crossfade started near the tail of the previous external subframe and
    /// must finish at the start of the next live subframe (0 = inactive).
    post_plc_tail_fade_pos: u8,
    post_plc_tail_anchor_l: f32,
    post_plc_tail_anchor_r: f32,
    /// Cached WSOLA pitch lag from the previous PLC tick so consecutive PLC
    /// subframes only need a fast ±4 lag refinement instead of a full search.
    last_pitch_lag: Option<usize>,
    last_pitch_frac: f32,
    /// True when the most recently popped subframe was an IMA-ADPCM FEC
    /// reconstruction. The next bit-exact primary frame is joined to it with
    /// a short linear correction so the codec switch cannot click.
    last_pop_was_fec: bool,
    /// Arm a short raised-cosine fade-in on the next rendered subframe
    /// (stream start / DTX wake), preventing a full-scale step from dither.
    pending_fade_in: bool,
    /// Arm a short splice from the last played sample on the next subframe
    /// (post-stall fast-forward / codec switch), preventing a discontinuity.
    pending_declick: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx512f: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
    #[cfg(target_arch = "aarch64")]
    has_neon: bool,
    xfade_lut: &'static [[f32; 16]; 17],
    xfade_stereo_lut: &'static [[f32; 32]; 17],
    coarse_cache: Box<CoarseHistoryCache>,
}

impl ZeroJitterSequencer {
    pub fn new() -> Self {
        let slots: Vec<SequencerSlot> = (0..RING_SLOTS)
            .map(|_| SequencerSlot {
                state: AtomicU32::new(STATUS_EMPTY),
                samples: UnsafeCell::new([0.0; SUBFRAME_STEREO_SAMPLES]),
            })
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            history_buf: [0.0; HISTORY_BUF_LEN],
            hist_head: 0,
            last_played: [0.0; 2],
            plc_recovery_tail: [0.0; CROSSFADE_FRAMES * 2],
            consecutive_plc_count: 0,
            consecutive_external_plc_count: 0,
            post_plc_guard_frames: 0,
            post_plc_tail_fade_pos: 0,
            post_plc_tail_anchor_l: 0.0,
            post_plc_tail_anchor_r: 0.0,
            last_pitch_lag: None,
            last_pitch_frac: 0.0,
            last_pop_was_fec: false,
            pending_fade_in: true,
            pending_declick: false,
            #[cfg(target_arch = "x86_64")]
            has_avx512f: std::arch::is_x86_feature_detected!("avx512f"),
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
            #[cfg(target_arch = "aarch64")]
            has_neon: std::arch::is_aarch64_feature_detected!("neon"),
            xfade_lut: plc_xfade_cos_lut(),
            xfade_stereo_lut: plc_xfade_cos_lut_stereo(),
            coarse_cache: CoarseHistoryCache::new_boxed(),
        }
    }

    /// Reset all sequencer slots and PLC state on stream re-initialization or DTX wake.
    ///
    /// Slots are indexed by `seq & (RING_SLOTS - 1)`, so a new stream that
    /// restarts at a previously used sequence number would otherwise find a
    /// stale `STATUS_PRIMARY_LOSSLESS` payload and play it. Clearing the
    /// history/tail also prevents PLC from extrapolating audio from the old
    /// stream after a reset.
    pub fn reset(&mut self) {
        for slot in self.slots.iter() {
            slot.state.store(STATUS_EMPTY, Ordering::Release);
        }
        self.history_buf.fill(0.0);
        self.hist_head = 0;
        self.coarse_cache.reset();
        self.last_played = [0.0; 2];
        self.plc_recovery_tail.fill(0.0);
        self.consecutive_plc_count = 0;
        self.consecutive_external_plc_count = 0;
        self.post_plc_guard_frames = 0;
        self.post_plc_tail_fade_pos = 0;
        self.post_plc_tail_anchor_l = 0.0;
        self.post_plc_tail_anchor_r = 0.0;
        self.last_pitch_lag = None;
        self.last_pitch_frac = 0.0;
        self.last_pop_was_fec = false;
        self.pending_fade_in = true;
        self.pending_declick = false;
    }

    #[inline(always)]
    fn history_slice(&self) -> &[f32; HISTORY_STEREO_SAMPLES] {
        // SAFETY: `self.hist_head <= HIST_SLACK_SLOTS * SUBFRAME_STEREO_SAMPLES`,
        // so `hist_head + HISTORY_STEREO_SAMPLES <= HISTORY_BUF_LEN`.
        unsafe {
            &*(self.history_buf.as_ptr().add(self.hist_head) as *const [f32; HISTORY_STEREO_SAMPLES])
        }
    }

    #[cfg(test)]
    fn history_mut(&mut self) -> &mut [f32; HISTORY_STEREO_SAMPLES] {
        self.coarse_cache.dirty_mid_mask = 0x3F;
        self.coarse_cache.dirty_side_mask = 0x3F;
        unsafe {
            &mut *(self.history_buf.as_mut_ptr().add(self.hist_head)
                as *mut [f32; HISTORY_STEREO_SAMPLES])
        }
    }

    /// Arm a 0.66 ms raised-cosine fade-in on the next rendered subframe.
    #[inline]
    pub fn arm_fade_in(&mut self) {
        self.pending_fade_in = true;
    }

    /// Arm a 1.0 ms raised-cosine splice from the last played sample on the
    /// next subframe (post-stall fast-forward / codec switch).
    #[inline]
    pub fn arm_declick(&mut self) {
        self.pending_declick = true;
    }

    #[inline]
    fn apply_boundary_ramps(&mut self, out: &mut [f32; SUBFRAME_STEREO_SAMPLES]) {
        if self.pending_fade_in {
            for (i, &w) in CROSSFADE_32_COS_UP_LUT.iter().enumerate() {
                out[i * 2] *= w;
                out[i * 2 + 1] *= w;
            }
            self.pending_fade_in = false;
            self.pending_declick = false;
        } else if self.pending_declick {
            let recent_peak = self.history_slice()[(HISTORY_FRAMES - SUBFRAME_FRAMES) * 2..]
                .iter()
                .fold(0.0f32, |m, s| m.max(s.abs()));
            let mut ac_diff = 0.0f32;
            let hist_tail = &self.history_slice()[(HISTORY_FRAMES - 32) * 2..];
            for k in 1..32 {
                ac_diff += (hist_tail[k * 2] - hist_tail[(k - 1) * 2]).abs()
                    + (hist_tail[k * 2 + 1] - hist_tail[(k - 1) * 2 + 1]).abs();
            }
            if recent_peak >= 0.0015 && ac_diff > 1e-3 {
                // Active AC waveform: pitch-matched WSOLA continuation crossfade
                // anchored to the slope-predicted continuation from `last_played`
                // so non-periodic / complex audio never steps at frame 0.
                let (lag, frac) = self.find_best_pitch_period();
                let [last_l, last_r] = self.last_played;
                let prev_l = self.history_slice()[(HISTORY_FRAMES - 2) * 2];
                let prev_r = self.history_slice()[(HISTORY_FRAMES - 2) * 2 + 1];
                let pred0_l = (last_l + (last_l - prev_l)).clamp(-1.0, 1.0);
                let pred0_r = (last_r + (last_r - prev_r)).clamp(-1.0, 1.0);
                let (hl0, hr0) = self.sample_wsola_at(lag, frac, 0);
                let err_l = pred0_l - hl0;
                let err_r = pred0_r - hr0;
                for (i, &w) in CROSSFADE_32_COS_DOWN_LUT.iter().enumerate() {
                    let (mut hl, mut hr) = self.sample_wsola_at(lag, frac, i);
                    if i < DECLICK_ONSET_FRAMES {
                        let ow = ONSET_8_COS_DOWN_LUT[i];
                        hl = (hl + err_l * ow).clamp(-1.0, 1.0);
                        hr = (hr + err_r * ow).clamp(-1.0, 1.0);
                    }
                    out[i * 2] = hl * w + out[i * 2] * (1.0 - w);
                    out[i * 2 + 1] = hr * w + out[i * 2 + 1] * (1.0 - w);
                }
            } else {
                let [last_l, last_r] = self.last_played;
                // 48 frames = 1.0 ms C1-continuous convex raised-cosine crossfade:
                // hides DC steps without ever overshooting ±1.0 and slamming the limiter.
                for (i, &w) in SPLICE_48_COS_DOWN_LUT.iter().enumerate() {
                    out[i * 2] = last_l * w + out[i * 2] * (1.0 - w);
                    out[i * 2 + 1] = last_r * w + out[i * 2 + 1] * (1.0 - w);
                }
            }
            self.pending_declick = false;
        }
    }

    #[inline(always)]
    fn sanitize_sample(s: f32) -> f32 {
        if s.is_finite() {
            s.clamp(-1.0e6, 1.0e6)
        } else {
            0.0
        }
    }

    /// Apply a C1 cubic-Hermite position+slope error-decay splice over `frames`
    /// stereo frames at the start of `out`, matching both the slope-predicted
    /// onset `pred0 = 2*last - prev` and incoming slope `m_prev = last - prev`
    /// while leaving samples at `>= frames` untouched.
    #[inline]
    fn apply_c1_hermite_splice(out: &mut [f32], prev: [f32; 2], last: [f32; 2], frames: usize) {
        let n = frames.min(out.len() / 2);
        if n < 2 {
            return;
        }
        let m_prev_l = last[0] - prev[0];
        let m_prev_r = last[1] - prev[1];
        let pred0_l = (last[0] + m_prev_l).clamp(-1.0, 1.0);
        let pred0_r = (last[1] + m_prev_r).clamp(-1.0, 1.0);
        let e0_l = pred0_l - out[0];
        let e0_r = pred0_r - out[1];
        let de_l = m_prev_l - (out[2] - out[0]);
        let de_r = m_prev_r - (out[3] - out[1]);
        let len_f = (n - 1) as f32;
        let inv_len = 1.0 / len_f;
        for i in 0..n {
            let t = (i as f32) * inv_len;
            let t2 = t * t;
            let t3 = t2 * t;
            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10_l = (t3 - 2.0 * t2 + t) * len_f;
            out[i * 2] = (out[i * 2] + e0_l * h00 + de_l * h10_l).clamp(-1.0, 1.0);
            out[i * 2 + 1] = (out[i * 2 + 1] + e0_r * h00 + de_r * h10_l).clamp(-1.0, 1.0);
        }
    }

    /// Smoothly integrate a frame decoded outside `ZeroJitterSequencer`
    /// (decode-at-pop Opus / CELT PLC), keeping history and crossfades coherent.
    #[inline]
    pub fn finalize_external_frame(&mut self, out: &mut [f32; SUBFRAME_STEREO_SAMPLES], is_plc: bool) {
        sanitize_in_place_f32(out);
        let exited_wsola_plc = self.consecutive_plc_count > 0;
        let exited_ext_plc = !is_plc && self.consecutive_external_plc_count > 0;
        if exited_wsola_plc {
            // Smoothly splice both WSOLA -> real Opus and WSOLA -> CELT PLC
            // using the active WSOLA continuation tail before clearing PLC state.
            for (i, &w_in) in CROSSFADE_32_COS_UP_LUT.iter().enumerate() {
                out[i * 2] = out[i * 2] * w_in + self.plc_recovery_tail[i * 2] * (1.0 - w_in);
                out[i * 2 + 1] =
                    out[i * 2 + 1] * w_in + self.plc_recovery_tail[i * 2 + 1] * (1.0 - w_in);
            }
            self.consecutive_plc_count = 0;
            self.last_pitch_lag = None;
            self.pending_declick = false;
            if !is_plc {
                self.post_plc_guard_frames = 3;
            }
        }
        if is_plc {
            // Mirror WSOLA's 40..60 ms fade-to-silence window on sustained
            // external CELT PLC runs using a C1 raised-cosine envelope so
            // extended outages decay smoothly without linear-ramp corners.
            self.post_plc_tail_fade_pos = 0;
            self.post_plc_tail_anchor_l = 0.0;
            self.post_plc_tail_anchor_r = 0.0;
            self.consecutive_external_plc_count =
                self.consecutive_external_plc_count.saturating_add(1);
            let cnt = self.consecutive_external_plc_count;
            if cnt > 24 {
                out.fill(0.0);
            } else if cnt > 16 {
                let total_steps = (8 * SUBFRAME_FRAMES - 1) as f32;
                let base_idx = ((cnt - 17) as usize) * SUBFRAME_FRAMES;
                for i in 0..SUBFRAME_FRAMES {
                    let u = ((base_idx + i) as f32) / total_steps;
                    let g = 0.5 * (1.0 + (u * std::f32::consts::PI).cos());
                    out[i * 2] *= g;
                    out[i * 2 + 1] *= g;
                }
            }
        } else if exited_ext_plc {
            self.post_plc_tail_fade_pos = 0;
            if self.consecutive_external_plc_count > 16 {
                self.pending_declick = true;
            } else if !self.pending_fade_in && !self.pending_declick {
                // Short CELT PLC recovery (1..=16): leave continuous MDCT
                // overlap untouched, but smoothly splice divergent boundaries.
                let last = self.last_played;
                let prev = [
                    self.history_slice()[(HISTORY_FRAMES - 2) * 2],
                    self.history_slice()[(HISTORY_FRAMES - 2) * 2 + 1],
                ];
                let m_prev_l = last[0] - prev[0];
                let m_prev_r = last[1] - prev[1];
                let pred0_l = (last[0] + m_prev_l).clamp(-1.0, 1.0);
                let pred0_r = (last[1] + m_prev_r).clamp(-1.0, 1.0);
                let jump = (pred0_l - out[0]).abs().max((pred0_r - out[1]).abs());
                let slope_jump = (m_prev_l - (out[2] - out[0]))
                    .abs()
                    .max((m_prev_r - (out[3] - out[1])).abs());
                if jump > 0.25 {
                    self.pending_declick = true;
                } else if jump > 0.035 || slope_jump > 0.08 {
                    Self::apply_c1_hermite_splice(out, prev, last, 16);
                }
            }
            self.consecutive_external_plc_count = 0;
            self.post_plc_guard_frames = 3;
        } else if !exited_wsola_plc
            && (self.post_plc_guard_frames > 0 || self.post_plc_tail_fade_pos > 0)
        {
            let mut scan_start = 0usize;
            if self.post_plc_tail_fade_pos > 0 {
                let pos = self.post_plc_tail_fade_pos as usize;
                self.post_plc_tail_fade_pos = 0;
                if !self.pending_fade_in
                    && !self.pending_declick
                    && pos < CROSSFADE_32_COS_DOWN_LUT.len()
                {
                    let anchor_l = self.post_plc_tail_anchor_l;
                    let anchor_r = self.post_plc_tail_anchor_r;
                    for (i, &w) in CROSSFADE_32_COS_DOWN_LUT[pos..].iter().enumerate() {
                        let idx = i * 2;
                        out[idx] = anchor_l * w + out[idx] * (1.0 - w);
                        out[idx + 1] = anchor_r * w + out[idx + 1] * (1.0 - w);
                    }
                    scan_start = CROSSFADE_32_COS_DOWN_LUT.len() - pos;
                }
            }
            if self.post_plc_guard_frames > 0 {
                self.post_plc_guard_frames -= 1;
                if !self.pending_fade_in && !self.pending_declick {
                    // Guard the first few live subframes after exiting PLC against a
                    // delayed intra-frame CELT/MDCT seam step jump (e.g. subframe 1
                    // of a 2-sf/4-sf native Opus frame decoded right after WSOLA PLC).
                    let hist_prev2 = [
                        self.history_slice()[(HISTORY_FRAMES - 3) * 2],
                        self.history_slice()[(HISTORY_FRAMES - 3) * 2 + 1],
                    ];
                    let hist_prev = [
                        self.history_slice()[(HISTORY_FRAMES - 2) * 2],
                        self.history_slice()[(HISTORY_FRAMES - 2) * 2 + 1],
                    ];
                    let hist_last = self.last_played;
                    for k in scan_start..SUBFRAME_FRAMES {
                        let prev2 = if k == 0 {
                            hist_prev2
                        } else if k == 1 {
                            hist_prev
                        } else if k == 2 {
                            hist_last
                        } else {
                            [out[(k - 3) * 2], out[(k - 3) * 2 + 1]]
                        };
                        let prev = if k == 0 {
                            hist_prev
                        } else if k == 1 {
                            hist_last
                        } else {
                            [out[(k - 2) * 2], out[(k - 2) * 2 + 1]]
                        };
                        let last = if k == 0 {
                            hist_last
                        } else {
                            [out[(k - 1) * 2], out[(k - 1) * 2 + 1]]
                        };
                        let pred0_l = 2.0 * last[0] - prev[0];
                        let pred0_r = 2.0 * last[1] - prev[1];
                        let jump_l = (pred0_l - out[k * 2]).abs();
                        let jump_r = (pred0_r - out[k * 2 + 1]).abs();
                        let prior_jump_l = (2.0 * prev[0] - prev2[0] - last[0]).abs();
                        let prior_jump_r = (2.0 * prev[1] - prev2[1] - last[1]).abs();
                        let ref_step_l = (last[0] - prev[0]).abs().max((prev[0] - prev2[0]).abs());
                        let ref_step_r = (last[1] - prev[1]).abs().max((prev[1] - prev2[1]).abs());
                        let seam_l = jump_l > 0.12
                            && jump_l > 1.75 * ref_step_l
                            && jump_l > 1.05 * prior_jump_l;
                        let seam_r = jump_r > 0.12
                            && jump_r > 1.75 * ref_step_r
                            && jump_r > 1.05 * prior_jump_r;
                        if seam_l || seam_r {
                            // Zero-overshoot C1 raised-cosine crossfade from `last` into
                            // the new branch so Gibbs ringing on `out[k+1] - out[k]` can
                            // never be amplified by Hermite `len_f` slope extrapolation.
                            let n = CROSSFADE_32_COS_DOWN_LUT.len().min(SUBFRAME_FRAMES - k);
                            for (i, &w) in CROSSFADE_32_COS_DOWN_LUT.iter().take(n).enumerate() {
                                let idx = (k + i) * 2;
                                out[idx] = last[0] * w + out[idx] * (1.0 - w);
                                out[idx + 1] = last[1] * w + out[idx + 1] * (1.0 - w);
                            }
                            if n < CROSSFADE_32_COS_DOWN_LUT.len() {
                                self.post_plc_tail_fade_pos = n as u8;
                                self.post_plc_tail_anchor_l = last[0];
                                self.post_plc_tail_anchor_r = last[1];
                            }
                            break;
                        }
                    }
                }
            }
        }
        if !is_plc || self.pending_declick || self.pending_fade_in {
            self.apply_boundary_ramps(out);
        }
        self.last_pop_was_fec = false;
        self.last_played = [
            out[SUBFRAME_STEREO_SAMPLES - 2],
            out[SUBFRAME_STEREO_SAMPLES - 1],
        ];
        self.append_to_history(out);
    }

    /// Invalidate a single ring slot if it currently belongs to `seq` so
    /// skipped or Opus-superseded subframes can never resurface 65,536
    /// subframes (~2.73 min) later after a 16-bit sequence wraparound.
    /// Uses an atomic CAS so it never races a concurrent `STATUS_BUSY` writer
    /// or wipes an unrelated epoch sharing the same ring index.
    #[inline]
    pub fn clear_slot(&self, seq: u16) {
        let slot = &self.slots[(seq as usize) & RING_MASK];
        for _ in 0..POP_BUSY_SPIN_LIMIT {
            let cur = slot.state.load(Ordering::Acquire);
            let cur_seq = (cur >> 16) as u16;
            let cur_status = cur & 0xFFFF;
            if cur_status == STATUS_EMPTY || cur_seq != seq {
                return;
            }
            if cur_status == STATUS_BUSY {
                std::hint::spin_loop();
                continue;
            }
            if slot
                .state
                .compare_exchange_weak(cur, STATUS_EMPTY, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Fast O(1) check before decoding FEC payloads: returns true ONLY if `target_seq` is still missing
    #[inline]
    pub fn is_slot_missing(&self, target_seq: u16) -> bool {
        let slot = &self.slots[(target_seq as usize) & RING_MASK];
        let cur = slot.state.load(Ordering::Acquire);
        let cur_seq = (cur >> 16) as u16;
        let cur_status = cur & 0xFFFF;
        cur_seq != target_seq || cur_status == STATUS_EMPTY
    }

    /// Returns true if this exact sequence already holds a decoded primary
    /// frame. Used by the receiver to skip a redundant decode when the same
    /// packet arrives over two paths (USB + Wi-Fi, or party-mode unicast +
    /// broadcast). FEC-healed slots deliberately return false so a late
    /// primary copy can still replace the concealment.
    #[inline]
    pub fn has_primary(&self, seq: u16) -> bool {
        let slot = &self.slots[(seq as usize) & RING_MASK];
        let cur = slot.state.load(Ordering::Acquire);
        (cur >> 16) as u16 == seq && (cur & 0xFFFF) == STATUS_PRIMARY_LOSSLESS
    }

    #[inline]
    pub fn push_primary(&self, seq: u16, pcm_f32: &[f32; SUBFRAME_STEREO_SAMPLES]) -> bool {
        let slot = &self.slots[(seq as usize) & RING_MASK];
        let busy_state = ((seq as u32) << 16) | STATUS_BUSY;
        for _ in 0..POP_BUSY_SPIN_LIMIT {
            let cur = slot.state.load(Ordering::Acquire);
            let cur_seq = (cur >> 16) as u16;
            let cur_status = cur & 0xFFFF;
            if cur_status == STATUS_BUSY {
                std::hint::spin_loop();
                continue;
            }
            if cur_status != STATUS_EMPTY {
                if cur_seq == seq {
                    if cur_status == STATUS_PRIMARY_LOSSLESS {
                        return false;
                    }
                } else if (seq.wrapping_sub(cur_seq) as i16) < 0 {
                    // Reject stale/delayed primary frame from an older 256-slot epoch
                    // so it cannot clobber a newer live slot sharing this ring index.
                    return false;
                }
            }
            if slot
                .state
                .compare_exchange_weak(cur, busy_state, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                unsafe {
                    let dst = &mut *slot.samples.get();
                    sanitize_copy_f32(pcm_f32, dst);
                }
                slot.state.store(
                    ((seq as u32) << 16) | STATUS_PRIMARY_LOSSLESS,
                    Ordering::Release,
                );
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn try_heal_with_fec(
        &self,
        target_seq: u16,
        fec_f32: &[f32; SUBFRAME_STEREO_SAMPLES],
    ) -> bool {
        let slot = &self.slots[(target_seq as usize) & RING_MASK];
        let cur = slot.state.load(Ordering::Acquire);
        let cur_seq = (cur >> 16) as u16;
        let cur_status = cur & 0xFFFF;

        if cur_status == STATUS_BUSY {
            return false;
        }
        if cur_status != STATUS_EMPTY {
            if cur_seq == target_seq {
                return false;
            }
            // Reject stale/delayed FEC from an older 256-slot epoch and never
            // downgrade an unconsumed primary frame sharing this ring index.
            if (target_seq.wrapping_sub(cur_seq) as i16) < 0
                || cur_status == STATUS_PRIMARY_LOSSLESS
            {
                return false;
            }
        }

        let busy_state = ((target_seq as u32) << 16) | STATUS_BUSY;
        if slot
            .state
            .compare_exchange(cur, busy_state, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }

        unsafe {
            let dst = &mut *slot.samples.get();
            sanitize_copy_f32(fec_f32, dst);
        }
        slot.state.store(
            ((target_seq as u32) << 16) | STATUS_HEALED_BY_FEC,
            Ordering::Release,
        );
        true
    }

    #[inline]
    fn append_to_history(&mut self, frame: &[f32; SUBFRAME_STEREO_SAMPLES]) {
        const MAX_HEAD: usize = HIST_SLACK_SLOTS * SUBFRAME_STEREO_SAMPLES;
        if self.hist_head < MAX_HEAD {
            let dst_off = self.hist_head + HISTORY_STEREO_SAMPLES;
            #[cfg(target_arch = "x86_64")]
            if self.has_avx512f {
                // SAFETY: `dst_off + 240 <= history_buf.len()` and gated by AVX-512F detection.
                unsafe {
                    fast_copy_240_avx512(frame.as_ptr(), self.history_buf.as_mut_ptr().add(dst_off));
                }
            } else {
                self.history_buf[dst_off..dst_off + SUBFRAME_STEREO_SAMPLES].copy_from_slice(frame);
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                self.history_buf[dst_off..dst_off + SUBFRAME_STEREO_SAMPLES].copy_from_slice(frame);
            }
            self.coarse_cache.dirty_mid_mask =
                ((self.coarse_cache.dirty_mid_mask << 1) | 1) & 0x3F;
            self.coarse_cache.dirty_side_mask =
                ((self.coarse_cache.dirty_side_mask << 1) | 1) & 0x3F;
            self.hist_head += SUBFRAME_STEREO_SAMPLES;
        } else {
            const KEEP: usize = HISTORY_STEREO_SAMPLES - SUBFRAME_STEREO_SAMPLES;
            let src_off = self.hist_head + SUBFRAME_STEREO_SAMPLES;
            #[cfg(target_arch = "x86_64")]
            if self.has_avx512f {
                // SAFETY: `src_off + KEEP <= history_buf.len()` and gated by AVX-512F detection.
                unsafe {
                    compact_history_1200_avx512(
                        self.history_buf.as_ptr().add(src_off),
                        self.history_buf.as_mut_ptr(),
                    );
                    fast_copy_240_avx512(frame.as_ptr(), self.history_buf.as_mut_ptr().add(KEEP));
                }
            } else {
                self.history_buf.copy_within(src_off..src_off + KEEP, 0);
                self.history_buf[KEEP..HISTORY_STEREO_SAMPLES].copy_from_slice(frame);
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                self.history_buf.copy_within(src_off..src_off + KEEP, 0);
                self.history_buf[KEEP..HISTORY_STEREO_SAMPLES].copy_from_slice(frame);
            }
            // Skip 4x coarse_cache copy_within (3.6 KB); mark all 6 subframes dirty lazily.
            self.coarse_cache.dirty_mid_mask = 0x3F;
            self.coarse_cache.dirty_side_mask = 0x3F;
            self.hist_head = 0;
        }
    }

    /// Evaluate full 32-frame energy-normalized joint-stereo autocorrelation at
    /// `lag` in a single 4-way unrolled pass over `tmpl` and `history`.
    #[inline]
    fn eval_lag_direct(&self, tmpl: &[f32; CROSSFADE_FRAMES * 2], lag: usize) -> f32 {
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let cand_start = template_start - lag;
        let cand: &[f32; CROSSFADE_FRAMES * 2] = self.history_slice()
            [cand_start * 2..(cand_start + CROSSFADE_FRAMES) * 2]
            .try_into()
            .unwrap();
        #[cfg(target_arch = "x86_64")]
        {
            if self.has_avx2_fma {
                // SAFETY: Fixed-size [f32; 64] arrays and gated by AVX2+FMA detection.
                return unsafe { eval_lag_direct_avx2_fma(tmpl, cand) };
            }
        }
        eval_lag_direct_scalar(tmpl, cand)
    }

    #[inline]
    fn parabolic_sub_sample(s_m: f32, best_score: f32, s_p: f32) -> f32 {
        parabolic_sub_sample_free(s_m, best_score, s_p)
    }



    #[inline]
    #[cfg(test)]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    fn refine_pitch_period_local_scalar(&self, center_lag: usize) -> (usize, f32) {
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let tmpl: &[f32; CROSSFADE_FRAMES * 2] = self.history_slice()
            [template_start * 2..(template_start + CROSSFADE_FRAMES) * 2]
            .try_into()
            .unwrap();
        let lo = center_lag.saturating_sub(4).max(16);
        let hi = (center_lag + 4).min(600);
        let mut scores = [0.0f32; 9];
        let mut best_lag = center_lag.clamp(16, 600);
        let mut best_score = f32::MIN;
        let mut best_idx = 0usize;

        for (idx, lag) in (lo..=hi).enumerate() {
            let score = self.eval_lag_direct(tmpl, lag);
            scores[idx] = score;
            if score > best_score {
                best_score = score;
                best_lag = lag;
                best_idx = idx;
            }
        }

        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = if best_idx > 0 {
                scores[best_idx - 1]
            } else {
                self.eval_lag_direct(tmpl, best_lag - 1)
            };
            let s_p = if best_lag < hi {
                scores[best_idx + 1]
            } else {
                self.eval_lag_direct(tmpl, best_lag + 1)
            };
            Self::parabolic_sub_sample(s_m, best_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }

    /// Find best pitch period P in [16..=600] frames (80 Hz .. 3000 Hz) via
    /// 2-stage coarse-to-fine energy-normalized joint-stereo autocorrelation:
    /// Stage 1 scans a 2x-decimated stereo template (16 frames, 12 kHz Nyquist)
    /// across dense HF [16..=64], step-2 mid [66..=120], and step-4 bass
    /// [124..=600] lags, keeping top-K separated peaks plus the best short-lag
    /// peak with 0.2% anti-harmonic protection; Stage 2 refines those peaks
    /// with full 32-frame correlation and parabolic sub-sample interpolation.
    fn wsola_coarse_scan_scalar(&self, top: &mut [CoarseCand; 5]) -> usize {
        let hist = self.history_slice();

        let mut e_mid = 0.0f32;
        let mut e_side = 0.0f32;
        for k in 688..HISTORY_FRAMES {
            let l = hist[k * 2];
            let r = hist[k * 2 + 1];
            let m = l + r;
            let s = l - r;
            e_mid += m * m;
            e_side += s * s;
        }
        let r_sign = if e_side > e_mid { -1.0f32 } else { 1.0f32 };

        let mut m2 = [0.0f32; 76];
        let mut e2_pref = [0.0f64; 77];
        let mut run2 = 0.0f64;
        for i in 0..76usize {
            let p = (568 + i * 2) * 2;
            let v = (hist[p] + r_sign * hist[p + 1]) + (hist[p + 2] + r_sign * hist[p + 3]);
            m2[i] = v;
            run2 += (v as f64) * (v as f64);
            e2_pref[i + 1] = run2;
        }

        let mut m4 = [0.0f32; 158];
        let mut e4_pref = [0.0f64; 159];
        let mut run4 = 0.0f64;
        for q in 0..120usize {
            let p = (88 + q * 4) * 2;
            let v = (hist[p] + r_sign * hist[p + 1])
                + (hist[p + 2] + r_sign * hist[p + 3])
                + (hist[p + 4] + r_sign * hist[p + 5])
                + (hist[p + 6] + r_sign * hist[p + 7]);
            m4[q] = v;
            run4 += (v as f64) * (v as f64);
            e4_pref[q + 1] = run4;
        }
        for q in 0..38usize {
            let v = m2[q * 2] + m2[q * 2 + 1];
            m4[120 + q] = v;
            run4 += (v as f64) * (v as f64);
            e4_pref[120 + q + 1] = run4;
        }

        let mut zones = [CoarseCand { lag: SUBFRAME_FRAMES, radius: 1, score: f32::MIN }; 5];
        for lag in (16..=120).step_by(2) {
            let b = (120 - lag) >> 1;
            let mut corr = 0.0f32;
            for k in 0..16 {
                corr += m2[60 + k] * m2[b + k];
            }
            let energy = ((e2_pref[b + 16] - e2_pref[b]).max(0.0) as f32) + 4e-6f32;
            let score = (corr * corr.abs()) / energy;
            let z = if lag <= 56 { 0 } else { 1 };
            if score > zones[z].score {
                zones[z] = CoarseCand { lag, radius: 1, score };
            }
        }
        for lag in (124..=600).step_by(4) {
            let q = (600 - lag) >> 2;
            let mut corr = 0.0f32;
            for k in 0..8 {
                corr += m4[150 + k] * m4[q + k];
            }
            let energy = ((e4_pref[q + 8] - e4_pref[q]).max(0.0) as f32) + 16e-6f32;
            let score = (corr * corr.abs()) / energy;
            let z = if lag <= 248 {
                2
            } else if lag <= 376 {
                3
            } else {
                4
            };
            if score > zones[z].score {
                zones[z] = CoarseCand { lag, radius: 2, score };
            }
        }
        *top = zones;
        5
    }

    fn find_best_pitch_period(&self) -> (usize, f32) {
        #[cfg(target_arch = "x86_64")]
        {
            if self.has_avx512f {
                // SAFETY: Fixed-size history [f32; 1440] and gated by AVX-512F detection.
                return unsafe { find_best_pitch_period_avx512(self.history_slice()) };
            }
            if self.has_avx2_fma {
                // SAFETY: Fixed-size history [f32; 1440] and gated by AVX2+FMA detection.
                return unsafe { find_best_pitch_period_avx2_fma(self.history_slice()) };
            }
        }
        self.find_best_pitch_period_scalar()
    }

    #[inline]
    fn find_best_pitch_period_scalar(&self) -> (usize, f32) {
        const TOP_K: usize = 4;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let mut top = [CoarseCand {
            lag: SUBFRAME_FRAMES,
            radius: 1,
            score: f32::MIN,
        }; TOP_K + 1];

        let top_len = self.wsola_coarse_scan_scalar(&mut top);

        // Stage 2: Full 32-frame refinement over each coarse peak neighborhood.
        let tmpl: &[f32; CROSSFADE_FRAMES * 2] = self.history_slice()
            [template_start * 2..(template_start + CROSSFADE_FRAMES) * 2]
            .try_into()
            .unwrap();
        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_center_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        for cand in top.iter().take(top_len) {
            let lo = cand.lag.saturating_sub(cand.radius).max(16);
            let hi = (cand.lag + cand.radius).min(600);
            let mut local_scores = [0.0f32; 5];
            let mut local_lag = cand.lag;
            let mut local_score = f32::MIN;
            let mut local_idx = 0usize;

            for (idx, lag) in (lo..=hi).enumerate() {
                let score = self.eval_lag_direct(tmpl, lag);
                local_scores[idx] = score;
                if score > local_score {
                    local_score = score;
                    local_lag = lag;
                    local_idx = idx;
                }
            }

            let mut cmp_score = local_score;
            if local_idx > 0 && local_lag < hi {
                let s_m = local_scores[local_idx - 1];
                let s_p = local_scores[local_idx + 1];
                let denom = 2.0 * (s_m - 2.0 * local_score + s_p);
                if denom.abs() > 1e-9 && s_m < local_score && s_p < local_score {
                    let frac = ((s_m - s_p) / denom).clamp(-0.5, 0.5);
                    cmp_score = local_score - 0.25 * (s_m - s_p) * frac;
                }
            }
            let threshold = if best_score == f32::MIN {
                f32::MIN
            } else {
                best_score + best_score.abs() * 0.002
            };
            if cmp_score > threshold {
                best_score = cmp_score;
                best_center_score = local_score;
                best_lag = local_lag;
                best_sm = if local_idx > 0 {
                    Some(local_scores[local_idx - 1])
                } else {
                    None
                };
                best_sp = if local_lag < hi {
                    Some(local_scores[local_idx + 1])
                } else {
                    None
                };
            }
        }

        // Parabolic sub-sample refinement [-0.5, 0.5] to avoid 15-60 deg HF phase error.
        let frac = if best_lag > 16 && best_lag < 600 {
            let s_m = best_sm.unwrap_or_else(|| self.eval_lag_direct(tmpl, best_lag - 1));
            let s_p = best_sp.unwrap_or_else(|| self.eval_lag_direct(tmpl, best_lag + 1));
            Self::parabolic_sub_sample(s_m, best_center_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }

    #[inline]
    fn sample_history_interp(&self, pos_f: f32) -> (f32, f32) {
        let clamped = pos_f.clamp(0.0, (HISTORY_FRAMES - 1) as f32);
        let idx = clamped.floor() as usize;
        if idx >= HISTORY_FRAMES - 1 {
            return (
                self.history_slice()[(HISTORY_FRAMES - 1) * 2],
                self.history_slice()[(HISTORY_FRAMES - 1) * 2 + 1],
            );
        }
        let a = clamped - (idx as f32);
        let l0 = self.history_slice()[idx * 2];
        let r0 = self.history_slice()[idx * 2 + 1];
        let l1 = self.history_slice()[(idx + 1) * 2];
        let r1 = self.history_slice()[(idx + 1) * 2 + 1];
        (l0 + (l1 - l0) * a, r0 + (r1 - r0) * a)
    }

    #[inline]
    fn sample_wsola_cycle(&self, pitch_lag: usize, frac: f32, cycle_off: usize) -> (f32, f32) {
        let base_pos = (HISTORY_FRAMES - pitch_lag + cycle_off) as f32 - frac;
        let (l0, r0) = self.sample_history_interp(base_pos);
        if pitch_lag < SUBFRAME_FRAMES {
            let xfade = (pitch_lag / 3).clamp(4, 16);
            if cycle_off >= pitch_lag - xfade && HISTORY_FRAMES >= 2 * pitch_lag {
                let k = cycle_off - (pitch_lag - xfade);
                let w_in = plc_xfade_cos_lut()[xfade][k];
                let next_pos = (HISTORY_FRAMES - 2 * pitch_lag + cycle_off) as f32 - 2.0 * frac;
                let (l1, r1) = self.sample_history_interp(next_pos);
                return (l0 * (1.0 - w_in) + l1 * w_in, r0 * (1.0 - w_in) + r1 * w_in);
            }
        }
        (l0, r0)
    }

    #[inline]
    fn sample_wsola_at(&self, pitch_lag: usize, frac: f32, i: usize) -> (f32, f32) {
        self.sample_wsola_cycle(pitch_lag, frac, i % pitch_lag)
    }

    /// Consumer (Real-Time Audio Thread): Pop next 2.5ms subframe with WSOLA Pitch-Period PLC
    #[inline]
    pub fn pop_next(&mut self, expected_seq: u16, out: &mut [f32; SUBFRAME_STEREO_SAMPLES]) -> u32 {
        let slot = &self.slots[(expected_seq as usize) & RING_MASK];
        for _ in 0..POP_BUSY_SPIN_LIMIT {
            let cur = slot.state.load(Ordering::Acquire);
            let cur_seq = (cur >> 16) as u16;
            let cur_status = cur & 0xFFFF;
            if cur_seq != expected_seq || cur_status == STATUS_EMPTY {
                break;
            }
            if cur_status == STATUS_BUSY {
                std::hint::spin_loop();
                continue;
            }
            if cur_status == STATUS_PRIMARY_LOSSLESS || cur_status == STATUS_HEALED_BY_FEC {
                let busy_state = ((expected_seq as u32) << 16) | STATUS_BUSY;
                if slot
                    .state
                    .compare_exchange_weak(cur, busy_state, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    unsafe {
                        *out = *slot.samples.get();
                    }
                    slot.state.store(
                        ((expected_seq as u32) << 16) | STATUS_EMPTY,
                        Ordering::Release,
                    );

                    // If recovering from a PLC event, crossfade the first 32 frames to prevent phase click!
                    if self.consecutive_plc_count > 0 {
                        for (i, &w_in) in CROSSFADE_32_COS_UP_LUT.iter().enumerate() {
                            let w_plc = 1.0 - w_in;
                            out[i * 2] = out[i * 2] * w_in + self.plc_recovery_tail[i * 2] * w_plc;
                            out[i * 2 + 1] =
                                out[i * 2 + 1] * w_in + self.plc_recovery_tail[i * 2 + 1] * w_plc;
                        }
                        self.consecutive_plc_count = 0;
                        self.last_pitch_lag = None;
                        // The PLC recovery crossfade already spliced frame 0.
                        // Disarm pending_declick so apply_boundary_ramps() below
                        // does not add the same step a second time.
                        self.pending_declick = false;
                    } else if (cur_status == STATUS_HEALED_BY_FEC || self.last_pop_was_fec)
                        && self.consecutive_external_plc_count <= 16
                    {
                        // C1 cubic-Hermite position+slope splice across primary <-> FEC
                        // and FEC <-> FEC boundaries over 0.17 ms, suppressing both the
                        // i=0 step and the ADPCM init_l/r i=1 slope overshoot kink.
                        let last = self.last_played;
                        let prev = [
                            self.history_slice()[(HISTORY_FRAMES - 2) * 2],
                            self.history_slice()[(HISTORY_FRAMES - 2) * 2 + 1],
                        ];
                        Self::apply_c1_hermite_splice(out, prev, last, FEC_DECLICK_FRAMES);
                        self.pending_declick = false;
                    }

                    self.last_pop_was_fec = cur_status == STATUS_HEALED_BY_FEC;
                    if self.consecutive_external_plc_count > 16 {
                        self.pending_declick = true;
                    }
                    self.consecutive_external_plc_count = 0;
                    self.post_plc_guard_frames = 0;
                    self.post_plc_tail_fade_pos = 0;
                    self.apply_boundary_ramps(out);
                    self.last_played = [
                        out[SUBFRAME_STEREO_SAMPLES - 2],
                        out[SUBFRAME_STEREO_SAMPLES - 1],
                    ];
                    self.append_to_history(out);
                    return cur_status;
                }
            } else {
                break;
            }
        }

        // WSOLA Pitch-Period Waveform Extrapolation
        self.consecutive_external_plc_count = 0;
        self.post_plc_guard_frames = 0;
        self.post_plc_tail_fade_pos = 0;
        self.consecutive_plc_count = self.consecutive_plc_count.saturating_add(1);
        if self.consecutive_plc_count > 24 {
            out.fill(0.0);
            self.plc_recovery_tail.fill(0.0);
            self.last_pitch_lag = None;
            self.last_pop_was_fec = false;
            self.last_played = [0.0; 2];
            self.append_to_history(out);
            return STATUS_EMPTY;
        }
        const MAX_HEAD: usize = HIST_SLACK_SLOTS * SUBFRAME_STEREO_SAMPLES;
        let [last_l, last_r] = self.last_played;
        if self.hist_head < MAX_HEAD {
            let split = self.hist_head + HISTORY_STEREO_SAMPLES;
            let (head_slice, tail_slice) = self.history_buf.split_at_mut(split);
            let hist: &[f32; HISTORY_STEREO_SAMPLES] =
                (&head_slice[self.hist_head..]).try_into().unwrap();
            let raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES] =
                (&mut tail_slice[..SUBFRAME_STEREO_SAMPLES]).try_into().unwrap();
            let res = {
                #[cfg(target_arch = "x86_64")]
                {
                    if self.has_avx512f {
                        unsafe {
                            plc_step_avx512(
                                hist,
                                self.hist_head,
                                &mut self.coarse_cache,
                                raw_dst,
                                out,
                                &mut self.plc_recovery_tail,
                                self.consecutive_plc_count,
                                self.last_pitch_lag,
                                self.last_pitch_frac,
                                last_l,
                                last_r,
                                self.xfade_lut,
                                self.xfade_stereo_lut,
                            )
                        }
                    } else if self.has_avx2_fma {
                        unsafe {
                            plc_step_avx2_fma(
                                hist,
                                self.hist_head,
                                &mut self.coarse_cache,
                                raw_dst,
                                out,
                                &mut self.plc_recovery_tail,
                                self.consecutive_plc_count,
                                self.last_pitch_lag,
                                self.last_pitch_frac,
                                last_l,
                                last_r,
                                self.xfade_lut,
                                self.xfade_stereo_lut,
                            )
                        }
                    } else {
                        plc_step_scalar(
                            hist,
                            self.hist_head,
                            &mut self.coarse_cache,
                            raw_dst,
                            out,
                            &mut self.plc_recovery_tail,
                            self.consecutive_plc_count,
                            self.last_pitch_lag,
                            self.last_pitch_frac,
                            last_l,
                            last_r,
                            self.xfade_lut,
                            self.xfade_stereo_lut,
                        )
                    }
                }
                #[cfg(target_arch = "aarch64")]
                {
                    if self.has_neon {
                        unsafe {
                            plc_step_neon(
                                hist,
                                self.hist_head,
                                &mut self.coarse_cache,
                                raw_dst,
                                out,
                                &mut self.plc_recovery_tail,
                                self.consecutive_plc_count,
                                self.last_pitch_lag,
                                self.last_pitch_frac,
                                last_l,
                                last_r,
                                self.xfade_lut,
                                self.xfade_stereo_lut,
                            )
                        }
                    } else {
                        plc_step_scalar(
                            hist,
                            self.hist_head,
                            &mut self.coarse_cache,
                            raw_dst,
                            out,
                            &mut self.plc_recovery_tail,
                            self.consecutive_plc_count,
                            self.last_pitch_lag,
                            self.last_pitch_frac,
                            last_l,
                            last_r,
                            self.xfade_lut,
                            self.xfade_stereo_lut,
                        )
                    }
                }
                #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                {
                    plc_step_scalar(
                        hist,
                        self.hist_head,
                        &mut self.coarse_cache,
                        raw_dst,
                        out,
                        &mut self.plc_recovery_tail,
                        self.consecutive_plc_count,
                        self.last_pitch_lag,
                        self.last_pitch_frac,
                        last_l,
                        last_r,
                        self.xfade_lut,
                        self.xfade_stereo_lut,
                    )
                }
            };
            if let Some((pitch_lag, pitch_frac)) = res {
                self.last_pitch_lag = Some(pitch_lag);
                self.last_pitch_frac = pitch_frac;
                self.hist_head += SUBFRAME_STEREO_SAMPLES;
                self.coarse_cache.dirty_mid_mask = ((self.coarse_cache.dirty_mid_mask << 1) | 1) & 0x3F;
                self.coarse_cache.dirty_side_mask = ((self.coarse_cache.dirty_side_mask << 1) | 1) & 0x3F;
                self.last_pop_was_fec = false;
                self.last_played = [
                    out[SUBFRAME_STEREO_SAMPLES - 2],
                    out[SUBFRAME_STEREO_SAMPLES - 1],
                ];
                return STATUS_EMPTY;
            }
        } else {
            let mut raw_plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let hist: &[f32; HISTORY_STEREO_SAMPLES] =
                (&self.history_buf[self.hist_head..self.hist_head + HISTORY_STEREO_SAMPLES])
                    .try_into()
                    .unwrap();
            let res = {
                #[cfg(target_arch = "x86_64")]
                {
                    if self.has_avx512f {
                        unsafe {
                            plc_step_avx512(
                                hist,
                                self.hist_head,
                                &mut self.coarse_cache,
                                &mut raw_plc,
                                out,
                                &mut self.plc_recovery_tail,
                                self.consecutive_plc_count,
                                self.last_pitch_lag,
                                self.last_pitch_frac,
                                last_l,
                                last_r,
                                self.xfade_lut,
                                self.xfade_stereo_lut,
                            )
                        }
                    } else if self.has_avx2_fma {
                        unsafe {
                            plc_step_avx2_fma(
                                hist,
                                self.hist_head,
                                &mut self.coarse_cache,
                                &mut raw_plc,
                                out,
                                &mut self.plc_recovery_tail,
                                self.consecutive_plc_count,
                                self.last_pitch_lag,
                                self.last_pitch_frac,
                                last_l,
                                last_r,
                                self.xfade_lut,
                                self.xfade_stereo_lut,
                            )
                        }
                    } else {
                        plc_step_scalar(
                            hist,
                            self.hist_head,
                            &mut self.coarse_cache,
                            &mut raw_plc,
                            out,
                            &mut self.plc_recovery_tail,
                            self.consecutive_plc_count,
                            self.last_pitch_lag,
                            self.last_pitch_frac,
                            last_l,
                            last_r,
                            self.xfade_lut,
                            self.xfade_stereo_lut,
                        )
                    }
                }
                #[cfg(target_arch = "aarch64")]
                {
                    if self.has_neon {
                        unsafe {
                            plc_step_neon(
                                hist,
                                self.hist_head,
                                &mut self.coarse_cache,
                                &mut raw_plc,
                                out,
                                &mut self.plc_recovery_tail,
                                self.consecutive_plc_count,
                                self.last_pitch_lag,
                                self.last_pitch_frac,
                                last_l,
                                last_r,
                                self.xfade_lut,
                                self.xfade_stereo_lut,
                            )
                        }
                    } else {
                        plc_step_scalar(
                            hist,
                            self.hist_head,
                            &mut self.coarse_cache,
                            &mut raw_plc,
                            out,
                            &mut self.plc_recovery_tail,
                            self.consecutive_plc_count,
                            self.last_pitch_lag,
                            self.last_pitch_frac,
                            last_l,
                            last_r,
                            self.xfade_lut,
                            self.xfade_stereo_lut,
                        )
                    }
                }
                #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                {
                    plc_step_scalar(
                        hist,
                        self.hist_head,
                        &mut self.coarse_cache,
                        &mut raw_plc,
                        out,
                        &mut self.plc_recovery_tail,
                        self.consecutive_plc_count,
                        self.last_pitch_lag,
                        self.last_pitch_frac,
                        last_l,
                        last_r,
                        self.xfade_lut,
                        self.xfade_stereo_lut,
                    )
                }
            };
            if let Some((pitch_lag, pitch_frac)) = res {
                self.last_pitch_lag = Some(pitch_lag);
                self.last_pitch_frac = pitch_frac;
                const KEEP: usize = HISTORY_STEREO_SAMPLES - SUBFRAME_STEREO_SAMPLES;
                let src_off = self.hist_head + SUBFRAME_STEREO_SAMPLES;
                #[cfg(target_arch = "x86_64")]
                if self.has_avx512f {
                    unsafe {
                        compact_history_1200_avx512(
                            self.history_buf.as_ptr().add(src_off),
                            self.history_buf.as_mut_ptr(),
                        );
                        fast_copy_240_avx512(raw_plc.as_ptr(), self.history_buf.as_mut_ptr().add(KEEP));
                    }
                } else {
                    self.history_buf.copy_within(src_off..src_off + KEEP, 0);
                    self.history_buf[KEEP..HISTORY_STEREO_SAMPLES].copy_from_slice(&raw_plc);
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    self.history_buf.copy_within(src_off..src_off + KEEP, 0);
                    self.history_buf[KEEP..HISTORY_STEREO_SAMPLES].copy_from_slice(&raw_plc);
                }
                // Skip 4x coarse_cache copy_within (3.6 KB); mark all 6 subframes dirty lazily.
                self.coarse_cache.dirty_mid_mask = 0x3F;
                self.coarse_cache.dirty_side_mask = 0x3F;
                self.hist_head = 0;
                self.last_pop_was_fec = false;
                self.last_played = [
                    out[SUBFRAME_STEREO_SAMPLES - 2],
                    out[SUBFRAME_STEREO_SAMPLES - 1],
                ];
                return STATUS_EMPTY;
            }
        }

        // Quiet fade-outs / between-song silence (<-56 dBFS): ramp cleanly to digital silence.
        for (i, &w) in CROSSFADE_32_COS_DOWN_LUT.iter().enumerate() {
            out[i * 2] = last_l * w;
            out[i * 2 + 1] = last_r * w;
        }
        out[CROSSFADE_FRAMES * 2..].fill(0.0);
        self.plc_recovery_tail.fill(0.0);
        self.last_pitch_lag = None;
        self.last_pop_was_fec = false;
        self.last_played = [
            out[SUBFRAME_STEREO_SAMPLES - 2],
            out[SUBFRAME_STEREO_SAMPLES - 1],
        ];
        self.append_to_history(out);
        STATUS_EMPTY
    }

    #[inline]
    pub fn consecutive_plc_count(&self) -> u32 {
        self.consecutive_plc_count
    }
}

impl Default for ZeroJitterSequencer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fec_sine_frame(subframe_index: u16) -> [f32; SUBFRAME_STEREO_SAMPLES] {
        let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let n = subframe_index as usize * SUBFRAME_FRAMES + i;
            let v = ((n as f32) * 2.0 * std::f32::consts::PI * 300.0 / 48_000.0).sin() * 0.5;
            frame[i * 2] = v;
            frame[i * 2 + 1] = v;
        }
        frame
    }

    fn fec_roundtrip(frame: &[f32; SUBFRAME_STEREO_SAMPLES]) -> [f32; SUBFRAME_STEREO_SAMPLES] {
        use crate::lpc_lossless::{
            decode_fec_subframe_to_f32, encode_fec_subframe, ADPCM_FEC_BYTES,
        };

        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for (dst, &s) in pcm_i16.iter_mut().zip(frame.iter()) {
            *dst = (s * 32767.0) as i16;
        }
        let mut fec_bytes = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm_i16, &mut fec_bytes);
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec_bytes, &mut decoded));
        decoded
    }

    #[test]
    fn test_wsola_plc_and_smooth_recovery_crossfade() {
        let mut seq = ZeroJitterSequencer::new();
        let mut sine_frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = ((i as f32) * 2.0 * std::f32::consts::PI * 400.0 / 48_000.0).sin() * 0.5;
            sine_frame[i * 2] = v;
            sine_frame[i * 2 + 1] = v;
        }

        // Prime history with 3 good frames
        for s in 0..3 {
            seq.push_primary(s, &sine_frame);
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        // Simulate burst loss at seq = 3 (invokes WSOLA PLC)
        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(3, &mut plc_out), STATUS_EMPTY);
        let energy: f32 = plc_out.iter().map(|x| x * x).sum();
        assert!(
            energy > 1.0,
            "WSOLA PLC must extrapolate non-zero harmonic energy"
        );

        // Recover at seq = 4 and verify smooth crossfade
        seq.push_primary(4, &sine_frame);
        let mut rec_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(4, &mut rec_out), STATUS_PRIMARY_LOSSLESS);
    }

    #[test]
    fn test_has_primary_skips_only_decoded_primary_slots() {
        let mut seq = ZeroJitterSequencer::new();
        let frame = [0.25f32; SUBFRAME_STEREO_SAMPLES];

        assert!(!seq.has_primary(7));
        assert!(seq.push_primary(7, &frame));
        assert!(seq.has_primary(7));
        assert!(!seq.has_primary(8));

        // A FEC-healed slot is not a primary copy: a late real packet may
        // still upgrade it.
        assert!(seq.try_heal_with_fec(9, &frame));
        assert!(!seq.has_primary(9));
        assert!(!seq.is_slot_missing(9));

        // Popping consumes the slot, so a duplicate arriving afterwards is
        // no longer considered decoded and would be rejected by the playhead.
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(7, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert!(!seq.has_primary(7));
    }

    #[test]
    fn test_plc_onset_continues_from_last_sample() {
        let mut seq = ZeroJitterSequencer::new();
        let mut prev_sample = 0.0f32;
        let mut last_sample = 0.0f32;

        // Use a continuous 300Hz sine across subframes so the pitch period
        // (160 frames) is well inside the WSOLA search range. Repeating one
        // 120-frame buffer would create artificial discontinuities.
        for s in 0..3u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * 2.0 * std::f32::consts::PI * 300.0 / 48_000.0).sin() * 0.5;
                frame[i * 2] = v;
                frame[i * 2 + 1] = v;
                prev_sample = last_sample;
                last_sample = v;
            }
            assert!(seq.push_primary(s, &frame));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(3, &mut plc_out), STATUS_EMPTY);

        // The old code multiplied the first extrapolated sample by 0.90,
        // producing a -1 dB step from the last real sample. With C1 onset
        // slope extrapolation, frame 0 advances by one sample slope from last_sample.
        let expected0 = (last_sample + (last_sample - prev_sample)).clamp(-1.0, 1.0);
        assert!(
            (plc_out[0] - expected0).abs() < 1e-4,
            "PLC onset stepped from {} (expected {}) to {}",
            last_sample,
            expected0,
            plc_out[0]
        );

        // The per-sample attenuation ramp must still reduce the frame energy.
        let start_energy: f32 = plc_out[..32].iter().map(|x| x * x).sum();
        let end_energy: f32 = plc_out[SUBFRAME_STEREO_SAMPLES - 32..]
            .iter()
            .map(|x| x * x)
            .sum();
        assert!(
            end_energy < start_energy,
            "PLC attenuation must ramp down across the subframe"
        );
    }

    #[test]
    fn test_plc_pitch_search_survives_anti_phase_stereo() {
        let mut seq = ZeroJitterSequencer::new();
        // 240 Hz => a 200-frame period, comfortably inside the 48..=240 search
        // range. L and R are exact opposites, so summing them before the
        // correlation cancels the signal to zero at every candidate lag.
        for n in 0..HISTORY_FRAMES {
            let v = ((n as f32) * 2.0 * std::f32::consts::PI * 240.0 / 48_000.0).sin() * 0.5;
            seq.history_mut()[n * 2] = v;
            seq.history_mut()[n * 2 + 1] = -v;
        }

        let (lag, _frac) = seq.find_best_pitch_period();
        println!("anti-phase pitch lag: {}", lag);
        assert!(
            (lag as i32 - 200).abs() <= 2,
            "anti-phase stereo chose lag {} ({} Hz), expected 200 frames",
            lag,
            48_000 / lag
        );
    }

    #[test]
    fn test_reset_discards_stale_slots_and_plc_history() {
        let mut seq = ZeroJitterSequencer::new();
        let stale = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        let fresh = [0.25f32; SUBFRAME_STEREO_SAMPLES];

        // Leave a decoded payload in slot 0 without consuming it.
        assert!(seq.push_primary(0, &stale));
        seq.reset();
        assert_eq!(seq.consecutive_plc_count(), 0);

        // History must be empty as well: a missing slot after reset produces
        // silence, not extrapolation from the previous stream.
        let mut plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(0, &mut plc), STATUS_EMPTY);
        assert!(plc.iter().all(|&s| s == 0.0));
        seq.reset();

        // A new stream reusing sequence 0 must be accepted, not rejected as
        // a duplicate of the stale payload.
        assert!(seq.push_primary(0, &fresh));
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(0, &mut out), STATUS_PRIMARY_LOSSLESS);
        // The first 32 frames fade in from silence on a fresh stream; the
        // steady-state sample must still be the exact primary value.
        assert_eq!(out[CROSSFADE_FRAMES * 2], 0.25);
    }

    #[test]
    fn test_fec_to_primary_splice_is_declicked() {
        use crate::lpc_lossless::{
            decode_fec_subframe_to_f32, encode_fec_subframe, ADPCM_FEC_BYTES,
        };

        fn sine_frame(subframe_index: u16) -> [f32; SUBFRAME_STEREO_SAMPLES] {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = subframe_index as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * 2.0 * std::f32::consts::PI * 300.0 / 48_000.0).sin() * 0.5;
                frame[i * 2] = v;
                frame[i * 2 + 1] = v;
            }
            frame
        }

        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let first = sine_frame(0);
        assert!(seq.push_primary(0, &first));
        assert_eq!(seq.pop_next(0, &mut out), STATUS_PRIMARY_LOSSLESS);

        // Reconstruct subframe 1 through the real IMA-ADPCM FEC codec. Its
        // accumulated error is what used to produce the codec-switch click.
        let second = sine_frame(1);
        let mut second_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for (dst, &s) in second_i16.iter_mut().zip(second.iter()) {
            *dst = (s * 32767.0) as i16;
        }
        let mut fec_bytes = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&second_i16, &mut fec_bytes);
        let mut fec_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec_bytes, &mut fec_f32));
        assert!(seq.try_heal_with_fec(1, &fec_f32));
        assert_eq!(seq.pop_next(1, &mut out), STATUS_HEALED_BY_FEC);
        let prev_fec_l = out[SUBFRAME_STEREO_SAMPLES - 4];
        let prev_fec_r = out[SUBFRAME_STEREO_SAMPLES - 3];
        let last_fec_l = out[SUBFRAME_STEREO_SAMPLES - 2];
        let last_fec_r = out[SUBFRAME_STEREO_SAMPLES - 1];
        let pred_l = (last_fec_l + (last_fec_l - prev_fec_l)).clamp(-1.0, 1.0);
        let pred_r = (last_fec_r + (last_fec_r - prev_fec_r)).clamp(-1.0, 1.0);

        // The following primary frame must start at the slope-predicted
        // continuation of the FEC frame, then converge to the bit-exact waveform.
        let third = sine_frame(2);
        assert!(seq.push_primary(2, &third));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert!(
            (out[0] - pred_l).abs() < 1e-6 && (out[1] - pred_r).abs() < 1e-6,
            "FEC->primary splice stepped from predicted ({pred_l}, {pred_r}) to ({}, {})",
            out[0],
            out[1]
        );
        for i in FEC_DECLICK_FRAMES..SUBFRAME_FRAMES {
            assert_eq!(out[i * 2], third[i * 2], "ramp leaked past frame {}", i);
            assert_eq!(out[i * 2 + 1], third[i * 2 + 1]);
        }

        // The correction is one-shot: the next primary frame is untouched.
        let fourth = sine_frame(3);
        assert!(seq.push_primary(3, &fourth));
        assert_eq!(seq.pop_next(3, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert_eq!(out[0], fourth[0]);
        assert_eq!(out[1], fourth[1]);
    }

    #[test]
    fn test_primary_to_fec_entry_is_declicked() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        for s in 0..2u16 {
            let frame = fec_sine_frame(s);
            assert!(seq.push_primary(s, &frame));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }
        let prev_l = out[SUBFRAME_STEREO_SAMPLES - 4];
        let prev_r = out[SUBFRAME_STEREO_SAMPLES - 3];
        let last_l = out[SUBFRAME_STEREO_SAMPLES - 2];
        let last_r = out[SUBFRAME_STEREO_SAMPLES - 1];
        let pred_l = (last_l + (last_l - prev_l)).clamp(-1.0, 1.0);
        let pred_r = (last_r + (last_r - prev_r)).clamp(-1.0, 1.0);

        let third = fec_sine_frame(2);
        let fec = fec_roundtrip(&third);
        assert!(seq.try_heal_with_fec(2, &fec));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_HEALED_BY_FEC);

        assert!(
            (out[0] - pred_l).abs() < 1e-6 && (out[1] - pred_r).abs() < 1e-6,
            "primary->FEC entry stepped from predicted ({pred_l}, {pred_r}) to ({}, {})",
            out[0],
            out[1]
        );
        // The splice must end before the bit-exact FEC waveform resumes.
        for i in FEC_DECLICK_FRAMES..SUBFRAME_FRAMES {
            assert_eq!(out[i * 2], fec[i * 2], "entry splice leaked past frame {i}");
            assert_eq!(out[i * 2 + 1], fec[i * 2 + 1]);
        }
    }

    #[test]
    fn test_fec_to_fec_boundary_is_declicked() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        for s in 0..2u16 {
            let frame = fec_sine_frame(s);
            assert!(seq.push_primary(s, &frame));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let second_fec = fec_roundtrip(&fec_sine_frame(2));
        assert!(seq.try_heal_with_fec(2, &second_fec));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_HEALED_BY_FEC);
        let prev_l = out[SUBFRAME_STEREO_SAMPLES - 4];
        let prev_r = out[SUBFRAME_STEREO_SAMPLES - 3];
        let last_l = out[SUBFRAME_STEREO_SAMPLES - 2];
        let last_r = out[SUBFRAME_STEREO_SAMPLES - 1];
        let pred_l = (last_l + (last_l - prev_l)).clamp(-1.0, 1.0);
        let pred_r = (last_r + (last_r - prev_r)).clamp(-1.0, 1.0);

        let third_fec = fec_roundtrip(&fec_sine_frame(3));
        assert!(seq.try_heal_with_fec(3, &third_fec));
        assert_eq!(seq.pop_next(3, &mut out), STATUS_HEALED_BY_FEC);
        assert!(
            (out[0] - pred_l).abs() < 1e-6 && (out[1] - pred_r).abs() < 1e-6,
            "FEC->FEC boundary stepped from predicted ({pred_l}, {pred_r}) to ({}, {})",
            out[0],
            out[1]
        );
    }

    #[test]
    fn test_fec_entry_splice_never_overshoots_full_scale_flip() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let hi = [0.95f32; SUBFRAME_STEREO_SAMPLES];

        for s in 0..2u16 {
            assert!(seq.push_primary(s, &hi));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        // A 2 kHz full-scale flip immediately after +0.95: additive splicing
        // would push the first samples toward +2.4 and slam the limiter.
        let mut flip = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = -((i as f32) * std::f32::consts::TAU * 2000.0 / 48_000.0).cos() * 0.95;
            flip[i * 2] = v;
            flip[i * 2 + 1] = v;
        }
        let fec = fec_roundtrip(&flip);
        assert!(seq.try_heal_with_fec(2, &fec));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_HEALED_BY_FEC);

        let peak = out.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            peak <= 1.0 + 1e-5,
            "convex FEC entry splice overshot input peak: {peak}"
        );
    }

    #[test]
    fn test_finalize_external_plc_clears_stale_wsola_tail() {
        let mut seq = ZeroJitterSequencer::new();
        let loud = [0.8f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(0, &loud));
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        seq.pop_next(0, &mut out);
        // Trigger WSOLA PLC -> consecutive_plc_count == 1, tail holds ~0.72
        seq.pop_next(1, &mut out);
        assert_eq!(seq.consecutive_plc_count(), 1);
        // CELT PLC takes over
        let mut celt_plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut celt_plc, true);
        assert_eq!(seq.consecutive_plc_count(), 0);
        // Subsequent silent real Opus frame must not inherit the old 0.72 WSOLA tail
        let mut real_silent = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut real_silent, false);
        assert!(real_silent[0].abs() < 1e-6);
    }

    #[test]
    fn test_wsola_plc_fades_to_silence_after_40ms() {
        let mut seq = ZeroJitterSequencer::new();
        for s in 0..3u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * 300.0 / 48_000.0).sin() * 0.5;
                frame[i * 2] = v;
                frame[i * 2 + 1] = v;
            }
            assert!(seq.push_primary(s, &frame));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for miss in 3..30u16 {
            assert_eq!(seq.pop_next(miss, &mut out), STATUS_EMPTY);
        }
        let tail_peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(tail_peak < 1e-6, "PLC must fade to silence after 60 ms, got {tail_peak}");
    }

    #[test]
    fn test_arm_declick_applies_raised_cosine_splice() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Establish steady +0.5 output history (pop two frames so the initial
        // fade-in on frame 0 is complete).
        let hi = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(0, &hi));
        assert_eq!(seq.pop_next(0, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert!(seq.push_primary(1, &hi));
        assert_eq!(seq.pop_next(1, &mut out), STATUS_PRIMARY_LOSSLESS);

        // Arm declick before a full-scale polarity flip (-0.5) such as a
        // Lossless <-> Opus lookahead jump.
        seq.arm_declick();
        let lo = [-0.5f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(2, &lo));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_PRIMARY_LOSSLESS);

        // Frame 0 starts exactly at the previous sample (+0.5) with zero jump.
        assert!((out[0] - 0.5).abs() < 1e-6, "frame 0 stepped to {}", out[0]);
        // Midpoint (frame 24) sits at 0.0 (halfway through raised cosine).
        assert!(out[24 * 2].abs() < 1e-5, "midpoint was {}", out[24 * 2]);
        // Monotonically decreasing across the 48-frame splice window.
        for i in 1..48 {
            assert!(
                out[i * 2] <= out[(i - 1) * 2] + 1e-6,
                "non-monotonic splice at frame {i}"
            );
        }
        // Unmodified from frame 48 onward.
        for i in 48..SUBFRAME_FRAMES {
            assert_eq!(out[i * 2], -0.5, "splice leaked past frame {i}");
        }
    }

    #[test]
    fn test_arm_declick_never_overshoots_on_ac_phase_flip() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Previous frame ends at +0.95.
        let prev = [0.95f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(0, &prev));
        assert_eq!(seq.pop_next(0, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert!(seq.push_primary(1, &prev));
        assert_eq!(seq.pop_next(1, &mut out), STATUS_PRIMARY_LOSSLESS);

        // Next frame starts at -0.95 then swings to +0.95 within 12 frames (a
        // 2 kHz full-scale tone). The old additive `out + dl * w` pushed peaks
        // to +2.45 and slammed the limiter; convex blending stays strictly <= 0.95.
        let mut ac = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = -((i as f32) * std::f32::consts::TAU * 2000.0 / 48_000.0).cos() * 0.95;
            ac[i * 2] = v;
            ac[i * 2 + 1] = v;
        }
        seq.arm_declick();
        assert!(seq.push_primary(2, &ac));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_PRIMARY_LOSSLESS);

        let peak = out.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            peak <= 0.95 + 1e-5,
            "convex declick overshot input peak: {peak}"
        );
    }

    #[test]
    fn test_wsola_plc_ramps_quiet_tails_to_silence() {
        let mut seq = ZeroJitterSequencer::new();
        let mut quiet_tail = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        // -60 dBFS (0.001) quiet fade-out / reverb tail.
        for i in 0..SUBFRAME_FRAMES {
            let v = ((i as f32) * std::f32::consts::TAU * 1000.0 / 48_000.0).sin() * 0.001;
            quiet_tail[i * 2] = v;
            quiet_tail[i * 2 + 1] = v;
        }
        for s in 0..3u16 {
            assert!(seq.push_primary(s, &quiet_tail));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(3, &mut plc_out), STATUS_EMPTY);
        // After the 32-frame raised-cosine ramp, trailing samples must be exact digital zero
        // with no 1 kHz pitch-loop oscillation.
        assert!(
            plc_out[CROSSFADE_FRAMES * 2..]
                .iter()
                .all(|&s| s == 0.0),
            "quiet-tail PLC leaked non-zero audio after ramp"
        );
    }

    #[test]
    fn test_wsola_plc_holds_steady_gain_at_480hz_and_tracks_100hz_bass() {
        // 480 Hz (lag = 100 <= 120) previously compounded 0.85^k down to ~0.16.
        let mut seq480 = ZeroJitterSequencer::new();
        for s in 0..4u16 {
            let mut f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * 480.0 / 48_000.0).sin() * 0.5;
                f[i * 2] = v;
                f[i * 2 + 1] = v;
            }
            assert!(seq480.push_primary(s, &f));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq480.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for miss in 4..16u16 {
            assert_eq!(seq480.pop_next(miss, &mut out), STATUS_EMPTY);
        }
        let peak_12 = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak_12 > 0.40, "480 Hz PLC collapsed to {peak_12}");

        // 100 Hz (lag = 480) across 6 primed frames (720-frame history) must not click.
        let mut seq100 = ZeroJitterSequencer::new();
        let mut prev = 0.0f32;
        for s in 0..6u16 {
            let mut f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * 100.0 / 48_000.0).sin() * 0.5;
                f[i * 2] = v;
                f[i * 2 + 1] = v;
            }
            assert!(seq100.push_primary(s, &f));
            assert_eq!(seq100.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
            prev = out[SUBFRAME_STEREO_SAMPLES - 2];
        }
        assert_eq!(seq100.pop_next(6, &mut out), STATUS_EMPTY);
        let mut max_step = 0.0f32;
        for i in 0..SUBFRAME_FRAMES {
            max_step = max_step.max((out[i * 2] - prev).abs());
            prev = out[i * 2];
        }
        assert!(max_step < 0.08, "100 Hz PLC onset clicked with step {max_step}");
    }

    #[test]
    fn test_finalize_external_wsola_to_celt_plc_crossfades_smoothly() {
        let mut seq = ZeroJitterSequencer::new();
        let loud = [0.6f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(0, &loud));
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(0, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert_eq!(seq.pop_next(1, &mut out), STATUS_EMPTY);
        assert_eq!(seq.consecutive_plc_count(), 1);
        let mut celt_plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut celt_plc, true);
        assert_eq!(seq.consecutive_plc_count(), 0);
        // Sample 0 must crossfade from active WSOLA tail rather than snapping to 0.0.
        assert!(celt_plc[0] > 0.4, "WSOLA->CELT PLC snapped to {}", celt_plc[0]);
    }

    #[test]
    fn test_finalize_external_celt_plc_fades_to_silence_and_declicks_recovery() {
        let mut seq = ZeroJitterSequencer::new();
        let mut prime = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut prime, false);
        for tick in 1..=26u32 {
            let mut plc = [0.5f32; SUBFRAME_STEREO_SAMPLES];
            seq.finalize_external_frame(&mut plc, true);
            if tick <= 16 {
                assert!((plc[0] - 0.5).abs() < 1e-6);
            } else if tick <= 24 {
                assert!(plc[SUBFRAME_STEREO_SAMPLES - 1] < plc[0]);
            } else {
                assert!(plc.iter().all(|&s| s == 0.0));
            }
        }
        let mut rec = [0.8f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut rec, false);
        assert!(rec[0].abs() < 0.05, "expected recovery declick splice from 0.0, got {}", rec[0]);
        assert!((rec[SUBFRAME_STEREO_SAMPLES - 1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn test_wsola_plc_high_melody_continuity_above_1khz() {
        // 1500 Hz -> exact 32-frame period (< SUBFRAME_FRAMES=120) tests dense HF
        // search [16..=96] + raised-cosine overlap-add crossfading; 1750 Hz (~27.43
        // frames) exercises parabolic sub-sample interpolation across non-integer lag.
        for (freq, expected_lag) in [(1500.0f32, Some(32i32)), (1750.0f32, None)] {
            let mut seq = ZeroJitterSequencer::new();
            let mut prev_sample = 0.0f32;
            for s in 0..6u16 {
                let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for i in 0..SUBFRAME_FRAMES {
                    let n = s as usize * SUBFRAME_FRAMES + i;
                    let v = ((n as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
                    frame[i * 2] = v;
                    frame[i * 2 + 1] = v;
                }
                assert!(seq.push_primary(s, &frame));
                let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
                prev_sample = out[SUBFRAME_STEREO_SAMPLES - 2];
            }

            let (lag, frac) = seq.find_best_pitch_period();
            assert!(
                lag < SUBFRAME_FRAMES,
                "freq={freq}: expected pitch_lag < SUBFRAME_FRAMES, got lag={lag} frac={frac}"
            );
            if let Some(exp) = expected_lag {
                assert!(
                    (lag as i32 - exp).abs() <= 1,
                    "freq={freq}: expected lag near {exp}, got lag={lag} frac={frac}"
                );
            }

            let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(6, &mut plc_out), STATUS_EMPTY);
            let energy: f32 = plc_out.iter().map(|x| x * x).sum();
            assert!(energy > 1.0, "freq={freq}: HF WSOLA PLC lost harmonic energy: {energy}");

            let max_theoretical_step = 0.5 * (std::f32::consts::TAU * freq / 48_000.0);
            let mut max_step = 0.0f32;
            for i in 0..SUBFRAME_FRAMES {
                max_step = max_step.max((plc_out[i * 2] - prev_sample).abs());
                prev_sample = plc_out[i * 2];
            }
            assert!(
                max_step < max_theoretical_step * 1.8,
                "freq={freq}: HF WSOLA PLC clicked with step {max_step} (ref slope step {max_theoretical_step})"
            );
        }
    }

    #[test]
    fn test_wsola_plc_preserves_minus_52_dbfs_soft_melody() {
        // -52 dBFS = 10^(-52/20) ~= 0.002512, which is above the 0.0015 mute floor
        // and must NOT be hard-muted to zero during short PLC gaps.
        let mut seq = ZeroJitterSequencer::new();
        let amp = 10.0f32.powf(-52.0 / 20.0);
        for s in 0..4u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * 400.0 / 48_000.0).sin() * amp;
                frame[i * 2] = v;
                frame[i * 2 + 1] = v;
            }
            assert!(seq.push_primary(s, &frame));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(4, &mut plc_out), STATUS_EMPTY);
        let tail_peak = plc_out[CROSSFADE_FRAMES * 2..]
            .iter()
            .fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            tail_peak > 0.0015,
            "-52 dBFS soft melody was muted during PLC (tail_peak={tail_peak})"
        );
    }

    #[test]
    fn test_sample_history_interp_handles_upper_edge_without_backward_clamp() {
        let mut seq = ZeroJitterSequencer::new();
        seq.history_mut()[(HISTORY_FRAMES - 2) * 2] = 0.0;
        seq.history_mut()[(HISTORY_FRAMES - 2) * 2 + 1] = 0.0;
        seq.history_mut()[(HISTORY_FRAMES - 1) * 2] = 1.0;
        seq.history_mut()[(HISTORY_FRAMES - 1) * 2 + 1] = -1.0;

        let (l_mid, r_mid) = seq.sample_history_interp((HISTORY_FRAMES - 2) as f32 + 0.4);
        assert!((l_mid - 0.4).abs() < 1e-4, "got l_mid={l_mid}");
        assert!((r_mid + 0.4).abs() < 1e-4, "got r_mid={r_mid}");

        let (l_end, r_end) = seq.sample_history_interp((HISTORY_FRAMES - 1) as f32 + 0.5);
        assert!((l_end - 1.0).abs() < 1e-5, "got l_end={l_end}");
        assert!((r_end + 1.0).abs() < 1e-5, "got r_end={r_end}");
    }

    #[test]
    fn test_arm_declick_uses_wsola_continuation_for_active_ac() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let freq = 400.0f32;
        for s in 0..4u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
                frame[i * 2] = v;
                frame[i * 2 + 1] = v;
            }
            assert!(seq.push_primary(s, &frame));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        // Arm declick before an inverted-phase jump on an active AC waveform:
        // sample 0..CROSSFADE_FRAMES crossfades from the predicted WSOLA continuation
        // rather than holding a flat DC sample for 48 frames.
        seq.arm_declick();
        let mut jumped = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let n = 4 * SUBFRAME_FRAMES + i;
            let v = -((n as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
            jumped[i * 2] = v;
            jumped[i * 2 + 1] = v;
        }
        assert!(seq.push_primary(4, &jumped));
        assert_eq!(seq.pop_next(4, &mut out), STATUS_PRIMARY_LOSSLESS);
        // Frame 4 must follow the 400 Hz slope rather than staying pinned at last_played.
        assert!(
            (out[4 * 2] - out[0]).abs() > 0.05,
            "AC declick held DC instead of WSOLA continuation"
        );
        assert_eq!(out[CROSSFADE_FRAMES * 2], jumped[CROSSFADE_FRAMES * 2]);
    }

    #[test]
    fn test_wsola_plc_subsample_pitch_snr() {
        let mut seq = ZeroJitterSequencer::new();
        let freq = 440.0f32; // Non-integer period (109.09 samples @ 48 kHz)
        let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        for s in 0u16..16 {
            for i in 0..SUBFRAME_FRAMES {
                let n = (s as usize) * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
                buf[i * 2] = v;
                buf[i * 2 + 1] = v;
            }
            assert!(seq.push_primary(s, &buf));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        // Measure pure WSOLA waveform continuation SNR (excluding PLC attenuation ramp).
        let (pitch_lag, frac) = seq.find_best_pitch_period();
        let mut sig_p = 0.0f64;
        let mut err_p = 0.0f64;
        let base_n = 16 * SUBFRAME_FRAMES;
        for i in 0..SUBFRAME_FRAMES {
            let (l, _) = seq.sample_wsola_at(pitch_lag, frac, i);
            let expected = (((base_n + i) as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
            let diff = (l - expected) as f64;
            sig_p += (expected as f64) * (expected as f64);
            err_p += diff * diff;
        }
        let snr_db = 10.0 * (sig_p / err_p.max(1e-12)).log10();
        assert!(
            snr_db > 45.0,
            "WSOLA sub-sample pitch SNR regressed: {snr_db:.1} dB (expected > 45 dB)"
        );
    }

    #[test]
    fn test_wsola_pitch_accuracy_and_consecutive_plc_stability() {
        for (freq, expected_period) in [(100.0f32, 480.0f32), (440.0f32, 48_000.0 / 440.0), (1500.0f32, 32.0f32)] {
            let mut seq = ZeroJitterSequencer::new();
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

            // Prime full 720-frame history (8 subframes = 960 frames)
            for s in 0u16..8 {
                for i in 0..SUBFRAME_FRAMES {
                    let n = (s as usize) * SUBFRAME_FRAMES + i;
                    let v = ((n as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
                    buf[i * 2] = v;
                    buf[i * 2 + 1] = v;
                }
                assert!(seq.push_primary(s, &buf));
                assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
            }

            let (lag, frac) = seq.find_best_pitch_period();
            let est_period = lag as f32 + frac;
            assert!(
                (est_period - expected_period).abs() <= 0.6,
                "freq={freq} Hz: estimated period {est_period:.2} (lag={lag}, frac={frac:.3}), expected {expected_period:.2}"
            );

            // Run 8 consecutive PLC ticks exercising cached ±4 refinement and verify
            // pitch lock stability, energy retention, and smooth transitions.
            let mut prev_l = out[SUBFRAME_STEREO_SAMPLES - 2];
            let max_step_ref = 0.5 * (std::f32::consts::TAU * freq / 48_000.0) * 2.0 + 0.02;
            for tick in 0u16..8 {
                assert_eq!(seq.pop_next(8 + tick, &mut out), STATUS_EMPTY);
                let cached = seq.last_pitch_lag.expect("cached pitch lag must be populated");
                assert!(
                    (cached as f32 - expected_period).abs() <= 2.0,
                    "freq={freq} Hz tick={tick}: cached lag drifted to {cached} (expected ~{expected_period:.1})"
                );
                let energy: f32 = out.iter().map(|x| x * x).sum();
                assert!(
                    energy > 1.0,
                    "freq={freq} Hz tick={tick}: consecutive PLC energy collapsed ({energy})"
                );
                for i in 0..SUBFRAME_FRAMES {
                    let step = (out[i * 2] - prev_l).abs();
                    assert!(
                        step < max_step_ref,
                        "freq={freq} Hz tick={tick} frame={i}: click step {step} > {max_step_ref}"
                    );
                    prev_l = out[i * 2];
                }
            }

            // Recovery clears cached pitch lag cleanly.
            assert!(seq.push_primary(16, &buf));
            assert_eq!(seq.pop_next(16, &mut out), STATUS_PRIMARY_LOSSLESS);
            assert_eq!(seq.last_pitch_lag, None);
        }
    }


    #[test]
    fn bh_w3_bug1_nan_inf_sanitized_across_primary_fec_and_external() {
        // Part A: push_primary -> WSOLA PLC -> clean primary recovery
        let mut seq = ZeroJitterSequencer::new();
        let mut poisoned = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        poisoned[238] = f32::INFINITY;
        poisoned[239] = f32::NAN;
        assert!(seq.push_primary(0, &poisoned));

        let mut out0 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(0, &mut out0), STATUS_PRIMARY_LOSSLESS);
        assert!(out0.iter().all(|s| s.is_finite()), "out0 must be finite");

        let mut plc1 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut plc2 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(1, &mut plc1), STATUS_EMPTY);
        assert_eq!(seq.pop_next(2, &mut plc2), STATUS_EMPTY);
        assert!(plc1.iter().all(|s| s.is_finite()), "plc1 must be finite");
        assert!(plc2.iter().all(|s| s.is_finite()), "plc2 must be finite");

        let clean = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(3, &clean));
        let mut out3 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(3, &mut out3), STATUS_PRIMARY_LOSSLESS);
        assert!(out3.iter().all(|s| s.is_finite()), "clean recovery out3 must be finite");
        assert!((out3[238] - 0.25).abs() < 1e-6);

        // Part B: try_heal_with_fec with non-finite samples
        let mut fec_poison = [0.15f32; SUBFRAME_STEREO_SAMPLES];
        fec_poison[0] = f32::NEG_INFINITY;
        fec_poison[239] = f32::NAN;
        assert!(seq.try_heal_with_fec(4, &fec_poison));
        let mut out4 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(4, &mut out4), STATUS_HEALED_BY_FEC);
        assert!(out4.iter().all(|s| s.is_finite()), "FEC output must be finite");

        // Part C: finalize_external_frame + arm_declick -> clean primary recovery
        let mut seq_ext = ZeroJitterSequencer::new();
        let mut ext = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        ext[238] = f32::NAN;
        ext[239] = f32::INFINITY;
        seq_ext.finalize_external_frame(&mut ext, false);
        assert!(ext.iter().all(|s| s.is_finite()), "finalized external frame must be finite");
        seq_ext.arm_declick();
        assert!(seq_ext.push_primary(1, &clean));
        let mut out_ext_rec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq_ext.pop_next(1, &mut out_ext_rec), STATUS_PRIMARY_LOSSLESS);
        assert!(
            out_ext_rec.iter().all(|s| s.is_finite()),
            "declick recovery after external frame must be finite"
        );
        assert!((out_ext_rec[238] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn bh_w3_bug4_no_double_declick_on_external_plc_gt16_plus_fec() {
        let mut seq = ZeroJitterSequencer::new();
        // Prime stream with one normal frame so initial `pending_fade_in` is cleared.
        let mut prime = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut prime, false);
        for _ in 0..26 {
            let mut ext = [0.5f32; SUBFRAME_STEREO_SAMPLES];
            seq.finalize_external_frame(&mut ext, true);
        }
        // Now consecutive_external_plc_count == 26 > 16 and last_played is exact 0.0.
        let fec = [0.8f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.try_heal_with_fec(1, &fec));
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(1, &mut out), STATUS_HEALED_BY_FEC);

        // Single 48-frame raised-cosine splice from last_played (~0.0) to 0.8:
        // At frame 4 (inside FEC_DECLICK_FRAMES = 8), double-splicing would
        // attenuate the sample a second time by the 8-frame FEC ramp.
        let alpha = 4.0f32 / 48.0f32;
        let w = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
        let expected_at_4 = 0.8 * (1.0 - w);
        assert!(
            (out[4 * 2] - expected_at_4).abs() < 1e-4,
            "frame 4 L was double-attenuated: got {}, expected {}",
            out[4 * 2],
            expected_at_4
        );
        assert!(
            (out[4 * 2 + 1] - expected_at_4).abs() < 1e-4,
            "frame 4 R was double-attenuated: got {}, expected {}",
            out[4 * 2 + 1],
            expected_at_4
        );
        assert!((out[48 * 2] - 0.8).abs() < 1e-6);
    }


    #[test]
    fn test_fec_boundary_splice_preserves_1khz_tone_slope() {
        // On a 1 kHz sine wave (48 samples/period), a primary <-> FEC boundary
        // with zero quantization error should not flatten the waveform into a
        // DC hold over FEC_DECLICK_FRAMES.
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let sine_1k = |subframe_idx: u16| -> [f32; SUBFRAME_STEREO_SAMPLES] {
            let mut f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = subframe_idx as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * 1000.0 / 48_000.0).sin() * 0.5;
                f[i * 2] = v;
                f[i * 2 + 1] = v;
            }
            f
        };

        // Prime two primary subframes so fade-in is finished and history is populated.
        for s in 0..2u16 {
            let f = sine_1k(s);
            assert!(seq.push_primary(s, &f));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }
        let prev_end = out[SUBFRAME_STEREO_SAMPLES - 2];
        let prev_prev = out[SUBFRAME_STEREO_SAMPLES - 4];
        let prev_slope = prev_end - prev_prev;

        // Feed exact 1 kHz continuation via FEC slot (simulating near-lossless LPC-RED / low-error FEC).
        let f2 = sine_1k(2);
        assert!(seq.try_heal_with_fec(2, &f2));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_HEALED_BY_FEC);

        // Compute max second-difference (curvature spike) across the boundary + splice window.
        // A pure 1 kHz sine at 0.5 amplitude has max |d2| = 0.5 * (2*pi*1000/48000)^2 ~= 0.00857.
        // A static-DC hold splice introduces a huge kink (|d2| > 0.06).
        let mut max_d2 = 0.0f32;
        let mut s_m2 = prev_prev;
        let mut s_m1 = prev_end;
        for i in 0..FEC_DECLICK_FRAMES + 2 {
            let s_0 = out[i * 2];
            let d2 = (s_0 - 2.0 * s_m1 + s_m2).abs();
            max_d2 = max_d2.max(d2);
            s_m2 = s_m1;
            s_m1 = s_0;
        }
        // Also verify slope at frame 1 is still pointing in the same direction as the 1 kHz wave.
        let spliced_slope_1 = out[2] - out[0];
        assert!(
            spliced_slope_1 * prev_slope > 0.0,
            "FEC splice flattened or reversed 1 kHz slope: prev_slope={prev_slope}, spliced_slope_1={spliced_slope_1}"
        );
        assert!(
            max_d2 < 0.035,
            "FEC splice created excessive second-difference kink on 1 kHz tone: max_d2={max_d2}"
        );
    }

    #[test]
    fn bug_proto_01_epoch_aware_push_primary_and_fec_reject_stale_and_clobber() {
        let mut seq = ZeroJitterSequencer::new();
        let primary_10 = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        let fec_266 = [-0.75f32; SUBFRAME_STEREO_SAMPLES];
        let primary_266 = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        let stale_10 = [-0.4f32; SUBFRAME_STEREO_SAMPLES];

        // Forward alias: slot 10 holds an unconsumed primary frame (seq 10).
        // FEC for seq 266 (10 + RING_SLOTS) shares the same ring slot and must
        // NOT downgrade or clobber live primary seq 10.
        assert!(seq.push_primary(10, &primary_10));
        assert!(
            !seq.try_heal_with_fec(10u16.wrapping_add(RING_SLOTS as u16), &fec_266),
            "FEC for aliased future epoch must not clobber unconsumed primary slot"
        );
        assert!(seq.has_primary(10));
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(10, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert!((out[SUBFRAME_STEREO_SAMPLES - 1] - 0.25).abs() < 1e-5);

        // Backward alias: slot 10 holds live primary seq 266.
        // A stale/delayed primary or FEC from older epoch seq 10 must be rejected.
        let seq_new = 10u16.wrapping_add(RING_SLOTS as u16);
        assert!(seq.push_primary(seq_new, &primary_266));
        assert!(
            !seq.push_primary(10, &stale_10),
            "stale primary from older epoch must not clobber newer primary"
        );
        assert!(
            !seq.try_heal_with_fec(10, &stale_10),
            "stale FEC from older epoch must not clobber newer primary"
        );
        assert!(seq.has_primary(seq_new));

        // Backward alias over u16 wraparound: live seq 220 vs stale seq 65500 (-256).
        let wrap_new = 220u16;
        let wrap_old = wrap_new.wrapping_sub(RING_SLOTS as u16);
        assert!(seq.try_heal_with_fec(wrap_new, &fec_266));
        assert!(
            !seq.push_primary(wrap_old, &stale_10),
            "stale pre-wrap primary must not clobber post-wrap FEC slot"
        );
        assert!(
            !seq.try_heal_with_fec(wrap_old, &stale_10),
            "stale pre-wrap FEC must not clobber post-wrap FEC slot"
        );
        assert!(!seq.is_slot_missing(wrap_new));

        // Forward primary upgrade across epochs (newer primary overwriting older unconsumed slot)
        // must still succeed.
        let newer_epoch = wrap_new.wrapping_add(RING_SLOTS as u16);
        assert!(seq.push_primary(newer_epoch, &primary_266));
        assert!(seq.has_primary(newer_epoch));
    }

    #[test]
    fn hyp_proto_01_clear_slot_bounds_busy_spin() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let seq = Arc::new(ZeroJitterSequencer::new());
        let target_seq = 42u16;
        let idx = (target_seq as usize) & RING_MASK;
        seq.slots[idx]
            .state
            .store(((target_seq as u32) << 16) | STATUS_BUSY, Ordering::Release);

        let seq_clone = Arc::clone(&seq);
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            seq_clone.clear_slot(target_seq);
            let _ = tx.send(());
        });

        let finished = rx.recv_timeout(Duration::from_millis(100)).is_ok();
        // Release BUSY so the worker thread can exit cleanly even on RED failure.
        seq.slots[idx].state.store(STATUS_EMPTY, Ordering::Release);
        let _ = handle.join();

        assert!(
            finished,
            "clear_slot spun indefinitely on a stuck STATUS_BUSY slot"
        );
    }

    #[test]
    fn test_wsola_simd_matches_scalar_parity() {
        let mut seq = ZeroJitterSequencer::new();
        for i in 0..HISTORY_FRAMES {
            let t = i as f32;
            seq.history_mut()[i * 2] = (t * 0.08).sin() * 0.5 + (t * 0.16).cos() * 0.2;
            seq.history_mut()[i * 2 + 1] = (t * 0.08 + 0.3).sin() * 0.45;
        }
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let tmpl: &[f32; CROSSFADE_FRAMES * 2] = seq.history_slice()
            [template_start * 2..(template_start + CROSSFADE_FRAMES) * 2]
            .try_into()
            .unwrap();
        let _ = tmpl;

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            for lag in [16usize, 47, 78, 120, 240, 512, 600] {
                let cand_start = template_start - lag;
                let cand: &[f32; CROSSFADE_FRAMES * 2] = seq.history_slice()
                    [cand_start * 2..(cand_start + CROSSFADE_FRAMES) * 2]
                    .try_into()
                    .unwrap();
                let s = eval_lag_direct_scalar(tmpl, cand);
                let v = unsafe { eval_lag_direct_avx2_fma(tmpl, cand) };
                assert!(
                    (s - v).abs() < 1e-4,
                    "eval_lag_direct SIMD/scalar mismatch at lag {lag}: scalar={s}, simd={v}"
                );
            }

            let mut top_s = [CoarseCand { lag: SUBFRAME_FRAMES, radius: 1, score: f32::MIN }; 5];
            let mut top_v = [CoarseCand { lag: SUBFRAME_FRAMES, radius: 1, score: f32::MIN }; 5];
            let len_s = seq.wsola_coarse_scan_scalar(&mut top_s);
            let len_v = unsafe { wsola_coarse_scan_avx2_fma(seq.history_slice(), &mut top_v) };
            assert_eq!(len_v, len_s, "coarse candidate count mismatch");
            for i in 0..len_s {
                assert_eq!(top_v[i].lag, top_s[i].lag, "coarse lag mismatch at idx {i}");
                assert!(
                    (top_v[i].score - top_s[i].score).abs() < 1e-4,
                    "coarse score mismatch at idx {i}: simd={}, scalar={}",
                    top_v[i].score,
                    top_s[i].score
                );
            }

            let peak_s = seq.history_slice().iter().fold(0.0f32, |m, x| m.max(x.abs()));
            let peak_v = unsafe { max_abs_f32_avx2(seq.history_slice()) };
            assert_eq!(peak_v.to_bits(), peak_s.to_bits());

            let (lag_s, frac_s) = seq.find_best_pitch_period_scalar();
            let (lag_v, frac_v) = unsafe { find_best_pitch_period_avx2_fma(seq.history_slice()) };
            assert_eq!(lag_v, lag_s, "find_best_pitch_period lag mismatch");
            assert!((frac_v - frac_s).abs() < 1e-4, "find_best_pitch_period frac mismatch");

            let (rlag_s, rfrac_s) = seq.refine_pitch_period_local_scalar(lag_s);
            let (rlag_v, rfrac_v) = unsafe { refine_pitch_period_local_avx2_fma(seq.history_slice(), lag_s) };
            assert_eq!(rlag_v, rlag_s, "refine_pitch_period_local lag mismatch");
            assert!((rfrac_v - rfrac_s).abs() < 1e-4, "refine_pitch_period_local frac mismatch");

            let mut dirty = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for (idx, v) in dirty.iter_mut().enumerate() {
                *v = match idx % 6 {
                    0 => f32::NAN,
                    1 => f32::INFINITY,
                    2 => f32::NEG_INFINITY,
                    3 => 2.5e6,
                    4 => -3.5e6,
                    _ => (idx as f32) * 0.01 - 1.0,
                };
            }
            let mut out_s = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut out_v = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for (d, &s) in out_s.iter_mut().zip(dirty.iter()) {
                *d = ZeroJitterSequencer::sanitize_sample(s);
            }
            unsafe { sanitize_copy_f32_avx2(&dirty, &mut out_v) };
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                assert_eq!(out_v[i].to_bits(), out_s[i].to_bits(), "sanitize_copy mismatch at {i}");
            }

            if std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512dq")
            {
                let mut top_512 = [CoarseCand { lag: SUBFRAME_FRAMES, radius: 1, score: f32::MIN }; 5];
                let len_512 = unsafe { wsola_coarse_scan_avx512(seq.history_slice(), &mut top_512) };
                assert_eq!(len_512, len_s, "avx512 coarse candidate count mismatch");
                for i in 0..len_s {
                    assert_eq!(top_512[i].lag, top_s[i].lag, "avx512 coarse lag mismatch at idx {i}");
                    assert!(
                        (top_512[i].score - top_s[i].score).abs() < 1e-4,
                        "avx512 coarse score mismatch at idx {i}: simd={}, scalar={}",
                        top_512[i].score,
                        top_s[i].score
                    );
                }

                let peak_512 = unsafe { max_abs_f32_avx512(seq.history_slice()) };
                assert_eq!(peak_512.to_bits(), peak_s.to_bits());

                let (lag_512, frac_512) = unsafe { find_best_pitch_period_avx512(seq.history_slice()) };
                assert_eq!(lag_512, lag_s, "avx512 find_best_pitch_period lag mismatch");
                assert!((frac_512 - frac_s).abs() < 1e-4, "avx512 find_best_pitch_period frac mismatch");

                let (rlag_512, rfrac_512) = unsafe { refine_pitch_period_local_avx512(seq.history_slice(), lag_s) };
                assert_eq!(rlag_512, rlag_s, "avx512 refine_pitch_period_local lag mismatch");
                assert!((rfrac_512 - rfrac_s).abs() < 1e-4, "avx512 refine_pitch_period_local frac mismatch");

                let mut out_512 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                unsafe { sanitize_copy_f32_avx512(&dirty, &mut out_512) };
                for i in 0..SUBFRAME_STEREO_SAMPLES {
                    assert_eq!(out_512[i].to_bits(), out_s[i].to_bits(), "avx512 sanitize_copy mismatch at {i}");
                }
            }
        }
    }

    #[test]
    fn test_arm_declick_ac_wsola_starts_continuously_from_last_played() {
        // Multi-tone non-periodic signal (similar to MusicLike) where WSOLA's
        // best lag match does not land on the exact amplitude of `last_played`.
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for s in 0..8u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((s as usize * SUBFRAME_FRAMES + i) as f32) / 48_000.0;
                let l = 0.25 * (std::f32::consts::TAU * 223.0 * t).sin()
                    + 0.18 * (std::f32::consts::TAU * 719.0 * t).cos()
                    + 0.12 * (std::f32::consts::TAU * 2111.0 * t).sin();
                let r = 0.22 * (std::f32::consts::TAU * 311.0 * t).cos()
                    + 0.16 * (std::f32::consts::TAU * 1031.0 * t).sin()
                    + 0.10 * (std::f32::consts::TAU * 3001.0 * t).cos();
                frame[i * 2] = l;
                frame[i * 2 + 1] = r;
            }
            assert!(seq.push_primary(s, &frame));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }
        let prev_l = out[SUBFRAME_STEREO_SAMPLES - 4];
        let prev_r = out[SUBFRAME_STEREO_SAMPLES - 3];
        let last_l = out[SUBFRAME_STEREO_SAMPLES - 2];
        let last_r = out[SUBFRAME_STEREO_SAMPLES - 1];
        let pred_l = (last_l + (last_l - prev_l)).clamp(-1.0, 1.0);
        let pred_r = (last_r + (last_r - prev_r)).clamp(-1.0, 1.0);

        seq.arm_declick();
        let mut next_frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((8 * SUBFRAME_FRAMES + i) as f32) / 48_000.0;
            next_frame[i * 2] = -0.35 * (std::f32::consts::TAU * 440.0 * t).sin();
            next_frame[i * 2 + 1] = 0.30 * (std::f32::consts::TAU * 550.0 * t).cos();
        }
        assert!(seq.push_primary(8, &next_frame));
        assert_eq!(seq.pop_next(8, &mut out), STATUS_PRIMARY_LOSSLESS);

        assert!(
            (out[0] - pred_l).abs() < 1e-4 && (out[1] - pred_r).abs() < 1e-4,
            "AC WSOLA declick stepped at frame 0: expected ({pred_l}, {pred_r}), got ({}, {})",
            out[0],
            out[1]
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn test_wsola_coarse_scan_nan_safe_fallback() {
        if !std::is_x86_feature_detected!("avx512f") {
            return;
        }
        let nan_hist = [f32::NAN; HISTORY_STEREO_SAMPLES];
        let mut top = [CoarseCand { lag: 0, radius: 0, score: 0.0 }; 5];
        let n = unsafe { wsola_coarse_scan_avx512(&nan_hist, &mut top) };
        assert_eq!(n, 5);
        for c in &top {
            assert!(
                (16..=600).contains(&c.lag),
                "NaN history produced out-of-range lag {}",
                c.lag
            );
            assert_eq!(c.score, f32::MIN);
        }
        // Also verify cached short/long scans on NaN history
        let mut cache = CoarseHistoryCache::new_boxed();
        cache.m2_mid.fill(f32::NAN);
        cache.m4_mid.fill(f32::NAN);
        let (z0, z1) = unsafe { wsola_coarse_scan_short_cached_avx512(cache.m2_mid.as_ptr()) };
        let [z2, z3, z4] = unsafe { wsola_coarse_scan_long_cached_avx512(cache.m4_mid.as_ptr()) };
        for c in [z0, z1, z2, z3, z4] {
            assert!((16..=600).contains(&c.lag), "cached NaN lag out of range: {}", c.lag);
            assert_eq!(c.score, f32::MIN);
        }
    }




    #[test]
    fn test_wsola_tick1_onset_slope_advances_from_last_played() {
        // Steep 1 kHz sine crossing zero at the subframe boundary (48 samples/period,
        // 120 samples/subframe = 2.5 periods -> ends right near zero-crossing with high slope).
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let freq = 1000.0f32;
        for s in 0..8u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = (s as usize) * SUBFRAME_FRAMES + i;
                let t = (n as f32) / 48_000.0;
                // L: sine with large slope at boundary; R: negative cosine/sine shifted
                frame[i * 2] = 0.5 * (std::f32::consts::TAU * freq * t).sin();
                frame[i * 2 + 1] = -0.4 * (std::f32::consts::TAU * freq * t + 0.3).sin();
            }
            assert!(seq.push_primary(s, &frame));
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let prev_l = out[SUBFRAME_STEREO_SAMPLES - 4];
        let prev_r = out[SUBFRAME_STEREO_SAMPLES - 3];
        let last_l = out[SUBFRAME_STEREO_SAMPLES - 2];
        let last_r = out[SUBFRAME_STEREO_SAMPLES - 1];
        let slope_l = last_l - prev_l;
        let slope_r = last_r - prev_r;
        assert!(slope_l.abs() > 0.04, "test requires steep L slope, got {slope_l}");
        assert!(slope_r.abs() > 0.03, "test requires steep R slope, got {slope_r}");

        // Trigger tick-1 WSOLA PLC onset by popping a missing sequence number.
        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(8, &mut plc_out), STATUS_EMPTY);

        let expected0_l = (last_l + slope_l).clamp(-1.0, 1.0);
        let expected0_r = (last_r + slope_r).clamp(-1.0, 1.0);
        assert!(
            (plc_out[0] - expected0_l).abs() < 1e-6 && (plc_out[1] - expected0_r).abs() < 1e-6,
            "tick-1 PLC onset repeated last_played instead of advancing by slope: expected ({expected0_l}, {expected0_r}), got ({}, {}) [last=({last_l}, {last_r}), slope=({slope_l}, {slope_r})]",
            plc_out[0],
            plc_out[1]
        );
        // Second derivative across the boundary must be ~0 (no 1-sample flat-spot click).
        let d2_l = (plc_out[0] - last_l) - (last_l - prev_l);
        let d2_r = (plc_out[1] - last_r) - (last_r - prev_r);
        assert!(
            d2_l.abs() < 1e-5 && d2_r.abs() < 1e-5,
            "boundary second derivative too large: d2_l={d2_l}, d2_r={d2_r}"
        );

        // Also directly verify AVX-512 fused and non-fused tick-1 onset helpers match scalar.
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx512f") {
            let mut raw_plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                raw_plc[i * 2] = 0.25 * ((i as f32) * 0.05).cos();
                raw_plc[i * 2 + 1] = -0.20 * ((i as f32) * 0.05).sin();
            }
            let orig_raw_plc = raw_plc;
            let tail = [0.0f32; CROSSFADE_FRAMES * 2];
            let mut avx_atten_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            unsafe {
                apply_plc_atten_and_xfade_avx512(
                    &mut raw_plc,
                    &mut avx_atten_out,
                    &tail,
                    1.0,
                    0.95,
                    true,
                    last_l,
                    last_r,
                    slope_l,
                    slope_r,
                );
            }
            let atten_step = (0.95f32 - 1.0f32) / ((SUBFRAME_FRAMES - 1) as f32);
            for i in 0..PLC_ONSET_SPLICE_FRAMES {
                let att = 1.0 + atten_step * (i as f32);
                let w_in = PLC_ONSET_COS_LUT[i];
                let pred_l = (last_l + slope_l * ((i + 1) as f32)).clamp(-1.0, 1.0);
                let pred_r = (last_r + slope_r * ((i + 1) as f32)).clamp(-1.0, 1.0);
                let ref_raw_l = pred_l * (1.0 - w_in) + orig_raw_plc[i * 2] * w_in;
                let ref_raw_r = pred_r * (1.0 - w_in) + orig_raw_plc[i * 2 + 1] * w_in;
                let ref_l = pred_l * (1.0 - w_in) + (orig_raw_plc[i * 2] * att) * w_in;
                let ref_r = pred_r * (1.0 - w_in) + (orig_raw_plc[i * 2 + 1] * att) * w_in;
                assert!(
                    (raw_plc[i * 2] - ref_raw_l).abs() < 1e-6
                        && (raw_plc[i * 2 + 1] - ref_raw_r).abs() < 1e-6,
                    "apply_plc_atten_and_xfade_avx512 raw_plc mismatch at frame {i}: got ({}, {}), expected ({ref_raw_l}, {ref_raw_r})",
                    raw_plc[i * 2],
                    raw_plc[i * 2 + 1]
                );
                assert!(
                    (avx_atten_out[i * 2] - ref_l).abs() < 1e-6
                        && (avx_atten_out[i * 2 + 1] - ref_r).abs() < 1e-6,
                    "apply_plc_atten_and_xfade_avx512 mismatch at frame {i}: got ({}, {}), expected ({ref_l}, {ref_r})",
                    avx_atten_out[i * 2],
                    avx_atten_out[i * 2 + 1]
                );
            }

            // Exercise synthesize_wsola_avx512 fused tick-1 path (pitch_lag >= SUBFRAME_FRAMES, safe_limit >= SUBFRAME_FRAMES).
            let mut hist = [0.0f32; HISTORY_STEREO_SAMPLES];
            for i in 0..HISTORY_FRAMES {
                let t = (i as f32) / 48_000.0;
                hist[i * 2] = 0.4 * (std::f32::consts::TAU * 300.0 * t).sin();
                hist[i * 2 + 1] = -0.3 * (std::f32::consts::TAU * 300.0 * t).cos();
            }
            let pitch_lag = 160usize;
            let base_start = HISTORY_FRAMES - pitch_lag - 1;
            let a1 = 0.25f32;
            let mut fused_raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut fused_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut fused_tail = [0.0f32; CROSSFADE_FRAMES * 2];
            let zero_row = [0.0f32; 16];
            let zero_stereo_row = [0.0f32; 32];
            unsafe {
                synthesize_wsola_avx512(
                    &hist,
                    &mut fused_raw,
                    &mut fused_out,
                    &mut fused_tail,
                    pitch_lag,
                    base_start,
                    a1,
                    false,
                    false,
                    pitch_lag,
                    &zero_row,
                    &zero_stereo_row,
                    base_start,
                    0.0,
                    1.0,
                    0.95,
                    true,
                    last_l,
                    last_r,
                    slope_l,
                    slope_r,
                );
            }
            for i in 0..PLC_ONSET_SPLICE_FRAMES {
                let att = 1.0 + atten_step * (i as f32);
                let w_in = PLC_ONSET_COS_LUT[i];
                let pred_l = (last_l + slope_l * ((i + 1) as f32)).clamp(-1.0, 1.0);
                let pred_r = (last_r + slope_r * ((i + 1) as f32)).clamp(-1.0, 1.0);
                let p = (base_start + i) * 2;
                let orig_raw_l = hist[p] + (hist[p + 2] - hist[p]) * a1;
                let orig_raw_r = hist[p + 1] + (hist[p + 3] - hist[p + 1]) * a1;
                let ref_raw_l = pred_l * (1.0 - w_in) + orig_raw_l * w_in;
                let ref_raw_r = pred_r * (1.0 - w_in) + orig_raw_r * w_in;
                let ref_l = pred_l * (1.0 - w_in) + (orig_raw_l * att) * w_in;
                let ref_r = pred_r * (1.0 - w_in) + (orig_raw_r * att) * w_in;
                assert!(
                    (fused_raw[i * 2] - ref_raw_l).abs() < 1e-6
                        && (fused_raw[i * 2 + 1] - ref_raw_r).abs() < 1e-6,
                    "synthesize_wsola_avx512 fused raw mismatch at frame {i}: got ({}, {}), expected ({ref_raw_l}, {ref_raw_r})",
                    fused_raw[i * 2],
                    fused_raw[i * 2 + 1]
                );
                assert!(
                    (fused_out[i * 2] - ref_l).abs() < 1e-6
                        && (fused_out[i * 2 + 1] - ref_r).abs() < 1e-6,
                    "synthesize_wsola_avx512 fused mismatch at frame {i}: got ({}, {}), expected ({ref_l}, {ref_r})",
                    fused_out[i * 2],
                    fused_out[i * 2 + 1]
                );
            }
        }
    }

    #[test]
    fn test_wsola_tick1_history_onset_splice_prevents_tick3_click() {
        let mut seq = ZeroJitterSequencer::new();

        // Feed 8 subframes (960 frames) of a 272-sample periodic carrier (176.47 Hz) plus a smooth
        // 20-sample transient dip at the end of subframe 7 so pitch detection locks near ~272 while
        // R[-1] and R[-272] differ by > 0.40.
        for seq_num in 0u16..8 {
            let mut sub = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for f in 0..SUBFRAME_FRAMES {
                let n = (seq_num as usize) * SUBFRAME_FRAMES + f;
                let t = (n as f32) / 48_000.0;
                let dip = if n >= 940 {
                    let u = ((n - 940) as f32) / 19.0;
                    -0.45 * 0.5 * (1.0 - (std::f32::consts::PI * u).cos())
                } else {
                    0.0
                };
                sub[f * 2] = 0.40 * (std::f32::consts::TAU * (48_000.0 / 272.0) * t).cos() + dip;
                sub[f * 2 + 1] =
                    0.40 * (std::f32::consts::TAU * (48_000.0 / 272.0) * t + 0.3).cos() + dip;
            }
            assert!(seq.push_primary(seq_num, &sub));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(seq_num, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        // Pop 4 consecutive PLC subframes (480 samples > pitch_lag) so tick 3 reads directly across
        // the history_buf boundary between last real sample R[-1] and tick-1 raw[0].
        let mut burst = Vec::with_capacity(4 * SUBFRAME_STEREO_SAMPLES);
        for k in 0u16..4 {
            let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(8 + k, &mut plc_out), STATUS_EMPTY);
            burst.extend_from_slice(&plc_out);
        }

        // Before the tick-1 history onset splice fix, tick 3 exhibited a d2 spike > 0.46 at the
        // +pitch_lag wrap across history_buf. After the fix, d2 remains smooth (< 0.12).
        let mut max_d2_l = 0.0f32;
        let mut max_d2_r = 0.0f32;
        let mut max_idx = 0usize;
        let total_frames = burst.len() / 2;
        for f in SUBFRAME_FRAMES..(total_frames - 1) {
            let d2_l =
                ((burst[(f + 1) * 2] - burst[f * 2]) - (burst[f * 2] - burst[(f - 1) * 2])).abs();
            let d2_r = ((burst[(f + 1) * 2 + 1] - burst[f * 2 + 1])
                - (burst[f * 2 + 1] - burst[(f - 1) * 2 + 1]))
                .abs();
            if d2_l > max_d2_l {
                max_d2_l = d2_l;
                max_idx = f;
            }
            if d2_r > max_d2_r {
                max_d2_r = d2_r;
                if d2_r >= max_d2_l {
                    max_idx = f;
                }
            }
        }
        assert!(
            max_d2_l < 0.12 && max_d2_r < 0.12,
            "multi-tick WSOLA PLC history boundary click detected at frame {max_idx}: max_d2_l={max_d2_l:.5}, max_d2_r={max_d2_r:.5}"
        );
    }


    #[test]
    #[ignore]
    fn bench_wsola_plc_backends() {
        use std::hint::black_box;
        use std::time::Instant;

        fn prime_seq(freq: f32, avx512: bool, avx2: bool, neon: bool) -> ZeroJitterSequencer {
            let mut seq = ZeroJitterSequencer::new();
            #[cfg(target_arch = "x86_64")]
            {
                seq.has_avx512f = avx512 && std::arch::is_x86_feature_detected!("avx512f");
                seq.has_avx2_fma = avx2
                    && std::arch::is_x86_feature_detected!("avx2")
                    && std::arch::is_x86_feature_detected!("fma");
            }
            #[cfg(target_arch = "aarch64")]
            {
                seq.has_neon = neon && std::arch::is_aarch64_feature_detected!("neon");
            }
            let _ = (avx512, avx2, neon);
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for s in 0u16..8 {
                for i in 0..SUBFRAME_FRAMES {
                    let n = (s as usize) * SUBFRAME_FRAMES + i;
                    let t = (n as f32) / 48_000.0;
                    buf[i * 2] = 0.45 * (std::f32::consts::TAU * freq * t).sin()
                        + 0.12 * (std::f32::consts::TAU * freq * 2.0 * t).cos();
                    buf[i * 2 + 1] = 0.42 * (std::f32::consts::TAU * freq * t + 0.25).sin()
                        + 0.10 * (std::f32::consts::TAU * freq * 2.0 * t).sin();
                }
                seq.push_primary(s, &buf);
                seq.pop_next(s, &mut out);
            }
            seq
        }

        fn measure_backend(name: &str, avx512: bool, avx2: bool, neon: bool) {
            let freqs = [1500.0f32, 440.0, 300.0, 100.0];
            let iters_t1 = 4000usize;
            let iters_burst = 2000usize;
            let mut t1_runs = [0.0f64; 3];
            let mut burst_runs = [0.0f64; 3];
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

            for run in 0..3 {
                let mut seqs: Vec<ZeroJitterSequencer> =
                    freqs.iter().map(|&f| prime_seq(f, avx512, avx2, neon)).collect();
                let saved_heads: Vec<usize> = seqs.iter().map(|s| s.hist_head).collect();
                let saved_last: Vec<[f32; 2]> = seqs.iter().map(|s| s.last_played).collect();

                // Tick-1 benchmark (clean cache after real packets)
                let t0 = Instant::now();
                let mut acc = 0.0f32;
                for it in 0..iters_t1 {
                    let idx = it & 3;
                    let s = &mut seqs[idx];
                    s.hist_head = saved_heads[idx];
                    s.last_played = saved_last[idx];
                    s.consecutive_plc_count = 0;
                    s.last_pitch_lag = None;
                    s.coarse_cache.dirty_mid_mask = 0x3F;
                    s.coarse_cache.dirty_side_mask = 0x3F;
                    s.pop_next(1000u16.wrapping_add(it as u16), black_box(&mut out));
                    acc += out[0];
                }
                let dt_t1 = t0.elapsed().as_nanos() as f64 / (iters_t1 as f64);
                black_box(acc);
                t1_runs[run] = dt_t1;

                // 4-tick burst benchmark (1 tick-1 + 3 consecutive PLC ticks, averaged per tick)
                let t1 = Instant::now();
                let mut acc_b = 0.0f32;
                for it in 0..iters_burst {
                    let idx = it & 3;
                    let s = &mut seqs[idx];
                    s.hist_head = saved_heads[idx];
                    s.last_played = saved_last[idx];
                    s.consecutive_plc_count = 0;
                    s.last_pitch_lag = None;
                    s.coarse_cache.dirty_mid_mask = 0x3F;
                    s.coarse_cache.dirty_side_mask = 0x3F;
                    for k in 0..4u16 {
                        s.pop_next(2000u16.wrapping_add((it * 4) as u16 + k), black_box(&mut out));
                        acc_b += out[0];
                    }
                }
                let dt_b = t1.elapsed().as_nanos() as f64 / ((iters_burst * 4) as f64);
                black_box(acc_b);
                burst_runs[run] = dt_b;
            }
            t1_runs.sort_by(|a, b| a.total_cmp(b));
            burst_runs.sort_by(|a, b| a.total_cmp(b));
            println!(
                "BENCH_WSOLA backend={name:<8} tick1_med={:.1}ns (runs={:.1},{:.1},{:.1}) burst4_per_tick_med={:.1}ns (runs={:.1},{:.1},{:.1})",
                t1_runs[1], t1_runs[0], t1_runs[1], t1_runs[2],
                burst_runs[1], burst_runs[0], burst_runs[1], burst_runs[2]
            );
        }

        measure_backend("scalar", false, false, false);
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            measure_backend("neon", false, false, true);
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            measure_backend("avx2_fma", false, true, false);
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx512f") {
            measure_backend("avx512f", true, true, false);
        }
    }

    #[test]
    #[ignore]
    fn bench_append_to_history_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut seq = ZeroJitterSequencer::new();
        let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (i, slot) in frame.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.13).sin() * 0.5;
        }
        const TRIALS: usize = 21;
        const ITERS: usize = 10_000;
        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                seq.append_to_history(black_box(&frame));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(seq.hist_head);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[BENCH R2] ZeroJitterSequencer::append_to_history median = {:.1} ns/sf",
            samples[TRIALS / 2]
        );
    }

    #[test]
    fn test_wsola_lazy_history_bit_exact_across_compaction() {
        // Push 40 real subframes (crossing the 32-subframe compaction boundary),
        // then trigger 4 consecutive WSOLA PLC ticks across all pitch zones and anti-phase stereo,
        // verifying AVX-512 / AVX2+FMA / scalar produce matching PLC output with lazy dirty refresh.
        for &(freq, r_sign) in &[(1500.0f32, 1.0f32), (440.0, 1.0), (100.0, 1.0), (440.0, -1.0)] {
            let run_case = |use_512: bool, use_avx2: bool| -> Vec<[f32; SUBFRAME_STEREO_SAMPLES]> {
                let _ = (use_512, use_avx2);
                let mut seq = ZeroJitterSequencer::new();
                #[cfg(target_arch = "x86_64")]
                {
                    seq.has_avx512f = use_512;
                    seq.has_avx2_fma = use_avx2;
                }
                let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for s in 0..40u16 {
                    let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    for i in 0..SUBFRAME_FRAMES {
                        let n = (s as usize) * SUBFRAME_FRAMES + i;
                        let t = (n as f32) / 48_000.0;
                        let v = 0.45 * (std::f32::consts::TAU * freq * t).sin()
                            + 0.12 * (std::f32::consts::TAU * freq * 2.0 * t).cos();
                        buf[i * 2] = v;
                        buf[i * 2 + 1] = v * r_sign;
                    }
                    seq.push_primary(s, &buf);
                    seq.pop_next(s, &mut out);
                }
                assert_eq!(seq.coarse_cache.dirty_mid_mask, 0x3F);
                assert_eq!(seq.coarse_cache.dirty_side_mask, 0x3F);

                let mut plc_outs = Vec::new();
                for k in 0..4u16 {
                    let mut plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let st = seq.pop_next(40 + k, &mut plc);
                    assert_eq!(st, STATUS_EMPTY);
                    plc_outs.push(plc);
                }
                plc_outs
            };

            let ref_out = run_case(false, false);
            let _ = &ref_out;
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                let a2_out = run_case(false, true);
                for (tick, (a, b)) in ref_out.iter().zip(a2_out.iter()).enumerate() {
                    for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
                        assert!(
                            (x - y).abs() <= 1.0e-5,
                            "WSOLA lazy cache AVX2 mismatch (freq={freq}, r_sign={r_sign}, tick={tick}, i={i}): {x} vs {y}"
                        );
                    }
                }
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx512f") {
                let a512_out = run_case(true, true);
                for (tick, (a, b)) in ref_out.iter().zip(a512_out.iter()).enumerate() {
                    for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
                        assert!(
                            (x - y).abs() <= 1.0e-5,
                            "WSOLA lazy cache AVX-512 mismatch (freq={freq}, r_sign={r_sign}, tick={tick}, i={i}): {x} vs {y}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_c9_wsola_plc_backend_parity_and_onset_splice() {
        let regimes: &[(f32, f32)] = &[
            (1500.0, 1.0), // Zone 0 (lag ~32)
            (440.0, 1.0),  // Zone 1 (lag ~109)
            (300.0, 1.0),  // Zone 2 (lag ~160)
            (100.0, 1.0),  // Zone 4 (lag ~480)
            (440.0, -1.0), // Anti-phase stereo (Side channel)
        ];

        for &(freq, r_sign) in regimes {
            let make_seq = |use_512: bool, use_avx2: bool, use_neon: bool| {
                let _ = (use_512, use_avx2, use_neon);
                let mut seq = ZeroJitterSequencer::new();
                #[cfg(target_arch = "x86_64")]
                {
                    seq.has_avx512f = use_512;
                    seq.has_avx2_fma = use_avx2;
                }
                #[cfg(target_arch = "aarch64")]
                {
                    seq.has_neon = use_neon;
                }
                let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for s in 0..8u16 {
                    let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    for i in 0..SUBFRAME_FRAMES {
                        let t = (s as usize * SUBFRAME_FRAMES + i) as f32 / 48_000.0;
                        let v = 0.5 * (2.0 * std::f32::consts::PI * freq * t).sin();
                        frame[i * 2] = v;
                        frame[i * 2 + 1] = v * r_sign;
                    }
                    seq.push_primary(s, &frame);
                    seq.pop_next(s, &mut out);
                }
                seq
            };

            let mut s_scalar = make_seq(false, false, false);
            let mut out_s = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
            for (tick, slot) in out_s.iter_mut().enumerate() {
                s_scalar.pop_next(8 + tick as u16, slot);
            }

            #[cfg(target_arch = "aarch64")]
            if std::arch::is_aarch64_feature_detected!("neon") {
                let mut s_neon = make_seq(false, false, true);
                let mut out_n = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
                for (tick, slot) in out_n.iter_mut().enumerate() {
                    s_neon.pop_next(8 + tick as u16, slot);
                }
                assert_eq!(s_neon.last_pitch_lag, s_scalar.last_pitch_lag, "NEON vs scalar lag mismatch at {freq}Hz");
                for tick in 0..4usize {
                    let max_diff = out_n[tick]
                        .iter()
                        .zip(out_s[tick].iter())
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0f32, f32::max);
                    assert!(max_diff < 1e-3, "NEON vs scalar diff {max_diff} at {freq}Hz tick {}", tick + 1);
                }
            }

            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
                let mut s_avx2 = make_seq(false, true, false);
                let mut out_a = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
                for (tick, slot) in out_a.iter_mut().enumerate() {
                    s_avx2.pop_next(8 + tick as u16, slot);
                }
                assert_eq!(s_avx2.last_pitch_lag, s_scalar.last_pitch_lag, "AVX2 vs scalar lag mismatch at {freq}Hz");
                for tick in 0..4usize {
                    let max_diff = out_a[tick]
                        .iter()
                        .zip(out_s[tick].iter())
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0f32, f32::max);
                    assert!(max_diff < 1e-3, "AVX2 vs scalar diff {max_diff} at {freq}Hz tick {}", tick + 1);
                }
            }

            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx512f") {
                let mut s_512 = make_seq(true, true, false);
                let mut out_5 = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
                for (tick, slot) in out_5.iter_mut().enumerate() {
                    s_512.pop_next(8 + tick as u16, slot);
                }
                assert_eq!(s_512.last_pitch_lag, s_scalar.last_pitch_lag, "AVX512 vs scalar lag mismatch at {freq}Hz");
                for tick in 0..4usize {
                    let max_diff = out_5[tick]
                        .iter()
                        .zip(out_s[tick].iter())
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0f32, f32::max);
                    assert!(max_diff < 1e-3, "AVX512 vs scalar diff {max_diff} at {freq}Hz tick {}", tick + 1);
                }
            }
        }
    }

    #[test]
    fn test_c9_wsola_cached_nan_safe_and_tick1_history_splice_all_backends() {
        // 1. NaN safety in cached coarse scans (scalar + AVX2+FMA + NEON)
        let m2_nan = [f32::NAN; M2_HISTORY_LEN];
        let m4_nan = [f32::NAN; M4_HISTORY_LEN];
        let (z0, z1) = wsola_coarse_scan_short_cached_scalar(&m2_nan);
        assert!((16..=600).contains(&z0.lag) && (16..=600).contains(&z1.lag));
        let longs = wsola_coarse_scan_long_cached_scalar(&m4_nan);
        for c in longs {
            assert!((16..=600).contains(&c.lag));
        }
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            let (nz0, nz1) = unsafe { wsola_coarse_scan_short_cached_neon(m2_nan.as_ptr()) };
            assert!((16..=600).contains(&nz0.lag) && (16..=600).contains(&nz1.lag));
            let nlongs = unsafe { wsola_coarse_scan_long_cached_neon(m4_nan.as_ptr()) };
            for c in nlongs {
                assert!((16..=600).contains(&c.lag));
            }
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
            let (az0, az1) = unsafe { wsola_coarse_scan_short_cached_avx2_fma(m2_nan.as_ptr()) };
            assert!((16..=600).contains(&az0.lag) && (16..=600).contains(&az1.lag));
            let alongs = unsafe { wsola_coarse_scan_long_cached_avx2_fma(m4_nan.as_ptr()) };
            for c in alongs {
                assert!((16..=600).contains(&c.lag));
            }
        }

        // 2. Tick-1 onset slope AND tick-1 history onset splice (no tick-3 discontinuity) across all backends
        #[allow(unused_mut)]
        let mut backends: Vec<(&str, bool, bool, bool)> = vec![("scalar", false, false, false)];
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            backends.push(("neon", false, false, true));
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
            backends.push(("avx2_fma", false, true, false));
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx512f") {
            backends.push(("avx512f", true, true, false));
        }

        for (name, use_512, use_avx2, use_neon) in backends {
            let mut seq = ZeroJitterSequencer::new();
            #[cfg(target_arch = "x86_64")]
            {
                seq.has_avx512f = use_512;
                seq.has_avx2_fma = use_avx2;
            }
            #[cfg(target_arch = "aarch64")]
            {
                seq.has_neon = use_neon;
            }
            let _ = (use_512, use_avx2, use_neon);
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for s in 0..8u16 {
                let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for i in 0..SUBFRAME_FRAMES {
                    let g = s as usize * SUBFRAME_FRAMES + i;
                    // Phase-shifted 440Hz + transient ramp at boundary to exercise tick-1 onset splice.
                    let t = g as f32 / 48_000.0;
                    let v = 0.6 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
                    frame[i * 2] = v;
                    frame[i * 2 + 1] = v;
                }
                seq.push_primary(s, &frame);
                seq.pop_next(s, &mut out);
            }
            let prev_l = out[SUBFRAME_STEREO_SAMPLES - 4];
            let last_l = out[SUBFRAME_STEREO_SAMPLES - 2];
            let expected_pred = (last_l + (last_l - prev_l)).clamp(-1.0, 1.0);

            // Tick 1 PLC: sample 0 must equal slope-predicted sample (w_in = 0.0) in BOTH out and history!
            seq.pop_next(8, &mut out);
            assert!(
                (out[0] - expected_pred).abs() < 1e-5,
                "{name}: tick-1 out[0] {} != expected slope pred {}",
                out[0],
                expected_pred
            );
            let hist_tick1_s0 = seq.history_slice()[(HISTORY_FRAMES - SUBFRAME_FRAMES) * 2];
            assert!(
                (hist_tick1_s0 - expected_pred).abs() < 1e-5,
                "{name}: tick-1 history onset splice missing ({} != {})",
                hist_tick1_s0,
                expected_pred
            );
        }
    }

    #[test]
    fn c10_q1_finalize_external_plc_runs_declick_when_armed() {
        let mut seq = ZeroJitterSequencer::new();
        let mut prime = [0.6f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut prime, false);
        seq.arm_declick();
        let mut plc = [-0.6f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut plc, true);
        assert!(
            (plc[0] - 0.6).abs() < 0.05,
            "Q1: armed declick was skipped on is_plc=true (plc[0]={})",
            plc[0]
        );
        assert!((plc[SUBFRAME_STEREO_SAMPLES - 2] + 0.6).abs() < 1e-5);
    }

    #[test]
    fn c10_q2_short_external_plc_recovery_splices_large_jump() {
        let mut seq = ZeroJitterSequencer::new();
        let mut prime = [0.5f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut prime, false);
        for _ in 0..3 {
            let mut plc = [0.5f32; SUBFRAME_STEREO_SAMPLES];
            seq.finalize_external_frame(&mut plc, true);
        }
        let mut rec = [-0.5f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut rec, false);
        let step0 = (rec[0] - 0.5).abs();
        assert!(
            step0 < 0.05,
            "Q2: short external PLC recovery left raw jump at sample 0: step0={step0}"
        );
        assert!((rec[SUBFRAME_STEREO_SAMPLES - 2] + 0.5).abs() < 1e-5);
    }

    #[test]
    fn t03_post_plc_recovery_splices_delayed_intra_frame_seam() {
        let mut seq = ZeroJitterSequencer::new();
        let mut prime = [-0.4f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut prime, false);
        for _ in 0..3 {
            let mut plc = [-0.4f32; SUBFRAME_STEREO_SAMPLES];
            seq.finalize_external_frame(&mut plc, true);
        }
        // Recovery subframe 0 is continuous; subframe 1 carries a delayed intra-frame
        // CELT/MDCT seam jump at k=11 (matching wifi_track_switch_short_gap).
        let mut rec0 = [-0.4f32; SUBFRAME_STEREO_SAMPLES];
        seq.finalize_external_frame(&mut rec0, false);

        let mut rec1 = [-0.4f32; SUBFRAME_STEREO_SAMPLES];
        for i in 11..SUBFRAME_FRAMES {
            rec1[i * 2] = 0.02;
            rec1[i * 2 + 1] = -0.01;
        }
        seq.finalize_external_frame(&mut rec1, false);
        let mut max_d2 = 0.0f32;
        for i in 2..SUBFRAME_FRAMES {
            let dl = (rec1[i * 2] - 2.0 * rec1[(i - 1) * 2] + rec1[(i - 2) * 2]).abs();
            let dr = (rec1[i * 2 + 1] - 2.0 * rec1[(i - 1) * 2 + 1] + rec1[(i - 2) * 2 + 1]).abs();
            max_d2 = max_d2.max(dl.max(dr));
        }
        assert!(
            max_d2 < 0.02,
            "T-03: delayed post-PLC intra-frame seam was not spliced smoothly: max_d2={max_d2}"
        );
        assert!((rec1[SUBFRAME_STEREO_SAMPLES - 2] - 0.02).abs() < 1e-5);

        // Once the guard window expires, normal clean frames with sharp transients
        // must pass through untouched.
        for _ in 0..3 {
            let mut clean = [0.02f32; SUBFRAME_STEREO_SAMPLES];
            seq.finalize_external_frame(&mut clean, false);
        }
        let mut transient = [0.02f32; SUBFRAME_STEREO_SAMPLES];
        for i in 11..SUBFRAME_FRAMES {
            transient[i * 2] = 0.6;
            transient[i * 2 + 1] = 0.6;
        }
        seq.finalize_external_frame(&mut transient, false);
        assert!(
            (transient[11 * 2] - 0.6).abs() < 1e-6,
            "T-03: clean transient outside post-PLC guard window was modified"
        );
    }

    #[test]
    fn c10_q3_fec_c1_hermite_splice_suppresses_i1_slope_kink() {
        let mut seq = ZeroJitterSequencer::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let zero = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(seq.push_primary(0, &zero));
        assert_eq!(seq.pop_next(0, &mut out), STATUS_PRIMARY_LOSSLESS);
        assert!(seq.push_primary(1, &zero));
        assert_eq!(seq.pop_next(1, &mut out), STATUS_PRIMARY_LOSSLESS);

        let mut fec = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        fec[0] = 0.0;
        fec[1] = 0.0;
        assert!(seq.try_heal_with_fec(2, &fec));
        assert_eq!(seq.pop_next(2, &mut out), STATUS_HEALED_BY_FEC);

        let d2_i1 = (out[2] - 2.0 * out[0] + 0.0).abs();
        assert!(
            d2_i1 < 0.08,
            "Q3: FEC boundary left large i=1 slope kink d2_i1={d2_i1}"
        );
        assert!((out[FEC_DECLICK_FRAMES * 2] - 0.25).abs() < 1e-6);
    }
    #[test]
    fn rt_boundary_cos_luts_match_runtime_cos_within_1_ulp() {
        let ulp_diff = |a: f32, b: f32| -> u32 { a.to_bits().abs_diff(b.to_bits()) };

        for (i, &w) in CROSSFADE_32_COS_UP_LUT.iter().enumerate() {
            let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
            let expected = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
            assert!(
                ulp_diff(w, expected) <= 1,
                "CROSSFADE_32_COS_UP_LUT[{i}]: got {w} vs {expected} (ulp={})",
                ulp_diff(w, expected)
            );
        }
        for (i, &w) in CROSSFADE_32_COS_DOWN_LUT.iter().enumerate() {
            let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
            let expected = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
            assert!(
                ulp_diff(w, expected) <= 1,
                "CROSSFADE_32_COS_DOWN_LUT[{i}]: got {w} vs {expected} (ulp={})",
                ulp_diff(w, expected)
            );
        }
        for (i, &w) in ONSET_8_COS_DOWN_LUT.iter().enumerate() {
            let alpha = (i as f32) / (DECLICK_ONSET_FRAMES as f32);
            let expected = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
            assert!(
                ulp_diff(w, expected) <= 1,
                "ONSET_8_COS_DOWN_LUT[{i}]: got {w} vs {expected} (ulp={})",
                ulp_diff(w, expected)
            );
        }
        for (i, &w) in SPLICE_48_COS_DOWN_LUT.iter().enumerate() {
            let alpha = (i as f32) / (DC_SPLICE_FRAMES as f32);
            let expected = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
            assert!(
                ulp_diff(w, expected) <= 1,
                "SPLICE_48_COS_DOWN_LUT[{i}]: got {w} vs {expected} (ulp={})",
                ulp_diff(w, expected)
            );
        }
    }

    #[test]
    fn test_p8_opt_02_sanitize_in_place_bit_exact_all_backends() {
        let mut clean = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (i, s) in clean.iter_mut().enumerate() {
            *s = ((i as f32) * 0.01) - 1.2;
        }
        clean[0] = -0.0;
        clean[1] = 1.0e6;
        clean[2] = -1.0e6;

        let check_case = |input: [f32; SUBFRAME_STEREO_SAMPLES], label: &str| {
            let mut ref_out = input;
            for s in ref_out.iter_mut() {
                *s = ZeroJitterSequencer::sanitize_sample(*s);
            }
            let mut disp_out = input;
            sanitize_in_place_f32(&mut disp_out);
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                assert_eq!(
                    disp_out[i].to_bits(),
                    ref_out[i].to_bits(),
                    "dispatch mismatch ({label}) at {i}"
                );
            }
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut a2 = input;
                    unsafe { sanitize_in_place_f32_avx2(&mut a2) };
                    for i in 0..SUBFRAME_STEREO_SAMPLES {
                        assert_eq!(
                            a2[i].to_bits(),
                            ref_out[i].to_bits(),
                            "avx2 mismatch ({label}) at {i}"
                        );
                    }
                }
                if std::arch::is_x86_feature_detected!("avx512f")
                    && std::arch::is_x86_feature_detected!("avx512dq")
                {
                    let mut a512 = input;
                    unsafe { sanitize_in_place_f32_avx512(&mut a512) };
                    for i in 0..SUBFRAME_STEREO_SAMPLES {
                        assert_eq!(
                            a512[i].to_bits(),
                            ref_out[i].to_bits(),
                            "avx512 mismatch ({label}) at {i}"
                        );
                    }
                }
            }
        };

        check_case(clean, "all_clean");
        for &bad in &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0001e6, -1.0001e6, f32::MAX] {
            for pos in [0usize, 7, 8, 15, 16, 31, 32, 223, 224, 239] {
                let mut buf = clean;
                buf[pos] = bad;
                check_case(buf, "single_dirty");
            }
        }
    }

    #[test]
    fn test_wsola_long_scan_nan_and_inf_matches_scalar() {
        let assert_zones_eq = |label: &str, got: [CoarseCand; 3], expected: [CoarseCand; 3]| {
            for (z, (g, e)) in got.iter().zip(expected.iter()).enumerate() {
                assert_eq!(g.lag, e.lag, "{label} zone {z} lag mismatch");
                assert_eq!(g.radius, e.radius, "{label} zone {z} radius mismatch");
                assert_eq!(
                    g.score.to_bits(),
                    e.score.to_bits(),
                    "{label} zone {z} score mismatch (got {} expected {})",
                    g.score,
                    e.score
                );
            }
        };

        for (label, val) in [
            ("all_nan", f32::NAN),
            ("all_pos_inf", f32::INFINITY),
            ("all_neg_inf", f32::NEG_INFINITY),
        ] {
            let m4 = [val; M4_HISTORY_LEN];
            let expected = wsola_coarse_scan_long_cached_scalar(&m4);
            for (z, c) in expected.iter().enumerate() {
                assert_eq!(c.radius, 2, "scalar {label} zone {z} expected fallback radius=2");
                assert_eq!(c.score, f32::MIN, "scalar {label} zone {z} expected f32::MIN score");
            }

            #[cfg(target_arch = "aarch64")]
            if std::arch::is_aarch64_feature_detected!("neon") {
                let got = unsafe { wsola_coarse_scan_long_cached_neon(m4.as_ptr()) };
                assert_zones_eq(&format!("neon_{label}"), got, expected);
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
                let got = unsafe { wsola_coarse_scan_long_cached_avx2_fma(m4.as_ptr()) };
                assert_zones_eq(&format!("avx2_fma_{label}"), got, expected);
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx512f") {
                let got = unsafe { wsola_coarse_scan_long_cached_avx512(m4.as_ptr()) };
                assert_zones_eq(&format!("avx512_{label}"), got, expected);
            }
        }
    }


    #[test]
    fn p1_f2_1_wsola_mid_side_sign_avx512_matches_scalar_4x_threshold() {
        // Construct a 32-frame stereo template where e_side / e_mid ~= 3.0
        // (1.0 < ratio < 4.0): L = cos(t), R = cos(t + 2*pi/3).
        // Under the 4x threshold, all backends must select Mid (+1.0).
        let mut history = [0.0f32; HISTORY_FRAMES * 2];
        for k in 688..HISTORY_FRAMES {
            let phase = (k - 688) as f32 * 0.37;
            history[k * 2] = phase.cos();
            history[k * 2 + 1] = (phase + 2.0 * core::f32::consts::FRAC_PI_3).cos();
        }
        let scalar = wsola_mid_side_sign_scalar(&history);
        assert_eq!(scalar, 1.0, "3x side/mid ratio must stay Mid (+1.0)");

        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                #[target_feature(enable = "avx2", enable = "fma")]
                unsafe fn run_avx2(h: &[f32; HISTORY_FRAMES * 2]) -> f32 {
                    use core::arch::x86_64::_mm256_loadu_ps;
                    unsafe {
                        let base = h.as_ptr().add(688 * 2);
                        let mut tv = [_mm256_loadu_ps(base); 8];
                        for (i, slot) in tv.iter_mut().enumerate() {
                            *slot = _mm256_loadu_ps(base.add(i * 8));
                        }
                        wsola_mid_side_sign_avx2_fma(&tv)
                    }
                }
                let avx2 = unsafe { run_avx2(&history) };
                assert_eq!(avx2, scalar);
            }
            if std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("fma")
            {
                #[target_feature(enable = "avx512f", enable = "fma")]
                unsafe fn run_avx512(h: &[f32; HISTORY_FRAMES * 2]) -> f32 {
                    use core::arch::x86_64::_mm512_loadu_ps;
                    unsafe {
                        let base = h.as_ptr().add(688 * 2);
                        let tv0 = _mm512_loadu_ps(base);
                        let tv1 = _mm512_loadu_ps(base.add(16));
                        let tv2 = _mm512_loadu_ps(base.add(32));
                        let tv3 = _mm512_loadu_ps(base.add(48));
                        wsola_mid_side_sign_avx512(tv0, tv1, tv2, tv3)
                    }
                }
                let avx512 = unsafe { run_avx512(&history) };
                assert_eq!(avx512, scalar);
            }
        }
    }

    #[test]
    fn p1_f2_2_sequencer_parabolic_sub_sample_never_returns_nan_on_huge_scores() {
        let delta =
            ZeroJitterSequencer::parabolic_sub_sample(0.6 * f32::MAX, 0.8 * f32::MAX, -0.6 * f32::MAX);
        assert!(delta.is_finite(), "parabolic_sub_sample returned non-finite {delta}");
        assert_eq!(delta, 0.0);
        assert_eq!(ZeroJitterSequencer::parabolic_sub_sample(f32::NAN, 1.0, 0.5), 0.0);
    }

    #[test]
    fn post_plc_tail_crossfade_completes_across_subframe_boundary() {
        for &k in &[104usize, 119usize] {
            let mut seq = ZeroJitterSequencer::new();
            let fill_const = |val: f32| {
                let mut f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for i in 0..SUBFRAME_FRAMES {
                    f[i * 2] = val;
                    f[i * 2 + 1] = val;
                }
                f
            };

            // Prime history and consume initial fade-in at -0.4.
            let mut prime = fill_const(-0.4);
            seq.finalize_external_frame(&mut prime, false);

            // Enter external PLC at -0.4, then exit to arm post_plc_guard_frames = 3.
            let mut plc = fill_const(-0.4);
            seq.finalize_external_frame(&mut plc, true);
            let mut exit = fill_const(-0.4);
            seq.finalize_external_frame(&mut exit, false);
            assert_eq!(seq.post_plc_guard_frames, 3);

            // Guard frames 1 and 2 remain steady at -0.4.
            let mut g1 = fill_const(-0.4);
            seq.finalize_external_frame(&mut g1, false);
            assert_eq!(seq.post_plc_guard_frames, 2);
            let mut g2 = fill_const(-0.4);
            seq.finalize_external_frame(&mut g2, false);
            assert_eq!(seq.post_plc_guard_frames, 1);

            // Guard frame 3 has a step jump (-0.4 -> +0.6) at sample k.
            let mut frame3 = fill_const(-0.4);
            for i in k..SUBFRAME_FRAMES {
                frame3[i * 2] = 0.6;
                frame3[i * 2 + 1] = 0.6;
            }
            seq.finalize_external_frame(&mut frame3, false);
            let n = SUBFRAME_FRAMES - k;
            let rem = CROSSFADE_32_COS_DOWN_LUT.len() - n;
            assert_eq!(seq.post_plc_guard_frames, 0);
            assert_eq!(seq.post_plc_tail_fade_pos, n as u8);

            // Frame 4 continues smoothly at +0.6 even though post_plc_guard_frames == 0.
            let mut frame4 = fill_const(0.6);
            seq.finalize_external_frame(&mut frame4, false);
            assert_eq!(seq.post_plc_tail_fade_pos, 0);

            let boundary_step_l =
                (frame4[0] - frame3[(SUBFRAME_FRAMES - 1) * 2]).abs();
            let boundary_step_r =
                (frame4[1] - frame3[(SUBFRAME_FRAMES - 1) * 2 + 1]).abs();
            assert!(
                boundary_step_l < 0.08 && boundary_step_r < 0.08,
                "k={k}: boundary discontinuity L={boundary_step_l} R={boundary_step_r}"
            );
            assert!(
                (frame4[rem * 2] - 0.6).abs() < 1e-6
                    && (frame4[rem * 2 + 1] - 0.6).abs() < 1e-6,
                "k={k}: not converged at sample {rem}: L={} R={}",
                frame4[rem * 2],
                frame4[rem * 2 + 1]
            );
            assert!(
                (frame4[(rem - 1) * 2] - 0.6).abs() < 0.01,
                "k={k}: tail LUT end did not reach target: {}",
                frame4[(rem - 1) * 2]
            );
        }
    }

    #[test]
    fn pop_next_clears_stale_post_plc_guard_and_tail_fade() {
        let mut seq = ZeroJitterSequencer::new();
        let mut frame = [0.1f32; SUBFRAME_STEREO_SAMPLES];

        // Path 1: live ring slot pop clears stale Opus post-PLC state.
        seq.post_plc_guard_frames = 3;
        seq.post_plc_tail_fade_pos = 12;
        assert!(seq.push_primary(1, &frame));
        let status = seq.pop_next(1, &mut frame);
        assert_eq!(status, STATUS_PRIMARY_LOSSLESS);
        assert_eq!(seq.post_plc_guard_frames, 0);
        assert_eq!(seq.post_plc_tail_fade_pos, 0);

        // Path 2: WSOLA PLC fallback clears stale Opus post-PLC state.
        seq.post_plc_guard_frames = 2;
        seq.post_plc_tail_fade_pos = 7;
        let _ = seq.pop_next(2, &mut frame);
        assert_eq!(seq.post_plc_guard_frames, 0);
        assert_eq!(seq.post_plc_tail_fade_pos, 0);
    }

    #[test]
    fn post_plc_delayed_seam_guard_ignores_clean_hf_sine_and_smooth_overshoot() {
        // 1. Clean 3.0..10.0 kHz full-scale sines right after PLC must not be notched.
        let mut tmp = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for freq in [3000.0f32, 3500.0, 3800.0, 4000.0, 8000.0, 10000.0] {
            let mut seq = ZeroJitterSequencer::new();
            let w = 2.0 * std::f32::consts::PI * freq / 48_000.0;
            let mut seed = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let v = (w * i as f32).sin();
                seed[i * 2] = v;
                seed[i * 2 + 1] = v;
            }
            assert!(seq.push_primary(1, &seed));
            let _ = seq.pop_next(1, &mut tmp);
            seq.post_plc_guard_frames = 3;

            let mut next_sf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let v = (w * (SUBFRAME_FRAMES + i) as f32).sin();
                next_sf[i * 2] = v;
                next_sf[i * 2 + 1] = v;
            }
            let expected = next_sf;
            seq.finalize_external_frame(&mut next_sf, false);
            assert_eq!(
                next_sf, expected,
                "clean {freq} Hz sine must not false-trigger delayed-seam crossfade"
            );
        }

        // 2. Smooth overshoot above +1.12 must not false-trigger either.
        let mut seq2 = ZeroJitterSequencer::new();
        let mut ramp = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = 1.00 + 0.002 * i as f32;
            ramp[i * 2] = v;
            ramp[i * 2 + 1] = v;
        }
        assert!(seq2.push_primary(1, &ramp));
        let _ = seq2.pop_next(1, &mut tmp);
        seq2.post_plc_guard_frames = 3;

        let mut ramp2 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = 1.00 + 0.002 * (SUBFRAME_FRAMES + i) as f32;
            ramp2[i * 2] = v;
            ramp2[i * 2 + 1] = v;
        }
        let expected2 = ramp2;
        seq2.finalize_external_frame(&mut ramp2, false);
        assert_eq!(
            ramp2, expected2,
            "smooth > +1.12 overshoot must not false-trigger delayed-seam crossfade"
        );
    }

    #[test]
    fn wsola_short_lag_ramp_does_not_false_early_exit() {
        // Low-frequency tone (185 Hz, period ~259.5 frames) over 6 subframes (720 frames)
        // places the 32-frame template at frames 688..720 where lag=16 achieves
        // r^2 ~ 0.9885 (> old 0.985 early_exit_thresh, < exact 1/1.002 Cauchy-Schwarz
        // bound 0.998004). Verify every cached WSOLA backend (and uncached AVX-512 when
        // available) does not short-circuit onto lag=16 and selects the true period (~259/519).
        let mut seq = ZeroJitterSequencer::new();
        let freq = 185.0f32;
        for s in 0..6u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let n = s as usize * SUBFRAME_FRAMES + i;
                let v = ((n as f32) * std::f32::consts::TAU * freq / 48_000.0).sin() * 0.5;
                frame[i * 2] = v;
                frame[i * 2 + 1] = v;
            }
            assert!(seq.push_primary(s, &frame));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let hist_head = 0usize;
        let history = *seq.history_slice();
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let tmpl = &history[template_start * 2..HISTORY_STEREO_SAMPLES];
        let tmpl_energy: f32 = tmpl.iter().map(|&v| v * v).sum();
        let lag16_r2 = eval_lag_full_scalar(&history, template_start, tmpl, 16) / tmpl_energy;
        assert!(
            lag16_r2 > 0.985 && lag16_r2 < 0.998004,
            "fixture must fall strictly between old 0.985 and new 0.998004 bounds, got r^2={lag16_r2}"
        );

        let fresh_coarse = || {
            let mut c = CoarseHistoryCache::new_boxed();
            c.dirty_mid_mask = 0x3F;
            c.dirty_side_mask = 0x3F;
            c
        };

        let mut coarse = fresh_coarse();
        let (lag_scalar, frac_scalar) =
            find_best_pitch_period_cached_scalar(&history, hist_head, &mut coarse);
        assert!(
            lag_scalar >= 250,
            "cached scalar WSOLA falsely early-exited onto lag={lag_scalar} (frac={frac_scalar})"
        );

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
            let mut coarse_avx2 = fresh_coarse();
            let (lag, frac) = unsafe {
                use core::arch::x86_64::*;
                let tp = history.as_ptr().add(template_start * 2);
                let t = [
                    _mm256_loadu_ps(tp),
                    _mm256_loadu_ps(tp.add(8)),
                    _mm256_loadu_ps(tp.add(16)),
                    _mm256_loadu_ps(tp.add(24)),
                    _mm256_loadu_ps(tp.add(32)),
                    _mm256_loadu_ps(tp.add(40)),
                    _mm256_loadu_ps(tp.add(48)),
                    _mm256_loadu_ps(tp.add(56)),
                ];
                find_best_pitch_period_cached_avx2_fma(&history, hist_head, &mut coarse_avx2, &t)
            };
            assert!(
                lag >= 250,
                "cached AVX2+FMA WSOLA falsely early-exited onto lag={lag} (frac={frac})"
            );
        }

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx512f") {
            let mut coarse_512 = fresh_coarse();
            let (lag_cached, frac_cached) = unsafe {
                use core::arch::x86_64::*;
                let tp = history.as_ptr().add(template_start * 2);
                let t0 = _mm512_loadu_ps(tp);
                let t1 = _mm512_loadu_ps(tp.add(16));
                let t2 = _mm512_loadu_ps(tp.add(32));
                let t3 = _mm512_loadu_ps(tp.add(48));
                find_best_pitch_period_cached_avx512(
                    &history,
                    hist_head,
                    &mut coarse_512,
                    t0,
                    t1,
                    t2,
                    t3,
                )
            };
            assert!(
                lag_cached >= 250,
                "cached AVX-512 WSOLA falsely early-exited onto lag={lag_cached} (frac={frac_cached})"
            );
            let (lag_uncached, frac_uncached) = unsafe { find_best_pitch_period_avx512(&history) };
            assert!(
                lag_uncached >= 250,
                "uncached AVX-512 WSOLA falsely early-exited onto lag={lag_uncached} (frac={frac_uncached})"
            );
        }

        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            let mut coarse_neon = fresh_coarse();
            let (lag, frac) = unsafe {
                use core::arch::aarch64::*;
                let tp = history.as_ptr().add(template_start * 2);
                let t = core::array::from_fn(|k| vld1q_f32(tp.add(k * 4)));
                find_best_pitch_period_cached_neon(&history, hist_head, &mut coarse_neon, &t)
            };
            assert!(
                lag >= 250,
                "cached NEON WSOLA falsely early-exited onto lag={lag} (frac={frac})"
            );
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_seq_slot_index_in_bounds() {
        let seq: u16 = kani::any();
        assert!(RING_SLOTS.is_power_of_two());
        assert_eq!(RING_MASK, RING_SLOTS - 1);
        let idx = (seq as usize) & RING_MASK;
        assert!(idx < RING_SLOTS);
    }

    #[kani::proof]
    fn verify_sanitize_sample_finite_and_bounded() {
        let x: f32 = kani::any();
        let y = ZeroJitterSequencer::sanitize_sample(x);
        assert!(y.is_finite());
        assert!(y >= -1.0e6 && y <= 1.0e6);
    }

    #[kani::proof]
    fn verify_parabolic_sub_sample_clamped() {
        let s_m: f32 = kani::any();
        let best_score: f32 = kani::any();
        let s_p: f32 = kani::any();
        let frac = parabolic_sub_sample_free(s_m, best_score, s_p);
        assert!(frac.is_finite());
        assert!(frac >= -0.5 && frac <= 0.5);
    }

    #[kani::proof]
    fn verify_wraparound_slot_alias_guard() {
        let seq_a: u16 = kani::any();
        let step: u16 = kani::any();
        kani::assume(step > 0 && step < RING_SLOTS as u16);
        let seq_b = seq_a.wrapping_add(step);
        let idx_a = (seq_a as usize) & RING_MASK;
        let idx_b = (seq_b as usize) & RING_MASK;
        assert_ne!(idx_a, idx_b);
    }
}




#[cfg(kani)]
mod kani_post_plc_seam_proofs {
    use super::*;

    #[kani::proof]
    fn kani_post_plc_tail_fade_and_splice_bounds() {
        let tail_pos: u8 = kani::any();
        kani::assume(tail_pos > 0 && (tail_pos as usize) < CROSSFADE_32_COS_DOWN_LUT.len());
        let pos = tail_pos as usize;
        let rem = CROSSFADE_32_COS_DOWN_LUT.len() - pos;
        assert!(rem >= 1 && rem < CROSSFADE_32_COS_DOWN_LUT.len());
        assert!((rem - 1) * 2 + 1 < SUBFRAME_STEREO_SAMPLES);

        let scan_start = rem;
        let k: usize = kani::any();
        kani::assume(k >= scan_start && k < SUBFRAME_FRAMES);
        let n = CROSSFADE_32_COS_DOWN_LUT.len().min(SUBFRAME_FRAMES - k);
        assert!(n >= 1 && n <= CROSSFADE_32_COS_DOWN_LUT.len());
        assert!((k + n - 1) * 2 + 1 < SUBFRAME_STEREO_SAMPLES);
        if n < CROSSFADE_32_COS_DOWN_LUT.len() {
            assert!(n <= u8::MAX as usize);
            assert!((n as u8) as usize == n);
        }

        let anchor: f32 = kani::any();
        let sample: f32 = kani::any();
        let w_idx: usize = kani::any();
        kani::assume(w_idx < CROSSFADE_32_COS_DOWN_LUT.len());
        kani::assume(anchor.is_finite() && anchor >= -1.0e6 && anchor <= 1.0e6);
        kani::assume(sample.is_finite() && sample >= -1.0e6 && sample <= 1.0e6);
        let w = CROSSFADE_32_COS_DOWN_LUT[w_idx];
        assert!(w >= 0.0 && w <= 1.0);
        let blended = anchor * w + sample * (1.0 - w);
        assert!(blended.is_finite());
        assert!(blended >= -1.0001e6 && blended <= 1.0001e6);
    }
}
