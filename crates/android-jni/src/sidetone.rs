use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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
}

impl SidetoneConfig {
    pub const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            gain_pct: AtomicU8::new(SIDETONE_DEFAULT_GAIN_PCT),
            headset_connected: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn update(&self, enabled: bool, gain_pct: u8, headset_connected: bool) {
        self.gain_pct.store(gain_pct.min(100), Ordering::Relaxed);
        self.headset_connected
            .store(headset_connected, Ordering::Relaxed);
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && self.headset_connected.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn gain_linear(&self) -> f32 {
        let pct = self.gain_pct.load(Ordering::Relaxed).min(100);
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
    pub fn push_drop_oldest(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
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
            self.head = (self.head + overflow) % SIDETONE_MAX_SAMPLES;
            self.len -= overflow;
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

    /// Pop up to `out.len()` samples into `out`, returning the count read.
    pub fn pop_into(&mut self, out: &mut [f32]) -> usize {
        let count = out.len().min(self.len);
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
        for (src, dst) in input[..n].iter().zip(out[..n].iter_mut()) {
            self.smoothed_gain += GAIN_SMOOTH_ALPHA * (target_gain - self.smoothed_gain);
            let clean = if src.is_finite() { *src } else { 0.0 };
            *dst = sanitize_and_soft_clip(clean * self.smoothed_gain);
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
