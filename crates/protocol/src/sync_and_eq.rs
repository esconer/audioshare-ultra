//! Microsecond Group Sync, Spatial Channel Routing, Audiophile Bauer Crossfeed & Studio EQ.

/// Clamp finite samples to `[-1.0e6, 1.0e6]` and replace NaN/Inf with `0.0`
/// so extreme driver glitches cannot overflow filter state to `Inf`/`NaN`.
#[inline(always)]
fn sanitize_audio_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-1.0e6, 1.0e6)
    } else {
        0.0
    }
}

/// Bulk branchless AVX2 sanitization: replaces NaN/Inf with `0.0`, clamps
/// finite samples to `[-1.0e6, 1.0e6]`, and adds `anti_denormal`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sanitize_audio_slice_avx2(samples: &mut [f32], anti_denormal: f32) {
    unsafe {
        use core::arch::x86_64::*;
        let len = samples.len();
        let ptr = samples.as_mut_ptr();
        let v_abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
        let v_inf = _mm256_set1_ps(f32::INFINITY);
        let v_max = _mm256_set1_ps(1.0e6);
        let v_min = _mm256_set1_ps(-1.0e6);
        let v_ad = _mm256_set1_ps(anti_denormal);

        let mut i = 0usize;
        while i + 16 <= len {
            let x0 = _mm256_loadu_ps(ptr.add(i));
            let x1 = _mm256_loadu_ps(ptr.add(i + 8));
            let m0 = _mm256_cmp_ps(_mm256_and_ps(x0, v_abs_mask), v_inf, _CMP_LT_OQ);
            let m1 = _mm256_cmp_ps(_mm256_and_ps(x1, v_abs_mask), v_inf, _CMP_LT_OQ);
            let c0 = _mm256_min_ps(_mm256_max_ps(x0, v_min), v_max);
            let c1 = _mm256_min_ps(_mm256_max_ps(x1, v_min), v_max);
            let r0 = _mm256_add_ps(_mm256_and_ps(c0, m0), v_ad);
            let r1 = _mm256_add_ps(_mm256_and_ps(c1, m1), v_ad);
            _mm256_storeu_ps(ptr.add(i), r0);
            _mm256_storeu_ps(ptr.add(i + 8), r1);
            i += 16;
        }
        while i + 8 <= len {
            let x0 = _mm256_loadu_ps(ptr.add(i));
            let m0 = _mm256_cmp_ps(_mm256_and_ps(x0, v_abs_mask), v_inf, _CMP_LT_OQ);
            let c0 = _mm256_min_ps(_mm256_max_ps(x0, v_min), v_max);
            _mm256_storeu_ps(ptr.add(i), _mm256_add_ps(_mm256_and_ps(c0, m0), v_ad));
            i += 8;
        }
        while i < len {
            *ptr.add(i) = sanitize_audio_sample(*ptr.add(i)) + anti_denormal;
            i += 1;
        }
    }
}

/// 1. Spatial Channel Role for Multi-Phone Stereo Pairing & 5.1/7.1 Rear Surround
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelRole {
    /// Normal Stereo (L, R)
    Stereo = 0,
    /// Left Speaker Only (Both speakers play Left channel for 2-phone physical stereo pair)
    LeftMono = 1,
    /// Right Speaker Only (Both speakers play Right channel)
    RightMono = 2,
    /// Center Vocal / Dialogue Extraction: Mid = (L + R) * 0.5
    CenterDialogue = 3,
    /// Side/Surround Difference Extraction: Side = (L - R) * 0.5
    SurroundAmbient = 4,
}

impl ChannelRole {
    pub fn from_u8(val: u8) -> Self {
        match val {
            1 => Self::LeftMono,
            2 => Self::RightMono,
            3 => Self::CenterDialogue,
            4 => Self::SurroundAmbient,
            _ => Self::Stereo,
        }
    }

    #[inline]
    pub fn apply_in_place(self, stereo_samples: &mut [f32]) {
        // Hoisted 4x-unrolled read-only peak scan: zero memory writes on clean
        // `Stereo` audio, and guarantees every sample (including any trailing
        // odd element) is sanitized before the branchless role loops below.
        StereoBiquad::sanitize_slice_hoisted_scalar(stereo_samples);
        match self {
            Self::Stereo => {}
            Self::LeftMono => {
                for frame in stereo_samples.as_chunks_mut::<2>().0 {
                    frame[1] = frame[0];
                }
            }
            Self::RightMono => {
                for frame in stereo_samples.as_chunks_mut::<2>().0 {
                    frame[0] = frame[1];
                }
            }
            Self::CenterDialogue => {
                // -6 dB center law. A coherent center (L == R == 1.0)
                // previously became 1.414 on both speakers because the
                // 0.7071 constant-power factor doubled the sum. 0.5 keeps
                // full-scale center content at full scale.
                for frame in stereo_samples.as_chunks_mut::<2>().0 {
                    let mid = (frame[0] + frame[1]) * 0.5;
                    frame[0] = mid;
                    frame[1] = mid;
                }
            }
            Self::SurroundAmbient => {
                // Also -6 dB: anti-phase input (L = -R = 1.0) produced
                // +/-1.414 and clipped. Side extraction remains exactly
                // anti-phase between the ears by design; scaling it down
                // only fixes the overload.
                for frame in stereo_samples.as_chunks_mut::<2>().0 {
                    let side = (frame[0] - frame[1]) * 0.5;
                    frame[0] = side;
                    frame[1] = -side;
                }
            }
        }
    }
}

/// Zero-click matrix blender for live [`ChannelRole`] switching.
///
/// Switching directly between `(L, R)` and `(L, L)` or `((L+R)/2, (L+R)/2)` in
/// one sample produces an audible step click. This blender slews the 2x2
/// routing matrix over ~3 ms and bypasses at zero cost once settled on Stereo.
pub struct ChannelRoleBlender {
    ll: f32,
    lr: f32,
    rl: f32,
    rr: f32,
}

impl Default for ChannelRoleBlender {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelRoleBlender {
    pub const fn new() -> Self {
        Self {
            ll: 1.0,
            lr: 0.0,
            rl: 0.0,
            rr: 1.0,
        }
    }

    #[inline]
    fn target_matrix(role: ChannelRole) -> (f32, f32, f32, f32) {
        match role {
            ChannelRole::Stereo => (1.0, 0.0, 0.0, 1.0),
            ChannelRole::LeftMono => (1.0, 0.0, 1.0, 0.0),
            ChannelRole::RightMono => (0.0, 1.0, 0.0, 1.0),
            ChannelRole::CenterDialogue => (0.5, 0.5, 0.5, 0.5),
            ChannelRole::SurroundAmbient => (0.5, -0.5, -0.5, 0.5),
        }
    }

    #[inline]
    pub fn process_in_place(&mut self, role: ChannelRole, stereo_samples: &mut [f32]) {
        let (t_ll, t_lr, t_rl, t_rr) = Self::target_matrix(role);
        let settled = (self.ll - t_ll).abs() <= 1.0e-5
            && (self.lr - t_lr).abs() <= 1.0e-5
            && (self.rl - t_rl).abs() <= 1.0e-5
            && (self.rr - t_rr).abs() <= 1.0e-5;
        if settled {
            self.ll = t_ll;
            self.lr = t_lr;
            self.rl = t_rl;
            self.rr = t_rr;
            role.apply_in_place(stereo_samples);
            return;
        }
        const ALPHA: f32 = 0.008; // ~2.6 ms time constant @ 48 kHz
        for frame in stereo_samples.as_chunks_mut::<2>().0 {
            self.ll += ALPHA * (t_ll - self.ll);
            self.lr += ALPHA * (t_lr - self.lr);
            self.rl += ALPHA * (t_rl - self.rl);
            self.rr += ALPHA * (t_rr - self.rr);
            let l = sanitize_audio_sample(frame[0]);
            let r = sanitize_audio_sample(frame[1]);
            frame[0] = l * self.ll + r * self.lr;
            frame[1] = l * self.rl + r * self.rr;
        }
        if stereo_samples.len() % 2 == 1 {
            if let Some(last) = stereo_samples.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }
    }
}

/// 2. Audiophile Bauer Stereophonic-to-Binaural Headphone Crossfeed (0.00ms Lookahead!)
///
/// Simulates studio monitor speakers at +/- 30 degrees by feeding a 270us (13-sample @ 48kHz)
/// delayed, 700Hz low-pass filtered cross-signal into the opposite ear.
pub struct BauerCrossfeedFilter {
    delay_l: [f32; 16],
    delay_r: [f32; 16],
    idx: usize,
    lp_l: f32,
    lp_r: f32,
    wet_mix: f32,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

impl BauerCrossfeedFilter {
    pub fn new() -> Self {
        Self {
            delay_l: [0.0; 16],
            delay_r: [0.0; 16],
            idx: 0,
            lp_l: 0.0,
            lp_r: 0.0,
            wet_mix: 0.0,
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    pub fn reset_state(&mut self) {
        self.delay_l = [0.0; 16];
        self.delay_r = [0.0; 16];
        self.idx = 0;
        self.lp_l = 0.0;
        self.lp_r = 0.0;
    }

    #[inline]
    pub fn process_in_place(&mut self, stereo: &mut [f32]) {
        self.wet_mix = 1.0;
        self.process_with_enable(stereo, true);
    }

    /// Click-free crossfeed toggle: ramps wet/dry smoothly over ~8 ms when
    /// enabled or disabled, and clears delay state cleanly once fully bypassed.
    #[inline]
    pub fn process_with_enable(&mut self, stereo: &mut [f32], enabled: bool) {
        if !enabled && self.wet_mix <= 1.0e-5 {
            if self.wet_mix > 0.0 {
                self.wet_mix = 0.0;
                self.delay_l = [0.0; 16];
                self.delay_r = [0.0; 16];
                self.lp_l = 0.0;
                self.lp_r = 0.0;
            }
            return;
        }

        const ANTI_DENORMAL: f32 = 1.0e-25;
        // 700 Hz 1-pole low-pass coefficient at 48kHz: 1 - exp(-2*pi*700/48000)
        const ALPHA_700HZ: f32 = 0.0875;
        const DIRECT_GAIN: f32 = 0.78;
        const CROSS_GAIN: f32 = 0.22; // DIRECT_GAIN + CROSS_GAIN == 1.00 (0.0 dB unity center)
        const ITD_SAMPLES: usize = 7; // 146 us ITD (+/-30 deg studio monitor angle, no 1.8kHz notch)
        const RAMP_STEP: f32 = 1.0 / 384.0; // ~8 ms smooth ramp @ 48 kHz

        // Steady-state fast path: fully wet and enabled (no per-sample ramp/branch).
        if enabled && self.wet_mix >= 1.0 {
            #[cfg(target_arch = "x86_64")]
            {
                let n_frames = stereo.len() / 2;
                if n_frames >= 8 && self.has_avx2_fma {
                    // SAFETY: `stereo[..n_frames * 2]` is in-bounds and gated 1-to-1 by AVX2+FMA detection.
                    unsafe {
                        self.process_steady_avx2_fma(&mut stereo[..n_frames * 2]);
                    }
                    if stereo.len() % 2 == 1 {
                        if let Some(last) = stereo.last_mut() {
                            *last = sanitize_audio_sample(*last);
                        }
                    }
                    return;
                }
            }
            self.process_steady_scalar(stereo);
            if stereo.len() % 2 == 1 {
                if let Some(last) = stereo.last_mut() {
                    *last = sanitize_audio_sample(*last);
                }
            }
            return;
        }

        for frame in stereo.as_chunks_mut::<2>().0 {
            let in_l = sanitize_audio_sample(frame[0]) + ANTI_DENORMAL;
            let in_r = sanitize_audio_sample(frame[1]) + ANTI_DENORMAL;

            // Low-pass filter current samples (head shadow simulation)
            self.lp_l += ALPHA_700HZ * (in_l - self.lp_l);
            self.lp_r += ALPHA_700HZ * (in_r - self.lp_r);

            self.delay_l[self.idx] = self.lp_l;
            self.delay_r[self.idx] = self.lp_r;

            let delayed_idx = (self.idx + 16 - ITD_SAMPLES) & 15;
            let cross_from_l = self.delay_l[delayed_idx];
            let cross_from_r = self.delay_r[delayed_idx];

            // Linkwitz/Bauer all-pass shelf: preserve high-frequency direct
            // energy `(in - lp) * CROSS_GAIN` so centered vocals stay flat.
            // The residual 1-pole low-pass at 10 kHz is ~7.5%, leaving
            // -0.21 dB instead of the old -1.41 dB treble loss.
            let hf_l = in_l - self.lp_l;
            let hf_r = in_r - self.lp_r;
            let wet_l = in_l * DIRECT_GAIN + (hf_l + cross_from_r) * CROSS_GAIN;
            let wet_r = in_r * DIRECT_GAIN + (hf_r + cross_from_l) * CROSS_GAIN;

            if enabled {
                self.wet_mix = (self.wet_mix + RAMP_STEP).min(1.0);
            } else {
                self.wet_mix = (self.wet_mix - RAMP_STEP).max(0.0);
            }
            let w = self.wet_mix;
            if w >= 1.0 {
                frame[0] = wet_l;
                frame[1] = wet_r;
            } else {
                let d = 1.0 - w;
                frame[0] = in_l * d + wet_l * w;
                frame[1] = in_r * d + wet_r * w;
            }

            self.idx = (self.idx + 1) & 15;
        }
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }
        if !enabled && self.wet_mix <= 1.0e-5 {
            self.wet_mix = 0.0;
            self.delay_l = [0.0; 16];
            self.delay_r = [0.0; 16];
            self.lp_l = 0.0;
            self.lp_r = 0.0;
        }
    }
    #[inline]
    fn process_steady_scalar(&mut self, stereo: &mut [f32]) {
        const ANTI_DENORMAL: f32 = 1.0e-25;
        const ALPHA_700HZ: f32 = 0.0875;
        const DIRECT_GAIN: f32 = 0.78;
        const CROSS_GAIN: f32 = 0.22;
        const ITD_SAMPLES: usize = 7;

        let mut lp_l = self.lp_l;
        let mut lp_r = self.lp_r;
        let mut idx = self.idx;
        for frame in stereo.as_chunks_mut::<2>().0 {
            let in_l = sanitize_audio_sample(frame[0]) + ANTI_DENORMAL;
            let in_r = sanitize_audio_sample(frame[1]) + ANTI_DENORMAL;

            lp_l += ALPHA_700HZ * (in_l - lp_l);
            lp_r += ALPHA_700HZ * (in_r - lp_r);

            self.delay_l[idx] = lp_l;
            self.delay_r[idx] = lp_r;

            let delayed_idx = (idx + 16 - ITD_SAMPLES) & 15;
            let cross_from_l = self.delay_l[delayed_idx];
            let cross_from_r = self.delay_r[delayed_idx];

            let hf_l = in_l - lp_l;
            let hf_r = in_r - lp_r;
            frame[0] = in_l * DIRECT_GAIN + (hf_l + cross_from_r) * CROSS_GAIN;
            frame[1] = in_r * DIRECT_GAIN + (hf_r + cross_from_l) * CROSS_GAIN;

            idx = (idx + 1) & 15;
        }
        self.lp_l = lp_l;
        self.lp_r = lp_r;
        self.idx = idx;
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_steady_avx2_fma(&mut self, stereo: &mut [f32]) {
        unsafe {
            const ANTI_DENORMAL: f32 = 1.0e-25;
            const ALPHA_700HZ: f32 = 0.0875;
            const ONE_MINUS_ALPHA: f32 = 1.0 - ALPHA_700HZ;
            const CROSS_GAIN: f32 = 0.22;
            const ITD_SAMPLES: usize = 7;

            sanitize_audio_slice_avx2(stereo, ANTI_DENORMAL);

            let n_frames = stereo.len() / 2;
            let ptr = stereo.as_mut_ptr();
            let dl_ptr = self.delay_l.as_mut_ptr();
            let dr_ptr = self.delay_r.as_mut_ptr();

            let mut lp_l = self.lp_l;
            let mut lp_r = self.lp_r;
            let mut idx = self.idx;

            for k in 0..n_frames {
                let fp = ptr.add(k * 2);
                let in_l = *fp;
                let in_r = *fp.add(1);

                let delayed_idx = (idx + 16 - ITD_SAMPLES) & 15;
                let cross_from_l = *dl_ptr.add(delayed_idx);
                let cross_from_r = *dr_ptr.add(delayed_idx);

                // Single-FMA loop-carried recurrence: (alpha * in) is loop-independent,
                // halving critical-path latency vs (oma * lp) + (alpha * in) via mul+fma.
                let a_in_l = in_l * ALPHA_700HZ;
                let a_in_r = in_r * ALPHA_700HZ;
                lp_l = ONE_MINUS_ALPHA.mul_add(lp_l, a_in_l);
                lp_r = ONE_MINUS_ALPHA.mul_add(lp_r, a_in_r);

                *dl_ptr.add(idx) = lp_l;
                *dr_ptr.add(idx) = lp_r;

                // in * 0.78 + ((in - lp) + cross_swapped) * 0.22 == in + (cross_swapped - lp) * 0.22
                *fp = (cross_from_r - lp_l).mul_add(CROSS_GAIN, in_l);
                *fp.add(1) = (cross_from_l - lp_r).mul_add(CROSS_GAIN, in_r);

                idx = (idx + 1) & 15;
            }
            self.lp_l = lp_l;
            self.lp_r = lp_r;
            self.idx = idx;
        }
    }
}

impl Default for BauerCrossfeedFilter {
    fn default() -> Self {
        Self::new()
    }
}

/// 3. NTP/PTP 4-Timestamp Clock Offset & Multi-Phone Group Sync Estimator
pub struct GroupSyncEstimator {
    pub clock_offset_us: i64,
    pub min_rtt_us: u32,
    rejected_streak: u32,
}

impl GroupSyncEstimator {
    pub const fn new() -> Self {
        Self {
            clock_offset_us: 0,
            min_rtt_us: u32::MAX,
            rejected_streak: 0,
        }
    }

    #[inline]
    pub fn record_ptp_exchange(&mut self, t1: i64, t2: i64, t3: i64, t4: i64) {
        let rtt_i64 = t4
            .saturating_sub(t1)
            .saturating_sub(t3.saturating_sub(t2));
        let rtt = rtt_i64.clamp(0, u32::MAX as i64) as u32;
        let offset = ((t2 as i128 - t1 as i128 + t3 as i128 - t4 as i128) / 2)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64;

        let is_first = self.min_rtt_us == u32::MAX;
        if rtt <= self.min_rtt_us.saturating_add(1500) {
            self.rejected_streak = 0;
            if rtt < self.min_rtt_us {
                self.min_rtt_us = rtt;
            }
            if is_first {
                self.clock_offset_us = offset;
            } else {
                self.clock_offset_us =
                    ((self.clock_offset_us as i128 * 7 + offset as i128) / 8) as i64;
            }
        } else {
            self.rejected_streak = self.rejected_streak.saturating_add(1);
            if self.rejected_streak >= 5 {
                // Transport switched to a higher-RTT link (e.g. USB -> Wi-Fi):
                // re-anchor `min_rtt_us` instead of freezing offset updates.
                self.min_rtt_us = rtt;
                self.rejected_streak = 0;
                self.clock_offset_us =
                    ((self.clock_offset_us as i128 * 7 + offset as i128) / 8) as i64;
            } else {
                self.min_rtt_us = self.min_rtt_us.saturating_add(50);
            }
        }
    }

    #[inline]
    pub fn aligned_target_subframes(
        &self,
        base_target: f32,
        max_group_delay_ms: u16,
        my_delay_ms: u16,
    ) -> f32 {
        let extra_ms = max_group_delay_ms.saturating_sub(my_delay_ms) as f32;
        // Up to 112 extra subframes (280 ms) lets wired devices align to slow
        // Bluetooth A2DP earbuds + Wi-Fi cushion + manual trim, matching the
        // client decoupler's 120-subframe (300 ms) watermark ceiling.
        let extra_subframes = (extra_ms / 2.5).clamp(0.0, 112.0);
        base_target + extra_subframes
    }
}

impl Default for GroupSyncEstimator {
    fn default() -> Self {
        Self::new()
    }
}

/// 4. Zero-Allocation Direct-Form II Transposed Stereo Biquad Filter
///
/// Supports smooth per-sample coefficient slewing and wet/dry fade so tapping
/// EQ presets, moving sliders, or resetting to flat never clicks.
#[derive(Clone, Copy)]
pub struct StereoBiquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    tgt_b0: f32,
    tgt_b1: f32,
    tgt_b2: f32,
    tgt_a1: f32,
    tgt_a2: f32,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
    wet_mix: f32,
    target_flat: bool,
    slewing: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

impl StereoBiquad {
    pub fn passthrough() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            tgt_b0: 1.0,
            tgt_b1: 0.0,
            tgt_b2: 0.0,
            tgt_a1: 0.0,
            tgt_a2: 0.0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
            wet_mix: 0.0,
            target_flat: true,
            slewing: false,
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    pub fn reset_state(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        !self.target_flat || self.wet_mix > 1.0e-5
    }

    pub fn set_peaking_eq(&mut self, freq_hz: f32, q: f32, gain_db: f32) {
        // UI/prefs may carry an out-of-range, non-finite, or stale gain. Bound
        // every parameter before computing coefficients so NaN/Inf can never
        // poison the biquad.
        let gain_db = if gain_db.is_finite() {
            gain_db.clamp(-24.0, 24.0)
        } else {
            0.0
        };
        let freq_hz = if freq_hz.is_finite() {
            freq_hz.clamp(20.0, 22_000.0)
        } else {
            1000.0
        };
        let q = if q.is_finite() {
            q.clamp(0.1, 20.0)
        } else {
            1.0
        };
        if gain_db.abs() < 0.05 {
            self.target_flat = true;
            if self.wet_mix <= 1.0e-5 {
                self.b0 = 1.0;
                self.b1 = 0.0;
                self.b2 = 0.0;
                self.a1 = 0.0;
                self.a2 = 0.0;
                self.tgt_b0 = 1.0;
                self.tgt_b1 = 0.0;
                self.tgt_b2 = 0.0;
                self.tgt_a1 = 0.0;
                self.tgt_a2 = 0.0;
                self.z1_l = 0.0;
                self.z2_l = 0.0;
                self.z1_r = 0.0;
                self.z2_r = 0.0;
                self.wet_mix = 0.0;
                self.slewing = false;
            }
            return;
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * freq_hz / 48_000.0;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        let inv_a0 = 1.0 / a0;
        let nb0 = b0 * inv_a0;
        let nb1 = b1 * inv_a0;
        let nb2 = b2 * inv_a0;
        let na1 = a1 * inv_a0;
        let na2 = a2 * inv_a0;

        if self.wet_mix <= 1.0e-5 {
            // Engaging from fully settled flat bypass: clear any stale delay
            // history and load target coefficients immediately while ramping
            // `wet_mix` 0 -> 1 over ~5 ms for a zero-click entry.
            self.z1_l = 0.0;
            self.z2_l = 0.0;
            self.z1_r = 0.0;
            self.z2_r = 0.0;
            self.b0 = nb0;
            self.b1 = nb1;
            self.b2 = nb2;
            self.a1 = na1;
            self.a2 = na2;
            self.tgt_b0 = nb0;
            self.tgt_b1 = nb1;
            self.tgt_b2 = nb2;
            self.tgt_a1 = na1;
            self.tgt_a2 = na2;
            self.wet_mix = 0.0;
            self.target_flat = false;
            self.slewing = false;
        } else {
            // Updating an already-active or mid-fade-out band (e.g. dragging
            // an EQ slider across 0 dB): keep filter state and `wet_mix`
            // continuous and slew coefficients smoothly instead of snapping
            // `wet_mix` to 0.0 with a click.
            self.tgt_b0 = nb0;
            self.tgt_b1 = nb1;
            self.tgt_b2 = nb2;
            self.tgt_a1 = na1;
            self.tgt_a2 = na2;
            self.target_flat = false;
            self.slewing = true;
        }
    }

    #[inline]
    pub fn process_stereo_in_place(&mut self, stereo: &mut [f32]) {
        if self.target_flat && self.wet_mix <= 1.0e-5 {
            self.wet_mix = 0.0;
            self.z1_l = 0.0;
            self.z2_l = 0.0;
            self.z1_r = 0.0;
            self.z2_r = 0.0;
            return;
        }
        const ANTI_DENORMAL: f32 = 1.0e-25;
        const COEFF_SLEW: f32 = 0.02; // ~1 ms time constant @ 48 kHz
        const WET_STEP: f32 = 1.0 / 240.0; // ~5 ms smooth ramp @ 48 kHz

        // Steady-state fast path: settled coefficients and fully wet (99.9% of audio).
        if !self.slewing && !self.target_flat && self.wet_mix >= 1.0 {
            #[cfg(target_arch = "x86_64")]
            {
                let n_frames = stereo.len() / 2;
                if n_frames >= 8 && self.has_avx2_fma {
                    // SAFETY: `stereo[..n_frames * 2]` is in-bounds and gated 1-to-1 by AVX2+FMA detection.
                    unsafe {
                        self.process_steady_avx2_fma(&mut stereo[..n_frames * 2]);
                    }
                    if stereo.len() > n_frames * 2 {
                        Self::sanitize_slice_hoisted_scalar(&mut stereo[n_frames * 2..]);
                    }
                    return;
                }
            }
            self.process_steady_scalar(stereo);
            return;
        }

        for frame in stereo.as_chunks_mut::<2>().0 {
            if self.slewing {
                self.b0 += COEFF_SLEW * (self.tgt_b0 - self.b0);
                self.b1 += COEFF_SLEW * (self.tgt_b1 - self.b1);
                self.b2 += COEFF_SLEW * (self.tgt_b2 - self.b2);
                self.a1 += COEFF_SLEW * (self.tgt_a1 - self.a1);
                self.a2 += COEFF_SLEW * (self.tgt_a2 - self.a2);
            }

            let in_l = sanitize_audio_sample(frame[0]) + ANTI_DENORMAL;
            let out_l = self.b0 * in_l + self.z1_l;
            self.z1_l = self.b1 * in_l - self.a1 * out_l + self.z2_l;
            self.z2_l = self.b2 * in_l - self.a2 * out_l;

            let in_r = sanitize_audio_sample(frame[1]) + ANTI_DENORMAL;
            let out_r = self.b0 * in_r + self.z1_r;
            self.z1_r = self.b1 * in_r - self.a1 * out_r + self.z2_r;
            self.z2_r = self.b2 * in_r - self.a2 * out_r;

            if self.target_flat {
                self.wet_mix = (self.wet_mix - WET_STEP).max(0.0);
            } else if self.wet_mix < 1.0 {
                self.wet_mix = (self.wet_mix + WET_STEP).min(1.0);
            }

            let w = self.wet_mix;
            if w >= 1.0 {
                frame[0] = out_l;
                frame[1] = out_r;
            } else if w <= 0.0 {
                frame[0] = in_l;
                frame[1] = in_r;
            } else {
                let d = 1.0 - w;
                frame[0] = in_l * d + out_l * w;
                frame[1] = in_r * d + out_r * w;
            }
        }
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }

        if self.slewing {
            let err = (self.b0 - self.tgt_b0).abs()
                + (self.b1 - self.tgt_b1).abs()
                + (self.b2 - self.tgt_b2).abs()
                + (self.a1 - self.tgt_a1).abs()
                + (self.a2 - self.tgt_a2).abs();
            // 5.0e-5 clears the f32 ULP stall floor (~1.1e-5 across 5 coeffs
            // when |b1|, |a1| ~= 2.0 on the 90 Hz bass band) with <0.0005 dB delta.
            if err < 5.0e-5 {
                self.b0 = self.tgt_b0;
                self.b1 = self.tgt_b1;
                self.b2 = self.tgt_b2;
                self.a1 = self.tgt_a1;
                self.a2 = self.tgt_a2;
                self.slewing = false;
            }
        }
        if self.target_flat && self.wet_mix <= 1.0e-5 {
            self.wet_mix = 0.0;
            self.z1_l = 0.0;
            self.z2_l = 0.0;
            self.z1_r = 0.0;
            self.z2_r = 0.0;
        }
    }
    #[inline]
    fn sanitize_slice_hoisted_scalar(stereo: &mut [f32]) {
        const LIMIT_BITS: u32 = 1.0e6f32.to_bits();
        let mut m0 = 0u32;
        let mut m1 = 0u32;
        let mut m2 = 0u32;
        let mut m3 = 0u32;
        let (chunks, rem) = stereo.as_chunks::<4>();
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
        if max_abs_bits > LIMIT_BITS {
            for s in stereo.iter_mut() {
                *s = sanitize_audio_sample(*s);
            }
        }
    }

    #[inline]
    fn process_steady_scalar(&mut self, stereo: &mut [f32]) {
        const ANTI_DENORMAL: f32 = 1.0e-25;
        Self::sanitize_slice_hoisted_scalar(stereo);
        let b0 = self.b0;
        let b1 = self.b1;
        let b2 = self.b2;
        let a1 = self.a1;
        let a2 = self.a2;
        let mut z1_l = self.z1_l;
        let mut z2_l = self.z2_l;
        let mut z1_r = self.z1_r;
        let mut z2_r = self.z2_r;
        for frame in stereo.as_chunks_mut::<2>().0 {
            let in_l = frame[0] + ANTI_DENORMAL;
            let in_r = frame[1] + ANTI_DENORMAL;
            let out_l = b0 * in_l + z1_l;
            let out_r = b0 * in_r + z1_r;
            z1_l = b1 * in_l - a1 * out_l + z2_l;
            z1_r = b1 * in_r - a1 * out_r + z2_r;
            z2_l = b2 * in_l - a2 * out_l;
            z2_r = b2 * in_r - a2 * out_r;
            frame[0] = out_l;
            frame[1] = out_r;
        }
        self.z1_l = z1_l;
        self.z2_l = z2_l;
        self.z1_r = z1_r;
        self.z2_r = z2_r;
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_steady_avx2_fma(&mut self, stereo: &mut [f32]) {
        unsafe {
            use core::arch::x86_64::*;
            const ANTI_DENORMAL: f32 = 1.0e-25;
            sanitize_audio_slice_avx2(stereo, ANTI_DENORMAL);

            let v_b0 = _mm_set1_ps(self.b0);
            let v_b1 = _mm_set1_ps(self.b1);
            let v_b2 = _mm_set1_ps(self.b2);
            let v_na1 = _mm_set1_ps(-self.a1);
            let v_na2 = _mm_set1_ps(-self.a2);
            let mut v_z1 = _mm_set_ps(0.0, 0.0, self.z1_r, self.z1_l);
            let mut v_z2 = _mm_set_ps(0.0, 0.0, self.z2_r, self.z2_l);

            let n_frames = stereo.len() / 2;
            let ptr = stereo.as_mut_ptr();
            for k in 0..n_frames {
                let fp = ptr.add(k * 2);
                let x = _mm_castpd_ps(_mm_load_sd(fp as *const f64));
                let y = _mm_fmadd_ps(v_b0, x, v_z1);
                let t1 = _mm_fmadd_ps(v_b1, x, v_z2);
                let t2 = _mm_mul_ps(v_b2, x);
                v_z1 = _mm_fmadd_ps(v_na1, y, t1);
                v_z2 = _mm_fmadd_ps(v_na2, y, t2);
                _mm_store_sd(fp as *mut f64, _mm_castps_pd(y));
            }

            self.z1_l = _mm_cvtss_f32(v_z1);
            self.z1_r = _mm_cvtss_f32(_mm_movehdup_ps(v_z1));
            self.z2_l = _mm_cvtss_f32(v_z2);
            self.z2_r = _mm_cvtss_f32(_mm_movehdup_ps(v_z2));
        }
    }
}

/// 5. 3-Band Studio Parametric Equalizer (Bass 90Hz, Vocal Presence 2.5kHz, Treble Air 10kHz)
pub struct StudioEqualizer {
    pub bass: StereoBiquad,
    pub presence: StereoBiquad,
    pub treble: StereoBiquad,
    last_bass_tenths: i32,
    last_pres_tenths: i32,
    last_treb_tenths: i32,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

impl StudioEqualizer {
    pub fn new() -> Self {
        Self {
            bass: StereoBiquad::passthrough(),
            presence: StereoBiquad::passthrough(),
            treble: StereoBiquad::passthrough(),
            last_bass_tenths: 0,
            last_pres_tenths: 0,
            last_treb_tenths: 0,
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    #[inline]
    pub fn update_if_changed(&mut self, bass_tenths: i32, pres_tenths: i32, treb_tenths: i32) {
        // Recompute each band independently so touching one band never
        // disturbs another band's state.
        if bass_tenths != self.last_bass_tenths {
            self.last_bass_tenths = bass_tenths;
            self.bass
                .set_peaking_eq(90.0, 0.707, (bass_tenths as f32) / 10.0);
        }
        if pres_tenths != self.last_pres_tenths {
            self.last_pres_tenths = pres_tenths;
            self.presence
                .set_peaking_eq(2500.0, 1.0, (pres_tenths as f32) / 10.0);
        }
        if treb_tenths != self.last_treb_tenths {
            self.last_treb_tenths = treb_tenths;
            self.treble
                .set_peaking_eq(10000.0, 0.707, (treb_tenths as f32) / 10.0);
        }
    }

    pub fn reset_state(&mut self) {
        self.bass.reset_state();
        self.presence.reset_state();
        self.treble.reset_state();
    }

    #[inline]
    pub fn process(&mut self, stereo: &mut [f32]) {
        // Fused single-pass 3-band fast path when all 3 bands are active and settled:
        // sanitizes each sample once instead of 3x and overlaps L/R biquad recurrences.
        if !self.bass.slewing
            && !self.bass.target_flat
            && self.bass.wet_mix >= 1.0
            && !self.presence.slewing
            && !self.presence.target_flat
            && self.presence.wet_mix >= 1.0
            && !self.treble.slewing
            && !self.treble.target_flat
            && self.treble.wet_mix >= 1.0
        {
            #[cfg(target_arch = "x86_64")]
            {
                let n_frames = stereo.len() / 2;
                if n_frames >= 4 && self.has_avx2_fma {
                    // SAFETY: `stereo[..n_frames * 2]` has >= 4 stereo frames and is gated 1-to-1 by AVX2+FMA detection.
                    unsafe {
                        self.process_3band_pipelined_avx2_fma(&mut stereo[..n_frames * 2]);
                    }
                    if stereo.len() > n_frames * 2 {
                        StereoBiquad::sanitize_slice_hoisted_scalar(&mut stereo[n_frames * 2..]);
                    }
                    return;
                }
            }
            self.process_3band_scalar(stereo);
            return;
        }
        if self.bass.is_active() {
            self.bass.process_stereo_in_place(stereo);
        }
        if self.presence.is_active() {
            self.presence.process_stereo_in_place(stereo);
        }
        if self.treble.is_active() {
            self.treble.process_stereo_in_place(stereo);
        }
    }
    #[inline]
    fn process_3band_scalar(&mut self, stereo: &mut [f32]) {
        const ANTI_DENORMAL: f32 = 1.0e-25;
        StereoBiquad::sanitize_slice_hoisted_scalar(stereo);
        let (bb0, bb1, bb2, ba1, ba2) = (
            self.bass.b0,
            self.bass.b1,
            self.bass.b2,
            self.bass.a1,
            self.bass.a2,
        );
        let (pb0, pb1, pb2, pa1, pa2) = (
            self.presence.b0,
            self.presence.b1,
            self.presence.b2,
            self.presence.a1,
            self.presence.a2,
        );
        let (tb0, tb1, tb2, ta1, ta2) = (
            self.treble.b0,
            self.treble.b1,
            self.treble.b2,
            self.treble.a1,
            self.treble.a2,
        );
        let (mut bz1_l, mut bz2_l, mut bz1_r, mut bz2_r) = (
            self.bass.z1_l,
            self.bass.z2_l,
            self.bass.z1_r,
            self.bass.z2_r,
        );
        let (mut pz1_l, mut pz2_l, mut pz1_r, mut pz2_r) = (
            self.presence.z1_l,
            self.presence.z2_l,
            self.presence.z1_r,
            self.presence.z2_r,
        );
        let (mut tz1_l, mut tz2_l, mut tz1_r, mut tz2_r) = (
            self.treble.z1_l,
            self.treble.z2_l,
            self.treble.z1_r,
            self.treble.z2_r,
        );
        for frame in stereo.as_chunks_mut::<2>().0 {
            let in_l = frame[0] + ANTI_DENORMAL;
            let in_r = frame[1] + ANTI_DENORMAL;

            let b_l = bb0 * in_l + bz1_l;
            let b_r = bb0 * in_r + bz1_r;
            bz1_l = bb1 * in_l - ba1 * b_l + bz2_l;
            bz1_r = bb1 * in_r - ba1 * b_r + bz2_r;
            bz2_l = bb2 * in_l - ba2 * b_l;
            bz2_r = bb2 * in_r - ba2 * b_r;

            let p_l = pb0 * b_l + pz1_l;
            let p_r = pb0 * b_r + pz1_r;
            pz1_l = pb1 * b_l - pa1 * p_l + pz2_l;
            pz1_r = pb1 * b_r - pa1 * p_r + pz2_r;
            pz2_l = pb2 * b_l - pa2 * p_l;
            pz2_r = pb2 * b_r - pa2 * p_r;

            let t_l = tb0 * p_l + tz1_l;
            let t_r = tb0 * p_r + tz1_r;
            tz1_l = tb1 * p_l - ta1 * t_l + tz2_l;
            tz1_r = tb1 * p_r - ta1 * t_r + tz2_r;
            tz2_l = tb2 * p_l - ta2 * t_l;
            tz2_r = tb2 * p_r - ta2 * t_r;

            frame[0] = t_l;
            frame[1] = t_r;
        }
        self.bass.z1_l = bz1_l;
        self.bass.z2_l = bz2_l;
        self.bass.z1_r = bz1_r;
        self.bass.z2_r = bz2_r;
        self.presence.z1_l = pz1_l;
        self.presence.z2_l = pz2_l;
        self.presence.z1_r = pz1_r;
        self.presence.z2_r = pz2_r;
        self.treble.z1_l = tz1_l;
        self.treble.z2_l = tz2_l;
        self.treble.z1_r = tz1_r;
        self.treble.z2_r = tz2_r;
    }

    /// 6-lane software-pipelined AVX2+FMA 3-band stereo biquad cascade.
    ///
    /// Packs `[Bass_L, Bass_R, Pres_L, Pres_R, Treb_L, Treb_R, 0, 0]` into a single
    /// `__m256` so all 3 bands x 2 channels advance in 5 vector FMA/mul instructions
    /// per stereo frame with 1x recurrence depth instead of 3x cascaded serial latency.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_3band_pipelined_avx2_fma(&mut self, stereo: &mut [f32]) {
        unsafe {
            use core::arch::x86_64::*;
            const ANTI_DENORMAL: f32 = 1.0e-25;
            let n_frames = stereo.len() / 2;
            debug_assert!(n_frames >= 4);

            sanitize_audio_slice_avx2(stereo, ANTI_DENORMAL);

            let (bb0, bb1, bb2, ba1, ba2) = (
                self.bass.b0,
                self.bass.b1,
                self.bass.b2,
                self.bass.a1,
                self.bass.a2,
            );
            let (pb0, pb1, pb2, pa1, pa2) = (
                self.presence.b0,
                self.presence.b1,
                self.presence.b2,
                self.presence.a1,
                self.presence.a2,
            );
            let (tb0, tb1, tb2, ta1, ta2) = (
                self.treble.b0,
                self.treble.b1,
                self.treble.b2,
                self.treble.a1,
                self.treble.a2,
            );

            let (mut bz1_l, mut bz2_l, mut bz1_r, mut bz2_r) = (
                self.bass.z1_l,
                self.bass.z2_l,
                self.bass.z1_r,
                self.bass.z2_r,
            );
            let (mut pz1_l, mut pz2_l, mut pz1_r, mut pz2_r) = (
                self.presence.z1_l,
                self.presence.z2_l,
                self.presence.z1_r,
                self.presence.z2_r,
            );

            let ptr = stereo.as_mut_ptr();

            // Prologue frame 0: Bass(in[0]) -> b0
            let in0_l = *ptr;
            let in0_r = *ptr.add(1);
            let b0_l = bb0 * in0_l + bz1_l;
            bz1_l = bb1 * in0_l - ba1 * b0_l + bz2_l;
            bz2_l = bb2 * in0_l - ba2 * b0_l;
            let b0_r = bb0 * in0_r + bz1_r;
            bz1_r = bb1 * in0_r - ba1 * b0_r + bz2_r;
            bz2_r = bb2 * in0_r - ba2 * b0_r;

            // Prologue frame 1: Bass(in[1]) -> b1, Presence(b0) -> p0
            let in1_l = *ptr.add(2);
            let in1_r = *ptr.add(3);
            let b1_l = bb0 * in1_l + bz1_l;
            bz1_l = bb1 * in1_l - ba1 * b1_l + bz2_l;
            bz2_l = bb2 * in1_l - ba2 * b1_l;
            let b1_r = bb0 * in1_r + bz1_r;
            bz1_r = bb1 * in1_r - ba1 * b1_r + bz2_r;
            bz2_r = bb2 * in1_r - ba2 * b1_r;

            let p0_l = pb0 * b0_l + pz1_l;
            pz1_l = pb1 * b0_l - pa1 * p0_l + pz2_l;
            pz2_l = pb2 * b0_l - pa2 * p0_l;
            let p0_r = pb0 * b0_r + pz1_r;
            pz1_r = pb1 * b0_r - pa1 * p0_r + pz2_r;
            pz2_r = pb2 * b0_r - pa2 * p0_r;

            // Load 6-lane coefficient and state vectors
            let v_b0 = _mm256_setr_ps(bb0, bb0, pb0, pb0, tb0, tb0, 0.0, 0.0);
            let v_b1 = _mm256_setr_ps(bb1, bb1, pb1, pb1, tb1, tb1, 0.0, 0.0);
            let v_b2 = _mm256_setr_ps(bb2, bb2, pb2, pb2, tb2, tb2, 0.0, 0.0);
            let v_na1 = _mm256_setr_ps(-ba1, -ba1, -pa1, -pa1, -ta1, -ta1, 0.0, 0.0);
            let v_na2 = _mm256_setr_ps(-ba2, -ba2, -pa2, -pa2, -ta2, -ta2, 0.0, 0.0);

            let mut v_z1 = _mm256_setr_ps(
                bz1_l,
                bz1_r,
                pz1_l,
                pz1_r,
                self.treble.z1_l,
                self.treble.z1_r,
                0.0,
                0.0,
            );
            let mut v_z2 = _mm256_setr_ps(
                bz2_l,
                bz2_r,
                pz2_l,
                pz2_r,
                self.treble.z2_l,
                self.treble.z2_r,
                0.0,
                0.0,
            );

            // Seed previous stage outputs `[b1_l, b1_r, p0_l, p0_r]` in the low 128-bit lane
            let mut prev_bp = _mm_setr_ps(b1_l, b1_r, p0_l, p0_r);

            // Steady-state pipelined loop: k = 2..n_frames
            // Produces b[k], p[k-1], t[k-2] in parallel; writes t[k-2] to frame[k-2].
            for k in 2..n_frames {
                let in_k = _mm_castpd_ps(_mm_load_sd(ptr.add(k * 2) as *const f64));
                let x_lo = _mm_movelh_ps(in_k, prev_bp);
                let x_hi = _mm_movehl_ps(prev_bp, prev_bp);
                let x = _mm256_insertf128_ps(_mm256_castps128_ps256(x_lo), x_hi, 1);

                let y = _mm256_fmadd_ps(v_b0, x, v_z1);
                let t1 = _mm256_fmadd_ps(v_b1, x, v_z2);
                let t2 = _mm256_mul_ps(v_b2, x);
                v_z1 = _mm256_fmadd_ps(v_na1, y, t1);
                v_z2 = _mm256_fmadd_ps(v_na2, y, t2);

                prev_bp = _mm256_castps256_ps128(y);
                let y_hi = _mm256_extractf128_ps(y, 1);
                _mm_store_sd(ptr.add((k - 2) * 2) as *mut f64, _mm_castps_pd(y_hi));
            }

            // Unpack state vectors and finish the final 2 pipeline stages
            let mut z1_arr = [0.0f32; 8];
            let mut z2_arr = [0.0f32; 8];
            let mut bp_arr = [0.0f32; 4];
            _mm256_storeu_ps(z1_arr.as_mut_ptr(), v_z1);
            _mm256_storeu_ps(z2_arr.as_mut_ptr(), v_z2);
            _mm_storeu_ps(bp_arr.as_mut_ptr(), prev_bp);

            let (b_last_l, b_last_r, p_prev_l, p_prev_r) =
                (bp_arr[0], bp_arr[1], bp_arr[2], bp_arr[3]);
            let (mut pz1_l, mut pz1_r, mut pz2_l, mut pz2_r) =
                (z1_arr[2], z1_arr[3], z2_arr[2], z2_arr[3]);
            let (mut tz1_l, mut tz1_r, mut tz2_l, mut tz2_r) =
                (z1_arr[4], z1_arr[5], z2_arr[4], z2_arr[5]);

            // Epilogue step 1: Presence(b[n-1]) -> p[n-1], Treble(p[n-2]) -> t[n-2]
            let p_last_l = pb0 * b_last_l + pz1_l;
            pz1_l = pb1 * b_last_l - pa1 * p_last_l + pz2_l;
            pz2_l = pb2 * b_last_l - pa2 * p_last_l;
            let p_last_r = pb0 * b_last_r + pz1_r;
            pz1_r = pb1 * b_last_r - pa1 * p_last_r + pz2_r;
            pz2_r = pb2 * b_last_r - pa2 * p_last_r;

            let t_prev_l = tb0 * p_prev_l + tz1_l;
            tz1_l = tb1 * p_prev_l - ta1 * t_prev_l + tz2_l;
            tz2_l = tb2 * p_prev_l - ta2 * t_prev_l;
            let t_prev_r = tb0 * p_prev_r + tz1_r;
            tz1_r = tb1 * p_prev_r - ta1 * t_prev_r + tz2_r;
            tz2_r = tb2 * p_prev_r - ta2 * t_prev_r;
            *ptr.add((n_frames - 2) * 2) = t_prev_l;
            *ptr.add((n_frames - 2) * 2 + 1) = t_prev_r;

            // Epilogue step 2: Treble(p[n-1]) -> t[n-1]
            let t_last_l = tb0 * p_last_l + tz1_l;
            tz1_l = tb1 * p_last_l - ta1 * t_last_l + tz2_l;
            tz2_l = tb2 * p_last_l - ta2 * t_last_l;
            let t_last_r = tb0 * p_last_r + tz1_r;
            tz1_r = tb1 * p_last_r - ta1 * t_last_r + tz2_r;
            tz2_r = tb2 * p_last_r - ta2 * t_last_r;
            *ptr.add((n_frames - 1) * 2) = t_last_l;
            *ptr.add((n_frames - 1) * 2 + 1) = t_last_r;

            self.bass.z1_l = z1_arr[0];
            self.bass.z1_r = z1_arr[1];
            self.bass.z2_l = z2_arr[0];
            self.bass.z2_r = z2_arr[1];
            self.presence.z1_l = pz1_l;
            self.presence.z1_r = pz1_r;
            self.presence.z2_l = pz2_l;
            self.presence.z2_r = pz2_r;
            self.treble.z1_l = tz1_l;
            self.treble.z1_r = tz1_r;
            self.treble.z2_l = tz2_l;
            self.treble.z2_r = tz2_r;
        }
    }
}

impl Default for StudioEqualizer {
    fn default() -> Self {
        Self::new()
    }
}

/// 6. Zero-Latency "Night Mode" Upward Whisper Compressor & Explosion Tamer (0.00ms Lookahead)
/// - Boosts quiet movie dialogue & game footsteps (-49 dBFS .. -18 dBFS) by up to +10.9 dB
/// - Tames sudden loud explosions/gunshots above -11 dBFS with a 4:1 ratio
/// - Noise-gates signals below -64 dBFS so background hiss is never amplified
///
/// The transfer curve is strictly monotonic: every zone's output level
/// `level * gain(level)` rises with the input level, so louder dialogue never
/// becomes quieter. The old curve fell from 0.2955 to 0.250 between -16 and
/// -12 dBFS, folding speech peaks inward.
const NIGHT_GATE_START: f32 = 0.0006; // -64.4 dBFS: unity below this floor
const NIGHT_NOISE_FLOOR: f32 = 0.0035; // -49.1 dBFS: full whisper boost
const NIGHT_WHISPER_ZONE: f32 = 0.12; // -18.4 dBFS
const NIGHT_LOUD_THRESH: f32 = 0.28; // -11.1 dBFS
const NIGHT_MAX_BOOST: f32 = 3.50; // +10.9 dB
const NIGHT_WHISPER_GAIN: f32 = 2.00;
/// Gain at the downward-compression knee. 1.35 (not 1.15) keeps
/// `d(level * gain)/d(level)` positive all the way to the knee.
const NIGHT_LOUD_GAIN: f32 = 1.35;

/// Target night-mode gain for a peak envelope level.
///
/// Below the gate the signal passes at unity. A smoothstep ramps the gain up
/// to `NIGHT_MAX_BOOST`, then two linear segments hand over to the 4:1
/// downward compressor. The control points are chosen so the output level is
/// monotonic at every boundary; the report's 2.00 -> 1.15 segment still had a
/// negative output slope near 0.25 and was corrected to 1.35.
#[inline(always)]
fn night_mode_target_gain(level: f32) -> f32 {
    const INV_GATE_SPAN: f32 = 1.0 / (NIGHT_NOISE_FLOOR - NIGHT_GATE_START);
    const INV_WHISPER_SPAN: f32 = 1.0 / (NIGHT_WHISPER_ZONE - NIGHT_NOISE_FLOOR);
    const INV_LOUD_SPAN: f32 = 1.0 / (NIGHT_LOUD_THRESH - NIGHT_WHISPER_ZONE);
    const LOUD_BASE: f32 = NIGHT_LOUD_THRESH * (NIGHT_LOUD_GAIN - 0.25);

    if level <= NIGHT_GATE_START {
        1.0
    } else if level < NIGHT_NOISE_FLOOR {
        let t = (level - NIGHT_GATE_START) * INV_GATE_SPAN;
        let smooth = t * t * (3.0 - 2.0 * t);
        1.0 + (NIGHT_MAX_BOOST - 1.0) * smooth
    } else if level < NIGHT_WHISPER_ZONE {
        let t = (level - NIGHT_NOISE_FLOOR) * INV_WHISPER_SPAN;
        NIGHT_MAX_BOOST - (NIGHT_MAX_BOOST - NIGHT_WHISPER_GAIN) * t
    } else if level <= NIGHT_LOUD_THRESH {
        let t = (level - NIGHT_WHISPER_ZONE) * INV_LOUD_SPAN;
        NIGHT_WHISPER_GAIN - (NIGHT_WHISPER_GAIN - NIGHT_LOUD_GAIN) * t
    } else {
        LOUD_BASE / level + 0.25
    }
}

pub struct NightModeCompressor {
    env: f32,
    /// Smoothed gain actually applied to the samples. Reductions move quickly
    /// so a transient cannot overshoot; recovery is slow to avoid pumping.
    gain_env: f32,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

impl NightModeCompressor {
    pub fn new() -> Self {
        Self {
            env: 0.0,
            gain_env: 1.0,
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    pub fn reset_state(&mut self) {
        self.env = 0.0;
        self.gain_env = 1.0;
    }

    /// Click-free Night Mode toggle: when disabled, smoothly slews `gain_env`
    /// back to 1.0 over ~3 ms before bypassing instead of stepping gain.
    #[inline]
    pub fn process_with_enable(&mut self, stereo: &mut [f32], enabled: bool) {
        if enabled {
            self.process_in_place(stereo);
            return;
        }
        if (self.gain_env - 1.0).abs() <= 1.0e-4 {
            self.gain_env = 1.0;
            self.env = 0.0;
            return;
        }
        for frame in stereo.as_chunks_mut::<2>().0 {
            let l = sanitize_audio_sample(frame[0]);
            let r = sanitize_audio_sample(frame[1]);
            self.gain_env += 0.008 * (1.0 - self.gain_env);
            frame[0] = (l * self.gain_env).clamp(-0.98, 0.98);
            frame[1] = (r * self.gain_env).clamp(-0.98, 0.98);
        }
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }
        if (self.gain_env - 1.0).abs() <= 1.0e-4 {
            self.gain_env = 1.0;
            self.env = 0.0;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_chunk_avx2_fma(
        frames_buf: &mut [f32],
        n_frames: usize,
        env: &mut f32,
        gain_env: &mut f32,
    ) {
        unsafe {
            use core::arch::x86_64::*;
            const ENV_ATT: f32 = 0.014;
            const ENV_REL: f32 = 0.00028;
            const ONE_MINUS_ENV_ATT_F64: f64 = 1.0 - (ENV_ATT as f64);
            const ONE_MINUS_ENV_REL_F64: f64 = 1.0 - (ENV_REL as f64);
            const GAIN_ATT: f32 = 0.5;
            const ONE_MINUS_GAIN_ATT: f32 = 1.0 - GAIN_ATT;
            const GAIN_REL: f32 = 0.0018;
            const ONE_MINUS_GAIN_REL: f32 = 1.0 - GAIN_REL;

            debug_assert!(n_frames <= 128 && frames_buf.len() >= n_frames * 2);

            let ptr = frames_buf.as_mut_ptr();
            let neg_lim = _mm256_set1_ps(-1.0e6);
            let pos_lim = _mm256_set1_ps(1.0e6);
            let sign_bit = _mm256_set1_ps(-0.0);
            let v_inf = _mm256_set1_ps(f32::INFINITY);
            let v_eps4 = _mm_set1_ps(1.0e-25);

            let v_ea4 = _mm_set1_ps(ENV_ATT);
            let v_er4 = _mm_set1_ps(ENV_REL);

            let mut buf_peaks = [core::mem::MaybeUninit::<f32>::uninit(); 128];
            let mut buf_att = [core::mem::MaybeUninit::<f32>::uninit(); 128];
            let mut buf_rel = [core::mem::MaybeUninit::<f32>::uninit(); 128];
            let mut buf_gains = [core::mem::MaybeUninit::<f32>::uninit(); 128];
            let peaks_ptr = buf_peaks.as_mut_ptr() as *mut f32;
            let att_ptr = buf_att.as_mut_ptr() as *mut f32;
            let rel_ptr = buf_rel.as_mut_ptr() as *mut f32;
            let gains_ptr = buf_gains.as_mut_ptr() as *mut f32;

            // Pass 1: AVX2 sanitize (zero-write on clean finite audio) + stereo peaks + env att/rel terms.
            let mut v_max_peak = _mm_setzero_ps();
            let mut f = 0usize;
            while f + 4 <= n_frames {
                let i = f * 2;
                let v = _mm256_loadu_ps(ptr.add(i));
                let abs_v = _mm256_andnot_ps(sign_bit, v);
                let fin = _mm256_cmp_ps(abs_v, v_inf, _CMP_LT_OQ);
                let bad = _mm256_movemask_ps(fin) != 0xFF
                    || _mm256_movemask_ps(_mm256_cmp_ps(abs_v, pos_lim, _CMP_GT_OQ)) != 0;
                let abs_s = if bad {
                    let san = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(v, neg_lim), pos_lim), fin);
                    _mm256_storeu_ps(ptr.add(i), san);
                    _mm256_andnot_ps(sign_bit, san)
                } else {
                    abs_v
                };
                let swapped = _mm256_permute_ps::<0xB1>(abs_s);
                let pair_max = _mm256_max_ps(abs_s, swapped);
                let lo = _mm256_castps256_ps128(pair_max);
                let hi = _mm256_extractf128_ps(pair_max, 1);
                let p4 = _mm_add_ps(_mm_shuffle_ps::<0x88>(lo, hi), v_eps4);
                v_max_peak = _mm_max_ps(v_max_peak, p4);
                _mm_storeu_ps(peaks_ptr.add(f), p4);
                _mm_storeu_ps(att_ptr.add(f), _mm_mul_ps(p4, v_ea4));
                _mm_storeu_ps(rel_ptr.add(f), _mm_mul_ps(p4, v_er4));
                f += 4;
            }
            let m2 = _mm_max_ps(v_max_peak, _mm_movehl_ps(v_max_peak, v_max_peak));
            let mut max_peak = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2)));
            while f < n_frames {
                let i = f * 2;
                let l = sanitize_audio_sample(*ptr.add(i));
                let r = sanitize_audio_sample(*ptr.add(i + 1));
                *ptr.add(i) = l;
                *ptr.add(i + 1) = r;
                let p = l.abs().max(r.abs()) + 1.0e-25;
                if p > max_peak {
                    max_peak = p;
                }
                *peaks_ptr.add(f) = p;
                *att_ptr.add(f) = p * ENV_ATT;
                *rel_ptr.add(f) = p * ENV_REL;
                f += 1;
            }

            // Pass 2: Fused branchless FMA recurrence so `env[k+1]` overlaps with
            // `night_mode_target_gain(level[k])` and `gain_env[k]` in OoO execution.
            let mut v_env = _mm_set_sd(*env as f64);
            let v_ea_om = _mm_set_sd(ONE_MINUS_ENV_ATT_F64);
            let v_er_om = _mm_set_sd(ONE_MINUS_ENV_REL_F64);
            let v_zero_d = _mm_setzero_pd();
            let v_zero_s = _mm_setzero_ps();
            let mut v_gain = _mm_set_ss(*gain_env);
            let v_ga_om = _mm_set_ss(ONE_MINUS_GAIN_ATT);
            let v_gr_om = _mm_set_ss(ONE_MINUS_GAIN_REL);
            let cap_possible = max_peak * NIGHT_MAX_BOOST > 0.82;

            if !cap_possible {
                for k in 0..n_frames {
                    let vp = _mm_load_ss(peaks_ptr.add(k));
                    let va = _mm_cvtss_sd(v_zero_d, _mm_load_ss(att_ptr.add(k)));
                    let vr = _mm_cvtss_sd(v_zero_d, _mm_load_ss(rel_ptr.add(k)));
                    v_env = _mm_max_sd(
                        _mm_fmadd_sd(v_ea_om, v_env, va),
                        _mm_fmadd_sd(v_er_om, v_env, vr),
                    );
                    let lv = _mm_cvtss_f32(_mm_max_ss(_mm_cvtsd_ss(v_zero_s, v_env), vp));
                    let tg = night_mode_target_gain(lv);
                    let g_att = _mm_fmadd_ss(v_ga_om, v_gain, _mm_set_ss(GAIN_ATT * tg));
                    let g_rel = _mm_fmadd_ss(v_gr_om, v_gain, _mm_set_ss(GAIN_REL * tg));
                    v_gain = _mm_min_ss(g_att, g_rel);
                    _mm_store_ss(gains_ptr.add(k), v_gain);
                }
            } else {
                for k in 0..n_frames {
                    let p = *peaks_ptr.add(k);
                    let vp = _mm_set_ss(p);
                    let va = _mm_cvtss_sd(v_zero_d, _mm_load_ss(att_ptr.add(k)));
                    let vr = _mm_cvtss_sd(v_zero_d, _mm_load_ss(rel_ptr.add(k)));
                    v_env = _mm_max_sd(
                        _mm_fmadd_sd(v_ea_om, v_env, va),
                        _mm_fmadd_sd(v_er_om, v_env, vr),
                    );
                    let lv = _mm_cvtss_f32(_mm_max_ss(_mm_cvtsd_ss(v_zero_s, v_env), vp));
                    let tg = night_mode_target_gain(lv);
                    let g_att = _mm_fmadd_ss(v_ga_om, v_gain, _mm_set_ss(GAIN_ATT * tg));
                    let g_rel = _mm_fmadd_ss(v_gr_om, v_gain, _mm_set_ss(GAIN_REL * tg));
                    v_gain = _mm_min_ss(g_att, g_rel);
                    let gf = _mm_cvtss_f32(v_gain);
                    if p * gf > 0.82 {
                        v_gain = _mm_set_ss(0.82 / p);
                    }
                    _mm_store_ss(gains_ptr.add(k), v_gain);
                }
            }
            *env = _mm_cvtsd_f64(v_env) as f32;
            *gain_env = _mm_cvtss_f32(v_gain);

            // Pass 3: 8-frame-wide AVX2 stereo scale + [-0.84, 0.84] clamp.
            let v_neg_ceil = _mm256_set1_ps(-0.84);
            let v_pos_ceil = _mm256_set1_ps(0.84);
            let mut k = 0usize;
            while k + 8 <= n_frames {
                let gv = _mm256_loadu_ps(gains_ptr.add(k));
                let g_lo128 = _mm256_castps256_ps128(gv);
                let g_hi128 = _mm256_extractf128_ps(gv, 1);
                let g_lo = _mm256_set_m128(
                    _mm_unpackhi_ps(g_lo128, g_lo128),
                    _mm_unpacklo_ps(g_lo128, g_lo128),
                );
                let g_hi = _mm256_set_m128(
                    _mm_unpackhi_ps(g_hi128, g_hi128),
                    _mm_unpacklo_ps(g_hi128, g_hi128),
                );
                let x0 = _mm256_loadu_ps(ptr.add(k * 2));
                let x1 = _mm256_loadu_ps(ptr.add(k * 2 + 8));
                let y0 = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(x0, g_lo), v_neg_ceil), v_pos_ceil);
                let y1 = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(x1, g_hi), v_neg_ceil), v_pos_ceil);
                _mm256_storeu_ps(ptr.add(k * 2), y0);
                _mm256_storeu_ps(ptr.add(k * 2 + 8), y1);
                k += 8;
            }
            while k < n_frames {
                let gv = *gains_ptr.add(k);
                *ptr.add(k * 2) = (*ptr.add(k * 2) * gv).clamp(-0.84, 0.84);
                *ptr.add(k * 2 + 1) = (*ptr.add(k * 2 + 1) * gv).clamp(-0.84, 0.84);
                k += 1;
            }
        }
    }

    #[inline]
    fn process_in_place_scalar(&mut self, stereo: &mut [f32]) {
        let mut env = self.env;
        let mut gain_env = self.gain_env;
        for frame in stereo.as_chunks_mut::<2>().0 {
            let l = sanitize_audio_sample(frame[0]);
            let r = sanitize_audio_sample(frame[1]);
            let peak = l.abs().max(r.abs()) + 1.0e-25;

            let env_coeff = if peak > env { 0.014 } else { 0.00028 };
            env += env_coeff * (peak - env);

            let level = env.max(peak);
            let target_gain = night_mode_target_gain(level);

            let coeff = if target_gain < gain_env { 0.5 } else { 0.0018 };
            gain_env += coeff * (target_gain - gain_env);
            if peak * gain_env > 0.82 {
                gain_env = 0.82 / peak;
            }

            frame[0] = (l * gain_env).clamp(-0.84, 0.84);
            frame[1] = (r * gain_env).clamp(-0.84, 0.84);
        }
        self.env = env;
        self.gain_env = gain_env;
    }

    #[inline]
    pub fn process_in_place(&mut self, stereo: &mut [f32]) {
        #[cfg(target_arch = "x86_64")]
        {
            let n_frames = stereo.len() / 2;
            if n_frames >= 8 && self.has_avx2_fma {
                let mut env = self.env;
                let mut gain_env = self.gain_env;
                let mut offset = 0usize;
                while offset < n_frames {
                    let n = (n_frames - offset).min(128);
                    // SAFETY: slice covers `n * 2` floats, `n <= 128`, gated by AVX2+FMA detection.
                    unsafe {
                        Self::process_chunk_avx2_fma(
                            &mut stereo[offset * 2..(offset + n) * 2],
                            n,
                            &mut env,
                            &mut gain_env,
                        );
                    }
                    offset += n;
                }
                self.env = env;
                self.gain_env = gain_env;
                if stereo.len() % 2 == 1 {
                    if let Some(last) = stereo.last_mut() {
                        *last = sanitize_audio_sample(*last);
                    }
                }
                return;
            }
        }
        self.process_in_place_scalar(stereo);
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }
    }
}

impl Default for NightModeCompressor {
    fn default() -> Self {
        Self::new()
    }
}

/// 7. 1-Click Acoustic Sonar Chirp Generator & Detector (Measures True Glass-to-Glass Latency)
pub struct LatencySonar;

impl LatencySonar {
    /// Precomputed 2.5 ms (120-frame) Hann-windowed 3.5 -> 7.0 kHz sonar chirp
    /// template cached via `OnceLock` to avoid per-subframe sin/cos evaluation.
    #[inline]
    fn chirp_template() -> &'static [f32; 120] {
        static CHIRP_TEMPLATE: std::sync::OnceLock<[f32; 120]> = std::sync::OnceLock::new();
        CHIRP_TEMPLATE.get_or_init(|| {
            let mut tmpl = [0.0f32; 120];
            for (i, slot) in tmpl.iter_mut().enumerate() {
                let t = (i as f32) / 120.0;
                // Hann window envelope so the chirp has zero click artifacts
                let window = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * t).cos());
                // The phase below is `i * 2pi * freq / 48000`, so the true
                // instantaneous frequency is d(phase)/d(time) = f0 + 2*delta*t.
                // Use delta = 1750 Hz to get the intended 3.5 -> 7.0 kHz sweep;
                // a delta of 3500 actually swept up to 10.5 kHz.
                let freq = 3500.0 + 1750.0 * t;
                *slot =
                    ((i as f32) * 2.0 * std::f32::consts::PI * freq / 48_000.0).sin() * window;
            }
            tmpl
        })
    }

    /// Injects a 2.5ms (120-frame) 3.5kHz -> 7.0kHz swept sonar pulse into a stereo subframe
    #[inline]
    pub fn inject_chirp(stereo_subframe: &mut [f32; 240]) {
        let tmpl = Self::chirp_template();
        for (i, &t) in tmpl.iter().enumerate() {
            let sample = t * 0.80;
            stereo_subframe[i * 2] = sample;
            stereo_subframe[i * 2 + 1] = sample;
        }
    }

    /// Precomputed template sub-window energies for shifts `-80..=80` (index `shift + 80`).
    #[inline]
    fn chirp_shift_energies() -> &'static [f32; 161] {
        static SHIFT_ENERGIES: std::sync::OnceLock<[f32; 161]> = std::sync::OnceLock::new();
        SHIFT_ENERGIES.get_or_init(|| {
            let tmpl = Self::chirp_template();
            let mut energies = [0.0f32; 161];
            for shift in -80i32..=80i32 {
                let t_start = (-shift).max(0) as usize;
                let overlap = 120 - shift.unsigned_abs() as usize;
                let mut e = 0.0f32;
                for &t in &tmpl[t_start..t_start + overlap] {
                    e += t * t;
                }
                energies[(shift + 80) as usize] = e;
            }
            energies
        })
    }

    #[inline]
    fn dot_product_f32_scalar(a: &[f32], b: &[f32]) -> f32 {
        debug_assert_eq!(a.len(), b.len());
        let mut acc = 0.0f32;
        for (&x, &y) in a.iter().zip(b.iter()) {
            acc += x * y;
        }
        acc
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn dot_product_f32_avx2_fma(a: &[f32], b: &[f32]) -> f32 {
    unsafe {
        use core::arch::x86_64::*;
        let len = a.len().min(b.len());
        let ap = a.as_ptr();
        let bp = b.as_ptr();
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut i = 0usize;
        while i + 16 <= len {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i)), _mm256_loadu_ps(bp.add(i)), acc0);
            acc1 = _mm256_fmadd_ps(
                _mm256_loadu_ps(ap.add(i + 8)),
                _mm256_loadu_ps(bp.add(i + 8)),
                acc1,
            );
            i += 16;
        }
        while i + 8 <= len {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i)), _mm256_loadu_ps(bp.add(i)), acc0);
            i += 8;
        }
        let sum8 = _mm256_add_ps(acc0, acc1);
        let lo = _mm256_castps256_ps128(sum8);
        let hi = _mm256_extractf128_ps(sum8, 1);
        let sum4 = _mm_add_ps(lo, hi);
        let shuf = _mm_movehdup_ps(sum4);
        let sum2 = _mm_add_ps(sum4, shuf);
        let mut total = _mm_cvtss_f32(_mm_add_ss(sum2, _mm_movehl_ps(sum2, sum2)));
        while i < len {
            total += *ap.add(i) * *bp.add(i);
            i += 1;
        }
        total
        }
}

    #[inline]
    fn has_avx2_fma() -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    }

    #[inline]
    fn dot_product_f32_with_flag(a: &[f32], b: &[f32], use_avx2_fma: bool) -> f32 {
        #[cfg(target_arch = "x86_64")]
        if use_avx2_fma {
            // SAFETY: Bounds checked (`a.len().min(b.len())`) and caller verified AVX2+FMA.
            return unsafe { Self::dot_product_f32_avx2_fma(a, b) };
        }
        let _ = use_avx2_fma;
        Self::dot_product_f32_scalar(a, b)
    }

    #[cfg(test)]
    #[inline]
    fn dot_product_f32(a: &[f32], b: &[f32]) -> f32 {
        Self::dot_product_f32_with_flag(a, b, Self::has_avx2_fma())
    }

    /// Detects the returning high-frequency sonar chirp in a captured microphone/loopback subframe
    #[inline]
    pub fn detect_chirp_return(stereo_subframe: &[f32; 240]) -> bool {
        let mut mono = [0.0f32; 120];
        for (i, slot) in mono.iter_mut().enumerate() {
            let s = (stereo_subframe[i * 2] + stereo_subframe[i * 2 + 1]) * 0.5;
            *slot = if s.is_finite() { s } else { 0.0 };
        }
        let mut zero_crossings = 0u32;
        let mut prev = mono[0];
        let mut max_peak = prev.abs();
        let mut sig_energy = prev * prev;
        for &cur in &mono[1..] {
            if cur.abs() > max_peak {
                max_peak = cur.abs();
            }
            sig_energy += cur * cur;
            if (cur >= 0.0 && prev < 0.0) || (cur < 0.0 && prev >= 0.0) {
                zero_crossings += 1;
            }
            prev = cur;
        }
        if max_peak <= 0.12
            || !(12..=48).contains(&zero_crossings)
            || sig_energy <= 1e-6
            || !sig_energy.is_finite()
        {
            return false;
        }

        // Matched-filter check against the precomputed 3.5 -> 7.0 kHz chirp
        // template across split offsets so steady single tones (e.g. 5 kHz) do
        // not false-trigger.
        let tmpl = Self::chirp_template();
        let shift_energies = Self::chirp_shift_energies();
        let threshold_sq = 0.75f32 * 0.75f32 * sig_energy;
        let use_avx2_fma = Self::has_avx2_fma();

        for shift in -80i32..=80i32 {
            let tmpl_e = shift_energies[(shift + 80) as usize];
            if tmpl_e <= 1e-6 {
                continue;
            }
            let m_start = shift.max(0) as usize;
            let t_start = (-shift).max(0) as usize;
            let overlap = 120 - shift.unsigned_abs() as usize;
            let dot = Self::dot_product_f32_with_flag(
                &mono[m_start..m_start + overlap],
                &tmpl[t_start..t_start + overlap],
                use_avx2_fma,
            );
            if dot * dot >= threshold_sq * tmpl_e {
                return true;
            }
        }
        false
    }

    #[inline]
    fn normalized_corr_at(
        window: &[f32; 120],
        tmpl: &[f32; 120],
        tmpl_energy: f32,
        use_avx2_fma: bool,
    ) -> f32 {
        let mut sum = 0.0f64;
        let mut energy = 0.0f64;
        for &s in window {
            let x = s as f64;
            sum += x;
            energy += x * x;
        }
        let variance = (energy - (sum * sum) * (1.0 / 120.0)) as f32;
        // Reject silence / pure DC (handles attenuated 0.05x room returns cleanly).
        if variance <= 1e-7 || !variance.is_finite() {
            return 0.0;
        }
        let dot = Self::dot_product_f32_with_flag(window, tmpl, use_avx2_fma);
        let denom = (variance * tmpl_energy).sqrt();
        if denom <= 1e-9 || !denom.is_finite() {
            return 0.0;
        }
        (dot / denom).clamp(-1.0, 1.0)
    }

    #[inline]
    fn finalize_lag_estimate(
        best_lag: usize,
        corrs: (f32, f32, f32),
        noise_sum_sq: f32,
        noise_count: usize,
        max_lag: usize,
        sample_rate_hz: u32,
        min_confidence: f32,
    ) -> Option<SonarLagEstimate> {
        let (prev_corr, best_corr, next_corr) = corrs;
        let min_conf = min_confidence.clamp(0.0, 1.0);
        if best_corr < min_conf || !best_corr.is_finite() {
            return None;
        }

        let snr_ratio = if noise_count > 0 {
            let noise_rms = (noise_sum_sq / noise_count as f32).sqrt().max(1e-4);
            best_corr / noise_rms
        } else {
            best_corr / 1e-4
        };
        if noise_count > 0 && snr_ratio < 2.0 {
            return None;
        }

        let offset = if best_lag > 0 && best_lag < max_lag {
            let denom = prev_corr - 2.0 * best_corr + next_corr;
            if denom.abs() > 1e-6 && denom.is_finite() {
                (0.5 * (prev_corr - next_corr) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };

        let refined_lag = (best_lag as f32 + offset).max(0.0);
        let lag_ms = refined_lag * 1000.0 / sample_rate_hz as f32;

        Some(SonarLagEstimate {
            lag_samples: best_lag,
            lag_ms,
            confidence: best_corr,
            snr_ratio,
        })
    }

    /// Zero-allocation matched-filter lag estimator over a mono capture buffer.
    ///
    /// Uses normalized cross-correlation (variance-normalized to reject silence and DC),
    /// parabolic sub-sample refinement, and an excluded-neighborhood noise-floor SNR check.
    pub fn estimate_chirp_lag_mono(
        mono: &[f32],
        sample_rate_hz: u32,
        min_confidence: f32,
    ) -> Option<SonarLagEstimate> {
        const WIN: usize = 120;
        if sample_rate_hz == 0 || mono.len() < WIN || !min_confidence.is_finite() {
            return None;
        }
        let tmpl = Self::chirp_template();
        let tmpl_energy = Self::chirp_shift_energies()[80];
        if tmpl_energy <= 1e-6 {
            return None;
        }
        let use_avx2_fma = Self::has_avx2_fma();
        let max_lag = mono.len() - WIN;

        let mut win_sum = 0.0f64;
        let clean = |x: f32| {
            if x.is_finite() {
                x.clamp(-1.0e6, 1.0e6)
            } else {
                0.0
            }
        };
        let dot_sanitized = |slice: &[f32]| -> f32 {
            let mut buf = [0.0f32; WIN];
            for (dst, &raw) in buf.iter_mut().zip(slice.iter()) {
                *dst = clean(raw);
            }
            Self::dot_product_f32_with_flag(&buf, tmpl, use_avx2_fma)
        };
        let mut win_e = 0.0f64;
        for &raw in &mono[..WIN] {
            let s = clean(raw) as f64;
            win_sum += s;
            win_e += s * s;
        }

        let mut best_lag = 0usize;
        let mut best_corr = 0.0f32;
        let corr_at = |lag: usize, sum: f64, energy: f64| -> f32 {
            let variance = (energy - (sum * sum) * (1.0 / WIN as f64)) as f32;
            if variance <= 1e-7 || !variance.is_finite() {
                return 0.0;
            }
            let dot = dot_sanitized(&mono[lag..lag + WIN]);
            let denom = (variance * tmpl_energy).sqrt();
            if denom <= 1e-9 || !denom.is_finite() {
                return 0.0;
            }
            (dot / denom).clamp(-1.0, 1.0)
        };

        for lag in 0..=max_lag {
            if lag > 0 {
                let leaving = clean(mono[lag - 1]) as f64;
                let entering = clean(mono[lag + WIN - 1]) as f64;
                if lag & 255 == 0
                    || leaving.abs() > 16.0
                    || !win_e.is_finite()
                    || !win_sum.is_finite()
                {
                    win_sum = 0.0;
                    win_e = 0.0;
                    for &raw in &mono[lag..lag + WIN] {
                        let s = clean(raw) as f64;
                        win_sum += s;
                        win_e += s * s;
                    }
                } else {
                    win_sum += entering - leaving;
                    win_e += entering * entering - leaving * leaving;
                }
            }
            let corr = corr_at(lag, win_sum, win_e);
            if corr > best_corr {
                best_corr = corr;
                best_lag = lag;
            }
        }

        let min_conf = min_confidence.clamp(0.0, 1.0);
        if best_corr < min_conf {
            return None;
        }

        // Compute neighbor correlations for parabolic sub-sample refinement.
        let neighbor_corr = |lag: usize| -> f32 {
            let mut s = 0.0f64;
            let mut e = 0.0f64;
            for &raw in &mono[lag..lag + WIN] {
                let x = clean(raw) as f64;
                s += x;
                e += x * x;
            }
            let variance = (e - (s * s) * (1.0 / WIN as f64)) as f32;
            if variance <= 1e-7 || !variance.is_finite() {
                return 0.0;
            }
            let dot = dot_sanitized(&mono[lag..lag + WIN]);
            let denom = (variance * tmpl_energy).sqrt();
            if denom <= 1e-9 || !denom.is_finite() {
                0.0
            } else {
                (dot / denom).clamp(-1.0, 1.0)
            }
        };
        let prev_corr = if best_lag > 0 {
            neighbor_corr(best_lag - 1)
        } else {
            best_corr
        };
        let next_corr = if best_lag < max_lag {
            neighbor_corr(best_lag + 1)
        } else {
            best_corr
        };

        // Pass 2 (zero-alloc): excluded-neighborhood noise floor outside |lag - best_lag| <= 120.
        let mut noise_sum_sq = 0.0f32;
        let mut noise_count = 0usize;
        win_sum = 0.0;
        win_e = 0.0;
        for &raw in &mono[..WIN] {
            let s = clean(raw) as f64;
            win_sum += s;
            win_e += s * s;
        }
        for lag in 0..=max_lag {
            if lag > 0 {
                let leaving = clean(mono[lag - 1]) as f64;
                let entering = clean(mono[lag + WIN - 1]) as f64;
                if lag & 255 == 0
                    || leaving.abs() > 16.0
                    || !win_e.is_finite()
                    || !win_sum.is_finite()
                {
                    win_sum = 0.0;
                    win_e = 0.0;
                    for &raw in &mono[lag..lag + WIN] {
                        let s = clean(raw) as f64;
                        win_sum += s;
                        win_e += s * s;
                    }
                } else {
                    win_sum += entering - leaving;
                    win_e += entering * entering - leaving * leaving;
                }
            }
            if lag.abs_diff(best_lag) <= WIN {
                continue;
            }
            let variance = (win_e - (win_sum * win_sum) * (1.0 / WIN as f64)) as f32;
            let c = if variance <= 1e-7 || !variance.is_finite() {
                0.0
            } else {
                let dot = dot_sanitized(&mono[lag..lag + WIN]);
                let denom = (variance * tmpl_energy).sqrt();
                if denom <= 1e-9 || !denom.is_finite() {
                    0.0
                } else {
                    (dot / denom).clamp(-1.0, 1.0)
                }
            };
            noise_sum_sq += c * c;
            noise_count += 1;
        }

        Self::finalize_lag_estimate(
            best_lag,
            (prev_corr, best_corr, next_corr),
            noise_sum_sq,
            noise_count,
            max_lag,
            sample_rate_hz,
            min_confidence,
        )
    }

    /// Zero-allocation matched-filter lag estimator over an interleaved stereo buffer.
    pub fn estimate_chirp_lag_stereo(
        stereo_interleaved: &[f32],
        sample_rate_hz: u32,
        min_confidence: f32,
    ) -> Option<SonarLagEstimate> {
        const WIN: usize = 120;
        let frames = stereo_interleaved.len() / 2;
        if sample_rate_hz == 0 || frames < WIN || !min_confidence.is_finite() {
            return None;
        }
        let tmpl = Self::chirp_template();
        let tmpl_energy = Self::chirp_shift_energies()[80];
        if tmpl_energy <= 1e-6 {
            return None;
        }
        let use_avx2_fma = Self::has_avx2_fma();
        let max_lag = frames - WIN;
        let mut window = [0.0f32; WIN];

        let clean = |x: f32| {
            if x.is_finite() {
                x.clamp(-1.0e6, 1.0e6)
            } else {
                0.0
            }
        };
        let fill_window = |start_frame: usize, dst: &mut [f32; WIN]| {
            for (i, slot) in dst.iter_mut().enumerate() {
                let base = (start_frame + i) * 2;
                *slot = (clean(stereo_interleaved[base]) + clean(stereo_interleaved[base + 1])) * 0.5;
            }
        };

        let mut best_lag = 0usize;
        let mut best_corr = 0.0f32;
        for lag in 0..=max_lag {
            fill_window(lag, &mut window);
            let corr = Self::normalized_corr_at(&window, tmpl, tmpl_energy, use_avx2_fma);
            if corr > best_corr {
                best_corr = corr;
                best_lag = lag;
            }
        }

        if best_corr < min_confidence.clamp(0.0, 1.0) {
            return None;
        }

        let prev_corr = if best_lag > 0 {
            fill_window(best_lag - 1, &mut window);
            Self::normalized_corr_at(&window, tmpl, tmpl_energy, use_avx2_fma)
        } else {
            best_corr
        };
        let next_corr = if best_lag < max_lag {
            fill_window(best_lag + 1, &mut window);
            Self::normalized_corr_at(&window, tmpl, tmpl_energy, use_avx2_fma)
        } else {
            best_corr
        };

        let mut noise_sum_sq = 0.0f32;
        let mut noise_count = 0usize;
        for lag in 0..=max_lag {
            if lag.abs_diff(best_lag) <= WIN {
                continue;
            }
            fill_window(lag, &mut window);
            let c = Self::normalized_corr_at(&window, tmpl, tmpl_energy, use_avx2_fma);
            noise_sum_sq += c * c;
            noise_count += 1;
        }

        Self::finalize_lag_estimate(
            best_lag,
            (prev_corr, best_corr, next_corr),
            noise_sum_sq,
            noise_count,
            max_lag,
            sample_rate_hz,
            min_confidence,
        )
    }
}

/// Result of an automated [`LatencySonar`] matched-filter lag measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SonarLagEstimate {
    /// Integer lag offset of the best chirp correlation peak in samples.
    pub lag_samples: usize,
    /// Sub-sample refined acoustic lag in milliseconds.
    pub lag_ms: f32,
    /// Normalized correlation peak in `[0.0, 1.0]`.
    pub confidence: f32,
    /// Peak-to-noise-floor RMS ratio excluding the mainlobe neighborhood.
    pub snr_ratio: f32,
}

/// Zero-allocation multi-ping acoustic sonar calibration session using MAD/median
/// outlier rejection.
#[derive(Debug, Clone)]
pub struct SonarCalibrationSession {
    min_confidence: f32,
    samples: [f32; 32],
    count: usize,
}

impl SonarCalibrationSession {
    pub fn new(min_confidence: f32) -> Self {
        Self {
            min_confidence: if min_confidence.is_finite() {
                min_confidence.clamp(0.0, 1.0)
            } else {
                0.35
            },
            samples: [0.0; 32],
            count: 0,
        }
    }

    /// Records a single sonar lag estimate if it meets confidence, SNR, and finiteness checks.
    pub fn record_estimate(&mut self, est: SonarLagEstimate) -> bool {
        if !est.lag_ms.is_finite()
            || !est.confidence.is_finite()
            || !est.snr_ratio.is_finite()
            || est.confidence < self.min_confidence
            || est.snr_ratio < 2.0
        {
            return false;
        }
        if self.count < self.samples.len() {
            self.samples[self.count] = est.lag_ms;
            self.count += 1;
        } else {
            self.samples.rotate_left(1);
            self.samples[self.samples.len() - 1] = est.lag_ms;
        }
        true
    }

    pub fn sample_count(&self) -> usize {
        self.count
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }

    #[inline]
    fn median_of(slice: &mut [f32]) -> Option<f32> {
        let len = slice.len();
        if len == 0 {
            return None;
        }
        slice.sort_unstable_by(|a, b| a.total_cmp(b));
        let mid = len / 2;
        if len % 2 == 1 {
            Some(slice[mid])
        } else {
            Some((slice[mid - 1] + slice[mid]) * 0.5)
        }
    }

    /// Returns the MAD-filtered median acoustic lag in milliseconds, if any valid pings exist.
    pub fn calibrated_lag_ms(&self) -> Option<f32> {
        if self.count == 0 {
            return None;
        }
        let mut work = [0.0f32; 32];
        work[..self.count].copy_from_slice(&self.samples[..self.count]);
        let med = Self::median_of(&mut work[..self.count])?;
        if self.count < 3 {
            return Some(med);
        }

        let mut devs = [0.0f32; 32];
        for i in 0..self.count {
            devs[i] = (self.samples[i] - med).abs();
        }
        let mad = Self::median_of(&mut devs[..self.count]).unwrap_or(0.0) * 1.4826;
        let max_dev = (mad * 3.0).max(1.0);

        let mut inliers = [0.0f32; 32];
        let mut inlier_count = 0usize;
        for &s in &self.samples[..self.count] {
            if (s - med).abs() <= max_dev {
                inliers[inlier_count] = s;
                inlier_count += 1;
            }
        }
        if inlier_count == 0 {
            Some(med)
        } else {
            Self::median_of(&mut inliers[..inlier_count])
        }
    }

    /// Returns the recommended integer delay trim in milliseconds relative to `baseline_ms`,
    /// clamped to `[-50, 50]` (matching Party Mode / Room 2D trim range).
    pub fn recommended_delay_trim_ms(&self, baseline_ms: f32) -> Option<i32> {
        let cal = self.calibrated_lag_ms()?;
        let base = if baseline_ms.is_finite() {
            baseline_ms
        } else {
            0.0
        };
        Some(((cal - base).round() as i32).clamp(-50, 50))
    }
}

impl Default for SonarCalibrationSession {
    fn default() -> Self {
        Self::new(0.35)
    }
}

/// 8. 1st-Order Psychoacoustic Noise-Shaped TPDF Dither (Boosts 16-bit perceived SNR from 96dB to 108dB)
///
/// Shifts quantization noise out of the 1-4kHz human vocal band up into >16kHz.
pub struct NoiseShapedQuantizer {
    err_l: f32,
    err_r: f32,
    prev_diff_abs: f32,
    rng: u32,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

impl NoiseShapedQuantizer {
    pub fn new() -> Self {
        Self {
            err_l: 0.0,
            err_r: 0.0,
            prev_diff_abs: 0.0,
            rng: 0x2468_ACE1,
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    #[inline]
    fn quantize_stereo_subframe_scalar(
        &mut self,
        src_f32: &[f32; 240],
        dst_i16: &mut [i16; 240],
    ) -> i16 {
        const ONE_BITS: u32 = 1.0f32.to_bits();

        // Hoisted NaN/Inf/clamp scan: 4-way unrolled integer bit-max catches
        // NaN, +/-Inf, and |s| > 1.0 in one auto-vectorizable pass.
        let mut m0 = 0u32;
        let mut m1 = 0u32;
        let mut m2 = 0u32;
        let mut m3 = 0u32;
        for c in src_f32.as_chunks::<4>().0 {
            m0 = m0.max(c[0].to_bits() & 0x7FFF_FFFF);
            m1 = m1.max(c[1].to_bits() & 0x7FFF_FFFF);
            m2 = m2.max(c[2].to_bits() & 0x7FFF_FFFF);
            m3 = m3.max(c[3].to_bits() & 0x7FFF_FFFF);
        }
        let max_abs_bits = m0.max(m1).max(m2.max(m3));
        let mut clean_buf = [0.0f32; 240];
        let clean: &[f32; 240] = if max_abs_bits <= ONE_BITS {
            src_f32
        } else {
            for (d, &s) in clean_buf.iter_mut().zip(src_f32.iter()) {
                *d = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
            }
            &clean_buf
        };

        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("fma") {
                // SAFETY: `fma` feature verified by runtime CPUID check above.
                return unsafe { self.quantize_stereo_subframe_scalar_fma(clean, dst_i16) };
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            self.quantize_stereo_subframe_scalar_loop::<true>(clean, dst_i16)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            self.quantize_stereo_subframe_scalar_loop::<false>(clean, dst_i16)
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "fma")]
    #[inline]
    unsafe fn quantize_stereo_subframe_scalar_fma(
        &mut self,
        clean: &[f32; 240],
        dst_i16: &mut [i16; 240],
    ) -> i16 {
        self.quantize_stereo_subframe_scalar_loop::<true>(clean, dst_i16)
    }

    #[inline(always)]
    fn quantize_stereo_subframe_scalar_loop<const USE_FMA: bool>(
        &mut self,
        clean: &[f32; 240],
        dst_i16: &mut [i16; 240],
    ) -> i16 {
        const INV_65535: f32 = 1.0 / 65535.0;
        let mut err_l = if self.err_l.is_finite() { self.err_l } else { 0.0 };
        let mut err_r = if self.err_r.is_finite() { self.err_r } else { 0.0 };
        let mut prev_diff_abs = self.prev_diff_abs;
        let mut rng = self.rng;
        let mut max_abs: i16 = 0;

        for i in 0..120 {
            let in_l = clean[i * 2];
            let in_r = clean[i * 2 + 1];

            if in_l.abs() < 1.0e-7 && in_r.abs() < 1.0e-7 {
                err_l = 0.0;
                err_r = 0.0;
                prev_diff_abs = 0.0;
                dst_i16[i * 2] = 0;
                dst_i16[i * 2 + 1] = 0;
                continue;
            }

            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let r1 = ((rng & 0xFFFF) as f32 * INV_65535) - 0.5;
            let r2 = (((rng >> 16) & 0xFFFF) as f32 * INV_65535) - 0.5;
            let dither_l = r1 + r2;
            let diff_abs = (in_l - in_r).abs();
            let sustained_mono = diff_abs < 1.0e-5 && prev_diff_abs < 1.0e-5;
            prev_diff_abs = diff_abs;
            let dither_r = if sustained_mono {
                err_r = err_l;
                dither_l
            } else {
                r1 - r2
            };

            let (q_l, q_r) = if USE_FMA {
                // Hardware-FMA shortened error recurrence (bit-exact with AVX2+FMA path):
                // err' = (q - (scaled + d - 0.85*err)) + d = q + (0.85*err - scaled)
                let scaled_l = in_l * 32766.0;
                let scaled_r = in_r * 32766.0;
                let base_l = scaled_l + dither_l;
                let base_r = scaled_r + dither_r;
                let sum_l = (-0.85f32).mul_add(err_l, base_l);
                let sum_r = (-0.85f32).mul_add(err_r, base_r);
                let q_l = sum_l.round_ties_even().clamp(-32767.0, 32767.0);
                let q_r = sum_r.round_ties_even().clamp(-32767.0, 32767.0);
                err_l = q_l + 0.85f32.mul_add(err_l, -scaled_l);
                err_r = q_r + 0.85f32.mul_add(err_r, -scaled_r);
                (q_l, q_r)
            } else {
                // Baseline non-FMA scalar path (avoids slow libm `fmaf` calls):
                let base_l = in_l * 32766.0 + dither_l;
                let base_r = in_r * 32766.0 + dither_r;
                let sum_l = base_l - 0.85 * err_l;
                let sum_r = base_r - 0.85 * err_r;
                let q_l = sum_l.round_ties_even().clamp(-32767.0, 32767.0);
                let q_r = sum_r.round_ties_even().clamp(-32767.0, 32767.0);
                err_l = (q_l - sum_l) + dither_l;
                err_r = (q_r - sum_r) + dither_r;
                (q_l, q_r)
            };

            let out_l = q_l as i16;
            let out_r = q_r as i16;
            dst_i16[i * 2] = out_l;
            dst_i16[i * 2 + 1] = out_r;
            max_abs = max_abs
                .max(out_l.saturating_abs())
                .max(out_r.saturating_abs());
        }
        self.err_l = err_l;
        self.err_r = err_r;
        self.prev_diff_abs = prev_diff_abs;
        self.rng = rng;
        max_abs
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    #[cold]
    #[inline(never)]
    unsafe fn quantize_stereo_subframe_avx2_fma_fallback(
        &mut self,
        src_f32: &[f32; 240],
        dst_i16: &mut [i16; 240],
        needs_sanitize: bool,
    ) -> i16 {
        unsafe {
            use core::arch::x86_64::*;
            const INV_65535: f32 = 1.0 / 65535.0;

            let sp = src_f32.as_ptr();
            let dst_ptr = dst_i16.as_mut_ptr();
            let mut clean_buf = [0.0f32; 240];
            let clean_ptr = if !needs_sanitize {
                sp
            } else {
                let v_abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
                let v_inf = _mm256_set1_ps(f32::INFINITY);
                let v_one = _mm256_set1_ps(1.0);
                let v_neg_one = _mm256_set1_ps(-1.0);
                let cp = clean_buf.as_mut_ptr();
                let mut j = 0usize;
                while j < 240 {
                    let x0 = _mm256_loadu_ps(sp.add(j));
                    let x1 = _mm256_loadu_ps(sp.add(j + 8));
                    let m0 = _mm256_cmp_ps(_mm256_and_ps(x0, v_abs_mask), v_inf, _CMP_LT_OQ);
                    let m1 = _mm256_cmp_ps(_mm256_and_ps(x1, v_abs_mask), v_inf, _CMP_LT_OQ);
                    let c0 = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(x0, v_neg_one), v_one), m0);
                    let c1 = _mm256_and_ps(_mm256_min_ps(_mm256_max_ps(x1, v_neg_one), v_one), m1);
                    _mm256_storeu_ps(cp.add(j), c0);
                    _mm256_storeu_ps(cp.add(j + 8), c1);
                    j += 16;
                }
                cp as *const f32
            };

            let v_scale = _mm_set1_ps(32766.0);
            let v_fb = _mm_set1_ps(0.85);
            let v_min = _mm_set1_ps(-32767.0);
            let v_max = _mm_set1_ps(32767.0);
            let v_zero = _mm_setzero_ps();
            let mut v_err = _mm_set_ps(0.0, 0.0, self.err_r, self.err_l);
            let mut prev_diff_abs = self.prev_diff_abs;
            let mut rng = self.rng;
            let mut v_max_abs = _mm_setzero_si128();

            for i in 0..120 {
                let in_l = *clean_ptr.add(i * 2);
                let in_r = *clean_ptr.add(i * 2 + 1);

                if in_l.abs() < 1.0e-7 && in_r.abs() < 1.0e-7 {
                    v_err = v_zero;
                    prev_diff_abs = 0.0;
                    *dst_ptr.add(i * 2) = 0;
                    *dst_ptr.add(i * 2 + 1) = 0;
                    continue;
                }

                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                let r1 = ((rng & 0xFFFF) as f32 * INV_65535) - 0.5;
                let r2 = (((rng >> 16) & 0xFFFF) as f32 * INV_65535) - 0.5;
                let dither_l = r1 + r2;
                let diff_abs = (in_l - in_r).abs();
                let sustained_mono = diff_abs < 1.0e-5 && prev_diff_abs < 1.0e-5;
                prev_diff_abs = diff_abs;
                let dither_r = if sustained_mono {
                    v_err = _mm_moveldup_ps(v_err);
                    dither_l
                } else {
                    r1 - r2
                };

                let v_in = _mm_castpd_ps(_mm_load_sd(clean_ptr.add(i * 2) as *const f64));
                let v_dith = _mm_set_ps(0.0, 0.0, dither_r, dither_l);
                let v_scaled = _mm_mul_ps(v_in, v_scale);
                let v_base = _mm_add_ps(v_scaled, v_dith);
                let v_sum = _mm_fnmadd_ps(v_fb, v_err, v_base);
                let v_rnd = _mm_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(v_sum);
                let v_q = _mm_min_ps(_mm_max_ps(v_rnd, v_min), v_max);
                v_err = _mm_add_ps(_mm_sub_ps(v_q, v_sum), v_dith);

                let v_i32 = _mm_cvttps_epi32(v_q);
                v_max_abs = _mm_max_epi32(v_max_abs, _mm_abs_epi32(v_i32));
                let packed = _mm_packs_epi32(v_i32, v_i32);
                core::ptr::write_unaligned(dst_ptr.add(i * 2) as *mut i32, _mm_cvtsi128_si32(packed));
            }

            self.err_l = _mm_cvtss_f32(v_err);
            self.err_r = _mm_cvtss_f32(_mm_movehdup_ps(v_err));
            self.prev_diff_abs = prev_diff_abs;
            self.rng = rng;
            let max_l = _mm_cvtsi128_si32(v_max_abs);
            let max_r = _mm_extract_epi32::<1>(v_max_abs);
            max_l.max(max_r) as i16
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn quantize_stereo_subframe_avx2_fma(
        &mut self,
        src_f32: &[f32; 240],
        dst_i16: &mut [i16; 240],
    ) -> i16 {
        unsafe {
            use core::arch::x86_64::*;
            const INV_65535: f32 = 1.0 / 65535.0;

            let sp = src_f32.as_ptr();
            let dst_ptr = dst_i16.as_mut_ptr();

            // Hoisted single-pass AVX2 scan: detect |s| > 0.999 or NaN/Inf, silent frames,
            // and near-mono frames. When |s| <= 0.999 and |err| <= 2.0, |sum| <= 32736 < 32767
            // so clamp(-32767, 32767) is provably a no-op (saves 8 cycles/frame on critical path!).
            let v_abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
            let v_safe_lim = _mm256_set1_ps(0.999);
            let v_sil = _mm256_set1_ps(1.0e-7);
            let v_mono = _mm256_set1_ps(1.0e-5);
            let mut acc_gt_safe = _mm256_setzero_ps();
            let mut acc_sil = _mm256_setzero_ps();
            let mut acc_mono = _mm256_setzero_ps();
            let mut k = 0usize;
            while k < 240 {
                let x0 = _mm256_loadu_ps(sp.add(k));
                let x1 = _mm256_loadu_ps(sp.add(k + 8));
                let a0 = _mm256_and_ps(x0, v_abs_mask);
                let a1 = _mm256_and_ps(x1, v_abs_mask);
                acc_gt_safe = _mm256_or_ps(acc_gt_safe, _mm256_cmp_ps(a0, v_safe_lim, _CMP_NLE_UQ));
                acc_gt_safe = _mm256_or_ps(acc_gt_safe, _mm256_cmp_ps(a1, v_safe_lim, _CMP_NLE_UQ));
                let s0 = _mm256_cmp_ps(a0, v_sil, _CMP_LT_OQ);
                let s1 = _mm256_cmp_ps(a1, v_sil, _CMP_LT_OQ);
                acc_sil = _mm256_or_ps(acc_sil, _mm256_and_ps(s0, _mm256_permute_ps::<0xB1>(s0)));
                acc_sil = _mm256_or_ps(acc_sil, _mm256_and_ps(s1, _mm256_permute_ps::<0xB1>(s1)));
                let d0 = _mm256_and_ps(_mm256_sub_ps(x0, _mm256_permute_ps::<0xB1>(x0)), v_abs_mask);
                let d1 = _mm256_and_ps(_mm256_sub_ps(x1, _mm256_permute_ps::<0xB1>(x1)), v_abs_mask);
                acc_mono = _mm256_or_ps(acc_mono, _mm256_cmp_ps(d0, v_mono, _CMP_LT_OQ));
                acc_mono = _mm256_or_ps(acc_mono, _mm256_cmp_ps(d1, v_mono, _CMP_LT_OQ));
                k += 16;
            }

            let fast_flags = _mm256_movemask_ps(_mm256_or_ps(acc_gt_safe, _mm256_or_ps(acc_sil, acc_mono)));
            // Negated `<=` intentionally catches NaN so non-finite error state enters the fallback.
            #[allow(clippy::neg_cmp_op_on_partial_ord)]
            if fast_flags != 0 || !(self.err_l.abs() <= 2.0) || !(self.err_r.abs() <= 2.0) {
                if !self.err_l.is_finite() {
                    self.err_l = 0.0;
                }
                if !self.err_r.is_finite() {
                    self.err_r = 0.0;
                }
                let v_one = _mm256_set1_ps(1.0);
                let mut acc_bad = _mm256_setzero_ps();
                let mut kb = 0usize;
                while kb < 240 {
                    let a0 = _mm256_and_ps(_mm256_loadu_ps(sp.add(kb)), v_abs_mask);
                    let a1 = _mm256_and_ps(_mm256_loadu_ps(sp.add(kb + 8)), v_abs_mask);
                    acc_bad = _mm256_or_ps(acc_bad, _mm256_cmp_ps(a0, v_one, _CMP_NLE_UQ));
                    acc_bad = _mm256_or_ps(acc_bad, _mm256_cmp_ps(a1, v_one, _CMP_NLE_UQ));
                    kb += 16;
                }
                return self.quantize_stereo_subframe_avx2_fma_fallback(
                    src_f32,
                    dst_i16,
                    _mm256_movemask_ps(acc_bad) != 0,
                );
            }

            // Zero-copy, branchless, clamp-free 8-frame-batched AVX2 dither/base + unrolled SSE feedback.
            // Uses algebraic identity: err' = (q - (scaled + d - 0.85*err)) + d = q + (0.85*err - scaled)
            // so `0.85*err - scaled` runs in parallel with `v_sum` and `round_ps` removes the int round-trip.
            let v_mask_ffff = _mm256_set1_epi32(0xFFFF);
            let v_inv = _mm256_set1_ps(INV_65535);
            let v_half = _mm256_set1_ps(0.5);
            let v_scale8 = _mm256_set1_ps(32766.0);
            let v_fb = _mm_set1_ps(0.85);
            let mut v_err = _mm_set_ps(0.0, 0.0, self.err_r, self.err_l);
            let mut rng = self.rng;
            let mut v_max_abs = _mm_setzero_si128();

            macro_rules! step_rng {
                ($r:ident) => {{
                    $r ^= $r << 13;
                    $r ^= $r >> 17;
                    $r ^= $r << 5;
                    $r as i32
                }};
            }

            macro_rules! step_frame_unclamped {
                ($vb:expr, $vs:expr) => {{
                    let v_sum = _mm_fnmadd_ps(v_fb, v_err, $vb);
                    let v_err_p = _mm_fmsub_ps(v_fb, v_err, $vs);
                    let v_q = _mm_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(v_sum);
                    v_err = _mm_add_ps(v_q, v_err_p);
                    _mm_cvttps_epi32(v_q)
                }};
            }

            let mut off = 0usize;
            while off < 240 {
                let r0 = step_rng!(rng);
                let r1 = step_rng!(rng);
                let r2 = step_rng!(rng);
                let r3 = step_rng!(rng);
                let r4 = step_rng!(rng);
                let r5 = step_rng!(rng);
                let r6 = step_rng!(rng);
                let r7 = step_rng!(rng);

                let v_rng = _mm256_setr_epi32(r0, r1, r2, r3, r4, r5, r6, r7);
                let f_lo = _mm256_cvtepi32_ps(_mm256_and_si256(v_rng, v_mask_ffff));
                let f_hi = _mm256_cvtepi32_ps(_mm256_srli_epi32::<16>(v_rng));
                let t1 = _mm256_sub_ps(_mm256_mul_ps(f_lo, v_inv), v_half);
                let t2 = _mm256_sub_ps(_mm256_mul_ps(f_hi, v_inv), v_half);
                let dl = _mm256_add_ps(t1, t2);
                let dr = _mm256_sub_ps(t1, t2);
                let u_lo = _mm256_unpacklo_ps(dl, dr);
                let u_hi = _mm256_unpackhi_ps(dl, dr);
                let dith0 = _mm256_permute2f128_ps::<0x20>(u_lo, u_hi);
                let dith1 = _mm256_permute2f128_ps::<0x31>(u_lo, u_hi);

                let in0 = _mm256_loadu_ps(sp.add(off));
                let in1 = _mm256_loadu_ps(sp.add(off + 8));
                let scaled0 = _mm256_mul_ps(in0, v_scale8);
                let scaled1 = _mm256_mul_ps(in1, v_scale8);
                let base0 = _mm256_add_ps(scaled0, dith0);
                let base1 = _mm256_add_ps(scaled1, dith1);

                // Frames 0..4
                let b01 = _mm256_castps256_ps128(base0);
                let s01 = _mm256_castps256_ps128(scaled0);
                let b23 = _mm256_extractf128_ps(base0, 1);
                let s23 = _mm256_extractf128_ps(scaled0, 1);

                let q0 = step_frame_unclamped!(b01, s01);
                let q1 = step_frame_unclamped!(_mm_movehl_ps(b01, b01), _mm_movehl_ps(s01, s01));
                let q2 = step_frame_unclamped!(b23, s23);
                let q3 = step_frame_unclamped!(_mm_movehl_ps(b23, b23), _mm_movehl_ps(s23, s23));

                let q01 = _mm_unpacklo_epi64(q0, q1);
                let q23 = _mm_unpacklo_epi64(q2, q3);
                v_max_abs = _mm_max_epi32(v_max_abs, _mm_abs_epi32(q01));
                v_max_abs = _mm_max_epi32(v_max_abs, _mm_abs_epi32(q23));
                _mm_storeu_si128(dst_ptr.add(off) as *mut __m128i, _mm_packs_epi32(q01, q23));

                // Frames 4..8
                let b45 = _mm256_castps256_ps128(base1);
                let s45 = _mm256_castps256_ps128(scaled1);
                let b67 = _mm256_extractf128_ps(base1, 1);
                let s67 = _mm256_extractf128_ps(scaled1, 1);

                let q4 = step_frame_unclamped!(b45, s45);
                let q5 = step_frame_unclamped!(_mm_movehl_ps(b45, b45), _mm_movehl_ps(s45, s45));
                let q6 = step_frame_unclamped!(b67, s67);
                let q7 = step_frame_unclamped!(_mm_movehl_ps(b67, b67), _mm_movehl_ps(s67, s67));

                let q45 = _mm_unpacklo_epi64(q4, q5);
                let q67 = _mm_unpacklo_epi64(q6, q7);
                v_max_abs = _mm_max_epi32(v_max_abs, _mm_abs_epi32(q45));
                v_max_abs = _mm_max_epi32(v_max_abs, _mm_abs_epi32(q67));
                _mm_storeu_si128(
                    dst_ptr.add(off + 8) as *mut __m128i,
                    _mm_packs_epi32(q45, q67),
                );

                off += 16;
            }

            self.err_l = _mm_cvtss_f32(v_err);
            self.err_r = _mm_cvtss_f32(_mm_movehdup_ps(v_err));
            self.prev_diff_abs = (*sp.add(238) - *sp.add(239)).abs();
            self.rng = rng;
            let hi = _mm_unpackhi_epi64(v_max_abs, v_max_abs);
            let m2 = _mm_max_epi32(v_max_abs, hi);
            let max_l = _mm_cvtsi128_si32(m2);
            let max_r = _mm_extract_epi32::<1>(m2);
            max_l.max(max_r) as i16
        }
    }

    #[inline]
    pub fn quantize_stereo_subframe(
        &mut self,
        src_f32: &[f32; 240],
        dst_i16: &mut [i16; 240],
    ) -> i16 {
        #[cfg(target_arch = "x86_64")]
        if self.has_avx2_fma {
            // SAFETY: Fixed 240-element arrays and gated 1-to-1 by AVX2+FMA detection.
            return unsafe { self.quantize_stereo_subframe_avx2_fma(src_f32, dst_i16) };
        }
        self.quantize_stereo_subframe_scalar(src_f32, dst_i16)
    }
}

impl Default for NoiseShapedQuantizer {
    fn default() -> Self {
        Self::new()
    }
}

/// 9. Phone Microphone 80Hz High-Pass Rumble Filter & Soft-Knee Downward Noise Gate
///
/// Minimum configurable manual noise-gate threshold in dBFS (most sensitive).
pub const MIC_GATE_THRESHOLD_MIN_DB: i8 = -65;
/// Maximum configurable manual noise-gate threshold in dBFS (strictest).
pub const MIC_GATE_THRESHOLD_MAX_DB: i8 = -30;
/// Default manual noise-gate threshold in dBFS for `MicPickupMode::Close`.
pub const MIC_GATE_THRESHOLD_DEFAULT_DB: i8 = -45;

/// Convert a clamped dBFS gate threshold (`-65..=-30`) into a linear amplitude.
#[inline]
pub fn mic_gate_db_to_linear(db: i8) -> f32 {
    let clamped = db.clamp(MIC_GATE_THRESHOLD_MIN_DB, MIC_GATE_THRESHOLD_MAX_DB);
    10.0f32.powf((clamped as f32) / 20.0)
}

/// Minimum configurable pre-RNNoise virtual microphone input boost in dB (0 = bit-exact bypass).
pub const MIC_INPUT_GAIN_MIN_DB: i8 = 0;
/// Maximum configurable pre-RNNoise virtual microphone input boost in dB.
pub const MIC_INPUT_GAIN_MAX_DB: i8 = 24;
/// Default pre-RNNoise virtual microphone input boost in dB.
pub const MIC_INPUT_GAIN_DEFAULT_DB: i8 = 0;

/// Precomputed linear gain table for `0..=24` dB (`10^(db/20)` rounded to nearest `f32`).
/// Guarantees bit-exact cross-platform results with zero runtime `powf` overhead.
const MIC_INPUT_GAIN_LINEAR_LUT: [f32; 25] = [
    1.0, // +0 dB
    1.1220185, // +1 dB
    1.2589254, // +2 dB
    1.412_537_6, // +3 dB
    1.5848932, // +4 dB
    1.7782794, // +5 dB
    1.9952623, // +6 dB
    2.2387211, // +7 dB
    2.5118864, // +8 dB
    2.818383, // +9 dB
    3.1622777, // +10 dB
    3.5481339, // +11 dB
    3.9810717, // +12 dB
    4.466836, // +13 dB
    5.0118723, // +14 dB
    5.623413, // +15 dB
    6.309_573_7, // +16 dB
    7.0794578, // +17 dB
    7.943282, // +18 dB
    8.912509, // +19 dB
    10.0, // +20 dB
    11.220_184, // +21 dB
    12.589254, // +22 dB
    14.125_376, // +23 dB
    15.848932, // +24 dB
];

/// Convert a clamped pre-RNNoise mic input boost (`0..=24` dB) into a linear gain multiplier.
/// Returns exact `1.0` when `db <= 0`.
#[inline]
pub const fn mic_input_gain_db_to_linear(db: i8) -> f32 {
    if db <= MIC_INPUT_GAIN_MIN_DB {
        return 1.0;
    }
    let clamped = if db > MIC_INPUT_GAIN_MAX_DB {
        MIC_INPUT_GAIN_MAX_DB
    } else {
        db
    };
    MIC_INPUT_GAIN_LINEAR_LUT[clamped as usize]
}

/// Apply pre-RNNoise mic input boost in place.
/// Bit-exact no-op when `gain_db <= 0`. Otherwise sanitizes non-finite samples to `0.0`,
/// scales by `mic_input_gain_db_to_linear(gain_db)`, and clamps to `[-16.0, 16.0]`.
#[inline]
pub fn apply_mic_input_gain_in_place(stereo: &mut [f32], gain_db: i8) {
    if gain_db <= MIC_INPUT_GAIN_MIN_DB {
        return;
    }
    let gain = mic_input_gain_db_to_linear(gain_db);
    for sample in stereo.iter_mut() {
        let s = if sample.is_finite() { *sample } else { 0.0 };
        *sample = (s * gain).clamp(-16.0, 16.0);
    }
}

/// Zero-allocation per-frame linear gain smoother for live pre-RNNoise mic input boost.
///
/// Ramps `current_gain` linearly toward `mic_input_gain_db_to_linear(target_gain_db)` over
/// [`Self::RAMP_FRAMES`] stereo frames (5 ms @ 48 kHz) so dragging the input boost slider
/// produces zero zipper noise or step clicks. When `target_gain_db <= 0` and `current_gain`
/// is already at unity (`1.0`), `apply_in_place` is a bit-exact no-op.
#[derive(Debug, Clone, Copy)]
pub struct MicInputGainSmoother {
    current_gain: f32,
    target_gain: f32,
    step: f32,
}

impl MicInputGainSmoother {
    /// Ramp duration in stereo frames (240 frames = 5 ms @ 48 kHz).
    pub const RAMP_FRAMES: f32 = 240.0;
    const UNITY_EPS: f32 = 1e-6;

    #[inline]
    pub const fn new() -> Self {
        Self {
            current_gain: 1.0,
            target_gain: 1.0,
            step: 0.0,
        }
    }

    #[inline]
    pub const fn current_gain(&self) -> f32 {
        self.current_gain
    }

    #[inline]
    pub fn reset(&mut self) {
        self.current_gain = 1.0;
        self.target_gain = 1.0;
        self.step = 0.0;
    }

    /// Snap smoother state immediately to `target_gain_db` (with zero ramp step).
    /// Used at hard session boundaries (PIN change, stream epoch switch, idle standby)
    /// so stale gain from a prior session never leaks into a new stream while keeping
    /// the configured boost active immediately if unchanged.
    #[inline]
    pub fn snap_to_db(&mut self, target_gain_db: i8) {
        let g = mic_input_gain_db_to_linear(target_gain_db);
        self.current_gain = g;
        self.target_gain = g;
        self.step = 0.0;
    }

    /// Apply smoothed pre-RNNoise mic input boost in place on interleaved stereo frames.
    /// Bit-exact no-op when `target_gain_db <= 0` and `current_gain` is already at unity.
    /// Otherwise linearly ramps per stereo frame toward the target gain, sanitizes
    /// non-finite samples to `0.0`, and clamps output to `[-16.0, 16.0]`.
    #[inline]
    pub fn apply_in_place(&mut self, stereo: &mut [f32], target_gain_db: i8) {
        if target_gain_db <= MIC_INPUT_GAIN_MIN_DB
            && (self.current_gain - 1.0).abs() <= Self::UNITY_EPS
        {
            self.current_gain = 1.0;
            self.target_gain = 1.0;
            self.step = 0.0;
            return;
        }
        let target = mic_input_gain_db_to_linear(target_gain_db);
        if (target - self.target_gain).abs() > Self::UNITY_EPS {
            self.target_gain = target;
            self.step = (target - self.current_gain) / Self::RAMP_FRAMES;
        }
        for frame in stereo.chunks_mut(2) {
            if self.step != 0.0 {
                let remaining = self.target_gain - self.current_gain;
                if remaining.abs() <= self.step.abs() * 1.001
                    || (remaining > 0.0) != (self.step > 0.0)
                {
                    self.current_gain = self.target_gain;
                    self.step = 0.0;
                } else {
                    let next = self.current_gain + self.step;
                    if next == self.current_gain {
                        self.current_gain = self.target_gain;
                        self.step = 0.0;
                    } else {
                        self.current_gain = next;
                    }
                }
            } else {
                self.current_gain = self.target_gain;
            }
            let gain = self.current_gain;
            for sample in frame.iter_mut() {
                let s = if sample.is_finite() { *sample } else { 0.0 };
                *sample = (s * gain).clamp(-16.0, 16.0);
            }
        }
    }
}

impl Default for MicInputGainSmoother {
    fn default() -> Self {
        Self::new()
    }
}

/// Virtual Microphone pickup / noise-gate / AGC profile (0 ms added latency).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum MicPickupMode {
    /// Adaptive noise-floor gate (`noise_floor + 8 dB`, clamped `-62..-38 dBFS`)
    /// paired with gentle speech-only AGC (up to `+12 dB`, frozen during silence).
    #[default]
    Auto = 0,
    /// Strict manual noise gate (uses `gate_threshold_db`, default `-45 dBFS`, no AGC)
    /// to reject nearby voices in a crowded/noisy desk setup.
    Close = 1,
    /// Relaxed far-field gate (`-62 dBFS`) + gentle speech-only AGC (up to `+15 dB`)
    /// so leaning back 1-2 meters stays clear without dropping out.
    Far = 2,
    /// Bypass gate and AGC (80 Hz rumble filter only) for external Discord/OBS chains.
    Raw = 3,
}

impl MicPickupMode {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Auto,
            1 => Self::Close,
            2 => Self::Far,
            3 => Self::Raw,
            _ => Self::Auto,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Adaptive)",
            Self::Close => "Close / Desk",
            Self::Far => "Far / Room",
            Self::Raw => "Raw (Off)",
        }
    }
}

/// Eliminates desk thumps, AC hum, and PC fan bleed when using Phone-as-PC-Mic,
/// with adaptive noise-floor gating and gentle speech-only AGC.
pub struct MicRumbleAndNoiseGate {
    hp_x1_l: f32,
    hp_y1_l: f32,
    hp_x1_r: f32,
    hp_y1_r: f32,
    gate_env: f32,
    noise_floor_env: f32,
    agc_gain: f32,
    last_total_gain: f32,
}

impl MicRumbleAndNoiseGate {
    /// Initial ambient floor estimate (~ -58 dBFS).
    const INITIAL_NOISE_FLOOR: f32 = 0.00125;
    /// Minimum tracked noise floor (~ -70 dBFS).
    const MIN_NOISE_FLOOR: f32 = 0.000316;
    /// Maximum tracked noise floor (~ -46 dBFS, matching AUTO_THRESH_MAX / 2.512 so
    /// the adaptive floor carries zero dead headroom above the -38 dBFS ceiling).
    const MAX_NOISE_FLOOR: f32 = 0.00502;
    /// Upper ambient ceiling when VAD is unavailable (~ -42.5 dBFS); louder signals
    /// are treated as speech so continuous talking without RNNoise never drags the
    /// adaptive floor upward.
    const NO_VAD_AMBIENT_CEILING: f32 = 0.0075;
    /// Adaptive gate minimum threshold (~ -62 dBFS).
    const AUTO_THRESH_MIN: f32 = 0.0008;
    /// Adaptive gate maximum threshold (~ -38 dBFS).
    const AUTO_THRESH_MAX: f32 = 0.0126;
    /// Far-field fixed gate threshold (~ -62 dBFS).
    const FAR_THRESH: f32 = 0.0008;
    /// Target speech peak level for gentle AGC (~ -14 dBFS).
    const AGC_TARGET_PEAK: f32 = 0.20;
    /// Max makeup gain in Auto mode (+12 dB).
    const AGC_MAX_GAIN_AUTO: f32 = 4.0;
    /// Max makeup gain in Far mode (+15 dB).
    const AGC_MAX_GAIN_FAR: f32 = 5.62;
    /// Minimum AGC gain (-6 dB) to gently tame loud shouts.
    const AGC_MIN_GAIN: f32 = 0.5;

    pub const fn new() -> Self {
        Self {
            hp_x1_l: 0.0,
            hp_y1_l: 0.0,
            hp_x1_r: 0.0,
            hp_y1_r: 0.0,
            gate_env: 0.0,
            noise_floor_env: Self::INITIAL_NOISE_FLOOR,
            agc_gain: 1.0,
            last_total_gain: 1.0,
        }
    }

    #[inline]
    pub fn current_noise_floor(&self) -> f32 {
        self.noise_floor_env
    }

    #[inline]
    pub fn current_agc_gain(&self) -> f32 {
        self.agc_gain
    }

    /// Legacy default entry point: 80 Hz rumble HPF + strict `-45 dBFS` Close gate.
    #[inline]
    pub fn process_in_place(&mut self, stereo: &mut [f32]) {
        self.process_with_config(stereo, MicPickupMode::Close, MIC_GATE_THRESHOLD_DEFAULT_DB, None);
    }

    /// Stage 1 only: 80 Hz 1-pole high-pass filter + NaN/Inf sanitization.
    /// Run before RNNoise so quiet far-field speech is never pre-chopped.
    #[inline]
    pub fn process_highpass_only(&mut self, stereo: &mut [f32]) {
        // 80 Hz 1-pole high-pass at 48kHz: R = exp(-2*pi*80/48000) = 0.98958
        const R: f32 = 0.98958;

        let mut hp_x1_l = self.hp_x1_l;
        let mut hp_y1_l = self.hp_y1_l;
        let mut hp_x1_r = self.hp_x1_r;
        let mut hp_y1_r = self.hp_y1_r;

        for frame in stereo.as_chunks_mut::<2>().0 {
            let in_l = sanitize_audio_sample(frame[0]);
            let in_r = sanitize_audio_sample(frame[1]);
            let mut hp_l = R * (hp_y1_l + in_l - hp_x1_l);
            let mut hp_r = R * (hp_y1_r + in_r - hp_x1_r);
            if hp_l.abs() < 1.0e-15 {
                hp_l = 0.0;
            }
            if hp_r.abs() < 1.0e-15 {
                hp_r = 0.0;
            }
            hp_x1_l = in_l;
            hp_y1_l = hp_l;
            hp_x1_r = in_r;
            hp_y1_r = hp_r;

            frame[0] = hp_l;
            frame[1] = hp_r;
        }
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }

        self.hp_x1_l = hp_x1_l;
        self.hp_y1_l = hp_y1_l;
        self.hp_x1_r = hp_x1_r;
        self.hp_y1_r = hp_y1_r;
    }

    /// Stage 2 only: adaptive/manual noise gate + gentle speech-only AGC.
    /// When RNNoise is active, run after RNNoise passing `Some(last_vad_prob)`.
    #[inline]
    pub fn process_gate_and_agc(
        &mut self,
        stereo: &mut [f32],
        mode: MicPickupMode,
        gate_threshold_db: i8,
        vad_prob: Option<f32>,
    ) {
        if mode == MicPickupMode::Raw {
            // Smoothly ramp gain back to 1.0 (~2 ms) to avoid single-sample clicks
            // when switching into Raw, and reset floor/gate trackers so returning
            // to Auto starts fresh instead of using stale state.
            self.noise_floor_env = Self::INITIAL_NOISE_FLOOR;
            self.gate_env = 0.0;
            if (self.last_total_gain - 1.0).abs() < 1.0e-5 && (self.agc_gain - 1.0).abs() < 1.0e-5 {
                self.last_total_gain = 1.0;
                self.agc_gain = 1.0;
                for s in stereo.iter_mut() {
                    *s = sanitize_audio_sample(*s);
                }
                return;
            }
            let mut gain = self.last_total_gain;
            for frame in stereo.as_chunks_mut::<2>().0 {
                let s_l = sanitize_audio_sample(frame[0]);
                let s_r = sanitize_audio_sample(frame[1]);
                gain += 0.01 * (1.0 - gain);
                frame[0] = (s_l * gain).clamp(-16.0, 16.0);
                frame[1] = (s_r * gain).clamp(-16.0, 16.0);
            }
            if stereo.len() % 2 == 1 {
                if let Some(last) = stereo.last_mut() {
                    *last = sanitize_audio_sample(*last);
                }
            }
            if (gain - 1.0).abs() < 1.0e-4 {
                gain = 1.0;
            }
            self.last_total_gain = gain;
            self.agc_gain = gain.max(1.0);
            return;
        }

        let manual_thresh = mic_gate_db_to_linear(gate_threshold_db);
        let vad_allows_floor_rise = vad_prob.is_none_or(|v| v < 0.35);
        let vad_allows_agc = vad_prob.is_none_or(|v| v >= 0.45);
        let max_agc_gain = match mode {
            MicPickupMode::Auto => Self::AGC_MAX_GAIN_AUTO,
            MicPickupMode::Far => Self::AGC_MAX_GAIN_FAR,
            MicPickupMode::Close | MicPickupMode::Raw => 1.0,
        };

        let mut gate_env = self.gate_env;
        let mut noise_floor = self.noise_floor_env;
        let mut agc_gain = self.agc_gain;
        let mut last_total_gain = self.last_total_gain;

        for frame in stereo.as_chunks_mut::<2>().0 {
            let s_l = sanitize_audio_sample(frame[0]);
            let s_r = sanitize_audio_sample(frame[1]);
            let peak = s_l.abs().max(s_r.abs());

            // Fast attack opens the gate on speech transients; slow release
            // (~80 ms at 48 kHz) keeps it open across natural pauses.
            let coeff = if peak > gate_env { 0.25 } else { 0.00025 };
            gate_env += coeff * (peak - gate_env);
            if gate_env < 1.0e-15 {
                gate_env = 0.0;
            }

            // Adaptive ambient noise-floor tracker (asymmetric envelope follower):
            // tracks smoothed `gate_env` (never instantaneous zero-crossings),
            // drops quickly (~50 ms) on quiet lulls, and rises slowly on sustained
            // non-speech ambient noise while freezing on speech. When VAD is absent
            // (RNNoise off), signals above NO_VAD_AMBIENT_CEILING (~ -42.5 dBFS) are
            // treated as speech so continuous talking never drags the floor upward.
            if mode == MicPickupMode::Auto {
                if gate_env < noise_floor {
                    noise_floor += 0.0004 * (gate_env - noise_floor);
                } else if vad_allows_floor_rise
                    && (vad_prob.is_some() || gate_env <= Self::NO_VAD_AMBIENT_CEILING)
                {
                    let rise_coeff = if vad_prob.is_some() { 0.00005 } else { 0.00002 };
                    noise_floor += rise_coeff * (gate_env - noise_floor);
                }
                noise_floor = noise_floor.clamp(Self::MIN_NOISE_FLOOR, Self::MAX_NOISE_FLOOR);
            }

            let effective_thresh = match mode {
                MicPickupMode::Auto => {
                    // +8 dB (~2.512x) above measured ambient floor.
                    (noise_floor * 2.512).clamp(Self::AUTO_THRESH_MIN, Self::AUTO_THRESH_MAX)
                }
                MicPickupMode::Close => manual_thresh,
                MicPickupMode::Far => Self::FAR_THRESH,
                MicPickupMode::Raw => 0.0,
            };

            let gate_gain = (gate_env / effective_thresh).clamp(0.05, 1.0);

            // Gentle speech-only AGC with click-free slew on mode switches.
            if matches!(mode, MicPickupMode::Auto | MicPickupMode::Far) {
                if agc_gain > max_agc_gain {
                    // Smoothly ramp down (e.g. Far -> Auto) instead of stepping.
                    agc_gain += 0.01 * (max_agc_gain - agc_gain);
                } else if vad_allows_agc && gate_env > effective_thresh * 1.4 {
                    let desired = (Self::AGC_TARGET_PEAK / gate_env.max(1.0e-4))
                        .clamp(Self::AGC_MIN_GAIN, max_agc_gain);
                    let agc_coeff = if desired < agc_gain { 0.002 } else { 0.00015 };
                    agc_gain += agc_coeff * (desired - agc_gain);
                }
            } else if (agc_gain - 1.0).abs() > 1.0e-5 {
                // Smoothly return AGC to unity when switching into Close mode.
                agc_gain += 0.01 * (1.0 - agc_gain);
                if (agc_gain - 1.0).abs() < 1.0e-4 {
                    agc_gain = 1.0;
                }
            } else {
                agc_gain = 1.0;
            }

            let total_gain = gate_gain * agc_gain;
            last_total_gain = total_gain;
            // Overflow safety rail only; downstream TruePeakLimiter shapes peaks cleanly.
            frame[0] = (s_l * total_gain).clamp(-16.0, 16.0);
            frame[1] = (s_r * total_gain).clamp(-16.0, 16.0);
        }
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }

        self.gate_env = gate_env;
        self.noise_floor_env = noise_floor;
        self.agc_gain = agc_gain;
        self.last_total_gain = last_total_gain;
    }

    /// Apply the last settled gate+AGC gain without updating floor or AGC state.
    /// Used during the 5 ms Push-To-Talk fade-out ramp when RNNoise is active so
    /// PTT release never causes a gain jump or drags the adaptive noise floor down.
    #[inline]
    pub fn apply_frozen_gain(&self, stereo: &mut [f32]) {
        let g = self.last_total_gain;
        for frame in stereo.as_chunks_mut::<2>().0 {
            let s_l = sanitize_audio_sample(frame[0]);
            let s_r = sanitize_audio_sample(frame[1]);
            frame[0] = (s_l * g).clamp(-16.0, 16.0);
            frame[1] = (s_r * g).clamp(-16.0, 16.0);
        }
        if stereo.len() % 2 == 1 {
            if let Some(last) = stereo.last_mut() {
                *last = sanitize_audio_sample(*last);
            }
        }
    }

    /// Full single-pass processing (80 Hz rumble HPF + mode gate + speech AGC).
    #[inline]
    pub fn process_with_config(
        &mut self,
        stereo: &mut [f32],
        mode: MicPickupMode,
        gate_threshold_db: i8,
        vad_prob: Option<f32>,
    ) {
        self.process_highpass_only(stereo);
        self.process_gate_and_agc(stereo, mode, gate_threshold_db, vad_prob);
    }
}

impl Default for MicRumbleAndNoiseGate {
    fn default() -> Self {
        Self::new()
    }
}

/// 10. QR Code Connection URI Builder (`asultra://connect?host=...&pin=...`)
fn percent_encode_query_value(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn percent_encode_host_query_value(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':' | b'[' | b']')
        {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn host_already_has_port(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((_, port_str)) = rest.split_once("]:") {
            return !port_str.is_empty() && port_str.parse::<u16>().is_ok();
        }
        return false;
    }
    if host.matches(':').count() == 1 {
        if let Some((_, port_str)) = host.split_once(':') {
            return !port_str.is_empty() && port_str.parse::<u16>().is_ok();
        }
    }
    false
}

pub fn build_qr_connect_uri(host_ip: &str, port: u16, pin: Option<&str>) -> String {
    let trimmed_host = host_ip.trim();
    let host_with_port = if host_already_has_port(trimmed_host) {
        trimmed_host.to_string()
    } else if trimmed_host.contains(':') && !trimmed_host.starts_with('[') {
        format!("[{}]:{}", trimmed_host, port)
    } else {
        format!("{}:{}", trimmed_host, port)
    };
    let encoded_host = percent_encode_host_query_value(&host_with_port);
    match pin.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => {
            format!(
                "asultra://connect?host={}&pin={}",
                encoded_host,
                percent_encode_query_value(p)
            )
        }
        None => format!("asultra://connect?host={}", encoded_host),
    }
}


/// 11. Phase-Continuous 1 kHz Hann-Enveloped Role Ping Chime Generator
///
/// Generates a 180 ms 1 kHz acoustic identification ping capped at -6 dBFS
/// (`<= 0.50` peak) so it never clips, honoring [`ChannelRole`] routing
/// (`LeftMono` leaves Right strictly `0.0`, `RightMono` leaves Left strictly
/// `0.0`, `SurroundAmbient` emits anti-phase `(+L, -R)`). Uses quadrature
/// phasor rotation in `f64` for zero trig calls and zero allocations on the
/// real-time audio path.
pub const PING_CHIME_FREQ_HZ: f64 = 1_000.0;
pub const PING_CHIME_DURATION_MS: usize = 180;
pub const PING_CHIME_FRAMES: usize =
    (crate::SAMPLE_RATE as usize * PING_CHIME_DURATION_MS) / 1_000;

#[cfg(target_arch = "x86_64")]
struct PingChimeTables {
    osc_cos: [f32; 128],
    osc_sin: [f32; 128],
    env_cos: [f32; 128],
    env_sin: [f32; 128],
    osc_cos_120: f64,
    osc_sin_120: f64,
    env_cos_120: f64,
    env_sin_120: f64,
    /// Precomputed 72-subframe stereo-interleaved canonical chime in IEEE-754 f16
    /// (33.75 KiB — fits 100% inside 48 KiB L1d cache, decoded in 1 instruction via
    /// AVX-512F `vcvtph2ps`). Exact peak <= 0.50 and < -66 dB quantization floor.
    canonical_stereo_f16: Box<[[u16; crate::SUBFRAME_STEREO_SAMPLES]; PING_CHIME_FRAMES / crate::SUBFRAME_FRAMES]>,
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn ping_chime_tables() -> &'static PingChimeTables {
    static TABLES: std::sync::OnceLock<PingChimeTables> = std::sync::OnceLock::new();
    TABLES.get_or_init(|| {
        let w_osc = std::f64::consts::TAU * PING_CHIME_FREQ_HZ / (crate::SAMPLE_RATE as f64);
        let w_env = std::f64::consts::TAU / ((PING_CHIME_FRAMES - 1) as f64);
        let mut osc_cos = [0.0f32; 128];
        let mut osc_sin = [0.0f32; 128];
        let mut env_cos = [0.0f32; 128];
        let mut env_sin = [0.0f32; 128];
        for k in 0..crate::SUBFRAME_FRAMES {
            let kf = k as f64;
            osc_cos[k] = (kf * w_osc).cos() as f32;
            osc_sin[k] = (kf * w_osc).sin() as f32;
            env_cos[k] = (kf * w_env).cos() as f32;
            env_sin[k] = (kf * w_env).sin() as f32;
        }
        // Exact IEEE-754 f32 -> f16 (round-to-nearest-even) for |v| <= 0.50 (init-only).
        fn f32_to_f16_bits(v: f32) -> u16 {
            let bits = v.to_bits();
            let sign = ((bits >> 16) & 0x8000) as u16;
            let exp = ((bits >> 23) & 0xFF) as i32;
            let frac = bits & 0x007F_FFFF;
            if exp == 0 {
                return sign;
            }
            let h_exp = exp - 127 + 15;
            if h_exp <= 0 {
                if h_exp < -10 {
                    return sign;
                }
                let m = (frac | 0x0080_0000) >> (14 - h_exp);
                return sign | (m as u16);
            }
            let rounded = (frac + 0x0000_0FFF + ((frac >> 13) & 1)) >> 13;
            let h_exp_final = h_exp + (rounded >> 10) as i32;
            let h_frac = (rounded & 0x03FF) as u16;
            sign | ((h_exp_final as u16) << 10) | h_frac
        }

        const SUBFRAMES: usize = PING_CHIME_FRAMES / crate::SUBFRAME_FRAMES;
        let mut canonical_stereo_f16 = vec![[0u16; crate::SUBFRAME_STEREO_SAMPLES]; SUBFRAMES];
        for (sf, slot) in canonical_stereo_f16.iter_mut().enumerate() {
            let base = sf * crate::SUBFRAME_FRAMES;
            for k in 0..crate::SUBFRAME_FRAMES {
                let gf = (base + k) as f64;
                let osc = (gf * w_osc).sin();
                let env = (0.5 * (1.0 - (gf * w_env).cos())).clamp(0.0, 1.0);
                let tone = (osc * env * 0.50).clamp(-0.50, 0.50) as f32;
                let h = f32_to_f16_bits(tone);
                slot[k * 2] = h;
                slot[k * 2 + 1] = h;
            }
        }
        let canonical_stereo_f16: Box<[[u16; crate::SUBFRAME_STEREO_SAMPLES]; SUBFRAMES]> =
            canonical_stereo_f16.into_boxed_slice().try_into().expect("72 chime subframes");
        let n = crate::SUBFRAME_FRAMES as f64;
        PingChimeTables {
            osc_cos,
            osc_sin,
            env_cos,
            env_sin,
            osc_cos_120: (n * w_osc).cos(),
            osc_sin_120: (n * w_osc).sin(),
            env_cos_120: (n * w_env).cos(),
            env_sin_120: (n * w_env).sin(),
            canonical_stereo_f16,
        }
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
unsafe fn mix_canonical_chime_240_avx512(
    out: &mut [f32; crate::SUBFRAME_STEREO_SAMPLES],
    tone_f16: &[u16; crate::SUBFRAME_STEREO_SAMPLES],
    negate: bool,
    gain_l: f32,
    gain_r: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        const NON_FINITE_IMM: i32 = 0x99;
        let out_ptr = out.as_mut_ptr();
        let tone_ptr = tone_f16.as_ptr();
        let v_one = _mm512_set1_ps(1.0);
        let v_neg_one = _mm512_set1_ps(-1.0);
        // AVX-512DQ VRANGEPS imm8 = 0x02: min(|m|, 1.0) preserving sign of m == clamp(m, -1.0, 1.0) in 1 instruction.
        const CLAMP_UNIT_IMM: i32 = 0x02;

        if gain_l == 1.0 && gain_r == 1.0 && !negate {
            macro_rules! mix4 {
                ($off:expr) => {{
                    let t0 = _mm512_cvtph_ps(_mm256_loadu_si256(tone_ptr.add($off) as *const __m256i));
                    let t1 = _mm512_cvtph_ps(_mm256_loadu_si256(tone_ptr.add($off + 16) as *const __m256i));
                    let t2 = _mm512_cvtph_ps(_mm256_loadu_si256(tone_ptr.add($off + 32) as *const __m256i));
                    let t3 = _mm512_cvtph_ps(_mm256_loadu_si256(tone_ptr.add($off + 48) as *const __m256i));
                    let o0 = _mm512_loadu_ps(out_ptr.add($off));
                    let o1 = _mm512_loadu_ps(out_ptr.add($off + 16));
                    let o2 = _mm512_loadu_ps(out_ptr.add($off + 32));
                    let o3 = _mm512_loadu_ps(out_ptr.add($off + 48));
                    let nf0 = _mm512_fpclass_ps_mask(o0, NON_FINITE_IMM);
                    let nf1 = _mm512_fpclass_ps_mask(o1, NON_FINITE_IMM);
                    let nf2 = _mm512_fpclass_ps_mask(o2, NON_FINITE_IMM);
                    let nf3 = _mm512_fpclass_ps_mask(o3, NON_FINITE_IMM);
                    let m0 = _mm512_mask_add_ps(t0, !nf0, o0, t0);
                    let m1 = _mm512_mask_add_ps(t1, !nf1, o1, t1);
                    let m2 = _mm512_mask_add_ps(t2, !nf2, o2, t2);
                    let m3 = _mm512_mask_add_ps(t3, !nf3, o3, t3);
                    _mm512_storeu_ps(out_ptr.add($off), _mm512_range_ps::<CLAMP_UNIT_IMM>(m0, v_one));
                    _mm512_storeu_ps(out_ptr.add($off + 16), _mm512_range_ps::<CLAMP_UNIT_IMM>(m1, v_one));
                    _mm512_storeu_ps(out_ptr.add($off + 32), _mm512_range_ps::<CLAMP_UNIT_IMM>(m2, v_one));
                    _mm512_storeu_ps(out_ptr.add($off + 48), _mm512_range_ps::<CLAMP_UNIT_IMM>(m3, v_one));
                }};
            }
            mix4!(0);
            mix4!(64);
            mix4!(128);
            macro_rules! mix1 {
                ($off:expr) => {{
                    let t = _mm512_cvtph_ps(_mm256_loadu_si256(tone_ptr.add($off) as *const __m256i));
                    let o = _mm512_loadu_ps(out_ptr.add($off));
                    let nf = _mm512_fpclass_ps_mask(o, NON_FINITE_IMM);
                    let m = _mm512_mask_add_ps(t, !nf, o, t);
                    _mm512_storeu_ps(out_ptr.add($off), _mm512_range_ps::<CLAMP_UNIT_IMM>(m, v_one));
                }};
            }
            mix1!(192);
            mix1!(208);
            mix1!(224);
            return;
        }

        let gl = if negate { -gain_l } else { gain_l };
        let gr = if negate { -gain_r } else { gain_r };
        let v_gains = _mm512_setr_ps(
            gl, gr, gl, gr, gl, gr, gl, gr,
            gl, gr, gl, gr, gl, gr, gl, gr,
        );
        let active_mask: __mmask16 = match (gain_l != 0.0, gain_r != 0.0) {
            (true, true) => 0xFFFF,
            (true, false) => 0x5555,
            (false, true) => 0xAAAA,
            (false, false) => 0x0000,
        };
        let mut off = 0usize;
        while off < crate::SUBFRAME_STEREO_SAMPLES {
            let t = _mm512_mul_ps(
                _mm512_cvtph_ps(_mm256_loadu_si256(tone_ptr.add(off) as *const __m256i)),
                v_gains,
            );
            let o = _mm512_loadu_ps(out_ptr.add(off));
            let nf = _mm512_fpclass_ps_mask(o, NON_FINITE_IMM);
            let m = _mm512_mask_add_ps(t, !nf, o, t);
            let _ = v_neg_one;
            let r = _mm512_mask_range_ps::<CLAMP_UNIT_IMM>(m, active_mask, m, v_one);
            _mm512_storeu_ps(out_ptr.add(off), r);
            off += 16;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512dq")]
#[allow(clippy::too_many_arguments)]
unsafe fn mix_ping_chime_120_avx512(
    out: &mut [f32; crate::SUBFRAME_STEREO_SAMPLES],
    tbl: &PingChimeTables,
    osc_re: f32,
    osc_im: f32,
    env_re: f32,
    env_im: f32,
    gain_l: f32,
    gain_r: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        const NON_FINITE_IMM: i32 = 0x99;

        let out_ptr = out.as_mut_ptr();
        let oc_ptr = tbl.osc_cos.as_ptr();
        let os_ptr = tbl.osc_sin.as_ptr();
        let ec_ptr = tbl.env_cos.as_ptr();
        let es_ptr = tbl.env_sin.as_ptr();

        let v_osc_re = _mm512_set1_ps(osc_re);
        let v_osc_im = _mm512_set1_ps(osc_im);
        // Pre-scale env phasor by 0.25 so `0.25 - 0.25 * env_re_k` directly equals `0.5 * env * PEAK_GAIN`!
        let v_env_re = _mm512_set1_ps(env_re * 0.25);
        let v_env_im = _mm512_set1_ps(env_im * 0.25);
        let v_qtr = _mm512_set1_ps(0.25);
        let v_half = _mm512_set1_ps(0.5);
        let v_neg_half = _mm512_set1_ps(-0.5);
        let v_zero = _mm512_setzero_ps();
        let v_one = _mm512_set1_ps(1.0);
        let v_neg_one = _mm512_set1_ps(-1.0);
        let dup_lo = _mm512_setr_epi32(0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7);
        let dup_hi = _mm512_setr_epi32(8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15);

        if gain_l == 1.0 && gain_r == 1.0 {
            // Fast path for Stereo / CenterDialogue: zero gain multiply, unmasked clamp, fused mask-add!
            macro_rules! mix16_unity {
                ($k:expr) => {{
                    let osc_k = _mm512_fmadd_ps(
                        v_osc_re,
                        _mm512_loadu_ps(os_ptr.add($k)),
                        _mm512_mul_ps(v_osc_im, _mm512_loadu_ps(oc_ptr.add($k))),
                    );
                    let env_s = _mm512_fmadd_ps(
                        v_env_im,
                        _mm512_loadu_ps(es_ptr.add($k)),
                        _mm512_fnmadd_ps(v_env_re, _mm512_loadu_ps(ec_ptr.add($k)), v_qtr),
                    );
                    let tone = _mm512_mul_ps(osc_k, env_s);

                    let st_lo = _mm512_permutexvar_ps(dup_lo, tone);
                    let st_hi = _mm512_permutexvar_ps(dup_hi, tone);
                    let o0 = _mm512_loadu_ps(out_ptr.add($k * 2));
                    let o1 = _mm512_loadu_ps(out_ptr.add($k * 2 + 16));
                    let nf0 = _mm512_fpclass_ps_mask(o0, NON_FINITE_IMM);
                    let nf1 = _mm512_fpclass_ps_mask(o1, NON_FINITE_IMM);
                    let m0 = _mm512_mask_add_ps(st_lo, !nf0, o0, st_lo);
                    let m1 = _mm512_mask_add_ps(st_hi, !nf1, o1, st_hi);
                    _mm512_storeu_ps(out_ptr.add($k * 2), _mm512_min_ps(_mm512_max_ps(m0, v_neg_one), v_one));
                    _mm512_storeu_ps(out_ptr.add($k * 2 + 16), _mm512_min_ps(_mm512_max_ps(m1, v_neg_one), v_one));
                }};
            }
            mix16_unity!(0);
            mix16_unity!(16);
            mix16_unity!(32);
            mix16_unity!(48);
            mix16_unity!(64);
            mix16_unity!(80);
            mix16_unity!(96);
            {
                let k = 112usize;
                let osc_k = _mm512_fmadd_ps(
                    v_osc_re,
                    _mm512_loadu_ps(os_ptr.add(k)),
                    _mm512_mul_ps(v_osc_im, _mm512_loadu_ps(oc_ptr.add(k))),
                );
                let env_s = _mm512_fmadd_ps(
                    v_env_im,
                    _mm512_loadu_ps(es_ptr.add(k)),
                    _mm512_fnmadd_ps(v_env_re, _mm512_loadu_ps(ec_ptr.add(k)), v_qtr),
                );
                let tone = _mm512_mul_ps(osc_k, env_s);
                let st_lo = _mm512_permutexvar_ps(dup_lo, tone);
                let o0 = _mm512_loadu_ps(out_ptr.add(224));
                let nf0 = _mm512_fpclass_ps_mask(o0, NON_FINITE_IMM);
                let m0 = _mm512_mask_add_ps(st_lo, !nf0, o0, st_lo);
                _mm512_storeu_ps(out_ptr.add(224), _mm512_min_ps(_mm512_max_ps(m0, v_neg_one), v_one));
            }
            return;
        }

        let v_gains = _mm512_setr_ps(
            gain_l, gain_r, gain_l, gain_r, gain_l, gain_r, gain_l, gain_r,
            gain_l, gain_r, gain_l, gain_r, gain_l, gain_r, gain_l, gain_r,
        );
        let active_mask: __mmask16 = match (gain_l != 0.0, gain_r != 0.0) {
            (true, true) => 0xFFFF,
            (true, false) => 0x5555,
            (false, true) => 0xAAAA,
            (false, false) => 0x0000,
        };

        macro_rules! mix16 {
            ($k:expr) => {{
                let osc_k = _mm512_fmadd_ps(
                    v_osc_re,
                    _mm512_loadu_ps(os_ptr.add($k)),
                    _mm512_mul_ps(v_osc_im, _mm512_loadu_ps(oc_ptr.add($k))),
                );
                let env_re_q = _mm512_fnmadd_ps(
                    v_env_im,
                    _mm512_loadu_ps(es_ptr.add($k)),
                    _mm512_mul_ps(v_env_re, _mm512_loadu_ps(ec_ptr.add($k))),
                );
                let env_s = _mm512_min_ps(_mm512_max_ps(_mm512_sub_ps(v_qtr, env_re_q), v_zero), v_half);
                let tone = _mm512_min_ps(_mm512_max_ps(_mm512_mul_ps(osc_k, env_s), v_neg_half), v_half);

                let st_lo = _mm512_mul_ps(_mm512_permutexvar_ps(dup_lo, tone), v_gains);
                let st_hi = _mm512_mul_ps(_mm512_permutexvar_ps(dup_hi, tone), v_gains);

                let o0 = _mm512_loadu_ps(out_ptr.add($k * 2));
                let o1 = _mm512_loadu_ps(out_ptr.add($k * 2 + 16));
                let nf0 = _mm512_fpclass_ps_mask(o0, NON_FINITE_IMM);
                let nf1 = _mm512_fpclass_ps_mask(o1, NON_FINITE_IMM);
                let m0 = _mm512_mask_add_ps(st_lo, !nf0, o0, st_lo);
                let m1 = _mm512_mask_add_ps(st_hi, !nf1, o1, st_hi);
                let r0 = _mm512_mask_min_ps(m0, active_mask, _mm512_max_ps(m0, v_neg_one), v_one);
                let r1 = _mm512_mask_min_ps(m1, active_mask, _mm512_max_ps(m1, v_neg_one), v_one);
                _mm512_storeu_ps(out_ptr.add($k * 2), r0);
                _mm512_storeu_ps(out_ptr.add($k * 2 + 16), r1);
            }};
        }

        mix16!(0);
        mix16!(16);
        mix16!(32);
        mix16!(48);
        mix16!(64);
        mix16!(80);
        mix16!(96);
        {
            let k = 112usize;
            let osc_k = _mm512_fmadd_ps(
                v_osc_re,
                _mm512_loadu_ps(os_ptr.add(k)),
                _mm512_mul_ps(v_osc_im, _mm512_loadu_ps(oc_ptr.add(k))),
            );
            let env_re_q = _mm512_fnmadd_ps(
                v_env_im,
                _mm512_loadu_ps(es_ptr.add(k)),
                _mm512_mul_ps(v_env_re, _mm512_loadu_ps(ec_ptr.add(k))),
            );
            let env_s = _mm512_min_ps(_mm512_max_ps(_mm512_sub_ps(v_qtr, env_re_q), v_zero), v_half);
            let tone = _mm512_min_ps(_mm512_max_ps(_mm512_mul_ps(osc_k, env_s), v_neg_half), v_half);
            let st_lo = _mm512_mul_ps(_mm512_permutexvar_ps(dup_lo, tone), v_gains);
            let o0 = _mm512_loadu_ps(out_ptr.add(224));
            let nf0 = _mm512_fpclass_ps_mask(o0, NON_FINITE_IMM);
            let m0 = _mm512_mask_add_ps(st_lo, !nf0, o0, st_lo);
            let r0 = _mm512_mask_min_ps(m0, active_mask, _mm512_max_ps(m0, v_neg_one), v_one);
            _mm512_storeu_ps(out_ptr.add(224), r0);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn mix_ping_chime_120_avx2_fma(
    out: &mut [f32; crate::SUBFRAME_STEREO_SAMPLES],
    tbl: &PingChimeTables,
    osc_re: f32,
    osc_im: f32,
    env_re: f32,
    env_im: f32,
    gain_l: f32,
    gain_r: f32,
) {
    unsafe {
        use core::arch::x86_64::*;
        let out_ptr = out.as_mut_ptr();
        let oc_ptr = tbl.osc_cos.as_ptr();
        let os_ptr = tbl.osc_sin.as_ptr();
        let ec_ptr = tbl.env_cos.as_ptr();
        let es_ptr = tbl.env_sin.as_ptr();

        let v_osc_re = _mm256_set1_ps(osc_re);
        let v_osc_im = _mm256_set1_ps(osc_im);
        let v_env_re = _mm256_set1_ps(env_re);
        let v_env_im = _mm256_set1_ps(env_im);
        let v_half = _mm256_set1_ps(0.5);
        let v_neg_half = _mm256_set1_ps(-0.5);
        let v_zero = _mm256_setzero_ps();
        let v_one = _mm256_set1_ps(1.0);
        let v_neg_one = _mm256_set1_ps(-1.0);
        let sign_mask = _mm256_set1_ps(-0.0);
        let inf = _mm256_set1_ps(f32::INFINITY);
        let v_gains = _mm256_setr_ps(gain_l, gain_r, gain_l, gain_r, gain_l, gain_r, gain_l, gain_r);
        let active_mask = _mm256_castsi256_ps(_mm256_setr_epi32(
            if gain_l != 0.0 { -1 } else { 0 },
            if gain_r != 0.0 { -1 } else { 0 },
            if gain_l != 0.0 { -1 } else { 0 },
            if gain_r != 0.0 { -1 } else { 0 },
            if gain_l != 0.0 { -1 } else { 0 },
            if gain_r != 0.0 { -1 } else { 0 },
            if gain_l != 0.0 { -1 } else { 0 },
            if gain_r != 0.0 { -1 } else { 0 },
        ));
        let dup_lo = _mm256_setr_epi32(0, 0, 1, 1, 2, 2, 3, 3);
        let dup_hi = _mm256_setr_epi32(4, 4, 5, 5, 6, 6, 7, 7);

        let mut k = 0usize;
        while k < crate::SUBFRAME_FRAMES {
            let oc = _mm256_loadu_ps(oc_ptr.add(k));
            let os = _mm256_loadu_ps(os_ptr.add(k));
            let ec = _mm256_loadu_ps(ec_ptr.add(k));
            let es = _mm256_loadu_ps(es_ptr.add(k));
            let osc_k = _mm256_fmadd_ps(v_osc_re, os, _mm256_mul_ps(v_osc_im, oc));
            let env_re_k = _mm256_fnmadd_ps(v_env_im, es, _mm256_mul_ps(v_env_re, ec));
            let env_k = _mm256_min_ps(
                _mm256_max_ps(_mm256_fnmadd_ps(v_half, env_re_k, v_half), v_zero),
                v_one,
            );
            let tone = _mm256_min_ps(
                _mm256_max_ps(_mm256_mul_ps(_mm256_mul_ps(osc_k, env_k), v_half), v_neg_half),
                v_half,
            );
            let st_lo = _mm256_mul_ps(_mm256_permutevar8x32_ps(tone, dup_lo), v_gains);
            let st_hi = _mm256_mul_ps(_mm256_permutevar8x32_ps(tone, dup_hi), v_gains);

            let o0 = _mm256_loadu_ps(out_ptr.add(k * 2));
            let o1 = _mm256_loadu_ps(out_ptr.add(k * 2 + 8));
            let f0 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, o0), inf, _CMP_LT_OQ);
            let f1 = _mm256_cmp_ps(_mm256_andnot_ps(sign_mask, o1), inf, _CMP_LT_OQ);
            let s0 = _mm256_and_ps(o0, f0);
            let s1 = _mm256_and_ps(o1, f1);
            let m0 = _mm256_add_ps(s0, st_lo);
            let m1 = _mm256_add_ps(s1, st_hi);
            let c0 = _mm256_min_ps(_mm256_max_ps(m0, v_neg_one), v_one);
            let c1 = _mm256_min_ps(_mm256_max_ps(m1, v_neg_one), v_one);
            _mm256_storeu_ps(out_ptr.add(k * 2), _mm256_blendv_ps(m0, c0, active_mask));
            _mm256_storeu_ps(out_ptr.add(k * 2 + 8), _mm256_blendv_ps(m1, c1, active_mask));
            k += 8;
        }
    }
}

pub struct PingChimeGenerator {
    osc_re: f64,
    osc_im: f64,
    osc_cos: f64,
    osc_sin: f64,
    env_re: f64,
    env_im: f64,
    env_cos: f64,
    env_sin: f64,
    remaining_frames: usize,
    canonical_subframe: u8,
    canonical_neg: bool,
    role: ChannelRole,
    #[cfg(target_arch = "x86_64")]
    tbl: &'static PingChimeTables,
    #[cfg(target_arch = "x86_64")]
    has_avx512f_dq: bool,
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

impl PingChimeGenerator {
    pub fn new() -> Self {
        let w_osc = std::f64::consts::TAU * PING_CHIME_FREQ_HZ / (crate::SAMPLE_RATE as f64);
        let w_env = std::f64::consts::TAU / ((PING_CHIME_FRAMES - 1) as f64);
        #[cfg(target_arch = "x86_64")]
        let tbl = ping_chime_tables();
        Self {
            osc_re: 1.0,
            osc_im: 0.0,
            osc_cos: w_osc.cos(),
            osc_sin: w_osc.sin(),
            env_re: 1.0,
            env_im: 0.0,
            env_cos: w_env.cos(),
            env_sin: w_env.sin(),
            remaining_frames: 0,
            canonical_subframe: u8::MAX,
            canonical_neg: false,
            role: ChannelRole::Stereo,
            #[cfg(target_arch = "x86_64")]
            tbl,
            #[cfg(target_arch = "x86_64")]
            has_avx512f_dq: std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512dq"),
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.remaining_frames > 0
    }

    /// Trigger (or re-trigger) a 180 ms 1 kHz Hann-enveloped ping chime for `role`.
    /// Re-triggering while active keeps the 1 kHz carrier phase continuous.
    #[inline]
    pub fn trigger(&mut self, role: ChannelRole) {
        self.role = role;
        if self.remaining_frames == 0 {
            self.osc_re = 1.0;
            self.osc_im = 0.0;
            self.canonical_subframe = 0;
            self.canonical_neg = false;
        } else if (self.canonical_subframe as usize) < (PING_CHIME_FRAMES / crate::SUBFRAME_FRAMES) {
            self.canonical_neg ^= (self.canonical_subframe & 1) != 0;
            self.canonical_subframe = 0;
            self.osc_re = if self.canonical_neg { -1.0 } else { 1.0 };
            self.osc_im = 0.0;
        } else {
            let inv_norm = (self.osc_re * self.osc_re + self.osc_im * self.osc_im)
                .sqrt()
                .recip();
            if inv_norm.is_finite() {
                self.osc_re *= inv_norm;
                self.osc_im *= inv_norm;
            } else {
                self.osc_re = 1.0;
                self.osc_im = 0.0;
            }
            self.canonical_subframe = u8::MAX;
        }
        self.env_re = 1.0;
        self.env_im = 0.0;
        self.remaining_frames = PING_CHIME_FRAMES;
    }

    #[inline(always)]
    fn role_gains(role: ChannelRole) -> (f32, f32) {
        match role {
            ChannelRole::Stereo | ChannelRole::CenterDialogue => (1.0, 1.0),
            ChannelRole::LeftMono => (1.0, 0.0),
            ChannelRole::RightMono => (0.0, 1.0),
            ChannelRole::SurroundAmbient => (1.0, -1.0),
        }
    }

    /// Mix the active ping chime into one 2.5 ms interleaved stereo subframe.
    /// No-op when idle. Peak chime amplitude is strictly `<= 0.50` (-6 dBFS).
    #[inline]
    pub fn mix_into_subframe(&mut self, out: &mut [f32; crate::SUBFRAME_STEREO_SAMPLES]) {
        if self.remaining_frames == 0 {
            return;
        }
        const PEAK_GAIN: f64 = 0.50; // -6.02 dBFS ceiling (<= 0.50 peak)

        let frames_to_gen = self.remaining_frames.min(crate::SUBFRAME_FRAMES);
        let (gain_l, gain_r) = Self::role_gains(self.role);

        #[cfg(target_arch = "x86_64")]
        if frames_to_gen == crate::SUBFRAME_FRAMES {
            if self.has_avx512f_dq {
                let tbl = self.tbl;
                let sf_idx = self.canonical_subframe as usize;
                if sf_idx < tbl.canonical_stereo_f16.len() {
                    // SAFETY: Fixed-size 240-sample buffers and gated 1-to-1 by AVX-512F+DQ detection.
                    unsafe {
                        mix_canonical_chime_240_avx512(
                            out,
                            &tbl.canonical_stereo_f16[sf_idx],
                            self.canonical_neg,
                            gain_l,
                            gain_r,
                        );
                    }
                    self.canonical_subframe = (sf_idx + 1) as u8;
                    self.remaining_frames -= crate::SUBFRAME_FRAMES;
                    return;
                }
                // SAFETY: Fixed-size 240-sample buffer and gated by AVX-512F+DQ detection.
                unsafe {
                    mix_ping_chime_120_avx512(
                        out,
                        tbl,
                        self.osc_re as f32,
                        self.osc_im as f32,
                        self.env_re as f32,
                        self.env_im as f32,
                        gain_l,
                        gain_r,
                    );
                }
                let next_osc_re = self.osc_re * tbl.osc_cos_120 - self.osc_im * tbl.osc_sin_120;
                let next_osc_im = self.osc_re * tbl.osc_sin_120 + self.osc_im * tbl.osc_cos_120;
                let next_env_re = self.env_re * tbl.env_cos_120 - self.env_im * tbl.env_sin_120;
                let next_env_im = self.env_re * tbl.env_sin_120 + self.env_im * tbl.env_cos_120;
                self.osc_re = next_osc_re;
                self.osc_im = next_osc_im;
                self.env_re = next_env_re;
                self.env_im = next_env_im;
                self.remaining_frames -= crate::SUBFRAME_FRAMES;
                return;
            }
            if self.has_avx2_fma {
                let tbl = self.tbl;
                // SAFETY: Fixed-size 240-sample buffer and gated by AVX2+FMA detection.
                unsafe {
                    mix_ping_chime_120_avx2_fma(
                        out,
                        tbl,
                        self.osc_re as f32,
                        self.osc_im as f32,
                        self.env_re as f32,
                        self.env_im as f32,
                        gain_l,
                        gain_r,
                    );
                }
                let next_osc_re = self.osc_re * tbl.osc_cos_120 - self.osc_im * tbl.osc_sin_120;
                let next_osc_im = self.osc_re * tbl.osc_sin_120 + self.osc_im * tbl.osc_cos_120;
                let next_env_re = self.env_re * tbl.env_cos_120 - self.env_im * tbl.env_sin_120;
                let next_env_im = self.env_re * tbl.env_sin_120 + self.env_im * tbl.env_cos_120;
                self.osc_re = next_osc_re;
                self.osc_im = next_osc_im;
                self.env_re = next_env_re;
                self.env_im = next_env_im;
                self.canonical_subframe = self.canonical_subframe.saturating_add(1);
                self.remaining_frames -= crate::SUBFRAME_FRAMES;
                return;
            }
        }

        let mut osc_re = self.osc_re;
        let mut osc_im = self.osc_im;
        let osc_cos = self.osc_cos;
        let osc_sin = self.osc_sin;

        let mut env_re = self.env_re;
        let mut env_im = self.env_im;
        let env_cos = self.env_cos;
        let env_sin = self.env_sin;

        // Pre-compute the 120-frame mono chime tone into a stack buffer using
        // branchless arithmetic, then apply the role-specialized stereo mix
        // (hoisting role branches out of the inner loop for clean vectorization).
        let mut tones = [0.0f32; crate::SUBFRAME_FRAMES];
        for tone_slot in tones.iter_mut().take(frames_to_gen) {
            let env_clamped = (0.5 * (1.0 - env_re)).clamp(0.0, 1.0);
            let t_clamped = (osc_im * env_clamped * PEAK_GAIN).clamp(-PEAK_GAIN, PEAK_GAIN);
            *tone_slot = t_clamped as f32;

            let next_osc_re = osc_re * osc_cos - osc_im * osc_sin;
            let next_osc_im = osc_re * osc_sin + osc_im * osc_cos;
            osc_re = next_osc_re;
            osc_im = next_osc_im;

            let next_env_re = env_re * env_cos - env_im * env_sin;
            let next_env_im = env_re * env_sin + env_im * env_cos;
            env_re = next_env_re;
            env_im = next_env_im;
        }
        let frames = &mut out.as_chunks_mut::<2>().0[..frames_to_gen];
        match (gain_l != 0.0, gain_r != 0.0) {
            (true, true) => {
                for (frame, &tone) in frames.iter_mut().zip(tones.iter()) {
                    let s0 = if frame[0].is_finite() { frame[0] } else { 0.0 };
                    let s1 = if frame[1].is_finite() { frame[1] } else { 0.0 };
                    frame[0] = (s0 + tone * gain_l).clamp(-1.0, 1.0);
                    frame[1] = (s1 + tone * gain_r).clamp(-1.0, 1.0);
                }
            }
            (true, false) => {
                for (frame, &tone) in frames.iter_mut().zip(tones.iter()) {
                    let s0 = if frame[0].is_finite() { frame[0] } else { 0.0 };
                    frame[0] = (s0 + tone * gain_l).clamp(-1.0, 1.0);
                    frame[1] = if frame[1].is_finite() { frame[1] } else { 0.0 };
                }
            }
            (false, true) => {
                for (frame, &tone) in frames.iter_mut().zip(tones.iter()) {
                    frame[0] = if frame[0].is_finite() { frame[0] } else { 0.0 };
                    let s1 = if frame[1].is_finite() { frame[1] } else { 0.0 };
                    frame[1] = (s1 + tone * gain_r).clamp(-1.0, 1.0);
                }
            }
            (false, false) => {}
        }

        self.osc_re = osc_re;
        self.osc_im = osc_im;
        self.env_re = env_re;
        self.env_im = env_im;
        if frames_to_gen == crate::SUBFRAME_FRAMES {
            self.canonical_subframe = self.canonical_subframe.saturating_add(1);
        } else {
            self.canonical_subframe = u8::MAX;
        }
        self.remaining_frames -= frames_to_gen;
    }
}

impl Default for PingChimeGenerator {
    fn default() -> Self {
        Self::new()
    }
}

/// Peak amplitude ceiling enforced by [`ChannelCheckGenerator`] on mixed output.
pub const CHANNEL_CHECK_PEAK_CEILING: f32 = 0.95;

#[derive(Debug, Clone, Copy)]
struct CadenceSegment {
    frames: usize,
    start_freq_hz: f64,
    end_freq_hz: f64,
    gain_l: f32,
    gain_r: f32,
}

impl CadenceSegment {
    const EMPTY: Self = Self {
        frames: 0,
        start_freq_hz: 0.0,
        end_freq_hz: 0.0,
        gain_l: 0.0,
        gain_r: 0.0,
    };
}

const CHANNEL_CHECK_MAX_SEGMENTS: usize = 5;

/// Zero-allocation per-role room calibration tonal cadence generator.
///
/// Produces unmistakable, phase-continuous, raised-cosine-enveloped multi-pulse
/// cadences identifying each [`ChannelRole`] during multi-phone room setup:
/// - [`ChannelRole::Stereo`]: warm dual-pulse 660 Hz -> 880 Hz on L & R.
/// - [`ChannelRole::LeftMono`]: crisp single-pulse 523.25 Hz (C5) isolated to Left (`R = 0.0`).
/// - [`ChannelRole::RightMono`]: crisp double-pulse 659.25 Hz (E5) isolated to Right (`L = 0.0`).
/// - [`ChannelRole::CenterDialogue`]: centered triple-pulse 783.99 Hz (G5) equal on L & R.
/// - [`ChannelRole::SurroundAmbient`]: gentle alternating L/R 440 Hz -> 554.37 Hz sweep.
pub struct ChannelCheckGenerator {
    segments: [CadenceSegment; CHANNEL_CHECK_MAX_SEGMENTS],
    segment_count: usize,
    seg_idx: usize,
    seg_frame: usize,
    phase: f64,
    role: ChannelRole,
    active: bool,
}

impl ChannelCheckGenerator {
    /// Construct an idle `ChannelCheckGenerator` (zero heap allocation).
    pub const fn new() -> Self {
        Self {
            segments: [CadenceSegment::EMPTY; CHANNEL_CHECK_MAX_SEGMENTS],
            segment_count: 0,
            seg_idx: 0,
            seg_frame: 0,
            phase: 0.0,
            role: ChannelRole::Stereo,
            active: false,
        }
    }

    #[inline]
    const fn cadence_for_role(role: ChannelRole) -> ([CadenceSegment; CHANNEL_CHECK_MAX_SEGMENTS], usize) {
        // All durations are exact multiples of SUBFRAME_FRAMES (120 frames = 2.5 ms @ 48 kHz).
        match role {
            // Warm dual-pulse 660 Hz -> 880 Hz on both L & R (120 ms + 60 ms gap + 140 ms = 320 ms)
            ChannelRole::Stereo => (
                [
                    CadenceSegment {
                        frames: 5_760,
                        start_freq_hz: 660.0,
                        end_freq_hz: 660.0,
                        gain_l: 1.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment {
                        frames: 2_880,
                        start_freq_hz: 0.0,
                        end_freq_hz: 0.0,
                        gain_l: 0.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment {
                        frames: 6_720,
                        start_freq_hz: 880.0,
                        end_freq_hz: 880.0,
                        gain_l: 1.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment::EMPTY,
                    CadenceSegment::EMPTY,
                ],
                3,
            ),
            // Crisp single-pulse 523.25 Hz (C5) isolated to Left channel (160 ms)
            ChannelRole::LeftMono => (
                [
                    CadenceSegment {
                        frames: 7_680,
                        start_freq_hz: 523.25,
                        end_freq_hz: 523.25,
                        gain_l: 1.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment::EMPTY,
                    CadenceSegment::EMPTY,
                    CadenceSegment::EMPTY,
                    CadenceSegment::EMPTY,
                ],
                1,
            ),
            // Crisp double-pulse 659.25 Hz (E5) isolated to Right channel (100 ms + 60 ms + 100 ms = 260 ms)
            ChannelRole::RightMono => (
                [
                    CadenceSegment {
                        frames: 4_800,
                        start_freq_hz: 659.25,
                        end_freq_hz: 659.25,
                        gain_l: 0.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment {
                        frames: 2_880,
                        start_freq_hz: 0.0,
                        end_freq_hz: 0.0,
                        gain_l: 0.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment {
                        frames: 4_800,
                        start_freq_hz: 659.25,
                        end_freq_hz: 659.25,
                        gain_l: 0.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment::EMPTY,
                    CadenceSegment::EMPTY,
                ],
                3,
            ),
            // Centered triple-pulse 783.99 Hz (G5) equal on L & R (80 + 50 + 80 + 50 + 80 = 340 ms)
            ChannelRole::CenterDialogue => (
                [
                    CadenceSegment {
                        frames: 3_840,
                        start_freq_hz: 783.99,
                        end_freq_hz: 783.99,
                        gain_l: 1.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment {
                        frames: 2_400,
                        start_freq_hz: 0.0,
                        end_freq_hz: 0.0,
                        gain_l: 0.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment {
                        frames: 3_840,
                        start_freq_hz: 783.99,
                        end_freq_hz: 783.99,
                        gain_l: 1.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment {
                        frames: 2_400,
                        start_freq_hz: 0.0,
                        end_freq_hz: 0.0,
                        gain_l: 0.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment {
                        frames: 3_840,
                        start_freq_hz: 783.99,
                        end_freq_hz: 783.99,
                        gain_l: 1.0,
                        gain_r: 1.0,
                    },
                ],
                5,
            ),
            // Gentle alternating L/R 440 Hz -> 554.37 Hz sweep (140 ms L + 50 ms gap + 140 ms R = 330 ms)
            ChannelRole::SurroundAmbient => (
                [
                    CadenceSegment {
                        frames: 6_720,
                        start_freq_hz: 440.0,
                        end_freq_hz: 497.185,
                        gain_l: 1.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment {
                        frames: 2_400,
                        start_freq_hz: 0.0,
                        end_freq_hz: 0.0,
                        gain_l: 0.0,
                        gain_r: 0.0,
                    },
                    CadenceSegment {
                        frames: 6_720,
                        start_freq_hz: 497.185,
                        end_freq_hz: 554.37,
                        gain_l: 0.0,
                        gain_r: 1.0,
                    },
                    CadenceSegment::EMPTY,
                    CadenceSegment::EMPTY,
                ],
                3,
            ),
        }
    }

    /// Total duration in 48 kHz frames for `role`'s calibration cadence.
    #[inline]
    pub const fn total_frames_for_role(role: ChannelRole) -> usize {
        let (segs, count) = Self::cadence_for_role(role);
        let mut total = 0usize;
        let mut i = 0usize;
        while i < count {
            total += segs[i].frames;
            i += 1;
        }
        total
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    #[inline]
    pub fn active_role(&self) -> ChannelRole {
        self.role
    }

    /// Trigger (or re-trigger) the calibration cadence for `role`.
    /// Preserves continuous oscillator phase when re-triggered mid-cadence.
    #[inline]
    pub fn trigger(&mut self, role: ChannelRole) {
        let (segs, count) = Self::cadence_for_role(role);
        self.segments = segs;
        self.segment_count = count;
        self.seg_idx = 0;
        self.seg_frame = 0;
        self.role = role;
        if !self.active || !self.phase.is_finite() {
            self.phase = 0.0;
        }
        self.active = count > 0;
    }

    /// Mix the active calibration cadence into one 2.5 ms interleaved stereo subframe.
    /// Zero-allocation, strict no-op when inactive, sanitizes non-finite input, and
    /// enforces a peak ceiling of `<= 0.95`.
    #[inline]
    pub fn mix_into_subframe(&mut self, out: &mut [f32; crate::SUBFRAME_STEREO_SAMPLES]) {
        if !self.active {
            return;
        }

        const TONE_PEAK: f64 = 0.45;
        const INV_SR: f64 = 1.0 / (crate::SAMPLE_RATE as f64);
        const TAU: f64 = std::f64::consts::TAU;
        const CEIL: f32 = CHANNEL_CHECK_PEAK_CEILING;

        for frame in out.as_chunks_mut::<2>().0.iter_mut() {
            if !self.active {
                break;
            }
            let seg = self.segments[self.seg_idx];
            let s0 = if frame[0].is_finite() { frame[0] } else { 0.0 };
            let s1 = if frame[1].is_finite() { frame[1] } else { 0.0 };

            let tone = if seg.start_freq_hz > 0.0 && seg.frames > 1 {
                let denom = (seg.frames - 1) as f64;
                let frac = (self.seg_frame as f64) / denom;
                let env = (0.5 * (1.0 - (TAU * frac).cos())).clamp(0.0, 1.0);
                let freq = seg.start_freq_hz + (seg.end_freq_hz - seg.start_freq_hz) * frac;
                let sample = (self.phase.sin() * env * TONE_PEAK).clamp(-TONE_PEAK, TONE_PEAK);
                self.phase += TAU * freq * INV_SR;
                if self.phase >= TAU {
                    self.phase -= TAU;
                }
                sample as f32
            } else {
                0.0
            };

            frame[0] = if seg.gain_l != 0.0 {
                (s0 + tone * seg.gain_l).clamp(-CEIL, CEIL)
            } else {
                s0.clamp(-CEIL, CEIL)
            };
            frame[1] = if seg.gain_r != 0.0 {
                (s1 + tone * seg.gain_r).clamp(-CEIL, CEIL)
            } else {
                s1.clamp(-CEIL, CEIL)
            };

            self.seg_frame += 1;
            if self.seg_frame >= seg.frames {
                self.seg_frame = 0;
                self.seg_idx += 1;
                while self.seg_idx < self.segment_count
                    && self.segments[self.seg_idx].frames == 0
                {
                    self.seg_idx += 1;
                }
                if self.seg_idx >= self.segment_count {
                    self.active = false;
                }
            }
        }
    }
}

impl Default for ChannelCheckGenerator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_multi_phone_ptp_sync_and_channel_roles() {
        let mut sync = GroupSyncEstimator::new();
        // Simulate Host clock 5,000 us ahead of Client clock with 2,000 us RTT
        sync.record_ptp_exchange(10_000, 16_000, 16_100, 12_100);
        assert_eq!(sync.clock_offset_us, 5_000);
        assert_eq!(sync.min_rtt_us, 2_000);

        // Phone 1 has 8ms wired delay; Phone 2 has 28ms speaker delay -> Phone 1 adds +8 subframes (20ms)
        let aligned = sync.aligned_target_subframes(2.0, 28, 8);
        assert!((aligned - 10.0).abs() < 0.01);

        let mut stereo = [1.0f32, -1.0f32, 0.5f32, 0.5f32];
        ChannelRole::LeftMono.apply_in_place(&mut stereo);
        assert_eq!(stereo, [1.0, 1.0, 0.5, 0.5]);

        let mut stereo2 = [1.0f32, -1.0f32];
        ChannelRole::RightMono.apply_in_place(&mut stereo2);
        assert_eq!(stereo2, [-1.0, -1.0]);

        assert_eq!(ChannelRole::from_u8(1), ChannelRole::LeftMono);
        assert_eq!(ChannelRole::from_u8(2), ChannelRole::RightMono);
        assert_eq!(ChannelRole::from_u8(3), ChannelRole::CenterDialogue);
        assert_eq!(ChannelRole::from_u8(4), ChannelRole::SurroundAmbient);
        assert_eq!(ChannelRole::from_u8(0), ChannelRole::Stereo);
    }

    #[test]
    fn test_group_sync_alignment_allows_112_extra_subframes() {
        let sync = GroupSyncEstimator::new();
        // 168 ms max group delay - 8 ms local delay = 160 ms = 64 subframes.
        assert!((sync.aligned_target_subframes(2.0, 168, 8) - 66.0).abs() < 0.01);
        // 288 ms max group delay - 8 ms local delay = 280 ms = 112 subframes.
        assert!((sync.aligned_target_subframes(0.0, 288, 8) - 112.0).abs() < 0.01);
        // Larger mismatches clamp at 112 extra subframes (280 ms).
        assert!((sync.aligned_target_subframes(2.0, 400, 8) - 114.0).abs() < 0.01);
        // A local delay longer than the group max adds nothing.
        assert!((sync.aligned_target_subframes(2.0, 8, 28) - 2.0).abs() < 0.01);
    }

    #[test]
    fn test_bauer_crossfeed_and_eq() {
        let mut crossfeed = BauerCrossfeedFilter::new();
        let mut samples = [0.5f32, -0.5f32, 0.2f32, -0.2f32];
        crossfeed.process_in_place(&mut samples);
        // Crossfeed shouldn't blow up or produce NaNs
        assert!(samples[0].is_finite());
        assert!(samples[1].is_finite());

        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(30, 20, -10); // +3dB bass, +2dB vocal, -1dB treble
        eq.process(&mut samples);
        assert!(samples[0].is_finite());
        assert!(samples[1].is_finite());
    }

    /// Measure the steady-state magnitude response of the crossfeed for a
    /// centered signal (`L == R`). The measurement window is 4800 samples, an
    /// integer number of cycles at 700 Hz, 1.8 kHz and 10 kHz, so the DFT has
    /// no rectangular-window leakage at those probes.
    fn crossfeed_centered_gain(freq_hz: f32) -> f32 {
        const SETTLE: usize = 2400;
        const MEASURE: usize = 4800;
        let mut filter = BauerCrossfeedFilter::new();
        let w = 2.0 * std::f32::consts::PI * freq_hz / 48_000.0;
        let mut out = vec![0.0f32; SETTLE + MEASURE];
        for (i, slot) in out.iter_mut().enumerate() {
            let v = if freq_hz == 0.0 {
                0.25
            } else {
                (w * i as f32).sin() * 0.25
            };
            let mut frame = [v, v];
            filter.process_in_place(&mut frame);
            *slot = frame[0];
        }
        let settled = &out[SETTLE..];
        if freq_hz == 0.0 {
            (settled.iter().sum::<f32>() / MEASURE as f32) / 0.25
        } else {
            (tone_amplitude(settled, freq_hz) / 0.25) as f32
        }
    }

    #[test]
    fn test_bauer_crossfeed_centered_response_is_flat() {
        // The old direct gain (0.84) plus a low-passed crossfeed (0.24) gave
        // centered audio +0.67 dB of bass, -1.51 dB of treble, and a -2.44 dB
        // comb notch near 1.85 kHz. 3D Mode must not change the timbre of
        // centered vocals; it should only widen hard-panned content.
        let dc = crossfeed_centered_gain(0.0);
        let low_mid = crossfeed_centered_gain(700.0);
        let notch = crossfeed_centered_gain(1800.0);
        let high = crossfeed_centered_gain(10_000.0);
        println!(
            "crossfeed centered gain: DC {:.4}, 700 Hz {:.4}, 1800 Hz {:.4}, 10 kHz {:.4}",
            dc, low_mid, notch, high
        );

        assert!(
            (dc - 1.0).abs() < 0.02,
            "centered DC gain is {:.4} instead of 1.0",
            dc
        );
        // The 1-pole 700 Hz low-pass still passes ~7.5% at 10 kHz, so the
        // HF complement leaves -0.21 dB rather than absolute unity. That is a
        // 1.2 dB improvement over the old 0.8502 (-1.41 dB) and well inside
        // the 0.03 bound.
        assert!(
            (high - 1.0).abs() < 0.03,
            "centered 10 kHz gain is {:.4} instead of ~1.0",
            high
        );
        assert!(
            notch > 0.85,
            "centered midrange gain is {:.4}; the old comb notch was ~0.755",
            notch
        );
    }

    #[test]
    fn test_bauer_crossfeed_still_mixes_opposite_channel() {
        // Fixing the center response must not turn the crossfeed into a plain
        // passthrough: a hard-left signal still needs to reach the right ear.
        const SETTLE: usize = 2400;
        const MEASURE: usize = 4800;
        let mut filter = BauerCrossfeedFilter::new();
        let w = 2.0 * std::f32::consts::PI * 700.0 / 48_000.0;
        let mut right = vec![0.0f32; SETTLE + MEASURE];
        for (i, slot) in right.iter_mut().enumerate() {
            let v = (w * i as f32).sin() * 0.5;
            let mut frame = [v, 0.0];
            filter.process_in_place(&mut frame);
            *slot = frame[1];
        }
        let leak = (tone_amplitude(&right[SETTLE..], 700.0) / 0.5) as f32;
        println!("crossfeed opposite-ear leak at 700 Hz: {:.4}", leak);
        assert!(
            leak > 0.05,
            "crossfeed no longer mixes into the opposite ear: {:.4}",
            leak
        );
        assert!(
            leak < 0.30,
            "crossfeed leaks too much into the opposite ear: {:.4}",
            leak
        );
    }

    #[test]
    fn test_eq_reset_to_flat_clears_filter_history() {
        // While all three bands are at 0 dB `StudioEqualizer::process`
        // ramps wet_mix to 0 and bypasses the biquads; re-engaging a band
        // after flat bypass must not discharge stale delay state as a click.
        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(60, 0, 0); // +6 dB bass
        let mut warmup = [0.25f32; 480];
        eq.process(&mut warmup);

        eq.update_if_changed(0, 0, 0); // user clicks Flat
        let mut settle = [0.25f32; 600]; // >= 5 ms flat fade-out to settled bypass
        eq.process(&mut settle);
        eq.update_if_changed(60, 0, 0); // re-engage the same bass boost

        let mut first = [0.0f32; 2];
        eq.process(&mut first);
        println!("first sample after EQ re-engage: {:?}", first);
        assert!(
            first[0].abs() < 1.0e-6 && first[1].abs() < 1.0e-6,
            "stale biquad state produced a click: {:?}",
            first
        );
    }

    #[test]
    fn test_eq_crossing_zero_db_during_fade_is_click_free() {
        // Dragging an EQ slider rapidly across 0 dB (+12 dB -> 0 dB for 2 ms
        // -> -6 dB) must keep `wet_mix` and filter state continuous rather than
        // hard-snapping `wet_mix = 0.0` mid-fade.
        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(120, 0, 0);
        let mut prev = 0.0f32;
        let mut max_step = 0.0f32;
        for block in 0..8 {
            match block {
                3 => eq.update_if_changed(0, 0, 0),    // enter 5 ms fade-out
                4 => eq.update_if_changed(-60, 0, 0),  // cross 0 dB at 2.5 ms (wet_mix ~ 0.5)
                _ => {}
            }
            let mut buf = [0.0f32; 240];
            for i in 0..120 {
                let t = (block * 120 + i) as f32;
                let s = (t * 2.0 * std::f32::consts::PI * 100.0 / 48_000.0).sin() * 0.25;
                buf[i * 2] = s;
                buf[i * 2 + 1] = s;
            }
            eq.process(&mut buf);
            for i in 0..120 {
                let s = buf[i * 2];
                if block > 0 || i > 0 {
                    max_step = max_step.max((s - prev).abs());
                }
                prev = s;
            }
        }
        assert!(
            max_step < 0.08,
            "crossing 0 dB mid-fade produced a click step of {:.4}",
            max_step
        );
    }

    #[test]
    fn test_qr_uri_builder() {
        assert_eq!(
            build_qr_connect_uri("192.168.1.50", 65530, Some("1234")),
            "asultra://connect?host=192.168.1.50:65530&pin=1234"
        );
        assert_eq!(
            build_qr_connect_uri("192.168.1.50", 65530, None),
            "asultra://connect?host=192.168.1.50:65530"
        );
    }

    #[test]
    fn test_night_mode_compressor() {
        let mut comp = NightModeCompressor::new();
        // Quiet whisper at ~0.05 (-26 dBFS) should receive upward boost
        let mut quiet_block = [0.05f32; 240];
        comp.process_in_place(&mut quiet_block);
        assert!(quiet_block[238].abs() > 0.05);

        // Loud explosion at 0.95 should be clamped
        let mut loud_block = [0.95f32; 240];
        comp.process_in_place(&mut loud_block);
        assert!(loud_block[238].abs() < 0.90);
    }

    #[test]
    fn test_night_mode_gate_has_no_step_discontinuity() {
        // Evaluate the gain one LSB either side of the old -55 dBFS gate
        // boundary. The old curve jumped from 1.0x to 3.75x (+11.5 dB).
        let low = 0.001799f32;
        let high = 0.001801f32;

        let mut below = NightModeCompressor::new();
        below.env = low;
        let mut a = [low, low];
        below.process_in_place(&mut a);
        let gain_below = a[0] / low;

        let mut above = NightModeCompressor::new();
        above.env = high;
        let mut b = [high, high];
        above.process_in_place(&mut b);
        let gain_above = b[0] / high;

        println!(
            "night gate gain across boundary: {:.4} -> {:.4}",
            gain_below, gain_above
        );
        assert!(
            (gain_above - gain_below).abs() < 0.25,
            "gain steps from {:.4} to {:.4} across the gate boundary",
            gain_below,
            gain_above
        );
    }

    fn settled_night_output(level: f32) -> f32 {
        let mut comp = NightModeCompressor::new();
        let mut out = 0.0f32;
        // 125 ms is long enough for both the 1.5 ms level envelope and the
        // slow gain-recovery smoother to settle on a constant input.
        for _ in 0..6000 {
            let mut frame = [level, level];
            comp.process_in_place(&mut frame);
            out = frame[0];
        }
        out
    }

    #[test]
    fn test_night_mode_transfer_is_monotonic() {
        // Normal speech sits between about -16 dBFS and -12 dBFS. The old
        // curve reduced gain faster than the level grew, so 0.19 input
        // produced less output than 0.18 (dynamic inversion / wavefolding).
        let levels = [
            0.16f32, 0.17, 0.18, 0.19, 0.20, 0.22, 0.24, 0.25, 0.27, 0.28,
        ];
        let outputs: Vec<f32> = levels.iter().map(|&l| settled_night_output(l)).collect();
        println!("night-mode transfer outputs: {:?}", outputs);

        for (pair, levels) in outputs.windows(2).zip(levels.windows(2)) {
            assert!(
                pair[1] > pair[0],
                "louder input {} -> {:.4} did not exceed {} -> {:.4}",
                levels[1],
                pair[1],
                levels[0],
                pair[0]
            );
        }
    }

    #[test]
    fn test_night_mode_transient_does_not_overshoot() {
        // A 0.85 transient on top of a 0.01 envelope must not receive whisper
        // boost on its leading edge. The old gain was computed from the
        // partially updated envelope (0.178) and amplified it to 1.41 before
        // hard-clipping at 0.89.
        let mut comp = NightModeCompressor::new();
        comp.env = 0.01;
        let mut frame = [0.85f32, 0.85];
        comp.process_in_place(&mut frame);
        let peak = frame[0].abs();
        println!("night-mode transient output peak: {:.4}", peak);
        assert!(
            peak <= 0.84 + 1.0e-6,
            "transient overshot to {} instead of staying under the clamp",
            peak
        );
        assert!(peak > 0.2, "transient was over-attenuated to {}", peak);
    }

    fn tone_amplitude(samples: &[f32], freq_hz: f32) -> f64 {
        let w = 2.0 * std::f64::consts::PI * freq_hz as f64 / 48_000.0;
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        for (n, &sample) in samples.iter().enumerate() {
            let phase = w * n as f64;
            re += sample as f64 * phase.cos();
            im += sample as f64 * phase.sin();
        }
        2.0 * (re * re + im * im).sqrt() / samples.len() as f64
    }

    #[test]
    fn test_night_mode_low_frequency_distortion() {
        // A steady 100 Hz bass tone at 0.2 sits in the old transition zone.
        // Its envelope ripples between peaks, so the gain modulation shows up
        // as harmonics. 0.9 s after a 0.1 s settle is an integer number of
        // cycles at 100 Hz and each measured harmonic, avoiding leakage.
        let mut comp = NightModeCompressor::new();
        let mut processed = Vec::with_capacity(48_000);
        for n in 0..48_000 {
            let v = ((n as f32) * 2.0 * std::f32::consts::PI * 100.0 / 48_000.0).sin() * 0.2;
            let mut frame = [v, v];
            comp.process_in_place(&mut frame);
            processed.push(frame[0]);
        }
        let settled = &processed[4_800..];
        let h1 = tone_amplitude(settled, 100.0);
        let h2 = tone_amplitude(settled, 200.0);
        let h3 = tone_amplitude(settled, 300.0);
        let h4 = tone_amplitude(settled, 400.0);
        let thd = (h2 * h2 + h3 * h3 + h4 * h4).sqrt() / h1;
        println!(
            "night-mode 100 Hz THD: {:.3}% (H1 {:.5}, H2 {:.5}, H3 {:.5}, H4 {:.5})",
            thd * 100.0,
            h1,
            h2,
            h3,
            h4
        );
        assert!(
            thd < 0.02,
            "100 Hz bass THD is {:.2}%, above the 2% ceiling",
            thd * 100.0
        );
    }

    #[test]
    fn test_latency_sonar_chirp_and_detection() {
        let mut chirp_subframe = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut chirp_subframe);
        assert!(LatencySonar::detect_chirp_return(&chirp_subframe));

        // Random noise or silence shouldn't trigger false positive
        let silence = [0.0f32; 240];
        assert!(!LatencySonar::detect_chirp_return(&silence));
    }

    #[test]
    fn test_latency_sonar_detects_chirp_split_across_subframes() {
        let mut chirp = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut chirp);

        // An acoustic return arrives at an arbitrary phase, so the 2.5ms
        // chirp is split between two capture subframes. At least one half
        // must still exceed the detection threshold.
        for split in [40usize, 50, 60, 70, 80, 90] {
            let mut first = [0.0f32; 240];
            let mut second = [0.0f32; 240];
            first[..split * 2].copy_from_slice(&chirp[..split * 2]);
            second[..(120 - split) * 2].copy_from_slice(&chirp[split * 2..]);
            assert!(
                LatencySonar::detect_chirp_return(&first)
                    || LatencySonar::detect_chirp_return(&second),
                "split at {} frames was missed",
                split
            );
        }

        // A 1kHz tone has too few zero crossings to be mistaken for a chirp.
        let mut tone = [0.0f32; 240];
        for i in 0..120 {
            let v = ((i as f32) * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0).sin() * 0.8;
            tone[i * 2] = v;
            tone[i * 2 + 1] = v;
        }
        assert!(!LatencySonar::detect_chirp_return(&tone));
    }

    #[test]
    fn test_latency_sonar_rejects_nyquist_click() {
        // A 16 kHz (Nyquist) alternating click has 119 zero crossings but no
        // 3.5-7.0 kHz chirp structure; it must not false-trigger the sonar.
        let mut click = [0.0f32; 240];
        for i in 0..120 {
            let v = if i % 2 == 0 { 0.8 } else { -0.8 };
            click[i * 2] = v;
            click[i * 2 + 1] = v;
        }
        assert!(!LatencySonar::detect_chirp_return(&click));

        // A genuine chirp must still be detected after adding the upper bound.
        let mut chirp = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut chirp);
        assert!(LatencySonar::detect_chirp_return(&chirp));
    }

    #[test]
    fn test_noise_shaped_quantizer() {
        let mut quantizer = NoiseShapedQuantizer::new();
        let src = [0.25f32; 240];
        let mut dst = [0i16; 240];
        let max_abs = quantizer.quantize_stereo_subframe(&src, &mut dst);
        assert!(max_abs > 0);
        assert!((dst[0] - 8192).abs() < 100);
    }

    #[test]
    fn test_noise_shaped_quantizer_recovers_from_non_finite_input() {
        let mut quantizer = NoiseShapedQuantizer::new();
        let mut src = [0.0f32; 240];
        for i in 0..120 {
            src[i * 2] = 0.5;
            src[i * 2 + 1] = -0.5;
        }
        src[0] = f32::NAN;

        let mut dst = [0i16; 240];
        let max_abs = quantizer.quantize_stereo_subframe(&src, &mut dst);
        assert!(max_abs > 16_000);
        assert!(
            dst[2..].iter().step_by(2).filter(|&&s| s != 0).count() > 100,
            "one NaN sample must not silence the rest of the left channel"
        );
        assert!(dst.iter().all(|&s| s != i16::MAX && s != i16::MIN));
    }

    #[test]
    fn test_noise_shaped_quantizer_keeps_silence_and_mono_side_clean() {
        // Digital silence must remain bit-exact zero so DTX can engage and
        // the lossless encoder does not spend bits on dither.
        let mut quantizer = NoiseShapedQuantizer::new();
        let silence = [0.0f32; 240];
        let mut silent_out = [123i16; 240];
        assert_eq!(
            quantizer.quantize_stereo_subframe(&silence, &mut silent_out),
            0
        );
        assert!(silent_out.iter().all(|&sample| sample == 0));

        // A centered/mono signal must quantize to identical L/R samples. The
        // old anti-phase dither made L-R a random +/-2 LSB signal, which the
        // Mid-Side lossless encoder had to transmit at 2-3 bits/sample.
        let mut mono = [0.0f32; 240];
        for i in 0..120 {
            let sample = ((i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin() * 0.4;
            mono[i * 2] = sample;
            mono[i * 2 + 1] = sample;
        }
        let mut mono_out = [0i16; 240];
        quantizer.quantize_stereo_subframe(&mono, &mut mono_out);
        for frame in mono_out.as_chunks::<2>().0 {
            assert_eq!(
                frame[0], frame[1],
                "mono input must produce an exactly zero Side channel"
            );
        }

        // Uncorrelated stereo still receives independent dither and must stay
        // finite and within the 16-bit range.
        let mut stereo = [0.0f32; 240];
        for (i, slot) in stereo.iter_mut().enumerate() {
            *slot = if i & 1 == 0 { 0.3 } else { -0.2 };
        }
        let mut stereo_out = [0i16; 240];
        quantizer.quantize_stereo_subframe(&stereo, &mut stereo_out);
        assert!(stereo_out.iter().all(|&sample| sample < i16::MAX));
    }

    #[test]
    fn test_channel_roles_do_not_boost_centered_or_anti_phase_peaks() {
        // Coherent center at full scale: (L + R) must not exceed the original
        // per-speaker amplitude. 1/sqrt(2) produced 1.414 (+3.01 dB) and
        // clipped any centered full-scale passage.
        let mut center = [1.0f32; 240];
        ChannelRole::CenterDialogue.apply_in_place(&mut center);
        let center_peak = center.iter().fold(0.0f32, |peak, &s| peak.max(s.abs()));

        // Anti-phase stereo at full scale: the extracted side signal reached
        // 1.414 and clipped before the output limiter even saw it.
        let mut anti_phase = [0.0f32; 240];
        for frame in anti_phase.as_chunks_mut::<2>().0 {
            frame[0] = 1.0;
            frame[1] = -1.0;
        }
        ChannelRole::SurroundAmbient.apply_in_place(&mut anti_phase);
        let surround_peak = anti_phase.iter().fold(0.0f32, |peak, &s| peak.max(s.abs()));

        println!(
            "center-dialogue peak: {:.6}, surround-ambient peak: {:.6}",
            center_peak, surround_peak
        );
        assert!(
            center_peak <= 1.0 + 1.0e-6,
            "center dialogue boosted full scale to {}",
            center_peak
        );
        assert!(
            surround_peak <= 1.0 + 1.0e-6,
            "surround extraction boosted anti-phase full scale to {}",
            surround_peak
        );
    }

    #[test]
    fn test_noise_shaped_quantizer_centered_audio_converges_after_stereo() {
        let mut quantizer = NoiseShapedQuantizer::new();

        // Any preceding uncorrelated stereo sample can leave the two error
        // integrators at different fractional values. Reproduce a concrete
        // divergence directly so the test does not depend on whatever the
        // final sample of one particular stereo waveform happened to be.
        quantizer.err_l = 0.4;
        quantizer.err_r = -0.4;

        // A quiet centered passage is where the residual error-state mismatch
        // dominates: 0.01 is only ~328 LSB, so a fraction of an LSB of
        // feedback difference flips the rounding decision.
        let mut mono = [0.0f32; 240];
        for i in 0..120 {
            let sample =
                ((i as f32) * 2.0 * std::f32::consts::PI * 997.0 / 48_000.0 + 0.3).sin() * 0.01;
            mono[i * 2] = sample;
            mono[i * 2 + 1] = sample;
        }

        let mut mismatches = 0usize;
        let mut mono_out = [0i16; 240];
        for _ in 0..4 {
            quantizer.quantize_stereo_subframe(&mono, &mut mono_out);
            mismatches += mono_out
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|frame| frame[0] != frame[1])
                .count();
        }
        println!("centered L/R mismatches after stereo: {}", mismatches);
        assert_eq!(
            mismatches, 0,
            "centered audio produced {} non-zero Side samples after stereo",
            mismatches
        );
    }

    #[test]
    fn test_mic_rumble_and_noise_gate() {
        let mut gate = MicRumbleAndNoiseGate::new();
        // Quiet hiss below gate threshold (0.0056)
        let mut quiet = [0.001f32; 240];
        gate.process_in_place(&mut quiet);
        assert!(quiet[238].abs() < 0.001); // Attenuated by gate
    }

    #[test]
    fn test_anti_denormal_preserves_subnormal_stability() {
        let mut biquad = StereoBiquad::passthrough();
        biquad.set_peaking_eq(1000.0, 1.0, 3.0);
        // Feed prolonged silence to test subnormal decay
        let mut silence = [0.0f32; 480];
        biquad.process_stereo_in_place(&mut silence);
        for &s in &silence {
            assert!(s.is_finite());
            // Filter states should remain finite and free of NaN/Inf
            assert!(s.abs() < 1e-4);
        }
    }

    #[test]
    fn test_per_band_biquad_bypass_is_bit_transparent() {
        // Fresh flat EQ is immediately bit-exact untouched.
        let mut fresh_eq = StudioEqualizer::new();
        let mut flat_fresh = [0.12345f32; 240];
        let original_fresh = flat_fresh;
        fresh_eq.process(&mut flat_fresh);
        assert_eq!(flat_fresh, original_fresh, "fresh 0dB EQ must be bit-identical");

        let mut eq = StudioEqualizer::new();
        // Boost only bass (+3 dB), presence and treble flat (0 dB)
        eq.update_if_changed(30, 0, 0);

        let mut signal = [0.5f32; 240];
        eq.process(&mut signal);

        // Resetting to 0 dB smoothly ramps wet_mix to 0 over ~5 ms (no click),
        // then settles into bit-exact bypass.
        eq.update_if_changed(0, 0, 0);
        let mut settle = [0.12345f32; 600];
        eq.process(&mut settle);

        let mut flat_signal = [0.12345f32; 240];
        let original = flat_signal;
        eq.process(&mut flat_signal);
        assert_eq!(flat_signal, original, "settled 0dB EQ must be bit-identical");
    }

    #[test]
    fn test_dsp_toggles_are_click_free() {
        // Constant stereo tone where hard-switching any DSP block would create
        // a large instant step discontinuity.
        let mut prev_l = 0.0f32;
        let mut max_step = 0.0f32;

        // 1. ChannelRoleBlender: Stereo -> MonoLeft -> CenterDialogue -> Stereo
        let mut blender = ChannelRoleBlender::new();
        for block in 0..8 {
            let role = match block {
                0 => ChannelRole::Stereo,
                1..=2 => ChannelRole::LeftMono,
                3..=4 => ChannelRole::CenterDialogue,
                _ => ChannelRole::Stereo,
            };
            let mut buf = [0.0f32; 240];
            for i in 0..120 {
                let t = (block * 120 + i) as f32;
                buf[i * 2] = (t * 2.0 * std::f32::consts::PI * 220.0 / 48_000.0).sin() * 0.5;
                buf[i * 2 + 1] = -(t * 2.0 * std::f32::consts::PI * 220.0 / 48_000.0).sin() * 0.5;
            }
            blender.process_in_place(role, &mut buf);
            for i in 0..120 {
                let s = buf[i * 2];
                if block > 0 || i > 0 {
                    max_step = max_step.max((s - prev_l).abs());
                }
                prev_l = s;
            }
        }
        assert!(
            max_step < 0.05,
            "ChannelRoleBlender produced a click step of {:.4}",
            max_step
        );

        // 2. BauerCrossfeedFilter::process_with_enable toggle ON -> OFF
        let mut xfeed = BauerCrossfeedFilter::new();
        let mut prev_r = 0.0f32;
        let mut xfeed_max_step = 0.0f32;
        for block in 0..8 {
            let enabled = (1..=3).contains(&block);
            let mut buf = [0.0f32; 240];
            for i in 0..120 {
                let t = (block * 120 + i) as f32;
                buf[i * 2] = (t * 2.0 * std::f32::consts::PI * 300.0 / 48_000.0).sin() * 0.6;
                buf[i * 2 + 1] = 0.0;
            }
            xfeed.process_with_enable(&mut buf, enabled);
            for i in 0..120 {
                let r = buf[i * 2 + 1];
                if block > 0 || i > 0 {
                    xfeed_max_step = xfeed_max_step.max((r - prev_r).abs());
                }
                prev_r = r;
            }
        }
        assert!(
            xfeed_max_step < 0.05,
            "BauerCrossfeedFilter toggle produced a click step of {:.4}",
            xfeed_max_step
        );

        // 3. NightModeCompressor::process_with_enable toggle ON -> OFF
        let mut night = NightModeCompressor::new();
        let mut prev_n = 0.0f32;
        let mut night_max_step = 0.0f32;
        for block in 0..10 {
            let enabled = (1..=4).contains(&block);
            let mut buf = [0.0f32; 240];
            for i in 0..120 {
                let t = (block * 120 + i) as f32;
                let s = (t * 2.0 * std::f32::consts::PI * 250.0 / 48_000.0).sin() * 0.06;
                buf[i * 2] = s;
                buf[i * 2 + 1] = s;
            }
            night.process_with_enable(&mut buf, enabled);
            for i in 0..120 {
                let s = buf[i * 2];
                if block > 0 || i > 0 {
                    night_max_step = night_max_step.max((s - prev_n).abs());
                }
                prev_n = s;
            }
        }
        assert!(
            night_max_step < 0.05,
            "NightModeCompressor toggle produced a click step of {:.4}",
            night_max_step
        );

        // 4. StudioEqualizer aggressive preset jump: Flat -> +12 dB -> -12 dB -> Flat
        let mut eq = StudioEqualizer::new();
        let mut prev_eq = 0.0f32;
        let mut eq_max_step = 0.0f32;
        for block in 0..12 {
            match block {
                0 => eq.update_if_changed(0, 0, 0),
                2 => eq.update_if_changed(120, 60, 80),
                5 => eq.update_if_changed(-120, -60, -80),
                8 => eq.update_if_changed(0, 0, 0),
                _ => {}
            }
            let mut buf = [0.0f32; 240];
            for i in 0..120 {
                let t = (block * 120 + i) as f32;
                let s = (t * 2.0 * std::f32::consts::PI * 200.0 / 48_000.0).sin() * 0.25;
                buf[i * 2] = s;
                buf[i * 2 + 1] = s;
            }
            eq.process(&mut buf);
            for i in 0..120 {
                let s = buf[i * 2];
                if block > 0 || i > 0 {
                    eq_max_step = eq_max_step.max((s - prev_eq).abs());
                }
                prev_eq = s;
            }
        }
        assert!(
            eq_max_step < 0.08,
            "StudioEqualizer preset jump produced a click step of {:.4}",
            eq_max_step
        );
    }

    #[test]
    fn test_all_upstream_dsp_filters_recover_from_nan() {
        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(60, 40, -30);
        let mut xfeed = BauerCrossfeedFilter::new();
        let mut night = NightModeCompressor::new();
        let mut mic = MicRumbleAndNoiseGate::new();

        let mut bad = [f32::NAN, f32::INFINITY, 0.25, -0.25];
        eq.process(&mut bad);
        xfeed.process_in_place(&mut bad);
        night.process_in_place(&mut bad);
        mic.process_in_place(&mut bad);
        assert!(bad.iter().all(|s| s.is_finite()));

        let mut good = [0.25f32, -0.25, 0.25, -0.25];
        eq.process(&mut good);
        xfeed.process_in_place(&mut good);
        night.process_in_place(&mut good);
        mic.process_in_place(&mut good);
        assert!(good.iter().all(|s| s.is_finite()));
        assert!(
            good[2].abs() > 0.01,
            "DSP chain stayed permanently muted after NaN"
        );
    }

    #[test]
    fn test_qr_uri_percent_encodes_special_pins_and_brackets_ipv6() {
        assert_eq!(
            build_qr_connect_uri("192.168.1.50", 65530, Some("a&b#c+1 2")),
            "asultra://connect?host=192.168.1.50:65530&pin=a%26b%23c%2B1%202"
        );
        assert_eq!(
            build_qr_connect_uri("fe80::1", 65530, Some("4829")),
            "asultra://connect?host=[fe80::1]:65530&pin=4829"
        );
    }

    #[test]
    fn test_all_upstream_dsp_filters_survive_huge_finite_glitch() {
        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(60, 0, 0); // engage +6 dB bass first
        for _ in 0..240 {
            let mut frame = [0.25f32, -0.25];
            eq.process(&mut frame);
        }
        eq.update_if_changed(120, 0, 0); // +12 dB -> slewing = true
        assert!(eq.bass.slewing, "test must start from an active coefficient slew");
        let mut xfeed = BauerCrossfeedFilter::new();
        let mut night = NightModeCompressor::new();
        let mut mic = MicRumbleAndNoiseGate::new();

        // Test both the spec vector (1.0e38) and the true biquad overflow trigger (f32::MAX).
        for &glitch in &[1.0e38f32, f32::MAX] {
            let mut buf = [glitch, -glitch, 0.25, -0.25];
            eq.process(&mut buf);
            xfeed.process_in_place(&mut buf);
            night.process_in_place(&mut buf);
            mic.process_in_place(&mut buf);
            assert!(buf.iter().all(|s| s.is_finite()), "glitch produced NaN/Inf");
        }

        // 2000 normal frames settle the 5.0e-5 coefficient snap and filter states.
        let mut frame = [0.25f32, -0.25];
        for _ in 0..2000 {
            eq.process(&mut frame);
            xfeed.process_in_place(&mut frame);
            night.process_in_place(&mut frame);
            mic.process_in_place(&mut frame);
        }
        assert!(
            frame.iter().all(|s| s.is_finite() && s.abs() > 0.01),
            "DSP chain stayed muted after a huge finite glitch: {:?}",
            frame
        );
        assert!(
            !eq.bass.slewing,
            "90 Hz bass coefficient slew must settle at the 5.0e-5 threshold"
        );

        // Verify Night Mode whisper -> loud onset does not hard-clip at +/-0.84.
        let mut onset_night = NightModeCompressor::new();
        for _ in 0..2000 {
            let mut whisper = [0.01f32, 0.01];
            onset_night.process_in_place(&mut whisper);
        }
        assert!(onset_night.gain_env > 2.5);
        let mut loud = [0.6f32, -0.6];
        onset_night.process_in_place(&mut loud);
        assert!(
            loud[0].abs() <= 0.82 + 1.0e-5 && loud[1].abs() <= 0.82 + 1.0e-5,
            "whisper-boosted Night Mode onset clipped past 0.82 soft cap: {:?}",
            loud
        );
    }

    #[test]
    fn test_group_sync_recovers_after_5_usb_to_wifi_rtt_jumps() {
        let mut sync = GroupSyncEstimator::new();
        sync.record_ptp_exchange(0, 100, 100, 200);
        assert_eq!(sync.min_rtt_us, 200);
        for _ in 0..4 {
            sync.record_ptp_exchange(0, 2000, 2000, 4000);
        }
        assert!(sync.min_rtt_us < 1000);
        sync.record_ptp_exchange(0, 2000, 2000, 4000);
        assert_eq!(sync.min_rtt_us, 4000);
    }

    #[test]
    fn test_latency_sonar_rejects_5khz_steady_tone() {
        let mut tone = [0.0f32; 240];
        for i in 0..120 {
            let s = (i as f32 * std::f32::consts::TAU * 5000.0 / 48_000.0).sin() * 0.15;
            tone[i * 2] = s;
            tone[i * 2 + 1] = s;
        }
        assert!(!LatencySonar::detect_chirp_return(&tone));
    }

    #[test]
    fn test_latency_sonar_detects_right_channel_only_chirp() {
        let mut full = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut full);
        let mut right_only = [0.0f32; 240];
        for i in 0..120 {
            right_only[i * 2 + 1] = full[i * 2 + 1];
        }
        assert!(LatencySonar::detect_chirp_return(&right_only));
    }

    #[test]
    fn test_qr_uri_trims_and_avoids_double_port_and_encodes_host() {
        assert_eq!(
            build_qr_connect_uri(" 192.168.1.50 ", 65530, Some("   ")),
            "asultra://connect?host=192.168.1.50:65530"
        );
        assert_eq!(
            build_qr_connect_uri("192.168.1.50:65530", 65530, Some(" 4829 ")),
            "asultra://connect?host=192.168.1.50:65530&pin=4829"
        );
        assert_eq!(
            build_qr_connect_uri("[fe80::1]:65530", 65530, None),
            "asultra://connect?host=[fe80::1]:65530"
        );
        assert_eq!(
            build_qr_connect_uri("192.168.1.50&evil=1", 65530, None),
            "asultra://connect?host=192.168.1.50%26evil%3D1:65530"
        );
    }

    #[test]
    fn test_ping_chime_channel_isolation_peak_ceiling_and_spectrum() {
        let mut chime = PingChimeGenerator::new();
        assert!(!chime.is_active());

        // Idle mix must be a strict no-op
        let mut idle_buf = [0.123f32; crate::SUBFRAME_STEREO_SAMPLES];
        chime.mix_into_subframe(&mut idle_buf);
        assert!(idle_buf.iter().all(|&s| s == 0.123));

        let roles = [
            ChannelRole::Stereo,
            ChannelRole::LeftMono,
            ChannelRole::RightMono,
            ChannelRole::CenterDialogue,
            ChannelRole::SurroundAmbient,
        ];
        let subframes = PING_CHIME_FRAMES / crate::SUBFRAME_FRAMES; // 72 subframes = 180 ms

        for role in roles {
            chime.trigger(role);
            assert!(chime.is_active());

            let mut left = Vec::with_capacity(PING_CHIME_FRAMES);
            let mut right = Vec::with_capacity(PING_CHIME_FRAMES);
            let mut max_l = 0.0f32;
            let mut max_r = 0.0f32;
            let mut max_step = 0.0f32;
            let mut prev = 0.0f32;

            for _ in 0..subframes {
                let mut buf = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
                chime.mix_into_subframe(&mut buf);
                for frame in buf.as_chunks::<2>().0 {
                    assert!(frame[0].is_finite() && frame[1].is_finite());
                    max_l = max_l.max(frame[0].abs());
                    max_r = max_r.max(frame[1].abs());
                    left.push(frame[0]);
                    right.push(frame[1]);
                    let active_sample = if role == ChannelRole::RightMono {
                        frame[1]
                    } else {
                        frame[0]
                    };
                    max_step = max_step.max((active_sample - prev).abs());
                    prev = active_sample;
                }
            }
            assert!(!chime.is_active(), "chime must auto-stop after 180 ms");
            assert!(max_l <= 0.50 + 1e-6, "role {role:?} Left exceeded -6 dBFS: {max_l}");
            assert!(max_r <= 0.50 + 1e-6, "role {role:?} Right exceeded -6 dBFS: {max_r}");
            // Phase continuity: max 1 kHz derivative at 0.50 peak is 2*pi*1000/48000*0.50 ~= 0.0655
            assert!(
                max_step < 0.075,
                "role {role:?} phase discontinuity step {max_step:.4}"
            );

            match role {
                ChannelRole::Stereo | ChannelRole::CenterDialogue => {
                    assert!(max_l > 0.48 && max_r > 0.48);
                    assert!(left.iter().zip(&right).all(|(l, r)| (l - r).abs() < 1e-6));
                }
                ChannelRole::LeftMono => {
                    assert!(max_l > 0.48);
                    assert_eq!(max_r, 0.0, "LeftMono must have exact 0.0 on Right");
                }
                ChannelRole::RightMono => {
                    assert_eq!(max_l, 0.0, "RightMono must have exact 0.0 on Left");
                    assert!(max_r > 0.48);
                }
                ChannelRole::SurroundAmbient => {
                    assert!(max_l > 0.48 && max_r > 0.48);
                    assert!(left.iter().zip(&right).all(|(l, r)| (l + r).abs() < 1e-6));
                }
            }

            // Verify 1 kHz spectral peak dominates off-frequency bins
            let probe = if role == ChannelRole::RightMono { &right } else { &left };
            let amp_1k = tone_amplitude(probe, 1_000.0);
            let amp_500 = tone_amplitude(probe, 500.0);
            let amp_2k = tone_amplitude(probe, 2_000.0);
            assert!(
                amp_1k > 0.20 && amp_1k > amp_500 * 20.0 && amp_1k > amp_2k * 20.0,
                "role {role:?} spectrum mismatch: 1k={amp_1k:.4}, 500={amp_500:.4}, 2k={amp_2k:.4}"
            );
        }

        // Additive mix over hot audio must never clip past [-1.0, 1.0]
        chime.trigger(ChannelRole::Stereo);
        for _ in 0..36 {
            let mut hot = [0.85f32; crate::SUBFRAME_STEREO_SAMPLES];
            chime.mix_into_subframe(&mut hot);
            assert!(hot.iter().all(|&s| s.is_finite() && (-1.0..=1.0).contains(&s)));
        }
    }

    #[test]
    fn test_channel_check_generator_roles_isolation_pulses_and_deactivation() {
        let mut gen = ChannelCheckGenerator::new();
        assert!(!gen.is_active());

        // Idle mix must be a strict no-op (zero cost when inactive).
        let mut idle_buf = [0.321f32; crate::SUBFRAME_STEREO_SAMPLES];
        gen.mix_into_subframe(&mut idle_buf);
        assert!(idle_buf.iter().all(|&s| s == 0.321));

        let roles = [
            ChannelRole::Stereo,
            ChannelRole::LeftMono,
            ChannelRole::RightMono,
            ChannelRole::CenterDialogue,
            ChannelRole::SurroundAmbient,
        ];

        // Helper: count distinct envelope pulses in a mono trace using a 10 ms RMS window.
        let count_pulses = |trace: &[f32]| -> usize {
            let win = 480; // 10 ms @ 48 kHz
            let mut in_pulse = false;
            let mut pulses = 0usize;
            for chunk in trace.chunks(win) {
                let peak = chunk.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()));
                if !in_pulse && peak > 0.15 {
                    in_pulse = true;
                    pulses += 1;
                } else if in_pulse && peak < 0.02 {
                    in_pulse = false;
                }
            }
            pulses
        };

        for role in roles {
            let total_frames = ChannelCheckGenerator::total_frames_for_role(role);
            assert_eq!(total_frames % crate::SUBFRAME_FRAMES, 0);
            let subframes = total_frames / crate::SUBFRAME_FRAMES;

            gen.trigger(role);
            assert!(gen.is_active());
            assert_eq!(gen.active_role(), role);

            let mut left = Vec::with_capacity(total_frames);
            let mut right = Vec::with_capacity(total_frames);
            let mut max_l = 0.0f32;
            let mut max_r = 0.0f32;
            let mut max_step_l = 0.0f32;
            let mut max_step_r = 0.0f32;
            let mut prev_l = 0.0f32;
            let mut prev_r = 0.0f32;

            for sf in 0..subframes {
                assert!(gen.is_active(), "role {role:?} deactivated early at sf {sf}/{subframes}");
                let mut buf = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
                gen.mix_into_subframe(&mut buf);
                for frame in buf.as_chunks::<2>().0 {
                    assert!(frame[0].is_finite() && frame[1].is_finite());
                    max_l = max_l.max(frame[0].abs());
                    max_r = max_r.max(frame[1].abs());
                    max_step_l = max_step_l.max((frame[0] - prev_l).abs());
                    max_step_r = max_step_r.max((frame[1] - prev_r).abs());
                    prev_l = frame[0];
                    prev_r = frame[1];
                    left.push(frame[0]);
                    right.push(frame[1]);
                }
            }

            assert!(
                !gen.is_active(),
                "role {role:?} must deactivate cleanly after {subframes} subframes"
            );
            assert!(
                max_l <= CHANNEL_CHECK_PEAK_CEILING + 1e-6
                    && max_r <= CHANNEL_CHECK_PEAK_CEILING + 1e-6,
                "role {role:?} exceeded peak ceiling: L={max_l}, R={max_r}"
            );
            // Raised-cosine envelope + phase continuity keeps max sample-to-sample step small
            // (max derivative at 880 Hz * 0.45 peak is 2*pi*880/48000*0.45 ~= 0.052).
            assert!(
                max_step_l < 0.07 && max_step_r < 0.07,
                "role {role:?} discontinuity: step_l={max_step_l:.4}, step_r={max_step_r:.4}"
            );

            match role {
                ChannelRole::Stereo => {
                    assert!(max_l > 0.40 && max_r > 0.40);
                    assert!(left.iter().zip(&right).all(|(l, r)| (l - r).abs() < 1e-6));
                    assert_eq!(count_pulses(&left), 2, "Stereo must produce 2 pulses");
                    let p1 = &left[..5_760];
                    let p2 = &left[8_640..];
                    assert!(
                        tone_amplitude(p1, 660.0) > tone_amplitude(p1, 880.0) * 10.0,
                        "Stereo pulse 1 must be 660 Hz"
                    );
                    assert!(
                        tone_amplitude(p2, 880.0) > tone_amplitude(p2, 660.0) * 10.0,
                        "Stereo pulse 2 must be 880 Hz"
                    );
                }
                ChannelRole::LeftMono => {
                    assert!(max_l > 0.40);
                    assert_eq!(max_r, 0.0, "LeftMono must be strictly isolated to Left (R == 0.0)");
                    assert_eq!(count_pulses(&left), 1, "LeftMono must produce 1 pulse");
                    assert!(
                        tone_amplitude(&left, 523.25) > tone_amplitude(&left, 659.25) * 10.0,
                        "LeftMono must be 523.25 Hz (C5)"
                    );
                }
                ChannelRole::RightMono => {
                    assert_eq!(max_l, 0.0, "RightMono must be strictly isolated to Right (L == 0.0)");
                    assert!(max_r > 0.40);
                    assert_eq!(count_pulses(&right), 2, "RightMono must produce 2 pulses");
                    assert!(
                        tone_amplitude(&right, 659.25) > tone_amplitude(&right, 523.25) * 10.0,
                        "RightMono must be 659.25 Hz (E5)"
                    );
                }
                ChannelRole::CenterDialogue => {
                    assert!(max_l > 0.40 && max_r > 0.40);
                    assert!(left.iter().zip(&right).all(|(l, r)| (l - r).abs() < 1e-6));
                    assert_eq!(count_pulses(&left), 3, "CenterDialogue must produce 3 pulses");
                    assert!(
                        tone_amplitude(&left, 783.99) > tone_amplitude(&left, 523.25) * 10.0,
                        "CenterDialogue must be 783.99 Hz (G5)"
                    );
                }
                ChannelRole::SurroundAmbient => {
                    assert!(max_l > 0.40 && max_r > 0.40);
                    assert_eq!(count_pulses(&left), 1, "SurroundAmbient must pulse Left first");
                    assert_eq!(count_pulses(&right), 1, "SurroundAmbient must pulse Right second");
                    // First segment is Left-only (R == 0.0), third segment is Right-only (L == 0.0).
                    assert!(right[..6_720].iter().all(|&s| s == 0.0));
                    assert!(left[9_120..].iter().all(|&s| s == 0.0));
                    // Verify upward frequency sweep: pulse 1 energy centers near 440..497 Hz,
                    // pulse 2 energy centers near 497..554 Hz.
                    let seg1 = &left[..6_720];
                    let seg2 = &right[9_120..];
                    let s1_low = tone_amplitude(seg1, 468.0);
                    let s1_hi = tone_amplitude(seg1, 783.99);
                    let s2_hi = tone_amplitude(seg2, 525.0);
                    let s2_off = tone_amplitude(seg2, 783.99);
                    assert!(s1_low > s1_hi * 5.0, "Surround seg1 sweep mismatch");
                    assert!(s2_hi > s2_off * 5.0, "Surround seg2 sweep mismatch");
                }
            }
        }
    }

    #[test]
    fn test_channel_check_generator_peak_ceiling_and_nan_sanitization() {
        let mut gen = ChannelCheckGenerator::new();

        // Additive mix over hot full-scale audio must stay <= 0.95.
        gen.trigger(ChannelRole::Stereo);
        let subframes =
            ChannelCheckGenerator::total_frames_for_role(ChannelRole::Stereo) / crate::SUBFRAME_FRAMES;
        for _ in 0..subframes {
            let mut hot = [0.92f32; crate::SUBFRAME_STEREO_SAMPLES];
            gen.mix_into_subframe(&mut hot);
            assert!(
                hot.iter()
                    .all(|&s| s.is_finite() && (-CHANNEL_CHECK_PEAK_CEILING..=CHANNEL_CHECK_PEAK_CEILING).contains(&s)),
                "hot mix exceeded 0.95 peak ceiling"
            );
        }
        assert!(!gen.is_active());

        // Non-finite input sanitization across every role.
        for role in [
            ChannelRole::Stereo,
            ChannelRole::LeftMono,
            ChannelRole::RightMono,
            ChannelRole::CenterDialogue,
            ChannelRole::SurroundAmbient,
        ] {
            gen.trigger(role);
            let mut poisoned = [f32::NAN; crate::SUBFRAME_STEREO_SAMPLES];
            poisoned[0] = f32::NAN;
            poisoned[1] = f32::INFINITY;
            poisoned[2] = f32::NEG_INFINITY;
            poisoned[3] = 2.5;
            gen.mix_into_subframe(&mut poisoned);
            assert!(
                poisoned.iter().all(|&s| {
                    s.is_finite()
                        && (-CHANNEL_CHECK_PEAK_CEILING..=CHANNEL_CHECK_PEAK_CEILING).contains(&s)
                }),
                "role {role:?} leaked non-finite or out-of-range sample"
            );
        }
    }

    #[test]
    fn test_ping_chime_sanitizes_non_finite_input() {
        let mut chime = PingChimeGenerator::new();
        for role in [
            ChannelRole::Stereo,
            ChannelRole::LeftMono,
            ChannelRole::RightMono,
            ChannelRole::SurroundAmbient,
        ] {
            chime.trigger(role);
            let mut poisoned = [f32::NAN; crate::SUBFRAME_STEREO_SAMPLES];
            poisoned[0] = f32::NAN;
            poisoned[1] = f32::INFINITY;
            poisoned[2] = f32::NEG_INFINITY;
            poisoned[3] = 0.25;
            chime.mix_into_subframe(&mut poisoned);
            assert!(
                poisoned.iter().all(|&s| s.is_finite() && (-1.0..=1.0).contains(&s)),
                "role {role:?} left non-finite or out-of-range sample in output"
            );
        }
    }

    #[test]
    fn bench_ping_chime_mix_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut chime = PingChimeGenerator::new();
        let mut buf = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;

        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for i in 0..ITERS {
                if i % 64 == 0 {
                    chime.trigger(ChannelRole::Stereo);
                }
                buf.fill(0.0);
                chime.mix_into_subframe(black_box(&mut buf));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&buf);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let median = samples[TRIALS / 2];

        println!(
            "[BENCH EXP-FEAT-03] PingChimeGenerator::mix_into_subframe median = {:.1} ns/sf",
            median
        );
    }


    #[test]
    fn bh_w3_bug8_channel_role_and_blender_sanitize_non_finite() {
        for role in [
            ChannelRole::Stereo,
            ChannelRole::LeftMono,
            ChannelRole::RightMono,
            ChannelRole::CenterDialogue,
            ChannelRole::SurroundAmbient,
        ] {
            let mut buf = [f32::NAN, 0.5, f32::INFINITY, -0.5, f32::NEG_INFINITY];
            role.apply_in_place(&mut buf);
            assert!(
                buf.iter().all(|s| s.is_finite() && (-1.0e6..=1.0e6).contains(s)),
                "ChannelRole::{role:?} leaked non-finite sample: {buf:?}"
            );
        }

        let mut left_buf = [f32::NAN, 0.5, f32::INFINITY, -0.5, 0.25];
        ChannelRole::LeftMono.apply_in_place(&mut left_buf);
        assert_eq!(left_buf, [0.0, 0.0, 0.0, 0.0, 0.25]);

        let mut blender = ChannelRoleBlender::new();
        let mut blend_buf = [f32::NAN, 0.5, f32::INFINITY, -0.5, f32::NAN];
        blender.process_in_place(ChannelRole::LeftMono, &mut blend_buf);
        assert!(
            blend_buf.iter().all(|s| s.is_finite()),
            "ChannelRoleBlender leaked non-finite sample while slewing: {blend_buf:?}"
        );
    }


    #[test]
    fn perf_latency_sonar_chirp_template_cached_and_bit_exact() {
        let t1 = LatencySonar::chirp_template();
        let t2 = LatencySonar::chirp_template();
        assert!(
            std::ptr::eq(t1, t2),
            "chirp template must be cached in a static OnceLock"
        );
        for (i, &val) in t1.iter().enumerate() {
            let t = (i as f32) / 120.0;
            let window = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * t).cos());
            let freq = 3500.0 + 1750.0 * t;
            let expected =
                ((i as f32) * 2.0 * std::f32::consts::PI * freq / 48_000.0).sin() * window;
            assert_eq!(val.to_bits(), expected.to_bits());
        }
        let mut buf = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut buf);
        assert!(LatencySonar::detect_chirp_return(&buf));
    }

    #[test]
    fn test_latency_sonar_dot_product_simd_matches_scalar() {
        let tmpl = LatencySonar::chirp_template();
        let mut mono = [0.0f32; 120];
        for (i, slot) in mono.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.23).sin() * 0.7 + ((i as f32) * 0.41).cos() * 0.2;
        }
        for shift in -80i32..=80i32 {
            let m_start = shift.max(0) as usize;
            let t_start = (-shift).max(0) as usize;
            let overlap = 120 - shift.unsigned_abs() as usize;
            let a = &mono[m_start..m_start + overlap];
            let b = &tmpl[t_start..t_start + overlap];
            let scalar = LatencySonar::dot_product_f32_scalar(a, b);
            let dispatched = LatencySonar::dot_product_f32(a, b);
            assert!(
                (scalar - dispatched).abs() < 1e-5,
                "dot_product_f32 SIMD/scalar mismatch at shift={shift}: scalar={scalar}, simd={dispatched}"
            );
        }
    }

    #[test]
    #[ignore]
    fn bench_studio_eq_3band_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(45, -20, 35);
        // Settle wet_mix ramp to 1.0 (steady-state audio path).
        let mut warmup = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for _ in 0..8 {
            eq.process(&mut warmup);
        }

        let mut template = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, slot) in template.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.13).sin() * 0.35 + ((i as f32) * 0.47).cos() * 0.15;
        }
        let mut buf = template;

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;
        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                buf.copy_from_slice(&template);
                eq.process(black_box(&mut buf));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&buf);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[BENCH C7] StudioEqualizer::process(3-band) median = {:.1} ns/sf",
            samples[TRIALS / 2]
        );
    }

    #[test]
    #[ignore]
    fn bench_stereo_biquad_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut bq = StereoBiquad::passthrough();
        bq.set_peaking_eq(90.0, 0.707, 4.5);
        let mut warmup = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for _ in 0..8 {
            bq.process_stereo_in_place(&mut warmup);
        }

        let mut template = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, slot) in template.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.13).sin() * 0.35 + ((i as f32) * 0.47).cos() * 0.15;
        }
        let mut buf = template;

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;
        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                buf.copy_from_slice(&template);
                bq.process_stereo_in_place(black_box(&mut buf));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&buf);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[BENCH C7] StereoBiquad::process_stereo_in_place median = {:.1} ns/sf",
            samples[TRIALS / 2]
        );
    }

    #[test]
    #[ignore]
    fn bench_night_mode_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut nm = NightModeCompressor::new();
        let mut template = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, slot) in template.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.17).sin() * 0.25 + ((i as f32) * 0.31).cos() * 0.10;
        }
        let mut buf = template;

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;
        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                buf.copy_from_slice(&template);
                nm.process_in_place(black_box(&mut buf));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&buf);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[BENCH C7] NightModeCompressor::process_in_place median = {:.1} ns/sf",
            samples[TRIALS / 2]
        );
    }

    #[test]
    #[ignore]
    fn bench_bauer_crossfeed_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut cf = BauerCrossfeedFilter::new();
        let mut template = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, slot) in template.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.19).sin() * 0.4 + ((i as f32) * 0.53).cos() * 0.15;
        }
        let mut buf = template;

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;
        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                buf.copy_from_slice(&template);
                cf.process_in_place(black_box(&mut buf));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&buf);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[BENCH C7] BauerCrossfeedFilter::process_in_place median = {:.1} ns/sf",
            samples[TRIALS / 2]
        );
    }

    #[test]
    #[ignore]
    fn bench_noise_shaped_quantizer_ns_per_subframe() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut q = NoiseShapedQuantizer::new();
        let mut src = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        for (i, slot) in src.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.11).sin() * 0.5 + ((i as f32) * 0.29).cos() * 0.2;
        }
        let mut dst = [0i16; crate::SUBFRAME_STEREO_SAMPLES];

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;
        let mut samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                black_box(q.quantize_stereo_subframe(black_box(&src), black_box(&mut dst)));
            }
            let ns = start.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(&dst);
            samples.push(ns);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[BENCH C7] NoiseShapedQuantizer::quantize_stereo_subframe median = {:.1} ns/sf",
            samples[TRIALS / 2]
        );
    }

    #[test]
    fn test_studio_eq_3band_simd_matches_scalar_parity() {
        let mut eq_simd = StudioEqualizer::new();
        let mut eq_scalar = StudioEqualizer::new();
        eq_simd.update_if_changed(55, -30, 40);
        eq_scalar.update_if_changed(55, -30, 40);

        // Warm up past wet_mix ramp so both enter the settled 3-band fast path.
        let mut w1 = [0.0f32; 240];
        let mut w2 = [0.0f32; 240];
        for _ in 0..8 {
            eq_simd.process(&mut w1);
            eq_scalar.process(&mut w2);
        }

        let mut peak_seen = 1.0f32;
        for block in 0..6 {
            let mut buf_simd = [0.0f32; 240];
            for (i, slot) in buf_simd.iter_mut().enumerate() {
                let t = (block * 240 + i) as f32;
                *slot = (t * 0.07).sin() * 0.45 + (t * 0.31).cos() * 0.25;
            }
            if block == 3 {
                // Inject NaN, +/-Inf, and extreme finite glitches
                buf_simd[0] = f32::NAN;
                buf_simd[1] = f32::INFINITY;
                buf_simd[14] = f32::NEG_INFINITY;
                buf_simd[15] = 1.0e12;
                buf_simd[238] = -1.0e12;
                buf_simd[239] = f32::NAN;
            }
            let mut buf_scalar = buf_simd;

            eq_simd.process(&mut buf_simd);
            eq_scalar.process_3band_scalar(&mut buf_scalar);

            let mut max_diff = 0.0f32;
            for (i, (&a, &b)) in buf_simd.iter().zip(buf_scalar.iter()).enumerate() {
                assert!(a.is_finite() && b.is_finite(), "non-finite at block={block} i={i}");
                let d = (a - b).abs();
                if d > max_diff {
                    max_diff = d;
                }
            }
            // Block 0 (1 subframe of normal audio) stays < 1e-5 absolute; blocks 1..2
            // (360 frames of 90 Hz resonant IIR) stay < 5e-5 (<-86 dB); blocks 3..5
            // (after a 1e6 clamped glitch where 1 f32 ULP = 0.0625) stay < 5e-5 relative.
            let max_mag = buf_scalar.iter().fold(1.0f32, |m, &v| m.max(v.abs()));
            peak_seen = peak_seen.max(max_mag);
            let tol = if block == 0 {
                1.0e-5
            } else if block < 3 {
                5.0e-5
            } else {
                5.0e-5 * peak_seen
            };
            assert!(
                max_diff < tol,
                "StudioEqualizer 3-band SIMD vs scalar mismatch at block={block}: max_diff={max_diff} (tol={tol}, max_mag={max_mag})"
            );
        }
    }

    #[test]
    fn test_stereo_biquad_simd_matches_scalar_parity() {
        let mut bq_simd = StereoBiquad::passthrough();
        let mut bq_scalar = StereoBiquad::passthrough();
        bq_simd.set_peaking_eq(2500.0, 1.2, 6.0);
        bq_scalar.set_peaking_eq(2500.0, 1.2, 6.0);

        let mut w1 = [0.0f32; 240];
        let mut w2 = [0.0f32; 240];
        for _ in 0..8 {
            bq_simd.process_stereo_in_place(&mut w1);
            bq_scalar.process_stereo_in_place(&mut w2);
        }

        let mut buf_simd = [0.0f32; 240];
        for (i, slot) in buf_simd.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.19).sin() * 0.4 + ((i as f32) * 0.41).cos() * 0.2;
        }
        buf_simd[10] = f32::NAN;
        buf_simd[11] = f32::NEG_INFINITY;
        let mut buf_scalar = buf_simd;

        bq_simd.process_stereo_in_place(&mut buf_simd);
        bq_scalar.process_steady_scalar(&mut buf_scalar);

        for (i, (&a, &b)) in buf_simd.iter().zip(buf_scalar.iter()).enumerate() {
            assert!(a.is_finite() && b.is_finite(), "non-finite at i={i}");
            assert!(
                (a - b).abs() < 1.0e-5,
                "StereoBiquad SIMD/scalar mismatch at i={i}: simd={a}, scalar={b}"
            );
        }
    }

    #[test]
    fn test_bauer_crossfeed_simd_matches_scalar_parity() {
        let mut cf_simd = BauerCrossfeedFilter::new();
        let mut cf_scalar = BauerCrossfeedFilter::new();
        cf_simd.wet_mix = 1.0;
        cf_scalar.wet_mix = 1.0;

        for block in 0..4 {
            let mut buf_simd = [0.0f32; 240];
            for (i, slot) in buf_simd.iter_mut().enumerate() {
                let t = (block * 240 + i) as f32;
                *slot = if i % 2 == 0 {
                    (t * 0.11).sin() * 0.5
                } else {
                    (t * 0.23).cos() * 0.35
                };
            }
            if block == 2 {
                buf_simd[4] = f32::NAN;
                buf_simd[5] = f32::INFINITY;
            }
            let mut buf_scalar = buf_simd;
            cf_simd.process_with_enable(&mut buf_simd, true);
            cf_scalar.process_steady_scalar(&mut buf_scalar);

            for (i, (&a, &b)) in buf_simd.iter().zip(buf_scalar.iter()).enumerate() {
                assert!(a.is_finite() && b.is_finite(), "non-finite at block={block} i={i}");
                assert!(
                    (a - b).abs() < 1.0e-5,
                    "BauerCrossfeedFilter SIMD/scalar mismatch at block={block} i={i}: simd={a}, scalar={b}"
                );
            }
        }
    }

    #[test]
    fn test_noise_shaped_quantizer_simd_matches_scalar_parity() {
        let mut q_simd = NoiseShapedQuantizer::new();
        let mut q_scalar = NoiseShapedQuantizer::new();

        // 1. Dynamic stereo + silence + mono convergence + NaN/Inf
        let mut src = [0.0f32; 240];
        for i in 0..40 {
            src[i * 2] = ((i as f32) * 0.13).sin() * 0.6;
            src[i * 2 + 1] = ((i as f32) * 0.29).cos() * 0.4;
        }
        // Frames 40..50: exact silence
        // Frames 50..80: centered mono
        for i in 50..80 {
            let v = ((i as f32) * 0.17).sin() * 0.5;
            src[i * 2] = v;
            src[i * 2 + 1] = v;
        }
        // Frames 80..85: non-finite & over-range
        src[160] = f32::NAN;
        src[161] = f32::INFINITY;
        src[162] = f32::NEG_INFINITY;
        src[163] = 2.5;
        src[164] = -2.5;
        for i in 85..120 {
            src[i * 2] = ((i as f32) * 0.09).sin() * 0.8;
            src[i * 2 + 1] = ((i as f32) * 0.19).cos() * 0.7;
        }

        let mut dst_simd = [0i16; 240];
        let mut dst_scalar = [0i16; 240];
        let peak_simd = q_simd.quantize_stereo_subframe(&src, &mut dst_simd);
        let peak_scalar = q_scalar.quantize_stereo_subframe_scalar(&src, &mut dst_scalar);

        // Silence frames must be exact zero on both paths
        for i in 40..50 {
            assert_eq!(dst_simd[i * 2], 0);
            assert_eq!(dst_simd[i * 2 + 1], 0);
        }
        // Output samples match within <= 1 LSB (round-to-nearest-even vs ties-away-from-zero)
        for i in 0..240 {
            let diff = (dst_simd[i] as i32 - dst_scalar[i] as i32).abs();
            assert!(
                diff <= 1,
                "NoiseShapedQuantizer SIMD/scalar mismatch at i={i}: simd={}, scalar={}",
                dst_simd[i],
                dst_scalar[i]
            );
        }
        assert!((peak_simd as i32 - peak_scalar as i32).abs() <= 1);
    }

    #[test]
    fn test_night_mode_simd_matches_scalar_parity() {
        // Test across all 5 transfer zones (gate, smoothstep, whisper, loud, explosion),
        // NaN/Inf sanitization, and both 120-frame and odd-length buffers.
        let mut base = vec![0.0f32; 240];
        for f in 0..120 {
            let amp = match f {
                0..=14 => 0.0002,   // below gate
                15..=34 => 0.0020,  // gate smoothstep
                35..=59 => 0.05,    // whisper zone
                60..=84 => 0.22,    // loud zone
                85..=104 => 0.95,   // explosion + cap
                _ => 0.008,         // recovery
            };
            let t = f as f32;
            base[f * 2] = (t * 0.23).sin() * amp;
            base[f * 2 + 1] = (t * 0.37).cos() * amp;
        }
        // First verify strict <= 1e-6 absolute parity on normal finite audio across all 5 zones.
        {
            let mut nm_sc = NightModeCompressor::new();
            let mut nm_sm = NightModeCompressor::new();
            for _ in 0..5 {
                let mut b_sc = base.clone();
                let mut b_sm = base.clone();
                nm_sc.process_in_place_scalar(&mut b_sc);
                nm_sm.process_in_place(&mut b_sm);
                for (idx, (&a, &b)) in b_sc.iter().zip(b_sm.iter()).enumerate() {
                    assert!((a - b).abs() <= 1.0e-6, "NightMode finite mismatch at idx={idx}: {a} vs {b}");
                }
                assert!((nm_sc.env - nm_sm.env).abs() <= 1.0e-6);
                assert!((nm_sc.gain_env - nm_sm.gain_env).abs() <= 1.0e-6);
            }
        }
        base[190] = f32::NAN;
        base[191] = f32::INFINITY;
        base[192] = f32::NEG_INFINITY;
        base[193] = 2.0e6;

        let mut nm_scalar = NightModeCompressor::new();
        let mut nm_simd = NightModeCompressor::new();
        for _ in 0..5 {
            let mut b_sc = base.clone();
            let mut b_sm = base.clone();
            nm_scalar.process_in_place_scalar(&mut b_sc);
            nm_simd.process_in_place(&mut b_sm);
            for (idx, (&a, &b)) in b_sc.iter().zip(b_sm.iter()).enumerate() {
                assert!(
                    (a - b).abs() <= 1.0e-6,
                    "NightMode SIMD/scalar mismatch at idx={idx}: scalar={a}, simd={b}"
                );
            }
            assert!((nm_scalar.env - nm_simd.env).abs() <= 5.0e-6 * nm_scalar.env.abs().max(1.0), "env mismatch: scalar={} simd={}", nm_scalar.env, nm_simd.env);
            assert!((nm_scalar.gain_env - nm_simd.gain_env).abs() <= 1.0e-6);
        }

        // Also explicitly verify AVX2+FMA tier if supported, and non-multiple-of-16 lengths (23 frames).
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            let mut b_sc = base[..46].to_vec();
            let mut b_a2 = base[..46].to_vec();
            let mut nm_sc = NightModeCompressor::new();
            let nm_a2 = NightModeCompressor::new();
            nm_sc.process_in_place_scalar(&mut b_sc);
            let mut env = nm_a2.env;
            let mut gain_env = nm_a2.gain_env;
            unsafe {
                NightModeCompressor::process_chunk_avx2_fma(&mut b_a2, 23, &mut env, &mut gain_env);
            }
            for (idx, (&a, &b)) in b_sc.iter().zip(b_a2.iter()).enumerate() {
                assert!(
                    (a - b).abs() <= 1.0e-6,
                    "NightMode AVX2/scalar mismatch at idx={idx}: scalar={a}, avx2={b}"
                );
            }
            assert!((nm_sc.env - env).abs() <= 1.0e-6);
            assert!((nm_sc.gain_env - gain_env).abs() <= 1.0e-6);
        }
    }

    #[test]
    fn test_noise_shaped_quantizer_fast_path_bit_exact_vs_scalar() {
        // Pure stereo in [-1.0, 1.0] with no silence and no mono -> triggers zero-copy AVX2 fast path.
        let mut q_simd = NoiseShapedQuantizer::new();
        let mut q_scalar = NoiseShapedQuantizer::new();
        for blk in 0..8 {
            let mut src = [0.0f32; 240];
            for i in 0..120 {
                let t = (blk * 120 + i) as f32;
                src[i * 2] = (t * 0.11).sin() * 0.6 + 0.15;
                src[i * 2 + 1] = (t * 0.29).cos() * 0.5 - 0.22;
            }
            let mut dst_simd = [0i16; 240];
            let mut dst_scalar = [0i16; 240];
            let p_simd = q_simd.quantize_stereo_subframe(&src, &mut dst_simd);
            let p_scalar = q_scalar.quantize_stereo_subframe_scalar(&src, &mut dst_scalar);
            assert_eq!(dst_simd, dst_scalar, "fast path mismatch on block {blk}");
            assert_eq!(p_simd, p_scalar, "fast path peak mismatch on block {blk}");
            assert_eq!(q_simd.rng, q_scalar.rng);
            assert!((q_simd.prev_diff_abs - q_scalar.prev_diff_abs).abs() <= 1.0e-6);
        }
    }

    #[test]
    #[ignore]
    fn bench_c10_speed_eq() {
        use std::hint::black_box;
        use std::time::Instant;


        let mut src = [0.0f32; 240];
        for i in 0..120 {
            let t = i as f32 * 0.08;
            src[i * 2] = (t.sin() * 0.5) + ((t * 2.1).cos() * 0.1);
            src[i * 2 + 1] = (t.cos() * 0.5) - ((t * 1.5).sin() * 0.1);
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

        let mut eq = StudioEqualizer::new();
        eq.update_if_changed(35, -20, 40);
        let mut warmup = src;
        for _ in 0..50 {
            eq.process(&mut warmup);
        }

        let mut buf = src;
        let eq_s = bench(100_000, || {
            buf.copy_from_slice(&src);
            eq.process_3band_scalar(black_box(&mut buf));
        });
        let eq_d = bench(100_000, || {
            buf.copy_from_slice(&src);
            eq.process(black_box(&mut buf));
        });

        let mut q = NoiseShapedQuantizer::new();
        let mut dst = [0i16; 240];
        let nsq_s = bench(100_000, || {
            let p = q.quantize_stereo_subframe_scalar(black_box(&src), black_box(&mut dst));
            black_box(p);
        });
        let nsq_d = bench(100_000, || {
            let p = q.quantize_stereo_subframe(black_box(&src), black_box(&mut dst));
            black_box(p);
        });

        eprintln!("C10_BENCH eq_3band_scalar       : {eq_s:8.1} ns");
        eprintln!("C10_BENCH eq_3band_simd         : {eq_d:8.1} ns");
        eprintln!("C10_BENCH nsq_scalar            : {nsq_s:8.1} ns");
        eprintln!("C10_BENCH nsq_simd              : {nsq_d:8.1} ns");
    }


    #[test]
    fn c10_s5_eq_and_nsq_scalar_vs_simd_parity_and_nan() {
        let mut base = [0.0f32; 240];
        for i in 0..120 {
            let t = i as f32 * 0.08;
            base[i * 2] = (t.sin() * 0.5) + ((t * 2.1).cos() * 0.1);
            base[i * 2 + 1] = (t.cos() * 0.5) - ((t * 1.5).sin() * 0.1);
        }
        let mut glitch = base;
        glitch[6] = f32::NAN;
        glitch[7] = f32::INFINITY;
        glitch[20] = f32::NEG_INFINITY;
        glitch[21] = 1.0e9;

        // 3-band EQ parity on normal + NaN/Inf glitch
        for (is_glitch, buf) in [(false, &base), (true, &glitch)] {
            let mut eq_s = StudioEqualizer::new();
            let mut eq_d = StudioEqualizer::new();
            eq_s.update_if_changed(35, -20, 40);
            eq_d.update_if_changed(35, -20, 40);
            for _ in 0..40 {
                let mut warm_s = base;
                let mut warm_d = base;
                eq_s.process(&mut warm_s);
                eq_d.process(&mut warm_d);
            }
            let mut out_s = *buf;
            let mut out_d = *buf;
            eq_s.process_3band_scalar(&mut out_s);
            eq_d.process(&mut out_d);
            let tol = if is_glitch { 5.0 } else { 2.0e-5 };
            for i in 0..240 {
                assert!(out_s[i].is_finite() && out_d[i].is_finite());
                assert!((out_s[i] - out_d[i]).abs() <= tol, "EQ mismatch (glitch={is_glitch}) at i={i}: s={} d={}", out_s[i], out_d[i]);
            }
        }

        // NoiseShapedQuantizer parity on normal + NaN/Inf/clamp glitch + silence
        let mut nsq_in = glitch;
        for i in 40..50 {
            nsq_in[i * 2] = 0.0;
            nsq_in[i * 2 + 1] = 0.0;
        }
        nsq_in[100] = 1.5;
        nsq_in[101] = -1.5;
        let mut q_s = NoiseShapedQuantizer::new();
        let mut q_d = NoiseShapedQuantizer::new();
        let mut dst_s = [0i16; 240];
        let mut dst_d = [0i16; 240];
        let ps = q_s.quantize_stereo_subframe_scalar(&nsq_in, &mut dst_s);
        let pd = q_d.quantize_stereo_subframe(&nsq_in, &mut dst_d);
        assert_eq!(ps, pd, "NSQ peak mismatch");
        assert_eq!(dst_s, dst_d, "NSQ scalar vs SIMD should be bit-exact with round_ties_even");
    }


    #[test]
    fn proto_02_ping_chime_retrigger_preserves_phase_across_all_backends() {
        // Build reference output using scalar, AVX2+FMA (if supported), and default (AVX-512 on AVX-512 CPUs).
        let mut chime_scalar = PingChimeGenerator::new();
        #[cfg(target_arch = "x86_64")]
        {
            chime_scalar.has_avx512f_dq = false;
            chime_scalar.has_avx2_fma = false;
        }

        let mut chime_default = PingChimeGenerator::new();

        #[cfg(target_arch = "x86_64")]
        let mut chime_avx2 = if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            let mut c = PingChimeGenerator::new();
            c.has_avx512f_dq = false;
            c.has_avx2_fma = true;
            Some(c)
        } else {
            None
        };

        // Sequence: trigger -> 1 subframe (odd: 2.5 cycles -> phase flips to -1.0) -> retrigger
        // -> 2 subframes (even: phase stays -1.0) -> retrigger
        // -> 3 subframes (odd: phase flips back to +1.0) -> retrigger -> 2 subframes.
        let steps: &[(usize, f64)] = &[
            (1, -1.0), // after 1 subframe, retrigger must keep osc_re == -1.0
            (2, -1.0), // after 2 more subframes, retrigger must keep osc_re == -1.0
            (3, 1.0),  // after 3 more subframes, retrigger must flip osc_re to +1.0
        ];

        chime_scalar.trigger(ChannelRole::Stereo);
        chime_default.trigger(ChannelRole::Stereo);
        #[cfg(target_arch = "x86_64")]
        if let Some(ref mut c) = chime_avx2 {
            c.trigger(ChannelRole::Stereo);
        }

        for &(num_subframes, expected_osc_re) in steps {
            for _ in 0..num_subframes {
                let mut out_s = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
                let mut out_d = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
                chime_scalar.mix_into_subframe(&mut out_s);
                chime_default.mix_into_subframe(&mut out_d);
                #[cfg(target_arch = "x86_64")]
                if let Some(ref mut c) = chime_avx2 {
                    let mut out_a2 = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
                    c.mix_into_subframe(&mut out_a2);
                    for i in 0..crate::SUBFRAME_STEREO_SAMPLES {
                        assert!(
                            (out_s[i] - out_a2[i]).abs() <= 1.0e-3,
                            "scalar vs avx2 mismatch before retrigger at i={i}: s={} a2={}",
                            out_s[i],
                            out_a2[i]
                        );
                    }
                }
                for i in 0..crate::SUBFRAME_STEREO_SAMPLES {
                    assert!(
                        (out_s[i] - out_d[i]).abs() <= 1.0e-3,
                        "scalar vs default mismatch before retrigger at i={i}: s={} d={}",
                        out_s[i],
                        out_d[i]
                    );
                }
            }

            // Re-trigger while active: carrier phase must remain continuous.
            chime_scalar.trigger(ChannelRole::Stereo);
            chime_default.trigger(ChannelRole::Stereo);
            assert!(
                (chime_scalar.osc_re - expected_osc_re).abs() < 1.0e-6,
                "scalar osc_re phase jump after {num_subframes} subframes: got {}, expected {expected_osc_re}",
                chime_scalar.osc_re
            );
            assert!(
                (chime_default.osc_re - expected_osc_re).abs() < 1.0e-6,
                "default osc_re phase jump after {num_subframes} subframes: got {}, expected {expected_osc_re}",
                chime_default.osc_re
            );
            #[cfg(target_arch = "x86_64")]
            if let Some(ref mut c) = chime_avx2 {
                c.trigger(ChannelRole::Stereo);
                assert!(
                    (c.osc_re - expected_osc_re).abs() < 1.0e-6,
                    "avx2 osc_re phase jump after {num_subframes} subframes: got {}, expected {expected_osc_re}",
                    c.osc_re
                );
            }
        }

        // Verify post-retrigger output parity across all backends.
        let mut out_s = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        let mut out_d = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
        chime_scalar.mix_into_subframe(&mut out_s);
        chime_default.mix_into_subframe(&mut out_d);
        for i in 0..crate::SUBFRAME_STEREO_SAMPLES {
            assert!(
                (out_s[i] - out_d[i]).abs() <= 1.0e-3,
                "post-retrigger scalar vs default mismatch at i={i}: s={} d={}",
                out_s[i],
                out_d[i]
            );
        }
        #[cfg(target_arch = "x86_64")]
        if let Some(ref mut c) = chime_avx2 {
            let mut out_a2 = [0.0f32; crate::SUBFRAME_STEREO_SAMPLES];
            c.mix_into_subframe(&mut out_a2);
            for i in 0..crate::SUBFRAME_STEREO_SAMPLES {
                assert!(
                    (out_s[i] - out_a2[i]).abs() <= 1.0e-3,
                    "post-retrigger scalar vs avx2 mismatch at i={i}: s={} a2={}",
                    out_s[i],
                    out_a2[i]
                );
            }
        }
    }

    #[test]
    fn test_p3_channel_role_and_mic_gate_bit_exact_parity() {
        let roles = [
            ChannelRole::Stereo,
            ChannelRole::LeftMono,
            ChannelRole::RightMono,
            ChannelRole::CenterDialogue,
            ChannelRole::SurroundAmbient,
        ];
        let base_inputs: &[&[f32]] = &[
            &[],
            &[0.5],
            &[f32::NAN],
            &[1.0, -1.0, 0.25, -0.75, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0e6, -2.0e6],
            &[0.1, -0.2, 0.3, -0.4, 0.5, -0.6, 0.7, -0.8],
        ];

        for &role in &roles {
            for &input in base_inputs {
                let mut fast = input.to_vec();
                role.apply_in_place(&mut fast);

                // Reference implementation
                let mut expected = input.to_vec();
                if role == ChannelRole::Stereo {
                    for s in &mut expected {
                        *s = sanitize_audio_sample(*s);
                    }
                } else {
                    for frame in expected.as_chunks_mut::<2>().0 {
                        let l = sanitize_audio_sample(frame[0]);
                        let r = sanitize_audio_sample(frame[1]);
                        match role {
                            ChannelRole::Stereo => {}
                            ChannelRole::LeftMono => {
                                frame[0] = l;
                                frame[1] = l;
                            }
                            ChannelRole::RightMono => {
                                frame[0] = r;
                                frame[1] = r;
                            }
                            ChannelRole::CenterDialogue => {
                                let mid = (l + r) * 0.5;
                                frame[0] = mid;
                                frame[1] = mid;
                            }
                            ChannelRole::SurroundAmbient => {
                                let side = (l - r) * 0.5;
                                frame[0] = side;
                                frame[1] = -side;
                            }
                        }
                    }
                    if expected.len() % 2 == 1 {
                        if let Some(last) = expected.last_mut() {
                            *last = sanitize_audio_sample(*last);
                        }
                    }
                }

                assert_eq!(fast.len(), expected.len());
                for (i, (a, b)) in fast.iter().zip(expected.iter()).enumerate() {
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "ChannelRole::{role:?} mismatch at i={i} for len={}: fast={a} expected={b}",
                        input.len()
                    );
                }
            }
        }

        // Verify MicRumbleAndNoiseGate handles empty, odd, and NaN/Inf cleanly.
        let mut gate = MicRumbleAndNoiseGate::new();
        let mut empty: [f32; 0] = [];
        gate.process_in_place(&mut empty);

        let mut samples = [f32::NAN, f32::INFINITY, 0.5, -0.5, 0.25, -0.25, 0.1];
        gate.process_in_place(&mut samples);
        for (i, &s) in samples.iter().enumerate() {
            assert!(s.is_finite(), "MicRumbleAndNoiseGate emitted non-finite at i={i}: {s}");
        }
    }

    #[test]
    fn test_bh1_quantize_stereo_subframe_scalar_nonfinite_err_sanitized() {
        let mut nsq = NoiseShapedQuantizer::new();
        nsq.err_l = f32::NAN;
        nsq.err_r = f32::INFINITY;
        let src = [0.25f32; 240];
        let mut dst = [0i16; 240];
        let peak = nsq.quantize_stereo_subframe_scalar(&src, &mut dst);
        assert!(peak > 0, "scalar quantizer should produce non-zero output");
        assert!(nsq.err_l.is_finite(), "scalar err_l must be finite after NaN input");
        assert!(nsq.err_r.is_finite(), "scalar err_r must be finite after Inf input");
    }

    #[test]
    fn test_bh1_quantize_stereo_subframe_nan_err_sanitized() {
        let mut src = [0.0f32; 240];
        for i in 0..120 {
            src[i * 2] = 0.25;
            src[i * 2 + 1] = -0.25;
        }
        let mut q_ref = NoiseShapedQuantizer::new();
        let mut ref_out = [0i16; 240];
        let _ = q_ref.quantize_stereo_subframe(&src, &mut ref_out);

        for (label, err_l, err_r) in [
            ("nan_l", f32::NAN, 0.0),
            ("nan_r", 0.0, f32::NAN),
            ("nan_both", f32::NAN, f32::NAN),
            ("inf_l", f32::INFINITY, 0.0),
        ] {
            let mut q = NoiseShapedQuantizer::new();
            q.err_l = err_l;
            q.err_r = err_r;
            let mut out = [0i16; 240];
            let peak = q.quantize_stereo_subframe(&src, &mut out);
            assert!(
                q.err_l.is_finite() && q.err_r.is_finite(),
                "{label}: non-finite error state persisted: err_l={}, err_r={}",
                q.err_l,
                q.err_r
            );
            assert!(
                peak < 16_000,
                "{label}: unexpected rail/clamp peak={peak}"
            );
            for (i, &s) in out.iter().enumerate() {
                assert!(
                    s.saturating_abs() < 16_000,
                    "{label}: unexpected sample out[{i}]={s}"
                );
            }
        }
    }

    #[test]
    fn test_estimate_chirp_lag_mono_recovers_after_prior_nan() {
        let mut mono = vec![0.0f32; 600];
        let tmpl = LatencySonar::chirp_template();
        let true_lag = 200usize;
        mono[true_lag..true_lag + tmpl.len()].copy_from_slice(tmpl);
        // Inject a single NaN well before `true_lag` (and before lag 256 resync).
        mono[50] = f32::NAN;
        let est = LatencySonar::estimate_chirp_lag_mono(&mono, 48_000, 0.7)
            .expect("chirp after an earlier NaN must still be detected");
        assert_eq!(est.lag_samples, true_lag);
        assert!(est.confidence > 0.9, "expected high confidence, got {}", est.confidence);
    }


    #[test]
    fn estimate_chirp_lag_mono_sanitizes_nan_in_noise_and_neighbor_windows() {
        let tmpl = LatencySonar::chirp_template();
        // Place a chirp at lag 0 plus repeating template copies in the excluded
        // noise region so the clean noise floor has finite, substantial RMS.
        let mut mono = vec![0.0f32; 600];
        for i in 0..120 {
            mono[i] = tmpl[i] * 0.5;
        }
        for i in 240..600 {
            mono[i] = tmpl[(i - 240) % 120] * 0.4;
        }
        let clean_res = LatencySonar::estimate_chirp_lag_mono(&mono, 48_000, 0.5)
            .expect("clean chirp should be detected");
        // Inject a single NaN into a noise window: previously this poisoned
        // noise_sum_sq to NaN -> noise_rms = 1e-4 -> bogus SNR ~10_000.
        mono[300] = f32::NAN;
        let nan_res = LatencySonar::estimate_chirp_lag_mono(&mono, 48_000, 0.5)
            .expect("chirp with isolated NaN in noise window should still be detected cleanly");
        assert!(
            nan_res.snr_ratio.is_finite() && nan_res.snr_ratio < 50.0,
            "single NaN in noise window must not collapse noise_rms to 1e-4 (got snr={})",
            nan_res.snr_ratio
        );
        assert!(
            (nan_res.snr_ratio - clean_res.snr_ratio).abs() < 2.0,
            "isolated NaN should not drastically distort SNR (clean={}, nan={})",
            clean_res.snr_ratio,
            nan_res.snr_ratio
        );
    }

    #[test]
    fn detect_chirp_return_rejects_infinity_in_non_chirp_frame() {
        let mut stereo = [0.0f32; 240];
        stereo[0] = f32::INFINITY;
        stereo[1] = f32::INFINITY;
        // Alternating +/-0.2 produces >12 zero crossings without any chirp.
        for i in 1..120 {
            let v = if (i / 3) % 2 == 0 { 0.2 } else { -0.2 };
            stereo[i * 2] = v;
            stereo[i * 2 + 1] = v;
        }
        assert!(
            !LatencySonar::detect_chirp_return(&stereo),
            "+Inf sample must not cause false-positive chirp detection"
        );
    }

    #[test]
    fn estimate_chirp_lag_mono_survives_finite_f32_max_spike() {
        let mut chirp_stereo = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut chirp_stereo);
        let mut mono = vec![0.0f32; 400];
        // Finite extreme right before the chirp previously overflowed `s * s` to +Inf
        // and poisoned the sliding energy accumulator until the next 256-sample resync.
        mono[5] = f32::MAX;
        let expected_lag = 140usize;
        for i in 0..120 {
            mono[expected_lag + i] = chirp_stereo[i * 2];
        }
        let est = LatencySonar::estimate_chirp_lag_mono(&mono, 48_000, 0.5)
            .expect("clean chirp after f32::MAX spike must still be detected");
        assert!(
            est.lag_samples.abs_diff(expected_lag) <= 1,
            "expected lag ~{expected_lag}, got {}",
            est.lag_samples
        );
    }

    #[test]
    fn estimate_chirp_lag_mono_no_blind_spot_immediately_after_spike_exits_window() {
        let mut chirp_stereo = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut chirp_stereo);
        let mut mono = vec![0.0f32; 300];
        // Spike at index 0 exits the 120-sample window at lag == 1; chirp at lag == 2
        // previously fell into the f32 catastrophic-cancellation blind spot until lag 256.
        mono[0] = f32::MAX;
        let expected_lag = 2usize;
        for i in 0..120 {
            mono[expected_lag + i] = chirp_stereo[i * 2];
        }
        let est = LatencySonar::estimate_chirp_lag_mono(&mono, 48_000, 0.5)
            .expect("chirp immediately after spike exit must be detected");
        assert!(
            est.lag_samples.abs_diff(expected_lag) <= 1,
            "expected lag ~{expected_lag}, got {}",
            est.lag_samples
        );
    }

    #[test]
    fn estimate_chirp_lag_stereo_survives_f32_max_spike() {
        let mut chirp_stereo = [0.0f32; 240];
        LatencySonar::inject_chirp(&mut chirp_stereo);
        let mut stereo = vec![0.0f32; 800];
        // Both channels at f32::MAX previously overflowed (L + R) * 0.5 to +Inf.
        stereo[0] = f32::MAX;
        stereo[1] = f32::MAX;
        let expected_lag = 140usize;
        stereo[expected_lag * 2..expected_lag * 2 + 240].copy_from_slice(&chirp_stereo);
        let est = LatencySonar::estimate_chirp_lag_stereo(&stereo, 48_000, 0.5)
            .expect("clean stereo chirp after f32::MAX spike must still be detected");
        assert!(
            est.lag_samples.abs_diff(expected_lag) <= 1,
            "expected lag ~{expected_lag}, got {}",
            est.lag_samples
        );
    }

    #[test]
    fn bauer_crossfeed_clears_state_after_full_ramp_down() {
        let mut filter = BauerCrossfeedFilter::new();
        // Populate delay lines and LP state with 384+ enabled frames of loud signal.
        let mut loud = vec![0.8f32; 400 * 2];
        filter.process_with_enable(&mut loud, true);

        // Ramp down with 384+ disabled frames so wet_mix hits exact 0.0 inside the loop.
        let mut ramp_down = vec![0.8f32; 400 * 2];
        filter.process_with_enable(&mut ramp_down, false);

        // Call bypassed once more (would skip cleanup if guarded by `wet_mix > 0.0`).
        let mut bypassed = vec![0.0f32; 16 * 2];
        filter.process_with_enable(&mut bypassed, false);

        // Re-enable with silence: stale delay/LP energy must be completely cleared.
        let mut silence = vec![0.0f32; 16 * 2];
        filter.process_with_enable(&mut silence, true);
        for (i, &s) in silence.iter().enumerate() {
            assert!(
                s.abs() < 1.0e-20,
                "stale crossfeed energy leaked at sample {i}: {s}"
            );
        }
    }

    #[test]
    fn stereo_biquad_avx2_odd_tail_sanitization_parity() {
        for &(bad, expected) in &[
            (f32::NAN, 0.0f32),
            (f32::INFINITY, 0.0f32),
            (f32::NEG_INFINITY, 0.0f32),
            (2.0e6f32, 1.0e6f32),
        ] {
            let mut bq = StereoBiquad::passthrough();
            bq.set_peaking_eq(1000.0, 1.0, 6.0);
            // Settle into steady-state fast path (slewing = false, wet_mix = 1.0).
            let mut warmup = vec![0.0f32; 1024 * 2];
            bq.process_stereo_in_place(&mut warmup);

            // Odd length >= 17 hits the AVX2+FMA fast path on x86_64.
            let mut buf = vec![0.0f32; 17];
            buf[16] = bad;
            bq.process_stereo_in_place(&mut buf);
            assert_eq!(
                buf[16].to_bits(),
                expected.to_bits(),
                "StereoBiquad odd tail mismatch for input {bad}"
            );
        }
    }

    #[test]
    fn studio_equalizer_avx2_odd_tail_sanitization_parity() {
        for &(bad, expected) in &[
            (f32::NAN, 0.0f32),
            (f32::INFINITY, 0.0f32),
            (f32::NEG_INFINITY, 0.0f32),
            (2.0e6f32, 1.0e6f32),
        ] {
            let mut eq = StudioEqualizer::new();
            eq.update_if_changed(30, 30, 30);
            // Settle all 3 bands into the fused steady-state fast path.
            let mut warmup = vec![0.0f32; 1024 * 2];
            eq.process(&mut warmup);

            // Odd length >= 9 hits the AVX2+FMA fused 3-band fast path on x86_64.
            let mut buf = vec![0.0f32; 9];
            buf[8] = bad;
            eq.process(&mut buf);
            assert_eq!(
                buf[8].to_bits(),
                expected.to_bits(),
                "StudioEqualizer odd tail mismatch for input {bad}"
            );
        }
    }

    #[test]
    fn mic_pickup_mode_auto_adapts_floor_and_opens_for_quiet_speech() {
        let mut gate = MicRumbleAndNoiseGate::new();
        // 1. Quiet room (~ -68 dBFS = 0.0004) for 1.5s so floor settles low.
        let mut quiet = vec![0.0f32; 240];
        for _ in 0..600 {
            for (i, ch) in quiet.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let v = 0.0004 * ((i as f32 * 0.13).sin());
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(
                &mut quiet,
                MicPickupMode::Auto,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                Some(0.05),
            );
        }
        assert!(
            gate.current_noise_floor() < 0.0007,
            "quiet room floor should adapt down, got {}",
            gate.current_noise_floor()
        );

        // Quiet far-field speech (-52 dBFS = 0.0025 at 300 Hz) must open the gate and get gentle AGC.
        let mut speech = vec![0.0f32; 240];
        let mut peak_out = 0.0f32;
        let mut phase = 0.0f32;
        let phase_inc = std::f32::consts::TAU * 300.0 / 48_000.0;
        for _ in 0..200 {
            for ch in speech.as_chunks_mut::<2>().0 {
                let v = 0.0025 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(
                &mut speech,
                MicPickupMode::Auto,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                Some(0.90),
            );
            for &x in &speech {
                peak_out = peak_out.max(x.abs());
            }
        }
        assert!(
            peak_out > 0.003,
            "Auto mode should pass & gently boost -52 dBFS quiet speech, got peak={peak_out}"
        );
        assert!(
            gate.current_agc_gain() > 1.2,
            "Auto mode should apply gentle speech AGC, got {}",
            gate.current_agc_gain()
        );

        // 2. Active speech with high VAD must not drag noise floor upward; low-VAD ambient noise must.
        let floor_after_speech = gate.current_noise_floor();
        assert!(
            floor_after_speech < 0.001,
            "high-VAD speech must not raise noise floor, got {floor_after_speech}"
        );
        let mut noisy = vec![0.0f32; 240];
        for _ in 0..800 {
            for (i, ch) in noisy.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let v = 0.005 * ((i as f32 * 0.37).sin());
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(
                &mut noisy,
                MicPickupMode::Auto,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                Some(0.05),
            );
        }
        assert!(
            gate.current_noise_floor() > 0.0025,
            "low-VAD ambient noise should raise adaptive floor, got {}",
            gate.current_noise_floor()
        );
    }

    #[test]
    fn mic_pickup_mode_close_respects_manual_threshold_without_agc() {
        let phase_inc = std::f32::consts::TAU * 400.0 / 48_000.0;

        // Threshold -55 dBFS should pass a -50 dBFS (0.00316) tone cleanly with unity AGC.
        let mut gate_low = MicRumbleAndNoiseGate::new();
        let mut buf = vec![0.0f32; 240];
        let mut phase = 0.0f32;
        let mut peak_low = 0.0f32;
        for _ in 0..80 {
            for ch in buf.as_chunks_mut::<2>().0 {
                let v = 0.00316 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate_low.process_with_config(&mut buf, MicPickupMode::Close, -55, None);
            peak_low = buf.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        }
        assert!(peak_low > 0.0025, "Close -55 dB should pass -50 dBFS tone, got {peak_low}");
        assert!((gate_low.current_agc_gain() - 1.0).abs() < 1e-4);

        // Threshold -35 dBFS should strongly gate the same -50 dBFS tone.
        let mut gate_high = MicRumbleAndNoiseGate::new();
        phase = 0.0;
        let mut peak_high = 0.0f32;
        for _ in 0..80 {
            for ch in buf.as_chunks_mut::<2>().0 {
                let v = 0.00316 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate_high.process_with_config(&mut buf, MicPickupMode::Close, -35, None);
            peak_high = buf.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        }
        assert!(peak_high < 0.0008, "Close -35 dB should strongly gate -50 dBFS tone, got {peak_high}");
    }

    #[test]
    fn mic_pickup_mode_far_boosts_quiet_speech_and_freezes_agc_in_silence() {
        let mut gate = MicRumbleAndNoiseGate::new();
        let phase_inc = std::f32::consts::TAU * 350.0 / 48_000.0;
        let mut phase = 0.0f32;
        let mut buf = vec![0.0f32; 240];
        for _ in 0..240 {
            for ch in buf.as_chunks_mut::<2>().0 {
                let v = 0.0025 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(&mut buf, MicPickupMode::Far, -45, Some(0.9));
        }
        let gain_during_speech = gate.current_agc_gain();
        assert!(
            gain_during_speech > 1.5 && gain_during_speech <= 5.63,
            "Far mode should boost quiet speech up to +15 dB, got {gain_during_speech}"
        );

        // Now feed silence with low VAD: AGC must not ramp up into noise.
        for _ in 0..200 {
            buf.fill(0.0001);
            gate.process_with_config(&mut buf, MicPickupMode::Far, -45, Some(0.05));
        }
        assert!(
            gate.current_agc_gain() <= gain_during_speech + 1e-3,
            "Far mode AGC must freeze/decay during silence, not boost noise ({} -> {})",
            gain_during_speech,
            gate.current_agc_gain()
        );
    }

    #[test]
    fn mic_pickup_mode_raw_bypasses_gate_and_agc_but_keeps_rumble_hpf() {
        let mut gate = MicRumbleAndNoiseGate::new();
        let phase_inc = std::f32::consts::TAU * 400.0 / 48_000.0;
        let mut phase = 0.0f32;
        let mut buf = vec![0.0f32; 240];
        let mut peak_400 = 0.0f32;
        for _ in 0..40 {
            for ch in buf.as_chunks_mut::<2>().0 {
                let v = 0.00125 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(&mut buf, MicPickupMode::Raw, -30, Some(0.0));
            peak_400 = buf.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        }
        assert!(peak_400 > 0.0009, "Raw mode must not gate -58 dBFS 400 Hz tone, got {peak_400}");
        assert!((gate.current_agc_gain() - 1.0).abs() < 1e-5);

        // DC / sub-20 Hz rumble should still be attenuated by 80 Hz HPF.
        for _ in 0..80 {
            buf.fill(0.5);
            gate.process_with_config(&mut buf, MicPickupMode::Raw, -30, Some(0.0));
        }
        let dc_residual = buf.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(dc_residual < 0.01, "Raw mode should keep 80 Hz HPF for DC/rumble, got {dc_residual}");
    }

    #[test]
    fn mic_pickup_mode_sanitizes_nan_and_inf_without_poisoning() {
        for mode in [MicPickupMode::Auto, MicPickupMode::Close, MicPickupMode::Far, MicPickupMode::Raw] {
            let mut gate = MicRumbleAndNoiseGate::new();
            let mut bad = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5, -0.5, f32::NAN];
            gate.process_with_config(&mut bad, mode, -45, Some(0.8));
            assert!(bad.iter().all(|x| x.is_finite()), "mode {mode:?} emitted non-finite output");
            assert!(gate.current_noise_floor().is_finite());
            assert!(gate.current_agc_gain().is_finite());
        }
    }

    #[test]
    fn mic_pickup_mode_auto_without_rnnoise_does_not_saturate_floor_on_speech() {
        let mut gate = MicRumbleAndNoiseGate::new();
        let phase_inc = std::f32::consts::TAU * 300.0 / 48_000.0;
        let mut phase = 0.0f32;
        let mut buf = vec![0.0f32; 240];
        // Continuous normal speech (~ -16.5 dBFS = 0.15) for 1 second with vad_prob = None.
        for _ in 0..400 {
            for ch in buf.as_chunks_mut::<2>().0 {
                let v = 0.15 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(&mut buf, MicPickupMode::Auto, -45, None);
        }
        assert!(
            gate.current_noise_floor() <= 0.0015,
            "continuous speech without RNNoise must not drag adaptive floor up, got {}",
            gate.current_noise_floor()
        );
    }

    #[test]
    fn mic_pickup_mode_far_preserves_headroom_above_1_5_for_downstream_limiter() {
        let mut gate = MicRumbleAndNoiseGate::new();
        let phase_inc = std::f32::consts::TAU * 350.0 / 48_000.0;
        let mut phase = 0.0f32;
        let mut buf = vec![0.0f32; 240];
        // Build Far AGC gain on quiet speech.
        for _ in 0..300 {
            for ch in buf.as_chunks_mut::<2>().0 {
                let v = 0.004 * phase.sin();
                phase += phase_inc;
                ch[0] = v;
                ch[1] = v;
            }
            gate.process_with_config(&mut buf, MicPickupMode::Far, -45, Some(0.9));
        }
        assert!(gate.current_agc_gain() > 3.5);
        // Sudden loud peak (0.5) must NOT be pre-clipped at 1.5 before TruePeakLimiter.
        buf.fill(0.5);
        gate.process_gate_and_agc(&mut buf, MicPickupMode::Far, -45, Some(0.9));
        assert!(
            buf[0] > 1.6,
            "sudden peak under Far AGC should pass >1.6 to downstream limiter, got {}",
            buf[0]
        );
    }

    #[test]
    fn mic_pickup_mode_switches_ramp_smoothly_without_step_click() {
        let mut gate = MicRumbleAndNoiseGate::new();
        let mut buf = vec![0.005f32; 240];
        for _ in 0..300 {
            buf.fill(0.005);
            gate.process_gate_and_agc(&mut buf, MicPickupMode::Far, -45, Some(0.9));
        }
        let gain_before = gate.current_agc_gain();
        assert!(gain_before > 3.0);
        // Switch Far -> Close: first sample must ramp smoothly, not snap straight to 1.0.
        let mut single = [0.005f32, 0.005f32];
        gate.process_gate_and_agc(&mut single, MicPickupMode::Close, -60, None);
        assert!(
            gate.current_agc_gain() > 2.5 && gate.current_agc_gain() < gain_before,
            "Far -> Close must slew smoothly, got {} (was {})",
            gate.current_agc_gain(),
            gain_before
        );
    }

    #[test]
    fn stereo_filters_sanitize_trailing_odd_non_finite_sample() {
        let mut cf = BauerCrossfeedFilter::new();
        let mut odd = vec![0.1f32; 21];
        odd[20] = f32::NAN;
        cf.process_with_enable(&mut odd, true);
        assert!(odd[20].is_finite() && odd[20] == 0.0);
        // Steady-state path (>= 8 frames)
        cf.wet_mix = 1.0;
        odd[20] = f32::INFINITY;
        cf.process_with_enable(&mut odd, true);
        assert!(odd[20].is_finite() && odd[20] == 0.0);

        let mut nm = NightModeCompressor::new();
        let mut odd_nm = vec![0.2f32; 21];
        odd_nm[20] = f32::NEG_INFINITY;
        nm.process_in_place(&mut odd_nm);
        assert!(odd_nm[20].is_finite() && odd_nm[20] == 0.0);

        let mut gate = MicRumbleAndNoiseGate::new();
        let mut odd_hp = vec![0.1f32; 5];
        odd_hp[4] = f32::NAN;
        gate.process_highpass_only(&mut odd_hp);
        assert!(odd_hp[4].is_finite() && odd_hp[4] == 0.0);

        let mut odd_gate = vec![0.1f32; 5];
        odd_gate[4] = f32::INFINITY;
        gate.process_gate_and_agc(&mut odd_gate, MicPickupMode::Auto, -45, None);
        assert!(odd_gate[4].is_finite() && odd_gate[4] == 0.0);

        let mut odd_frozen = vec![0.1f32; 5];
        odd_frozen[4] = f32::NAN;
        gate.apply_frozen_gain(&mut odd_frozen);
        assert!(odd_frozen[4].is_finite() && odd_frozen[4] == 0.0);

        // Raw ramp path (after non-unity last_total_gain from Auto above)
        let mut odd_raw = vec![0.1f32; 5];
        odd_raw[4] = f32::NAN;
        gate.process_gate_and_agc(&mut odd_raw, MicPickupMode::Raw, -45, None);
        assert!(odd_raw[4].is_finite() && odd_raw[4] == 0.0);

        // Short odd buffers (< 8 frames) deterministically exercise scalar paths on AVX2 hosts.
        let mut odd_cf_scalar = vec![0.1f32; 5];
        odd_cf_scalar[4] = f32::NAN;
        cf.wet_mix = 1.0;
        cf.process_with_enable(&mut odd_cf_scalar, true);
        assert!(odd_cf_scalar[4].is_finite() && odd_cf_scalar[4] == 0.0);

        let mut odd_nm_scalar = vec![0.2f32; 5];
        odd_nm_scalar[4] = f32::INFINITY;
        nm.process_in_place(&mut odd_nm_scalar);
        assert!(odd_nm_scalar[4].is_finite() && odd_nm_scalar[4] == 0.0);

        // NightModeCompressor disabled ramp-down path.
        nm.gain_env = 0.5;
        let mut odd_nm_ramp = vec![0.2f32; 5];
        odd_nm_ramp[4] = f32::NAN;
        nm.process_with_enable(&mut odd_nm_ramp, false);
        assert!(odd_nm_ramp[4].is_finite() && odd_nm_ramp[4] == 0.0);

        // StereoBiquad ramp/slew path.
        let mut bq = StereoBiquad::passthrough();
        bq.set_peaking_eq(1000.0, 1.0, 6.0);
        let mut odd_eq_slew = vec![0.1f32; 5];
        odd_eq_slew[4] = f32::NEG_INFINITY;
        bq.process_stereo_in_place(&mut odd_eq_slew);
        assert!(odd_eq_slew[4].is_finite() && odd_eq_slew[4] == 0.0);
    }

    #[test]
    fn test_mic_input_gain_db_to_linear_and_apply() {
        assert_eq!(MIC_INPUT_GAIN_MIN_DB, 0);
        assert_eq!(MIC_INPUT_GAIN_MAX_DB, 24);
        assert_eq!(MIC_INPUT_GAIN_DEFAULT_DB, 0);

        // Exact 1.0 at <= 0 dB and clamped at 24 dB.
        assert_eq!(mic_input_gain_db_to_linear(0).to_bits(), 1.0f32.to_bits());
        assert_eq!(mic_input_gain_db_to_linear(-12).to_bits(), 1.0f32.to_bits());
        let g6 = mic_input_gain_db_to_linear(6);
        let g12 = mic_input_gain_db_to_linear(12);
        let g24 = mic_input_gain_db_to_linear(24);
        assert!((g6 - 10.0f32.powf(6.0 / 20.0)).abs() < 1e-6);
        assert!((g12 - 10.0f32.powf(12.0 / 20.0)).abs() < 1e-5);
        assert!((g24 - 10.0f32.powf(24.0 / 20.0)).abs() < 1e-5);
        assert_eq!(
            mic_input_gain_db_to_linear(100).to_bits(),
            mic_input_gain_db_to_linear(24).to_bits()
        );

        // 0 dB / negative is bit-exact no-op (even preserving -0.0 and NaN bit patterns).
        let orig = [-0.0f32, 0.125, -0.25, f32::from_bits(0x7fc0_1234)];
        let mut buf0 = orig;
        apply_mic_input_gain_in_place(&mut buf0, 0);
        for (a, b) in buf0.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        let mut buf_neg = orig;
        apply_mic_input_gain_in_place(&mut buf_neg, -6);
        for (a, b) in buf_neg.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }

        // +6 / +12 / +24 dB scaling.
        let mut b6 = [0.05f32, -0.05f32];
        apply_mic_input_gain_in_place(&mut b6, 6);
        assert!((b6[0] - 0.05 * g6).abs() < 1e-6);
        assert!((b6[1] + 0.05 * g6).abs() < 1e-6);

        let mut b12 = [0.05f32, -0.05f32];
        apply_mic_input_gain_in_place(&mut b12, 12);
        assert!((b12[0] - 0.05 * g12).abs() < 1e-5);
        assert!((b12[1] + 0.05 * g12).abs() < 1e-5);

        let mut b24 = [0.05f32, -0.05f32];
        apply_mic_input_gain_in_place(&mut b24, 24);
        assert!((b24[0] - 0.05 * g24).abs() < 1e-4);
        assert!((b24[1] + 0.05 * g24).abs() < 1e-4);

        // Out-of-range gain clamps to 24 dB, non-finite sanitizes to 0.0, rail clamps to [-16.0, 16.0].
        let mut bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0, -2.0];
        apply_mic_input_gain_in_place(&mut bad, 60);
        assert_eq!(bad[0], 0.0);
        assert_eq!(bad[1], 0.0);
        assert_eq!(bad[2], 0.0);
        assert_eq!(bad[3], 16.0);
        assert_eq!(bad[4], -16.0);
    }

    #[test]
    fn test_mic_input_gain_smoother_snap_to_db_avoids_stale_ramp() {
        let mut sm = MicInputGainSmoother::new();
        let mut warm = [0.02f32; 480];
        sm.apply_in_place(&mut warm, 24);
        assert!(sm.current_gain() > 15.0);

        // Hard session reset after lowering boost to 0 dB while idle: immediate bit-exact bypass.
        sm.snap_to_db(0);
        assert_eq!(sm.current_gain(), 1.0);
        let orig = [-0.25f32, 0.5, -0.125, 0.75];
        let mut buf = orig;
        sm.apply_in_place(&mut buf, 0);
        for (a, b) in buf.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }

        // Hard session reset when boost stays at +24 dB: starts at +24 dB with zero attenuation ramp.
        sm.snap_to_db(24);
        let expected = mic_input_gain_db_to_linear(24);
        assert_eq!(sm.current_gain(), expected);
        let mut s2 = [0.05f32, -0.05];
        sm.apply_in_place(&mut s2, 24);
        assert!((s2[0] - 0.05 * expected).abs() < 1e-5);
    }

    #[test]
    fn test_mic_input_gain_smoother_ramps_without_step_click() {
        // 1. Unity bypass (0 dB and negative) is bit-exact no-op.
        let mut smoother = MicInputGainSmoother::new();
        assert_eq!(smoother.current_gain(), 1.0);
        let orig = [-0.0f32, 0.2, -0.35, f32::from_bits(0x7fc0_1234)];
        let mut buf = orig;
        smoother.apply_in_place(&mut buf, 0);
        for (a, b) in buf.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        smoother.apply_in_place(&mut buf, -6);
        for (a, b) in buf.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }

        // 2. Step 0 -> +18 dB on a continuous 440 Hz sine across consecutive 120-frame subframes.
        const SR: f32 = 48_000.0;
        const FRAMES_PER_SF: usize = 120;
        let make_sine = |start_frame: usize| -> [f32; FRAMES_PER_SF * 2] {
            let mut out = [0.0f32; FRAMES_PER_SF * 2];
            for i in 0..FRAMES_PER_SF {
                let phase = 2.0 * core::f32::consts::PI * 440.0 * ((start_frame + i) as f32) / SR;
                let s = 0.05 * phase.sin();
                out[i * 2] = s;
                out[i * 2 + 1] = s;
            }
            out
        };

        // Baseline unsmoothed jump at subframe boundary.
        let sf0_raw = make_sine(0);
        let mut sf1_unsmoothed = make_sine(FRAMES_PER_SF);
        apply_mic_input_gain_in_place(&mut sf1_unsmoothed, 18);
        let unsmoothed_boundary_delta = (sf1_unsmoothed[0] - sf0_raw[(FRAMES_PER_SF - 1) * 2]).abs();

        // Smoothed ramp across subframes 1..=3 (240 frames = 5 ms to reach +18 dB).
        let mut sf0_smooth = make_sine(0);
        smoother.apply_in_place(&mut sf0_smooth, 0);
        let mut sf1_smooth = make_sine(FRAMES_PER_SF);
        smoother.apply_in_place(&mut sf1_smooth, 18);
        let smoothed_boundary_delta =
            (sf1_smooth[0] - sf0_smooth[(FRAMES_PER_SF - 1) * 2]).abs();
        assert!(
            smoothed_boundary_delta < unsmoothed_boundary_delta * 0.25,
            "smoothed 0->+18 dB boundary delta must avoid step click (smooth={smoothed_boundary_delta:.5}, raw={unsmoothed_boundary_delta:.5})"
        );
        // After 120 frames, we should be roughly halfway between 1.0 and +18 dB.
        let target18 = mic_input_gain_db_to_linear(18);
        assert!(smoother.current_gain() > 1.0 && smoother.current_gain() < target18);

        // After 240 frames total, smoother reaches exact +18 dB target.
        let mut sf2_smooth = make_sine(FRAMES_PER_SF * 2);
        smoother.apply_in_place(&mut sf2_smooth, 18);
        assert!((smoother.current_gain() - target18).abs() < 1e-4);

        // 3. Ramping back down +18 dB -> 0 dB settles smoothly back to exact unity.
        let mut sf3 = make_sine(FRAMES_PER_SF * 3);
        let mut sf4 = make_sine(FRAMES_PER_SF * 4);
        smoother.apply_in_place(&mut sf3, 0);
        assert!(smoother.current_gain() > 1.0 && smoother.current_gain() < target18);
        smoother.apply_in_place(&mut sf4, 0);
        assert!((smoother.current_gain() - 1.0).abs() <= 1e-6);

        // 4. Non-finite samples sanitize to 0.0 and clamp to [-16.0, 16.0].
        let mut bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 20.0, -20.0];
        smoother.apply_in_place(&mut bad, 24);
        assert_eq!(bad[0], 0.0);
        assert_eq!(bad[1], 0.0);
        assert_eq!(bad[2], 0.0);
        assert_eq!(bad[3], 16.0);
        assert_eq!(bad[4], -16.0);
    }

    #[test]
    fn mic_input_gain_smoother_mid_ramp_reversal_never_stalls() {
        let mut smoother = MicInputGainSmoother::new();
        // Ramp 0 dB -> +20 dB for 211 frames (~8.9 dB), then retarget to +19 dB.
        let mut part1 = vec![0.1f32; 211 * 2];
        smoother.apply_in_place(&mut part1, 20);
        let mut part2 = vec![0.1f32; 480 * 2];
        smoother.apply_in_place(&mut part2, 19);
        let expected = mic_input_gain_db_to_linear(19);
        assert!(
            (smoother.current_gain() - expected).abs() <= 1e-5,
            "reversal must converge to {expected}, got {}",
            smoother.current_gain()
        );
    }
}


#[cfg(kani)]
mod kani_mic_gain_proofs {
    use super::*;

    #[kani::proof]
    fn kani_mic_input_gain_smoother_unity_noop_and_bounds() {
        // Verify LUT monotonicity and bounds across all i8 inputs.
        let db_a: i8 = kani::any();
        let db_b: i8 = kani::any();
        let ga = mic_input_gain_db_to_linear(db_a);
        let gb = mic_input_gain_db_to_linear(db_b);
        assert!(ga.is_finite() && ga >= 1.0 && ga <= 16.0);
        if db_a <= db_b {
            assert!(ga <= gb);
        }

        // Case A: target <= 0 dB at unity is bit-exact no-op (even for -0.0 and NaN).
        let mut smoother = MicInputGainSmoother::new();
        let s0 = f32::from_bits(kani::any());
        let s1 = f32::from_bits(kani::any());
        let mut buf = [s0, s1];
        let db_noop: i8 = kani::any();
        kani::assume(db_noop <= 0);
        smoother.apply_in_place(&mut buf, db_noop);
        assert!(buf[0].to_bits() == s0.to_bits());
        assert!(buf[1].to_bits() == s1.to_bits());
        assert!(smoother.current_gain() == 1.0);

        // Case B: active ramp across ANY target_gain_db: i8 stays finite and clamped.
        let cur: f32 = kani::any();
        let tgt: f32 = kani::any();
        let db_any: i8 = kani::any();
        kani::assume(cur.is_finite() && cur > 1.0 + MicInputGainSmoother::UNITY_EPS && cur <= 16.0);
        kani::assume(tgt.is_finite() && tgt >= 1.0 && tgt <= 16.0);
        smoother.current_gain = cur;
        smoother.target_gain = tgt;
        smoother.step = (tgt - cur) / MicInputGainSmoother::RAMP_FRAMES;

        let mut buf2 = [s0, s1];
        smoother.apply_in_place(&mut buf2, db_any);
        assert!(buf2[0].is_finite() && buf2[0] >= -16.0 && buf2[0] <= 16.0);
        assert!(buf2[1].is_finite() && buf2[1] >= -16.0 && buf2[1] <= 16.0);
        assert!(smoother.current_gain().is_finite());
        assert!(smoother.current_gain() >= 1.0 && smoother.current_gain() <= 16.0);
    }
}
