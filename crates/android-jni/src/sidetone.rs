use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, Ordering};

/// Maximum buffered sidetone latency at 48 kHz: 480 stereo frames = 10.0 ms.
pub const SIDETONE_MAX_FRAMES: usize = 480;
/// Maximum buffered stereo interleaved `f32` samples (`480 * 2`).
pub const SIDETONE_MAX_SAMPLES: usize = SIDETONE_MAX_FRAMES * 2;
/// Hard ceiling after soft-clipping to prevent DAC overload / ear fatigue.
pub const SIDETONE_SOFT_CLIP_LIMIT: f32 = 0.98;
/// Default sidetone gain percentage (used when enabled).
pub const SIDETONE_DEFAULT_GAIN_PCT: u8 = 50;
/// Single-pole per-sample gain smoothing coefficient (~1 ms time constant @ 48 kHz).
const GAIN_SMOOTH_ALPHA: f32 = 0.02;

/// Lock-free runtime configuration for local phone-side mic sidetone.
///
/// Defaults to `enabled = false` and `headset_connected = false` so live
/// microphone audio can NEVER play out of the phone loudspeaker (acoustic
/// feedback / howl lockout).
pub struct SidetoneConfig {
    pub enabled: AtomicBool,
    pub gain_pct: AtomicU8,
    pub headset_connected: AtomicBool,
    /// Single-word atomic snapshot: bit 8 = enabled, bit 9 = headset_connected,
    /// bits 0..=7 = clamped gain_pct (0..=100). Prevents torn reads on ARM64.
    packed: AtomicU16,
}

impl SidetoneConfig {
    const ENABLED_BIT: u16 = 1 << 8;
    const HEADSET_BIT: u16 = 1 << 9;

    #[inline]
    const fn pack(enabled: bool, gain_pct: u8, headset_connected: bool) -> u16 {
        let g = if gain_pct > 100 { 100 } else { gain_pct } as u16;
        let e = if enabled { Self::ENABLED_BIT } else { 0 };
        let h = if headset_connected { Self::HEADSET_BIT } else { 0 };
        g | e | h
    }

    pub const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            gain_pct: AtomicU8::new(SIDETONE_DEFAULT_GAIN_PCT),
            headset_connected: AtomicBool::new(false),
            packed: AtomicU16::new(Self::pack(false, SIDETONE_DEFAULT_GAIN_PCT, false)),
        }
    }

    #[inline]
    pub fn update(&self, enabled: bool, gain_pct: u8, headset_connected: bool) {
        let clamped = gain_pct.min(100);
        self.packed
            .store(Self::pack(enabled, clamped, headset_connected), Ordering::Release);
        self.gain_pct.store(clamped, Ordering::Relaxed);
        self.headset_connected
            .store(headset_connected, Ordering::Relaxed);
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        let word = self.packed.load(Ordering::Acquire);
        (word & (Self::ENABLED_BIT | Self::HEADSET_BIT)) == (Self::ENABLED_BIT | Self::HEADSET_BIT)
    }

    #[inline]
    pub fn gain_linear(&self) -> f32 {
        let pct = ((self.packed.load(Ordering::Acquire) & 0x00FF) as u8).min(100);
        (pct as f32) / 100.0
    }
}

impl Default for SidetoneConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide sidetone configuration shared between JNI and the RT mic loop.
pub static GLOBAL_SIDETONE_CONFIG: SidetoneConfig = SidetoneConfig::new();

/// Host-testable helper invoked by JNI `nativeSetMicSidetoneConfig`.
#[inline]
pub fn android_set_mic_sidetone_config(enabled: bool, gain_pct: u8, headset_connected: bool) {
    GLOBAL_SIDETONE_CONFIG.update(enabled, gain_pct, headset_connected);
}

/// Sanitize a sample against `NaN` / `±Inf` and apply smooth soft-clipping
/// bounded strictly to `[-SIDETONE_SOFT_CLIP_LIMIT, SIDETONE_SOFT_CLIP_LIMIT]`.
#[inline]
pub fn sanitize_and_soft_clip(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    let shaped = sample / (1.0 + sample.abs());
    shaped.clamp(-SIDETONE_SOFT_CLIP_LIMIT, SIDETONE_SOFT_CLIP_LIMIT)
}

/// Zero-allocation bounded `<10 ms` drop-oldest ring buffer (`<= 480` stereo frames).
///
/// When a push would exceed `SIDETONE_MAX_SAMPLES`, the oldest samples are
/// dropped so sidetone latency stays strictly bounded under 10 ms instead of
/// accumulating backlog.
pub struct SidetoneRing {
    buf: [f32; SIDETONE_MAX_SAMPLES],
    head: usize, // read index
    len: usize,  // valid samples in [0..=SIDETONE_MAX_SAMPLES]
}

impl SidetoneRing {
    pub const fn new() -> Self {
        Self {
            buf: [0.0; SIDETONE_MAX_SAMPLES],
            head: 0,
            len: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        SIDETONE_MAX_SAMPLES
    }

    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Push interleaved stereo samples, dropping the oldest samples if full.
    /// Always operates on whole stereo frames (even sample counts) so L/R phase
    /// can never shift by one sample if a caller passes an odd-length slice.
    pub fn push_drop_oldest(&mut self, samples: &[f32]) {
        let even_len = samples.len() & !1;
        if even_len == 0 {
            return;
        }
        let samples = &samples[..even_len];
        // If input alone is larger than the entire ring, keep only the tail.
        let src = if samples.len() >= SIDETONE_MAX_SAMPLES {
            self.head = 0;
            self.len = 0;
            &samples[samples.len() - SIDETONE_MAX_SAMPLES..]
        } else {
            samples
        };

        let overflow = (self.len + src.len()).saturating_sub(SIDETONE_MAX_SAMPLES);
        if overflow > 0 {
            let drop_even = (overflow + 1) & !1;
            let drop_clamped = drop_even.min(self.len);
            self.head = (self.head + drop_clamped) % SIDETONE_MAX_SAMPLES;
            self.len -= drop_clamped;
        }

        let mut tail = (self.head + self.len) % SIDETONE_MAX_SAMPLES;
        for &s in src {
            self.buf[tail] = if s.is_finite() { s } else { 0.0 };
            tail += 1;
            if tail == SIDETONE_MAX_SAMPLES {
                tail = 0;
            }
        }
        self.len += src.len();
    }

    /// Pop up to `out.len()` stereo-aligned samples into `out`, returning the count read.
    pub fn pop_into(&mut self, out: &mut [f32]) -> usize {
        let count = out.len().min(self.len) & !1;
        for dst in out.iter_mut().take(count) {
            *dst = self.buf[self.head];
            self.head += 1;
            if self.head == SIDETONE_MAX_SAMPLES {
                self.head = 0;
            }
        }
        self.len -= count;
        count
    }
}

impl Default for SidetoneRing {
    fn default() -> Self {
        Self::new()
    }
}

/// Zero-allocation RT sidetone DSP processor with zipper-free gain smoothing,
/// soft-clipping, NaN/Inf sanitization, immediate mute/feedback-guard silence,
/// and a bounded `<10 ms` drop-oldest ring buffer.
pub struct SidetoneProcessor {
    smoothed_gain: f32,
    ring: SidetoneRing,
}

impl SidetoneProcessor {
    pub const fn new() -> Self {
        Self {
            smoothed_gain: 0.0,
            ring: SidetoneRing::new(),
        }
    }

    #[inline]
    pub fn smoothed_gain(&self) -> f32 {
        self.smoothed_gain
    }

    #[inline]
    pub fn buffered_samples(&self) -> usize {
        self.ring.len()
    }

    #[inline]
    pub fn ring_capacity(&self) -> usize {
        self.ring.capacity()
    }

    /// Process `input` into `out` and enqueue into the bounded `<10 ms` ring.
    ///
    /// Immediately outputs silence and clears any buffered audio when
    /// `!cfg.is_active()` (disabled or no headset connected) or `muted`.
    pub fn process_frame(
        &mut self,
        input: &[f32],
        out: &mut [f32],
        cfg: &SidetoneConfig,
        muted: bool,
    ) -> usize {
        let n = input.len().min(out.len());
        if !cfg.is_active() || muted {
            out[..n].fill(0.0);
            self.smoothed_gain = 0.0;
            self.ring.clear();
            return n;
        }

        let target_gain = cfg.gain_linear();
        let pairs = n / 2;
        for frame in 0..pairs {
            let idx = frame * 2;
            self.smoothed_gain += GAIN_SMOOTH_ALPHA * (target_gain - self.smoothed_gain);
            let l = if input[idx].is_finite() { input[idx] } else { 0.0 };
            let r = if input[idx + 1].is_finite() { input[idx + 1] } else { 0.0 };
            out[idx] = sanitize_and_soft_clip(l * self.smoothed_gain);
            out[idx + 1] = sanitize_and_soft_clip(r * self.smoothed_gain);
        }
        if n % 2 == 1 {
            self.smoothed_gain += GAIN_SMOOTH_ALPHA * (target_gain - self.smoothed_gain);
            let tail = if input[n - 1].is_finite() {
                input[n - 1]
            } else {
                0.0
            };
            out[n - 1] = sanitize_and_soft_clip(tail * self.smoothed_gain);
        }
        self.ring.push_drop_oldest(&out[..n]);
        n
    }

    /// Drain buffered sidetone samples (up to `out.len()`), zero-filling the
    /// remainder so an AAudio output callback never reads stale data.
    pub fn drain_into(&mut self, out: &mut [f32]) -> usize {
        let read = self.ring.pop_into(out);
        if read < out.len() {
            out[read..].fill(0.0);
        }
        read
    }

    #[inline]
    pub fn reset(&mut self) {
        self.smoothed_gain = 0.0;
        self.ring.clear();
    }
}

impl Default for SidetoneProcessor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod stereo_ramp_tests {
    use super::*;

    #[test]
    fn test_sidetone_gain_ramp_preserves_stereo_lr_symmetry() {
        let cfg = SidetoneConfig::new();
        cfg.update(true, 100, true);
        let mut proc = SidetoneProcessor::new();
        let input = [0.5f32; 48];
        let mut out = [0.0f32; 48];
        let written = proc.process_frame(&input, &mut out, &cfg, false);
        assert_eq!(written, 48);
        for frame in 0..24 {
            assert_eq!(
                out[frame * 2],
                out[frame * 2 + 1],
                "L and R must receive identical smoothed gain on stereo frame {frame}"
            );
        }
        assert!(out[46] > out[0], "gain should ramp upward across frames");
    }

    #[test]
    fn push_drop_oldest_preserves_stereo_lr_alignment_on_odd_slice() {
        let mut ring = SidetoneRing::new();
        // Fill ring with (L=1.0, R=-1.0) pairs, then push an odd-length slice.
        let mut odd = vec![0.0f32; SIDETONE_MAX_SAMPLES + 3];
        for i in (0..odd.len() - 1).step_by(2) {
            odd[i] = 0.25;
            odd[i + 1] = -0.25;
        }
        odd[SIDETONE_MAX_SAMPLES + 2] = 0.99; // trailing unpaired sample
        ring.push_drop_oldest(&odd);
        assert_eq!(ring.len() % 2, 0);
        let mut out = [0.0f32; 4];
        let n = ring.pop_into(&mut out);
        assert_eq!(n, 4);
        assert!((out[0] - 0.25).abs() < 1e-6 && (out[1] + 0.25).abs() < 1e-6);
    }

    #[test]
    fn pop_into_odd_slice_preserves_stereo_lr_alignment() {
        let mut ring = SidetoneRing::new();
        ring.push_drop_oldest(&[0.1, -0.1, 0.2, -0.2, 0.3, -0.3]);
        let mut odd_out = [0.0f32; 3];
        let popped = ring.pop_into(&mut odd_out);
        assert_eq!(popped, 2, "odd output buffer must pop an even stereo-aligned count");
        assert_eq!(&odd_out[..2], &[0.1, -0.1]);
        let mut rest = [0.0f32; 4];
        assert_eq!(ring.pop_into(&mut rest), 4);
        assert_eq!(rest, [0.2, -0.2, 0.3, -0.3]);
    }
}
