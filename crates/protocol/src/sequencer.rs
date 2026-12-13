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

/// Number of subframes of slack appended to `history_buf` so `append_to_history`
/// only compacts `1,200` floats once every 16 subframes instead of every call.
const HIST_SLACK_SLOTS: usize = 16;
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

#[cfg(target_arch = "x86_64")]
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

#[inline]
fn max_abs_f32(slice: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            // SAFETY: Bounds checked (`slice.len()`) and gated by AVX-512F detection.
            return unsafe { max_abs_f32_avx512(slice) };
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: Bounds checked (`slice.len()`) and gated by AVX2 detection.
            return unsafe { max_abs_f32_avx2(slice) };
        }
    }
    slice.iter().fold(0.0f32, |m, s| m.max(s.abs()))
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

#[inline(always)]
fn sanitize_copy_f32(
    src: &[f32; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512dq")
        {
            // SAFETY: Fixed-size [f32; 240] arrays and gated by AVX-512F+DQ detection.
            unsafe { sanitize_copy_f32_avx512(src, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: Fixed-size [f32; 240] arrays and gated by AVX2 detection.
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
    let denom = 2.0 * (s_m - 2.0 * best_score + s_p);
    if denom.abs() > 1e-9 && s_m < best_score && s_p < best_score {
        ((s_m - s_p) / denom).clamp(-0.5, 0.5)
    } else {
        0.0
    }
}

#[cfg(target_arch = "x86_64")]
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

            let threshold = if best_score == f32::MIN {
                f32::MIN
            } else {
                best_score + best_score.abs() * 0.002
            };
            if local_score > threshold {
                best_score = local_score;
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
            parabolic_sub_sample_free(s_m, best_score, s_p)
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
    const HALF_HISTORY: usize = HISTORY_FRAMES / 2; // 360
    const TOP_K: usize = 4;
    let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES; // 688

    // Split history frames 88..720 (the only frames ever read for lags 16..=600)
    // into contiguous even-frame and odd-frame stereo buffers without zero-init.
    let mut hist_even = std::mem::MaybeUninit::<[f32; HALF_HISTORY * 2]>::uninit();
    let mut hist_odd = std::mem::MaybeUninit::<[f32; HALF_HISTORY * 2]>::uninit();
    let h_ptr = history.as_ptr();
    let e_ptr = hist_even.as_mut_ptr() as *mut f32;
    let o_ptr = hist_odd.as_mut_ptr() as *mut f32;
    let mut j = 44usize; // frame 88 = (688 - 600)
    while j < HALF_HISTORY {
        // 4 stereo frames = 8 floats = 4 f64 lanes: [F0, F1, F2, F3]
        let v = _mm256_loadu_ps(h_ptr.add(j * 4));
        // Permute 64-bit lanes to [F0, F2, F1, F3]
        let p = _mm256_castpd_ps(_mm256_permute4x64_pd(_mm256_castps_pd(v), 0b11_01_10_00));
        _mm_storeu_ps(e_ptr.add(j * 2), _mm256_castps256_ps128(p));
        _mm_storeu_ps(o_ptr.add(j * 2), _mm256_extractf128_ps(p, 1));
        j += 2;
    }

    // Template starts at even frame `template_start = 688`, so its 2x-decimated
    // 16 stereo frames (32 floats) live contiguously at `hist_even[(688/2)*2..]`.
    let tmpl_off = (template_start >> 1) * 2;
    let t0 = _mm256_loadu_ps(e_ptr.add(tmpl_off));
    let t1 = _mm256_loadu_ps(e_ptr.add(tmpl_off + 8));
    let t2 = _mm256_loadu_ps(e_ptr.add(tmpl_off + 16));
    let t3 = _mm256_loadu_ps(e_ptr.add(tmpl_off + 24));

    let mut top_len = 0usize;
    let mut best_short = CoarseCand {
        lag: SUBFRAME_FRAMES,
        radius: 1,
        score: f32::MIN,
    };

    let mut eval_and_push = |lag: usize, radius: usize| {
        let cand_start = template_start - lag;
        let off = (cand_start >> 1) * 2;
        let base_ptr = if (cand_start & 1) == 0 {
            e_ptr.add(off)
        } else {
            o_ptr.add(off)
        };
        let x0 = _mm256_loadu_ps(base_ptr);
        let x1 = _mm256_loadu_ps(base_ptr.add(8));
        let x2 = _mm256_loadu_ps(base_ptr.add(16));
        let x3 = _mm256_loadu_ps(base_ptr.add(24));

        let c0 = _mm256_fmadd_ps(t2, x2, _mm256_mul_ps(t0, x0));
        let c1 = _mm256_fmadd_ps(t3, x3, _mm256_mul_ps(t1, x1));
        let e0 = _mm256_fmadd_ps(x2, x2, _mm256_mul_ps(x0, x0));
        let e1 = _mm256_fmadd_ps(x3, x3, _mm256_mul_ps(x1, x1));

        let corr = hsum256_ps(_mm256_add_ps(c0, c1));
        let energy = hsum256_ps(_mm256_add_ps(e0, e1)) + 1e-6f32;
        let score = (corr * corr.abs()) / energy;

        if lag <= 120 {
            let short_thresh = if best_short.score == f32::MIN {
                f32::MIN
            } else {
                best_short.score + best_short.score.abs() * 0.002
            };
            if score > short_thresh {
                best_short = CoarseCand { lag, radius, score };
            }
        }
        for item in top.iter_mut().take(top_len) {
            if item.lag.abs_diff(lag) <= 5 {
                if score > item.score {
                    *item = CoarseCand { lag, radius, score };
                }
                return;
            }
        }
        if top_len < TOP_K {
            top[top_len] = CoarseCand { lag, radius, score };
            top_len += 1;
        } else {
            let mut min_idx = 0usize;
            for idx in 1..TOP_K {
                if top[idx].score < top[min_idx].score {
                    min_idx = idx;
                }
            }
            let min_s = top[min_idx].score;
            if score > min_s + min_s.abs() * 0.002 {
                top[min_idx] = CoarseCand { lag, radius, score };
            }
        }
    };

    for lag in 16..=64 {
        eval_and_push(lag, 1);
    }
    for lag in (66..=120).step_by(2) {
        eval_and_push(lag, 1);
    }
    for lag in (124..=600).step_by(4) {
        eval_and_push(lag, 2);
    }

    if best_short.score > f32::MIN
        && !top[..top_len]
            .iter()
            .any(|c| c.lag.abs_diff(best_short.lag) <= 2)
    {
        top[top_len] = best_short;
        top_len += 1;
    }

    for i in 1..top_len {
        let key = top[i];
        let mut j = i;
        while j > 0 && top[j - 1].lag > key.lag {
            top[j] = top[j - 1];
            j -= 1;
        }
        top[j] = key;
    }
    top_len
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

#[cfg(target_arch = "x86_64")]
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

/// 2x-decimated AVX-512 coarse pitch scan with 16-wide `f32` O(1) prefix-sum window energies.
/// Only builds `odd_hist`/`o_pref` for the short-lag range `j = 312..360` (48 pairs vs 316!).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn wsola_coarse_scan_avx512(
    history: &[f32; HISTORY_STEREO_SAMPLES],
    top: &mut [CoarseCand; 5],
) -> usize {
    unsafe {
        use core::arch::x86_64::*;
        use std::mem::MaybeUninit;
        const TOP_K: usize = 4;
        const HALF_HISTORY: usize = HISTORY_FRAMES / 2; // 360
        const ODD_START: usize = 312; // covers cand_start >= 624 (lags 16..=63)
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES; // 688

        let mut hist_even = MaybeUninit::<[f32; HALF_HISTORY * 2]>::uninit();
        let mut hist_odd = MaybeUninit::<[f32; (HALF_HISTORY - ODD_START) * 2]>::uninit();
        let mut e_pref = MaybeUninit::<[f32; HALF_HISTORY + 1]>::uninit();
        let mut o_pref = MaybeUninit::<[f32; (HALF_HISTORY - ODD_START) + 1]>::uninit();

        let h_ptr = history.as_ptr();
        let e_ptr = hist_even.as_mut_ptr() as *mut f32;
        let o_ptr = hist_odd.as_mut_ptr() as *mut f32;
        let ep = e_pref.as_mut_ptr() as *mut f32;
        let op = o_pref.as_mut_ptr() as *mut f32;

        // Permute 2 ZMMs of stereo frames (16 frames = 32 floats) -> 8 even frames (16 floats).
        // Each stereo frame is 1 `f64` (2 floats). Even frames are lanes 0,2,4,6 of v0 and 0,2,4,6 of v1!
        let ev_idx = _mm512_setr_epi64(0, 2, 4, 6, 8, 10, 12, 14);
        let od_idx = _mm512_setr_epi64(1, 3, 5, 7, 9, 11, 13, 15);
        // Pairwise L^2 + R^2 for 16 frames (ev_a = 8 frames, ev_b = 8 frames):
        // Pick even-indexed floats (L) and odd-indexed floats (R) from [ev_a, ev_b].
        let l_idx = _mm512_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30);
        let r_idx = _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31);

        let mut e_acc = _mm512_setzero_ps();
        *ep.add(44) = 0.0;

        // 1) j = 44..312 (268 pairs = 16 iterations of 16 pairs + 12 pairs): EVEN ONLY!
        let mut j = 44usize;
        while j + 16 <= ODD_START {
            let v0 = _mm512_loadu_ps(h_ptr.add(j * 4));
            let v1 = _mm512_loadu_ps(h_ptr.add(j * 4 + 16));
            let v2 = _mm512_loadu_ps(h_ptr.add(j * 4 + 32));
            let v3 = _mm512_loadu_ps(h_ptr.add(j * 4 + 48));
            let ev_a = _mm512_castpd_ps(_mm512_permutex2var_pd(
                _mm512_castps_pd(v0),
                ev_idx,
                _mm512_castps_pd(v1),
            ));
            let ev_b = _mm512_castpd_ps(_mm512_permutex2var_pd(
                _mm512_castps_pd(v2),
                ev_idx,
                _mm512_castps_pd(v3),
            ));
            _mm512_storeu_ps(e_ptr.add(j * 2), ev_a);
            _mm512_storeu_ps(e_ptr.add(j * 2 + 16), ev_b);

            let sq_a = _mm512_mul_ps(ev_a, ev_a);
            let sq_b = _mm512_mul_ps(ev_b, ev_b);
            let lr_sum = _mm512_add_ps(
                _mm512_permutex2var_ps(sq_a, l_idx, sq_b),
                _mm512_permutex2var_ps(sq_a, r_idx, sq_b),
            );
            let (scan, next) = prefix_scan_16_f32_avx512(lr_sum, e_acc);
            _mm512_storeu_ps(ep.add(j + 1), scan);
            e_acc = next;
            j += 16;
        }
        // Remaining 12 pairs before ODD_START (j = 300..312): 16-lane masked write (mask 0x0FFF).
        if j < ODD_START {
            let rem = ODD_START - j; // 12
            let v0 = _mm512_loadu_ps(h_ptr.add(j * 4));
            let v1 = _mm512_loadu_ps(h_ptr.add(j * 4 + 16));
            let v2 = _mm512_loadu_ps(h_ptr.add(j * 4 + 32));
            let v3 = _mm512_loadu_ps(h_ptr.add(j * 4 + 48));
            let ev_a = _mm512_castpd_ps(_mm512_permutex2var_pd(
                _mm512_castps_pd(v0),
                ev_idx,
                _mm512_castps_pd(v1),
            ));
            let ev_b = _mm512_castpd_ps(_mm512_permutex2var_pd(
                _mm512_castps_pd(v2),
                ev_idx,
                _mm512_castps_pd(v3),
            ));
            _mm512_storeu_ps(e_ptr.add(j * 2), ev_a);
            let mask_b: __mmask16 = ((1u32 << ((rem - 8) * 2)) - 1) as __mmask16;
            _mm512_mask_storeu_ps(e_ptr.add(j * 2 + 16), mask_b, ev_b);

            let sq_a = _mm512_mul_ps(ev_a, ev_a);
            let sq_b = _mm512_mul_ps(ev_b, ev_b);
            let lr_sum = _mm512_add_ps(
                _mm512_permutex2var_ps(sq_a, l_idx, sq_b),
                _mm512_permutex2var_ps(sq_a, r_idx, sq_b),
            );
            let (scan, _) = prefix_scan_16_f32_avx512(lr_sum, e_acc);
            let mask_ep: __mmask16 = ((1u32 << rem) - 1) as __mmask16;
            _mm512_mask_storeu_ps(ep.add(j + 1), mask_ep, scan);
            e_acc = _mm512_set1_ps(*ep.add(ODD_START));
            j = ODD_START;
        }

        // 2) j = 312..360 (48 pairs = exactly 3 iterations of 16 pairs): EVEN + ODD!
        let mut o_acc = _mm512_setzero_ps();
        *op = 0.0;
        while j < HALF_HISTORY {
            let oj = j - ODD_START;
            let v0 = _mm512_loadu_ps(h_ptr.add(j * 4));
            let v1 = _mm512_loadu_ps(h_ptr.add(j * 4 + 16));
            let v2 = _mm512_loadu_ps(h_ptr.add(j * 4 + 32));
            let v3 = _mm512_loadu_ps(h_ptr.add(j * 4 + 48));
            let d0 = _mm512_castps_pd(v0);
            let d1 = _mm512_castps_pd(v1);
            let d2 = _mm512_castps_pd(v2);
            let d3 = _mm512_castps_pd(v3);

            let ev_a = _mm512_castpd_ps(_mm512_permutex2var_pd(d0, ev_idx, d1));
            let ev_b = _mm512_castpd_ps(_mm512_permutex2var_pd(d2, ev_idx, d3));
            let od_a = _mm512_castpd_ps(_mm512_permutex2var_pd(d0, od_idx, d1));
            let od_b = _mm512_castpd_ps(_mm512_permutex2var_pd(d2, od_idx, d3));
            _mm512_storeu_ps(e_ptr.add(j * 2), ev_a);
            _mm512_storeu_ps(e_ptr.add(j * 2 + 16), ev_b);
            _mm512_storeu_ps(o_ptr.add(oj * 2), od_a);
            _mm512_storeu_ps(o_ptr.add(oj * 2 + 16), od_b);

            let sq_ea = _mm512_mul_ps(ev_a, ev_a);
            let sq_eb = _mm512_mul_ps(ev_b, ev_b);
            let e_sum = _mm512_add_ps(
                _mm512_permutex2var_ps(sq_ea, l_idx, sq_eb),
                _mm512_permutex2var_ps(sq_ea, r_idx, sq_eb),
            );
            let (e_scan, e_next) = prefix_scan_16_f32_avx512(e_sum, e_acc);
            _mm512_storeu_ps(ep.add(j + 1), e_scan);
            e_acc = e_next;

            let sq_oa = _mm512_mul_ps(od_a, od_a);
            let sq_ob = _mm512_mul_ps(od_b, od_b);
            let o_sum = _mm512_add_ps(
                _mm512_permutex2var_ps(sq_oa, l_idx, sq_ob),
                _mm512_permutex2var_ps(sq_oa, r_idx, sq_ob),
            );
            let (o_scan, o_next) = prefix_scan_16_f32_avx512(o_sum, o_acc);
            _mm512_storeu_ps(op.add(oj + 1), o_scan);
            o_acc = o_next;

            j += 16;
        }

        // 2x-decimated template (16 stereo frames = 32 floats) lives in 2 ZMM registers.
        let tmpl_off = (template_start >> 1) * 2;
        let t0 = _mm512_loadu_ps(e_ptr.add(tmpl_off));
        let t1 = _mm512_loadu_ps(e_ptr.add(tmpl_off + 16));

        struct TopKState<'a> {
            top: &'a mut [CoarseCand; 5],
            top_len: usize,
            min_top_thresh: f32,
            best_short: CoarseCand,
            short_thresh: f32,
        }
        impl<'a> TopKState<'a> {
            #[inline(always)]
            fn push(&mut self, lag: usize, radius: usize, score: f32) {
                if lag <= 120 && score > self.short_thresh {
                    self.best_short = CoarseCand { lag, radius, score };
                    self.short_thresh = score + score.abs() * 0.002;
                }
                if self.top_len == TOP_K && score <= self.min_top_thresh {
                    return;
                }
                for item in self.top.iter_mut().take(self.top_len) {
                    if item.lag.abs_diff(lag) <= 5 {
                        if score > item.score {
                            *item = CoarseCand { lag, radius, score };
                            if self.top_len == TOP_K {
                                let mut ms = self.top[0].score;
                                for c in self.top.iter().take(TOP_K).skip(1) {
                                    if c.score < ms {
                                        ms = c.score;
                                    }
                                }
                                self.min_top_thresh = ms + ms.abs() * 0.002;
                            }
                        }
                        return;
                    }
                }
                if self.top_len < TOP_K {
                    self.top[self.top_len] = CoarseCand { lag, radius, score };
                    self.top_len += 1;
                    if self.top_len == TOP_K {
                        let mut ms = self.top[0].score;
                        for c in self.top.iter().take(TOP_K).skip(1) {
                            if c.score < ms {
                                ms = c.score;
                            }
                        }
                        self.min_top_thresh = ms + ms.abs() * 0.002;
                    }
                } else {
                    let mut min_idx = 0usize;
                    for idx in 1..TOP_K {
                        if self.top[idx].score < self.top[min_idx].score {
                            min_idx = idx;
                        }
                    }
                    let min_s = self.top[min_idx].score;
                    if score > min_s + min_s.abs() * 0.002 {
                        self.top[min_idx] = CoarseCand { lag, radius, score };
                        let mut ms = self.top[0].score;
                        for c in self.top.iter().take(TOP_K).skip(1) {
                            if c.score < ms {
                                ms = c.score;
                            }
                        }
                        self.min_top_thresh = ms + ms.abs() * 0.002;
                    }
                }
            }
        }
        let mut st = TopKState {
            top,
            top_len: 0,
            min_top_thresh: f32::MIN,
            best_short: CoarseCand {
                lag: SUBFRAME_FRAMES,
                radius: 1,
                score: f32::MIN,
            },
            short_thresh: f32::MIN,
        };

        let abs_mask128 = _mm_castsi128_ps(_mm_set1_epi32(0x7FFF_FFFFu32 as i32));
        let eps128 = _mm_set1_ps(1e-6f32);
        let abs_mask256 = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
        let eps256 = _mm256_set1_ps(1e-6f32);
        let rev8 = _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0);
        let long_e_idx = _mm512_setr_epi32(14, 12, 10, 8, 6, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0);

        // Short lags 16..=63 (step 1, 6 iterations of 8 lags): saturates both 512-bit FMA ports!
        let mut lag = 16usize;
        while lag <= 56 {
            let h0 = (template_start - lag) >> 1;
            let o1 = ((template_start - (lag + 1)) >> 1) - ODD_START;
            let pe0 = e_ptr.add(h0 * 2);
            let po0 = o_ptr.add(o1 * 2);
            let pe1 = e_ptr.add((h0 - 1) * 2);
            let po1 = o_ptr.add((o1 - 1) * 2);
            let pe2 = e_ptr.add((h0 - 2) * 2);
            let po2 = o_ptr.add((o1 - 2) * 2);
            let pe3 = e_ptr.add((h0 - 3) * 2);
            let po3 = o_ptr.add((o1 - 3) * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(pe0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(pe0)));
            let c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(po0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(po0)));
            let c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(pe1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(pe1)));
            let c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(po1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(po1)));
            let c4 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(pe2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(pe2)));
            let c5 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(po2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(po2)));
            let c6 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(pe3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(pe3)));
            let c7 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(po3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(po3)));
            let corr8 = hsum8_512_ps(c0, c1, c2, c3, c4, c5, c6, c7);

            let e_ev_rev = _mm_sub_ps(_mm_loadu_ps(ep.add(h0 + 13)), _mm_loadu_ps(ep.add(h0 - 3)));
            let e_od_rev = _mm_sub_ps(_mm_loadu_ps(op.add(o1 + 13)), _mm_loadu_ps(op.add(o1 - 3)));
            let e_ev = _mm_shuffle_ps(e_ev_rev, e_ev_rev, 0x1B);
            let e_od = _mm_shuffle_ps(e_od_rev, e_od_rev, 0x1B);
            let e_lo = _mm_unpacklo_ps(e_ev, e_od);
            let e_hi = _mm_unpackhi_ps(e_ev, e_od);
            let ener8 = _mm256_add_ps(_mm256_insertf128_ps(_mm256_castps128_ps256(e_lo), e_hi, 1), eps256);

            let num8 = _mm256_mul_ps(corr8, _mm256_and_ps(corr8, abs_mask256));
            if st.top_len < TOP_K {
                let score8 = _mm256_div_ps(num8, ener8);
                let mut scores = [0.0f32; 8];
                _mm256_storeu_ps(scores.as_mut_ptr(), score8);
                for (k, &s) in scores.iter().enumerate() {
                    st.push(lag + k, 1, s);
                }
            } else {
                let gate = st.min_top_thresh.min(st.short_thresh);
                let mask = _mm256_movemask_ps(_mm256_cmp_ps(
                    num8,
                    _mm256_mul_ps(_mm256_set1_ps(gate), ener8),
                    _CMP_GT_OQ,
                ));
                if mask != 0 {
                    let score8 = _mm256_div_ps(num8, ener8);
                    let mut scores = [0.0f32; 8];
                    _mm256_storeu_ps(scores.as_mut_ptr(), score8);
                    let mut m = mask as u32;
                    while m != 0 {
                        let k = m.trailing_zeros() as usize;
                        m &= m - 1;
                        st.push(lag + k, 1, scores[k]);
                    }
                }
            }
            lag += 8;
        }

        // Mid lags 64..=118 (step 2): 3 iterations of 8 lags (64..=110) + 1 tail of 4 lags (112..=118).
        lag = 64;
        while lag <= 96 {
            let h0 = (template_start - lag) >> 1;
            let p0 = e_ptr.add(h0 * 2);
            let p1 = e_ptr.add((h0 - 1) * 2);
            let p2 = e_ptr.add((h0 - 2) * 2);
            let p3 = e_ptr.add((h0 - 3) * 2);
            let p4 = e_ptr.add((h0 - 4) * 2);
            let p5 = e_ptr.add((h0 - 5) * 2);
            let p6 = e_ptr.add((h0 - 6) * 2);
            let p7 = e_ptr.add((h0 - 7) * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p0)));
            let c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p1)));
            let c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p2)));
            let c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p3)));
            let c4 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p4.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p4)));
            let c5 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p5.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p5)));
            let c6 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p6.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p6)));
            let c7 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p7.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p7)));
            let corr8 = hsum8_512_ps(c0, c1, c2, c3, c4, c5, c6, c7);

            let ener8_rev = _mm256_sub_ps(_mm256_loadu_ps(ep.add(h0 + 9)), _mm256_loadu_ps(ep.add(h0 - 7)));
            let ener8 = _mm256_add_ps(_mm256_permutevar8x32_ps(ener8_rev, rev8), eps256);

            let num8 = _mm256_mul_ps(corr8, _mm256_and_ps(corr8, abs_mask256));
            let gate = st.min_top_thresh.min(st.short_thresh);
            let mask = _mm256_movemask_ps(_mm256_cmp_ps(
                num8,
                _mm256_mul_ps(_mm256_set1_ps(gate), ener8),
                _CMP_GT_OQ,
            ));
            if mask != 0 {
                let score8 = _mm256_div_ps(num8, ener8);
                let mut scores = [0.0f32; 8];
                _mm256_storeu_ps(scores.as_mut_ptr(), score8);
                let mut m = mask as u32;
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    m &= m - 1;
                    st.push(lag + k * 2, 1, scores[k]);
                }
            }
            lag += 16;
        }
        // Tail mid lags [112, 114, 116, 118]
        {
            let h0 = (template_start - 112) >> 1;
            let p0 = e_ptr.add(h0 * 2);
            let p1 = e_ptr.add((h0 - 1) * 2);
            let p2 = e_ptr.add((h0 - 2) * 2);
            let p3 = e_ptr.add((h0 - 3) * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p0)));
            let c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p1)));
            let c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p2)));
            let c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p3)));
            let corr4 = hsum4_512_ps(c0, c1, c2, c3);
            let ener4_rev = _mm_sub_ps(_mm_loadu_ps(ep.add(h0 + 13)), _mm_loadu_ps(ep.add(h0 - 3)));
            let ener4 = _mm_add_ps(_mm_shuffle_ps(ener4_rev, ener4_rev, 0x1B), eps128);
            let num4 = _mm_mul_ps(corr4, _mm_and_ps(corr4, abs_mask128));
            let gate = st.min_top_thresh.min(st.short_thresh);
            let mask = _mm_movemask_ps(_mm_cmpgt_ps(num4, _mm_mul_ps(_mm_set1_ps(gate), ener4)));
            if mask != 0 {
                let score4 = _mm_div_ps(num4, ener4);
                let mut scores = [0.0f32; 4];
                _mm_storeu_ps(scores.as_mut_ptr(), score4);
                st.push(112, 1, scores[0]);
                st.push(114, 1, scores[1]);
                st.push(116, 1, scores[2]);
                st.push(118, 1, scores[3]);
            }
        }

        // Boundary batch [120, 124, 128, 132]: ALL EVEN
        {
            let h0 = (template_start - 120) >> 1;
            let p0 = e_ptr.add(h0 * 2);
            let p1 = e_ptr.add((h0 - 2) * 2);
            let p2 = e_ptr.add((h0 - 4) * 2);
            let p3 = e_ptr.add((h0 - 6) * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p0)));
            let c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p1)));
            let c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p2)));
            let c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p3)));
            let corr4 = hsum4_512_ps(c0, c1, c2, c3);
            let ener4 = _mm_add_ps(
                _mm_setr_ps(
                    *ep.add(h0 + 16) - *ep.add(h0),
                    *ep.add(h0 + 14) - *ep.add(h0 - 2),
                    *ep.add(h0 + 12) - *ep.add(h0 - 4),
                    *ep.add(h0 + 10) - *ep.add(h0 - 6),
                ),
                eps128,
            );
            let score4 = _mm_div_ps(_mm_mul_ps(corr4, _mm_and_ps(corr4, abs_mask128)), ener4);
            let mut scores = [0.0f32; 4];
            _mm_storeu_ps(scores.as_mut_ptr(), score4);
            st.push(120, 1, scores[0]);
            st.push(124, 2, scores[1]);
            st.push(128, 2, scores[2]);
            st.push(132, 2, scores[3]);
        }

        // Long lags 136..=580 (step 4, 14 iterations of 8 lags, ALL EVEN)
        lag = 136;
        while lag <= 552 {
            let h0 = (template_start - lag) >> 1;
            let p0 = e_ptr.add(h0 * 2);
            let p1 = e_ptr.add((h0 - 2) * 2);
            let p2 = e_ptr.add((h0 - 4) * 2);
            let p3 = e_ptr.add((h0 - 6) * 2);
            let p4 = e_ptr.add((h0 - 8) * 2);
            let p5 = e_ptr.add((h0 - 10) * 2);
            let p6 = e_ptr.add((h0 - 12) * 2);
            let p7 = e_ptr.add((h0 - 14) * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p0)));
            let c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p1)));
            let c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p2)));
            let c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p3)));
            let c4 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p4.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p4)));
            let c5 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p5.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p5)));
            let c6 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p6.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p6)));
            let c7 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p7.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p7)));
            let corr8 = hsum8_512_ps(c0, c1, c2, c3, c4, c5, c6, c7);

            let e_diff16 = _mm512_sub_ps(_mm512_loadu_ps(ep.add(h0 + 2)), _mm512_loadu_ps(ep.add(h0 - 14)));
            let ener8 = _mm256_add_ps(_mm512_castps512_ps256(_mm512_permutexvar_ps(long_e_idx, e_diff16)), eps256);

            let num8 = _mm256_mul_ps(corr8, _mm256_and_ps(corr8, abs_mask256));
            let mask = _mm256_movemask_ps(_mm256_cmp_ps(
                num8,
                _mm256_mul_ps(_mm256_set1_ps(st.min_top_thresh), ener8),
                _CMP_GT_OQ,
            ));
            if mask != 0 {
                let score8 = _mm256_div_ps(num8, ener8);
                let mut scores = [0.0f32; 8];
                _mm256_storeu_ps(scores.as_mut_ptr(), score8);
                let mut m = mask as u32;
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    m &= m - 1;
                    st.push(lag + k * 4, 2, scores[k]);
                }
            }
            lag += 32;
        }
        // Tail long lags [584, 588, 592, 596]
        {
            let h0 = (template_start - 584) >> 1;
            let p0 = e_ptr.add(h0 * 2);
            let p1 = e_ptr.add((h0 - 2) * 2);
            let p2 = e_ptr.add((h0 - 4) * 2);
            let p3 = e_ptr.add((h0 - 6) * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p0)));
            let c1 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p1.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p1)));
            let c2 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p2.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p2)));
            let c3 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p3.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p3)));
            let corr4 = hsum4_512_ps(c0, c1, c2, c3);
            let ener4 = _mm_add_ps(
                _mm_setr_ps(
                    *ep.add(h0 + 16) - *ep.add(h0),
                    *ep.add(h0 + 14) - *ep.add(h0 - 2),
                    *ep.add(h0 + 12) - *ep.add(h0 - 4),
                    *ep.add(h0 + 10) - *ep.add(h0 - 6),
                ),
                eps128,
            );
            let num4 = _mm_mul_ps(corr4, _mm_and_ps(corr4, abs_mask128));
            let mask = _mm_movemask_ps(_mm_cmpgt_ps(num4, _mm_mul_ps(_mm_set1_ps(st.min_top_thresh), ener4)));
            if mask != 0 {
                let score4 = _mm_div_ps(num4, ener4);
                let mut scores = [0.0f32; 4];
                _mm_storeu_ps(scores.as_mut_ptr(), score4);
                st.push(584, 2, scores[0]);
                st.push(588, 2, scores[1]);
                st.push(592, 2, scores[2]);
                st.push(596, 2, scores[3]);
            }
        }
        {
            let h0 = (template_start - 600) >> 1;
            let p0 = e_ptr.add(h0 * 2);
            let c0 = _mm512_fmadd_ps(t1, _mm512_loadu_ps(p0.add(16)), _mm512_mul_ps(t0, _mm512_loadu_ps(p0)));
            let corr = _mm512_reduce_add_ps(c0);
            let ener = (*ep.add(h0 + 16) - *ep.add(h0)) + 1e-6f32;
            st.push(600, 2, (corr * corr.abs()) / ener);
        }

        let mut top_len = st.top_len;
        let best_short = st.best_short;
        let top = st.top;
        if best_short.score > f32::MIN
            && !top[..top_len]
                .iter()
                .any(|c| c.lag.abs_diff(best_short.lag) <= 2)
        {
            top[top_len] = best_short;
            top_len += 1;
        }

        for i in 1..top_len {
            let key = top[i];
            let mut j = i;
            while j > 0 && top[j - 1].lag > key.lag {
                top[j] = top[j - 1];
                j -= 1;
            }
            top[j] = key;
        }
        top_len
    }
}

/// Evaluate 4 consecutive full 32-frame (64-float) lags `[lo, lo+1, lo+2, lo+3]` with AVX-512F
/// and O(1) sliding window energy (saves 12 ZMM energy FMAs + 1 `hsum4_512_ps`).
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
        let score4 = _mm_div_ps(_mm_mul_ps(corr4, _mm_and_ps(corr4, abs_mask)), ener4);
        let mut out = [0.0f32; 4];
        _mm_storeu_ps(out.as_mut_ptr(), score4);
        out
    }
}

/// Evaluate 8 consecutive full 32-frame (64-float) lags `[lo..lo+8]` with AVX-512F
/// and O(1) sliding window energy (saturates both 512-bit FMA ports, saves 28 ZMM energy FMAs).
#[cfg(target_arch = "x86_64")]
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
        const TOP_K: usize = 4;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let mut top = [CoarseCand {
            lag: SUBFRAME_FRAMES,
            radius: 1,
            score: f32::MIN,
        }; TOP_K + 1];
        let top_len = wsola_coarse_scan_avx512(history, &mut top);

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

        let mut best_lag = SUBFRAME_FRAMES;
        let mut best_score = f32::MIN;
        let mut best_sm: Option<f32> = None;
        let mut best_sp: Option<f32> = None;

        for cand in top.iter().take(top_len) {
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

            let threshold = if best_score == f32::MIN {
                f32::MIN
            } else {
                best_score + best_score.abs() * 0.002
            };
            if local_score > threshold {
                best_score = local_score;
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
            parabolic_sub_sample_free(s_m, best_score, s_p)
        } else {
            0.0
        };
        (best_lag, frac)
    }
}

#[cfg(target_arch = "x86_64")]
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

        let lo = center_lag.saturating_sub(4).max(16);
        let hi = (center_lag + 4).min(600);
        let count = hi - lo + 1;
        let mut scores = [0.0f32; 9];
        let mut idx = 0usize;
        if count >= 8 {
            let (s8, mut e_acc) = eval_8_consec_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, lo);
            scores[0..8].copy_from_slice(&s8);
            idx = 8;
            if count == 9 {
                let cp = h_ptr.add((template_start - (lo + 8)) * 2);
                let c0 = _mm512_fmadd_ps(t2, _mm512_loadu_ps(cp.add(32)), _mm512_mul_ps(t0, _mm512_loadu_ps(cp)));
                let c1 = _mm512_fmadd_ps(t3, _mm512_loadu_ps(cp.add(48)), _mm512_mul_ps(t1, _mm512_loadu_ps(cp.add(16))));
                let corr = _mm512_reduce_add_ps(_mm512_add_ps(c0, c1));
                let al = *cp as f64;
                let ar = *cp.add(1) as f64;
                let sl = *cp.add(64) as f64;
                let sr = *cp.add(65) as f64;
                e_acc += (al * al + ar * ar) - (sl * sl + sr * sr);
                let energy = (e_acc.max(0.0) as f32) + 1e-6f32;
                scores[8] = (corr * corr.abs()) / energy;
                idx = 9;
            }
        } else if count >= 4 {
            let s4 = eval_4_lags_full_avx512(h_ptr, template_start, t0, t1, t2, t3, [lo, lo + 1, lo + 2, lo + 3]);
            scores[0..4].copy_from_slice(&s4);
            idx = 4;
        }
        while idx < count {
            scores[idx] = eval_lag(lo + idx);
            idx += 1;
        }

        let mut best_lag = center_lag.clamp(16, 600);
        let mut best_score = f32::MIN;
        let mut best_idx = 0usize;
        for (i, &score) in scores.iter().take(count).enumerate() {
            if score > best_score {
                best_score = score;
                best_lag = lo + i;
                best_idx = i;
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
        while i + 16 <= len {
            let h0 = _mm512_loadu_ps(hist_ptr.add(i));
            let h1 = _mm512_loadu_ps(hist_ptr.add(i + 2));
            let out = _mm512_mul_ps(_mm512_fmadd_ps(_mm512_sub_ps(h1, h0), v_a1, h0), v_scale);
            _mm512_storeu_ps(dst_ptr.add(i), out);
            i += 16;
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
    raw_plc: &[f32; SUBFRAME_STEREO_SAMPLES],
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
        let rp = raw_plc.as_ptr();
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
                let pred_l = (last_l + slope_l * (i as f32)).clamp(-1.0, 1.0);
                let pred_r = (last_r + slope_r * (i as f32)).clamp(-1.0, 1.0);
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

/// Single-entry fused AVX-512 WSOLA synthesis + attenuation/crossfade + continuation tail.
/// Eliminates repeated `is_x86_feature_detected!` checks and cross-target-feature call overhead,
/// and writes directly into `raw_dst` (which can alias the disjoint next slot of `history_buf`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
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

        let mut cycle_off = 0usize;
        let mut pos = 0usize;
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
    raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    plc_recovery_tail: &mut [f32; CROSSFADE_FRAMES * 2],
    consecutive_plc_count: u32,
    last_pitch_lag: Option<usize>,
    last_l: f32,
    last_r: f32,
    xfade_lut: &[[f32; 16]; 17],
    xfade_stereo_lut: &[[f32; 32]; 17],
) -> Option<usize> {
    unsafe {
        let recent_peak = max_abs_f32_avx512(&hist[(HISTORY_FRAMES - SUBFRAME_FRAMES) * 2..]);
        if recent_peak < 0.0015 {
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
                refine_pitch_period_local_avx512(hist, prev_lag)
            } else {
                find_best_pitch_period_avx512(hist)
            }
        } else {
            find_best_pitch_period_avx512(hist)
        };
        let prev_l = hist[(HISTORY_FRAMES - 2) * 2];
        let prev_r = hist[(HISTORY_FRAMES - 2) * 2 + 1];
        let slope_l = last_l - prev_l;
        let slope_r = last_r - prev_r;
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
        Some(pitch_lag)
    }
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
    /// Cached WSOLA pitch lag from the previous PLC tick so consecutive PLC
    /// subframes only need a fast ±4 lag refinement instead of a full search.
    last_pitch_lag: Option<usize>,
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
    xfade_lut: &'static [[f32; 16]; 17],
    #[cfg(target_arch = "x86_64")]
    xfade_stereo_lut: &'static [[f32; 32]; 17],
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
            last_pitch_lag: None,
            last_pop_was_fec: false,
            pending_fade_in: true,
            pending_declick: false,
            #[cfg(target_arch = "x86_64")]
            has_avx512f: std::arch::is_x86_feature_detected!("avx512f"),
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
            xfade_lut: plc_xfade_cos_lut(),
            #[cfg(target_arch = "x86_64")]
            xfade_stereo_lut: plc_xfade_cos_lut_stereo(),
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
        self.last_played = [0.0; 2];
        self.plc_recovery_tail.fill(0.0);
        self.consecutive_plc_count = 0;
        self.consecutive_external_plc_count = 0;
        self.last_pitch_lag = None;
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
            for i in 0..CROSSFADE_FRAMES {
                let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
                let w = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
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
                // avoids smearing high-frequency tones across a 48-frame DC hold.
                let (lag, frac) = self.find_best_pitch_period();
                for i in 0..CROSSFADE_FRAMES {
                    let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
                    let w = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
                    let (hl, hr) = self.sample_wsola_at(lag, frac, i);
                    out[i * 2] = hl * w + out[i * 2] * (1.0 - w);
                    out[i * 2 + 1] = hr * w + out[i * 2 + 1] * (1.0 - w);
                }
            } else {
                let [last_l, last_r] = self.last_played;
                // 48 frames = 1.0 ms C1-continuous convex raised-cosine crossfade:
                // hides DC steps without ever overshooting ±1.0 and slamming the limiter.
                const SPLICE_FRAMES: usize = 48;
                for i in 0..SPLICE_FRAMES {
                    let alpha = (i as f32) / (SPLICE_FRAMES as f32);
                    let w = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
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

    /// Smoothly integrate a frame decoded outside `ZeroJitterSequencer`
    /// (decode-at-pop Opus / CELT PLC), keeping history and crossfades coherent.
    #[inline]
    pub fn finalize_external_frame(&mut self, out: &mut [f32; SUBFRAME_STEREO_SAMPLES], is_plc: bool) {
        for s in out.iter_mut() {
            *s = Self::sanitize_sample(*s);
        }
        if self.consecutive_plc_count > 0 {
            // Smoothly splice both WSOLA -> real Opus and WSOLA -> CELT PLC
            // using the active WSOLA continuation tail before clearing PLC state.
            for i in 0..CROSSFADE_FRAMES {
                let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
                let w_in = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
                out[i * 2] = out[i * 2] * w_in + self.plc_recovery_tail[i * 2] * (1.0 - w_in);
                out[i * 2 + 1] =
                    out[i * 2 + 1] * w_in + self.plc_recovery_tail[i * 2 + 1] * (1.0 - w_in);
            }
            self.consecutive_plc_count = 0;
            self.last_pitch_lag = None;
            self.pending_declick = false;
        }
        if is_plc {
            // Mirror WSOLA's 40..60 ms fade-to-silence window on sustained
            // external CELT PLC runs so extended outages decay cleanly instead
            // of looping residual buzz, and declick the first recovery frame.
            self.consecutive_external_plc_count =
                self.consecutive_external_plc_count.saturating_add(1);
            let cnt = self.consecutive_external_plc_count;
            if cnt > 24 {
                out.fill(0.0);
            } else if cnt > 16 {
                let prev_gain = 1.0 - ((cnt - 17) as f32) / 8.0;
                let next_gain = 1.0 - ((cnt - 16) as f32) / 8.0;
                let denom = (SUBFRAME_FRAMES - 1).max(1) as f32;
                for i in 0..SUBFRAME_FRAMES {
                    let g = prev_gain + (next_gain - prev_gain) * ((i as f32) / denom);
                    out[i * 2] *= g;
                    out[i * 2 + 1] *= g;
                }
            }
        } else if self.consecutive_external_plc_count > 0 {
            if self.consecutive_external_plc_count > 16 {
                self.pending_declick = true;
            }
            self.consecutive_external_plc_count = 0;
        }
        if !is_plc {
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
            {
                if self.has_avx512f {
                    // SAFETY: `dst_off + SUBFRAME_STEREO_SAMPLES <= HISTORY_BUF_LEN`.
                    unsafe {
                        fast_copy_240_avx512(frame.as_ptr(), self.history_buf.as_mut_ptr().add(dst_off));
                    }
                    self.hist_head += SUBFRAME_STEREO_SAMPLES;
                    return;
                }
            }
            self.history_buf[dst_off..dst_off + SUBFRAME_STEREO_SAMPLES].copy_from_slice(frame);
            self.hist_head += SUBFRAME_STEREO_SAMPLES;
        } else {
            // Compact once every 16 subframes: copy last 1,200 floats to index 0, append 240.
            const KEEP: usize = HISTORY_STEREO_SAMPLES - SUBFRAME_STEREO_SAMPLES;
            let src_off = self.hist_head + SUBFRAME_STEREO_SAMPLES;
            #[cfg(target_arch = "x86_64")]
            {
                if self.has_avx512f {
                    unsafe {
                        compact_history_1200_avx512(
                            self.history_buf.as_ptr().add(src_off),
                            self.history_buf.as_mut_ptr(),
                        );
                        fast_copy_240_avx512(frame.as_ptr(), self.history_buf.as_mut_ptr().add(KEEP));
                    }
                    self.hist_head = 0;
                    return;
                }
            }
            self.history_buf.copy_within(src_off..src_off + KEEP, 0);
            self.history_buf[KEEP..HISTORY_STEREO_SAMPLES].copy_from_slice(frame);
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
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                // SAFETY: Fixed-size [f32; 64] arrays and gated by AVX2+FMA detection.
                return unsafe { eval_lag_direct_avx2_fma(tmpl, cand) };
            }
        }
        eval_lag_direct_scalar(tmpl, cand)
    }

    #[inline]
    fn parabolic_sub_sample(s_m: f32, best_score: f32, s_p: f32) -> f32 {
        let denom = 2.0 * (s_m - 2.0 * best_score + s_p);
        if denom.abs() > 1e-9 && s_m < best_score && s_p < best_score {
            ((s_m - s_p) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        }
    }

    /// Fast ±4 lag local refinement around a cached pitch period for consecutive
    /// PLC ticks, avoiding the 720-frame prefix scan and full 16..=600 search.
    #[inline]
    fn refine_pitch_period_local(&self, center_lag: usize) -> (usize, f32) {
        #[cfg(target_arch = "x86_64")]
        {
            if self.has_avx512f {
                // SAFETY: Fixed-size history [f32; 1440] and gated by AVX-512F detection.
                return unsafe { refine_pitch_period_local_avx512(self.history_slice(), center_lag) };
            }
            if self.has_avx2_fma {
                // SAFETY: Fixed-size history [f32; 1440] and gated by AVX2+FMA detection.
                return unsafe { refine_pitch_period_local_avx2_fma(self.history_slice(), center_lag) };
            }
        }
        self.refine_pitch_period_local_scalar(center_lag)
    }

    #[inline]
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
        const HALF_HISTORY: usize = HISTORY_FRAMES / 2;
        const HALF_CROSSFADE: usize = CROSSFADE_FRAMES / 2;
        const TOP_K: usize = 4;
        let template_start = HISTORY_FRAMES - CROSSFADE_FRAMES;
        let mut prefix_e_even = [0.0f64; HALF_HISTORY + 1];
        let mut prefix_e_odd = [0.0f64; HALF_HISTORY + 1];
        let mut run_even = 0.0f64;
        let mut run_odd = 0.0f64;
        for j in 0..HALF_HISTORY {
            let base = j * 4;
            let le = self.history_slice()[base] as f64;
            let re = self.history_slice()[base + 1] as f64;
            run_even += le * le + re * re;
            prefix_e_even[j + 1] = run_even;

            let lo = self.history_slice()[base + 2] as f64;
            let ro = self.history_slice()[base + 3] as f64;
            run_odd += lo * lo + ro * ro;
            prefix_e_odd[j + 1] = run_odd;
        }

        let mut tmpl_even = [0.0f32; CROSSFADE_FRAMES];
        for k in 0..HALF_CROSSFADE {
            let src_idx = (template_start + k * 2) * 2;
            tmpl_even[k * 2] = self.history_slice()[src_idx];
            tmpl_even[k * 2 + 1] = self.history_slice()[src_idx + 1];
        }

        let eval_lag_coarse = |lag: usize| -> f32 {
            let cand_start = template_start - lag;
            let base = cand_start * 2;
            let h = &self.history_slice()[base..base + CROSSFADE_FRAMES * 2];
            let mut c0 = 0.0f32;
            let mut c1 = 0.0f32;
            let mut c2 = 0.0f32;
            let mut c3 = 0.0f32;
            let mut k = 0usize;
            while k < HALF_CROSSFADE {
                let ti = k * 2;
                let hi = k * 4;
                c0 += tmpl_even[ti] * h[hi];
                c1 += tmpl_even[ti + 1] * h[hi + 1];
                c2 += tmpl_even[ti + 2] * h[hi + 4];
                c3 += tmpl_even[ti + 3] * h[hi + 5];
                k += 2;
            }
            let corr = (c0 + c1) + (c2 + c3);
            let half = cand_start >> 1;
            let e_raw = if (cand_start & 1) == 0 {
                prefix_e_even[half + HALF_CROSSFADE] - prefix_e_even[half]
            } else {
                prefix_e_odd[half + HALF_CROSSFADE] - prefix_e_odd[half]
            };
            let energy = (e_raw.max(0.0) as f32) + 1e-6f32;
            (corr * corr.abs()) / energy
        };

        let mut top_len = 0usize;
        let mut best_short = CoarseCand {
            lag: SUBFRAME_FRAMES,
            radius: 1,
            score: f32::MIN,
        };

        let mut push_cand = |lag: usize, radius: usize, score: f32| {
            if lag <= 120 {
                let short_thresh = if best_short.score == f32::MIN {
                    f32::MIN
                } else {
                    best_short.score + best_short.score.abs() * 0.002
                };
                if score > short_thresh {
                    best_short = CoarseCand { lag, radius, score };
                }
            }
            for item in top.iter_mut().take(top_len) {
                if item.lag.abs_diff(lag) <= 5 {
                    if score > item.score {
                        *item = CoarseCand { lag, radius, score };
                    }
                    return;
                }
            }
            if top_len < TOP_K {
                top[top_len] = CoarseCand { lag, radius, score };
                top_len += 1;
            } else {
                let mut min_idx = 0usize;
                for idx in 1..TOP_K {
                    if top[idx].score < top[min_idx].score {
                        min_idx = idx;
                    }
                }
                let min_s = top[min_idx].score;
                if score > min_s + min_s.abs() * 0.002 {
                    top[min_idx] = CoarseCand { lag, radius, score };
                }
            }
        };

        for lag in 16..=64 {
            push_cand(lag, 1, eval_lag_coarse(lag));
        }
        for lag in (66..=120).step_by(2) {
            push_cand(lag, 1, eval_lag_coarse(lag));
        }
        for lag in (124..=600).step_by(4) {
            push_cand(lag, 2, eval_lag_coarse(lag));
        }

        if best_short.score > f32::MIN
            && !top[..top_len]
                .iter()
                .any(|c| c.lag.abs_diff(best_short.lag) <= 2)
        {
            top[top_len] = best_short;
            top_len += 1;
        }

        for i in 1..top_len {
            let key = top[i];
            let mut j = i;
            while j > 0 && top[j - 1].lag > key.lag {
                top[j] = top[j - 1];
                j -= 1;
            }
            top[j] = key;
        }
        top_len
    }

    #[inline]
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

            let threshold = if best_score == f32::MIN {
                f32::MIN
            } else {
                best_score + best_score.abs() * 0.002
            };
            if local_score > threshold {
                best_score = local_score;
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
            Self::parabolic_sub_sample(s_m, best_score, s_p)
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
                        for i in 0..CROSSFADE_FRAMES {
                            let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
                            let w_in = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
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
                        // Splice primary <-> FEC and FEC <-> FEC boundaries by fading
                        // the slope-predicted boundary error to zero over 0.17 ms,
                        // preserving the incoming waveform's slope without DC flat-spots.
                        let [last_l, last_r] = self.last_played;
                        let prev_l = self.history_slice()[(HISTORY_FRAMES - 2) * 2];
                        let prev_r = self.history_slice()[(HISTORY_FRAMES - 2) * 2 + 1];
                        let pred0_l = (last_l + (last_l - prev_l)).clamp(-1.0, 1.0);
                        let pred0_r = (last_r + (last_r - prev_r)).clamp(-1.0, 1.0);
                        let err_l = pred0_l - out[0];
                        let err_r = pred0_r - out[1];
                        for i in 0..FEC_DECLICK_FRAMES {
                            let alpha = (i as f32) / ((FEC_DECLICK_FRAMES - 1) as f32);
                            let w = 0.5 * (1.0 + (alpha * std::f32::consts::PI).cos());
                            out[i * 2] = (out[i * 2] + err_l * w).clamp(-1.0, 1.0);
                            out[i * 2 + 1] = (out[i * 2 + 1] + err_r * w).clamp(-1.0, 1.0);
                        }
                        self.pending_declick = false;
                    }

                    self.last_pop_was_fec = cur_status == STATUS_HEALED_BY_FEC;
                    if self.consecutive_external_plc_count > 16 {
                        self.pending_declick = true;
                    }
                    self.consecutive_external_plc_count = 0;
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
        #[cfg(target_arch = "x86_64")]
        {
            if self.has_avx512f {
                const MAX_HEAD: usize = HIST_SLACK_SLOTS * SUBFRAME_STEREO_SAMPLES;
                let [last_l, last_r] = self.last_played;
                if self.hist_head < MAX_HEAD {
                    let split = self.hist_head + HISTORY_STEREO_SAMPLES;
                    let (head_slice, tail_slice) = self.history_buf.split_at_mut(split);
                    let hist: &[f32; HISTORY_STEREO_SAMPLES] =
                        (&head_slice[self.hist_head..]).try_into().unwrap();
                    let raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES] =
                        (&mut tail_slice[..SUBFRAME_STEREO_SAMPLES]).try_into().unwrap();
                    if let Some(pitch_lag) = unsafe {
                        plc_step_avx512(
                            hist,
                            raw_dst,
                            out,
                            &mut self.plc_recovery_tail,
                            self.consecutive_plc_count,
                            self.last_pitch_lag,
                            last_l,
                            last_r,
                            self.xfade_lut,
                            self.xfade_stereo_lut,
                        )
                    } {
                        self.last_pitch_lag = Some(pitch_lag);
                        self.hist_head += SUBFRAME_STEREO_SAMPLES;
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
                    if let Some(pitch_lag) = unsafe {
                        plc_step_avx512(
                            hist,
                            &mut raw_plc,
                            out,
                            &mut self.plc_recovery_tail,
                            self.consecutive_plc_count,
                            self.last_pitch_lag,
                            last_l,
                            last_r,
                            self.xfade_lut,
                            self.xfade_stereo_lut,
                        )
                    } {
                        self.last_pitch_lag = Some(pitch_lag);
                        self.append_to_history(&raw_plc);
                        self.last_pop_was_fec = false;
                        self.last_played = [
                            out[SUBFRAME_STEREO_SAMPLES - 2],
                            out[SUBFRAME_STEREO_SAMPLES - 1],
                        ];
                        return STATUS_EMPTY;
                    }
                }
            }
        }
        // Quiet fade-outs / between-song silence (<-56 dBFS): ramp cleanly to digital silence.
        let recent_peak = max_abs_f32(&self.history_slice()[(HISTORY_FRAMES - SUBFRAME_FRAMES) * 2..]);
        if recent_peak < 0.0015 {
            let [last_l, last_r] = self.last_played;
            for i in 0..SUBFRAME_FRAMES {
                let w = if i < CROSSFADE_FRAMES {
                    let alpha = (i as f32) / (CROSSFADE_FRAMES as f32);
                    0.5 * (1.0 + (alpha * std::f32::consts::PI).cos())
                } else {
                    0.0
                };
                out[i * 2] = last_l * w;
                out[i * 2 + 1] = last_r * w;
            }
            self.plc_recovery_tail.fill(0.0);
            self.last_pitch_lag = None;
            self.last_pop_was_fec = false;
            self.last_played = [
                out[SUBFRAME_STEREO_SAMPLES - 2],
                out[SUBFRAME_STEREO_SAMPLES - 1],
            ];
            self.append_to_history(out);
            return STATUS_EMPTY;
        }

        let (start_attenuation, target_attenuation) = if self.consecutive_plc_count == 1 {
            (1.0f32, 0.90f32)
        } else if self.consecutive_plc_count <= 16 {
            (0.85f32, 0.85f32)
        } else if self.consecutive_plc_count <= 24 {
            // Fade smoothly to digital silence between 40 ms and 60 ms so long
            // stock-OS Wi-Fi scan freezes never loop as metallic buzz.
            let prev_frac = ((self.consecutive_plc_count - 17) as f32) / 8.0;
            let next_frac = ((self.consecutive_plc_count - 16) as f32) / 8.0;
            ((1.0 - prev_frac) * 0.85, (1.0 - next_frac) * 0.85)
        } else {
            (0.0f32, 0.0f32)
        };
        let (pitch_lag, pitch_frac) = if self.consecutive_plc_count > 1 {
            if let Some(prev_lag) = self.last_pitch_lag {
                self.refine_pitch_period_local(prev_lag)
            } else {
                self.find_best_pitch_period()
            }
        } else {
            self.find_best_pitch_period()
        };
        self.last_pitch_lag = Some(pitch_lag);

        let [last_l, last_r] = self.last_played;
        let prev_l = self.history_slice()[(HISTORY_FRAMES - 2) * 2];
        let prev_r = self.history_slice()[(HISTORY_FRAMES - 2) * 2 + 1];
        let slope_l = last_l - prev_l;
        let slope_r = last_r - prev_r;

        // Precompute constant integer offset & fractional linear interpolation
        // weights once outside the 152-frame synthesis loop (eliminating 152+
        // float clamp/floor/cast ops and per-sample OnceLock lookups).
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
            &plc_xfade_cos_lut()[xfade]
        } else {
            &[0.0f32; 16]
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
        let is_tick1 = self.consecutive_plc_count == 1;

        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx512f") {
                const MAX_HEAD: usize = HIST_SLACK_SLOTS * SUBFRAME_STEREO_SAMPLES;
                let xfade_stereo_row = if use_xfade {
                    &plc_xfade_cos_lut_stereo()[xfade]
                } else {
                    &[0.0f32; 32]
                };
                if self.hist_head < MAX_HEAD {
                    // Zero-copy direct-to-history synthesis (15/16 of subframes!):
                    // `hist` (`[hist_head..hist_head+1440]`) and `dst` (`[hist_head+1440..hist_head+1680]`)
                    // are strictly disjoint slices of `self.history_buf`.
                    let split = self.hist_head + HISTORY_STEREO_SAMPLES;
                    let (head_slice, tail_slice) = self.history_buf.split_at_mut(split);
                    let hist = &head_slice[self.hist_head..];
                    let raw_dst: &mut [f32; SUBFRAME_STEREO_SAMPLES] =
                        (&mut tail_slice[..SUBFRAME_STEREO_SAMPLES]).try_into().unwrap();
                    unsafe {
                        synthesize_wsola_avx512(
                            hist,
                            raw_dst,
                            out,
                            &mut self.plc_recovery_tail,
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
                            is_tick1,
                            last_l,
                            last_r,
                            slope_l,
                            slope_r,
                        );
                    }
                    self.hist_head += SUBFRAME_STEREO_SAMPLES;
                } else {
                    let mut raw_plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let hist = &self.history_buf[self.hist_head..self.hist_head + HISTORY_STEREO_SAMPLES];
                    unsafe {
                        synthesize_wsola_avx512(
                            hist,
                            &mut raw_plc,
                            out,
                            &mut self.plc_recovery_tail,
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
                            is_tick1,
                            last_l,
                            last_r,
                            slope_l,
                            slope_r,
                        );
                    }
                    self.append_to_history(&raw_plc);
                }
                self.last_pop_was_fec = false;
                self.last_played = [
                    out[SUBFRAME_STEREO_SAMPLES - 2],
                    out[SUBFRAME_STEREO_SAMPLES - 1],
                ];
                return STATUS_EMPTY;
            }
        }

        let hist = &self.history_buf[self.hist_head..self.hist_head + HISTORY_FRAMES * 2];
        let sample_cycle_fast = |off: usize| -> (f32, f32) {
            let idx = base_start + off;
            let (l0, r0) = if clamp_last && idx >= HISTORY_FRAMES - 1 {
                (hist[(HISTORY_FRAMES - 1) * 2], hist[(HISTORY_FRAMES - 1) * 2 + 1])
            } else {
                let p = idx * 2;
                let hl0 = hist[p];
                let hr0 = hist[p + 1];
                (hl0 + (hist[p + 2] - hl0) * a1, hr0 + (hist[p + 3] - hr0) * a1)
            };
            if use_xfade && off >= xfade_start {
                let k = off - xfade_start;
                let w_in = xfade_row[k];
                let p2 = (next_start + off) * 2;
                let n_l0 = hist[p2];
                let n_r0 = hist[p2 + 1];
                let l1 = n_l0 + (hist[p2 + 2] - n_l0) * a2;
                let r1 = n_r0 + (hist[p2 + 3] - n_r0) * a2;
                (l0 + (l1 - l0) * w_in, r0 + (r1 - r0) * w_in)
            } else {
                (l0, r0)
            }
        };

        let mut raw_plc_uninit = std::mem::MaybeUninit::<[f32; SUBFRAME_STEREO_SAMPLES]>::uninit();
        let mut cycle_off = 0usize;
        let raw_ptr = raw_plc_uninit.as_mut_ptr() as *mut f32;
        let atten_step =
            (target_attenuation - start_attenuation) / ((SUBFRAME_FRAMES - 1) as f32);
        let mut attenuation = start_attenuation;
        for i in 0..SUBFRAME_FRAMES {
            let (raw_l, raw_r) = sample_cycle_fast(cycle_off);
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
            unsafe {
                *raw_ptr.add(i * 2) = raw_l;
                *raw_ptr.add(i * 2 + 1) = raw_r;
            }

            let mut l = raw_l * attenuation;
            let mut r = raw_r * attenuation;
            attenuation += atten_step;

            if is_tick1 {
                if i < PLC_ONSET_SPLICE_FRAMES {
                    let w_in = PLC_ONSET_COS_LUT[i];
                    let pred_l = (last_l + slope_l * (i as f32)).clamp(-1.0, 1.0);
                    let pred_r = (last_r + slope_r * (i as f32)).clamp(-1.0, 1.0);
                    l = pred_l * (1.0 - w_in) + l * w_in;
                    r = pred_r * (1.0 - w_in) + r * w_in;
                }
            } else if i < CROSSFADE_FRAMES {
                let w_in = PLC_CONSEC_COS_LUT[i];
                l = self.plc_recovery_tail[i * 2] * (1.0 - w_in) + l * w_in;
                r = self.plc_recovery_tail[i * 2 + 1] * (1.0 - w_in) + r * w_in;
            }

            out[i * 2] = l;
            out[i * 2 + 1] = r;
        }

        // Prepare continuation tail at the current output attenuation for the next
        // PLC frame or real packet recovery.
        for i in 0..CROSSFADE_FRAMES {
            let (rl, rr) = sample_cycle_fast(cycle_off);
            cycle_off += 1;
            if cycle_off == pitch_lag {
                cycle_off = 0;
            }
            self.plc_recovery_tail[i * 2] = rl * target_attenuation;
            self.plc_recovery_tail[i * 2 + 1] = rr * target_attenuation;
        }

        self.last_pop_was_fec = false;
        self.last_played = [
            out[SUBFRAME_STEREO_SAMPLES - 2],
            out[SUBFRAME_STEREO_SAMPLES - 1],
        ];
        // SAFETY: All 240 elements of `raw_plc_uninit` were written above.
        self.append_to_history(unsafe { raw_plc_uninit.assume_init_ref() });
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
                last_sample = v;
            }
            assert!(seq.push_primary(s, &frame));
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(seq.pop_next(s, &mut out), STATUS_PRIMARY_LOSSLESS);
        }

        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(seq.pop_next(3, &mut plc_out), STATUS_EMPTY);

        // The old code multiplied the first extrapolated sample by 0.90,
        // producing a -1 dB step from the last real sample.
        assert!(
            (plc_out[0] - last_sample).abs() < 1e-4,
            "PLC onset stepped from {} to {}",
            last_sample,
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
}
