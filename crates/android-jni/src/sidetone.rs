use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, AtomicUsize, Ordering};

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

    /// Process `input` into `out` without touching the internal `ring`.
    ///
    /// Used by real-time TX paths that push directly into `SharedSidetoneQueue`
    /// so each subframe avoids redundant `push_drop_oldest` writes into an unused ring.
    pub fn process_frame_into(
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
        n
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
        let n = self.process_frame_into(input, out, cfg, muted);
        if !cfg.is_active() || muted {
            self.ring.clear();
        } else {
            self.ring.push_drop_oldest(&out[..n]);
        }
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


/// Power-of-two backing storage for [`SharedSidetoneQueue`].
/// Logical fill is strictly capped to [`SIDETONE_MAX_SAMPLES`] (960 = 10 ms @ 48 kHz).
const SHARED_RING_SLOTS: usize = 1024;
const SHARED_RING_MASK: usize = SHARED_RING_SLOTS - 1;

/// Lock-free single-producer / single-consumer (SPSC) stereo `f32` ring buffer
/// connecting the Phone Mic TX thread (`party_tx.rs`) to the lazy shared-mode
/// Android AAudio sidetone output callback.
///
/// Zero allocations, zero mutexes, and strictly bounded to `<10 ms` latency.
pub struct SharedSidetoneQueue {
    buf: UnsafeCell<[f32; SHARED_RING_SLOTS]>,
    write_pos: AtomicUsize,
    read_pos: AtomicUsize,
    clear_requested: AtomicBool,
}

// SAFETY: Enforced by strict SPSC usage: only the Phone Mic TX thread calls
// `push_stereo`, and only the single AAudio output callback thread calls
// `pop_into_zero_filled`. Atomic `Acquire`/`Release` indices prevent data races.
unsafe impl Send for SharedSidetoneQueue {}
unsafe impl Sync for SharedSidetoneQueue {}

impl SharedSidetoneQueue {
    pub const fn new() -> Self {
        Self {
            buf: UnsafeCell::new([0.0; SHARED_RING_SLOTS]),
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
            clear_requested: AtomicBool::new(false),
        }
    }

    /// Ask the consumer callback to discard any queued samples immediately.
    #[inline]
    pub fn request_clear(&self) {
        self.clear_requested.store(true, Ordering::Release);
    }

    /// Push stereo-aligned finite samples without blocking or touching `read_pos`.
    /// When the queue is already at the `10 ms` cap (`SIDETONE_MAX_SAMPLES`),
    /// excess tail samples are dropped rather than allowing latency to grow.
    #[inline]
    pub fn push_stereo(&self, samples: &[f32]) -> usize {
        let even_len = samples.len() & !1;
        if even_len == 0 {
            return 0;
        }
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        let free = SIDETONE_MAX_SAMPLES.saturating_sub(used) & !1;
        let to_write = even_len.min(free);
        if to_write == 0 {
            return 0;
        }
        // SAFETY: SPSC contract guarantees the consumer will not read slots in
        // `[w, w + to_write)` until `write_pos` is published with `Release`.
        // Use raw element pointers rather than `&mut *self.buf.get()` so we
        // never materialize a whole-array mutable reference that aliases the
        // consumer thread's concurrent reads.
        let base = self.buf.get() as *mut f32;
        let mut idx = w & SHARED_RING_MASK;
        for &s in &samples[..to_write] {
            unsafe {
                base.add(idx).write(if s.is_finite() { s } else { 0.0 });
            }
            idx = (idx + 1) & SHARED_RING_MASK;
        }
        self.write_pos.store(w.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// Pop up to `out.len()` stereo-aligned samples, zero-filling the remainder
    /// so the AAudio output callback never emits stale samples or clicks.
    #[inline]
    pub fn pop_into_zero_filled(&self, out: &mut [f32]) -> usize {
        if self.clear_requested.swap(false, Ordering::AcqRel) {
            let w = self.write_pos.load(Ordering::Acquire);
            self.read_pos.store(w, Ordering::Release);
            out.fill(0.0);
            return 0;
        }
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);
        let to_read = (out.len().min(avail)) & !1;
        if to_read > 0 {
            // SAFETY: SPSC contract guarantees the producer will not overwrite
            // slots in `[r, r + to_read)` until `read_pos` advances with `Release`.
            // Use raw element pointers rather than `&*self.buf.get()` so we
            // never materialize a whole-array shared reference that aliases the
            // producer thread's concurrent writes.
            let base = self.buf.get() as *const f32;
            let mut idx = r & SHARED_RING_MASK;
            for dst in out.iter_mut().take(to_read) {
                *dst = unsafe { base.add(idx).read() };
                idx = (idx + 1) & SHARED_RING_MASK;
            }
            self.read_pos.store(r.wrapping_add(to_read), Ordering::Release);
        }
        if to_read < out.len() {
            out[to_read..].fill(0.0);
        }
        to_read
    }

    /// Approximate queued sample count (for tests / diagnostics).
    #[inline]
    pub fn len(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r).min(SIDETONE_MAX_SAMPLES)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for SharedSidetoneQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Lazy shared-mode Android AAudio output stream for `<10 ms` local phone-mic
/// sidetone monitoring. Uses `AAUDIO_SHARING_MODE_SHARED` so it mixes cleanly
/// with `ClientEngine` playback when both are active and still works standalone
/// when only Phone Mic is running.
#[cfg(target_os = "android")]
pub struct SidetoneOutputStream {
    stream: *mut android_aaudio_sidetone::AAudioStream,
    ctx_ptr: *mut android_aaudio_sidetone::SidetoneCallbackCtx,
}

#[cfg(target_os = "android")]
// SAFETY: `SidetoneOutputStream` owns both the AAudio handle and its boxed
// callback context exclusively and closes the stream before freeing the box.
unsafe impl Send for SidetoneOutputStream {}

#[cfg(target_os = "android")]
impl SidetoneOutputStream {
    pub fn open(queue: std::sync::Arc<SharedSidetoneQueue>) -> Option<Self> {
        android_aaudio_sidetone::open_stream(queue).map(|(stream, ctx_ptr)| Self { stream, ctx_ptr })
    }

    #[inline]
    pub fn needs_reopen(&self) -> bool {
        // SAFETY: `ctx_ptr` remains valid until `Drop` closes `stream` first.
        unsafe { (*self.ctx_ptr).disconnected.load(Ordering::Acquire) }
    }
}

#[cfg(target_os = "android")]
impl Drop for SidetoneOutputStream {
    fn drop(&mut self) {
        // SAFETY: Stop and close the AAudio stream BEFORE freeing `ctx_ptr` so
        // no in-flight audio or error callback can dereference freed memory.
        unsafe {
            android_aaudio_sidetone::close_stream(self.stream, self.ctx_ptr);
        }
    }
}

#[cfg(target_os = "android")]
mod android_aaudio_sidetone {
    use super::{SharedSidetoneQueue, GLOBAL_SIDETONE_CONFIG, SIDETONE_MAX_FRAMES};
    use core::ffi::c_void;
    use std::cell::UnsafeCell;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::Arc;

    #[repr(C)]
    pub(super) struct AAudioStreamBuilder(c_void);
    #[repr(C)]
    pub(super) struct AAudioStream(c_void);

    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_FORMAT_PCM_I16: i32 = 1;
    const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;
    const SIDETONE_SAMPLE_RATE: i32 = 48_000;

    type DataCallback = extern "C" fn(*mut AAudioStream, *mut c_void, *mut c_void, i32) -> i32;
    type ErrorCallback = extern "C" fn(*mut AAudioStream, *mut c_void, i32);

    #[link(name = "aaudio")]
    extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> i32;
        fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, dir: i32);
        fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, rate: i32);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channels: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: i32);
        fn AAudioStreamBuilder_setBufferCapacityInFrames(
            builder: *mut AAudioStreamBuilder,
            num_frames: i32,
        );
        fn AAudioStreamBuilder_setDataCallback(
            builder: *mut AAudioStreamBuilder,
            callback: DataCallback,
            user_data: *mut c_void,
        );
        fn AAudioStreamBuilder_setErrorCallback(
            builder: *mut AAudioStreamBuilder,
            callback: ErrorCallback,
            user_data: *mut c_void,
        );
        fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> i32;
        fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> i32;
        fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFormat(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFramesPerBurst(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_setBufferSizeInFrames(stream: *mut AAudioStream, num_frames: i32) -> i32;
        fn AAudioStream_requestStart(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_requestStop(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_close(stream: *mut AAudioStream) -> i32;
    }

    pub(super) struct SidetoneCallbackCtx {
        queue: Arc<SharedSidetoneQueue>,
        actual_format: AtomicI32,
        actual_channels: AtomicI32,
        pub(super) disconnected: AtomicBool,
        scratch: UnsafeCell<[f32; 512]>,
    }

    extern "C" fn sidetone_data_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> i32 {
        if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
            return AAUDIO_CALLBACK_RESULT_CONTINUE;
        }
        // SAFETY: `user_data` points to `SidetoneCallbackCtx` alive until stream close.
        unsafe {
            let ctx = &*(user_data as *const SidetoneCallbackCtx);
            let frames = num_frames as usize;
            let format = ctx.actual_format.load(Ordering::Acquire);
            let channels = ctx.actual_channels.load(Ordering::Acquire);

            // Fail-safe lockout: never output mic samples if headset is removed or disabled.
            if !GLOBAL_SIDETONE_CONFIG.is_active() {
                ctx.queue.request_clear();
                match (format, channels) {
                    (AAUDIO_FORMAT_PCM_FLOAT, 2) => {
                        core::slice::from_raw_parts_mut(audio_data as *mut f32, frames * 2).fill(0.0);
                    }
                    (AAUDIO_FORMAT_PCM_FLOAT, 1) => {
                        core::slice::from_raw_parts_mut(audio_data as *mut f32, frames).fill(0.0);
                    }
                    (AAUDIO_FORMAT_PCM_I16, 2) => {
                        core::slice::from_raw_parts_mut(audio_data as *mut i16, frames * 2).fill(0);
                    }
                    (AAUDIO_FORMAT_PCM_I16, 1) => {
                        core::slice::from_raw_parts_mut(audio_data as *mut i16, frames).fill(0);
                    }
                    _ => {}
                }
                return AAUDIO_CALLBACK_RESULT_CONTINUE;
            }

            const CHUNK_FRAMES: usize = 256;
            match (format, channels) {
                (AAUDIO_FORMAT_PCM_FLOAT, 2) => {
                    let out = core::slice::from_raw_parts_mut(audio_data as *mut f32, frames * 2);
                    ctx.queue.pop_into_zero_filled(out);
                }
                (AAUDIO_FORMAT_PCM_FLOAT, 1) => {
                    let out = core::slice::from_raw_parts_mut(audio_data as *mut f32, frames);
                    let scratch = &mut *ctx.scratch.get();
                    for dst in out.chunks_mut(CHUNK_FRAMES) {
                        let src = &mut scratch[..dst.len() * 2];
                        ctx.queue.pop_into_zero_filled(src);
                        for (i, d) in dst.iter_mut().enumerate() {
                            *d = 0.5 * (src[i * 2] + src[i * 2 + 1]);
                        }
                    }
                }
                (AAUDIO_FORMAT_PCM_I16, 2) => {
                    let out = core::slice::from_raw_parts_mut(audio_data as *mut i16, frames * 2);
                    let scratch = &mut *ctx.scratch.get();
                    for dst in out.chunks_mut(CHUNK_FRAMES * 2) {
                        let src = &mut scratch[..dst.len()];
                        ctx.queue.pop_into_zero_filled(src);
                        for (d, &s) in dst.iter_mut().zip(src.iter()) {
                            let scaled = (s.clamp(-1.0, 1.0) * 32_767.0).round();
                            *d = scaled.clamp(-32_768.0, 32_767.0) as i16;
                        }
                    }
                }
                (AAUDIO_FORMAT_PCM_I16, 1) => {
                    let out = core::slice::from_raw_parts_mut(audio_data as *mut i16, frames);
                    let scratch = &mut *ctx.scratch.get();
                    for dst in out.chunks_mut(CHUNK_FRAMES) {
                        let src = &mut scratch[..dst.len() * 2];
                        ctx.queue.pop_into_zero_filled(src);
                        for (i, d) in dst.iter_mut().enumerate() {
                            let mono = 0.5 * (src[i * 2] + src[i * 2 + 1]);
                            let scaled = (mono.clamp(-1.0, 1.0) * 32_767.0).round();
                            *d = scaled.clamp(-32_768.0, 32_767.0) as i16;
                        }
                    }
                }
                _ => {}
            }
        }
        AAUDIO_CALLBACK_RESULT_CONTINUE
    }

    extern "C" fn sidetone_error_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        _error: i32,
    ) {
        if !user_data.is_null() {
            // SAFETY: `user_data` remains valid until stream close.
            unsafe {
                let ctx = &*(user_data as *const SidetoneCallbackCtx);
                ctx.disconnected.store(true, Ordering::Release);
            }
        }
    }

    fn try_open_format(
        queue: Arc<SharedSidetoneQueue>,
        requested_format: i32,
    ) -> Option<(*mut AAudioStream, *mut SidetoneCallbackCtx)> {
        let ctx_ptr = Box::into_raw(Box::new(SidetoneCallbackCtx {
            queue,
            actual_format: AtomicI32::new(requested_format),
            actual_channels: AtomicI32::new(2),
            disconnected: AtomicBool::new(false),
            scratch: UnsafeCell::new([0.0; 512]),
        }));
        unsafe {
            let mut builder: *mut AAudioStreamBuilder = core::ptr::null_mut();
            if AAudio_createStreamBuilder(&mut builder) != 0 || builder.is_null() {
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }
            AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_OUTPUT);
            AAudioStreamBuilder_setPerformanceMode(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
            AAudioStreamBuilder_setSharingMode(builder, AAUDIO_SHARING_MODE_SHARED);
            AAudioStreamBuilder_setSampleRate(builder, SIDETONE_SAMPLE_RATE);
            AAudioStreamBuilder_setChannelCount(builder, 2);
            AAudioStreamBuilder_setFormat(builder, requested_format);
            AAudioStreamBuilder_setBufferCapacityInFrames(builder, SIDETONE_MAX_FRAMES as i32);
            AAudioStreamBuilder_setDataCallback(
                builder,
                sidetone_data_callback,
                ctx_ptr as *mut c_void,
            );
            AAudioStreamBuilder_setErrorCallback(
                builder,
                sidetone_error_callback,
                ctx_ptr as *mut c_void,
            );

            let mut stream: *mut AAudioStream = core::ptr::null_mut();
            let res = AAudioStreamBuilder_openStream(builder, &mut stream);
            AAudioStreamBuilder_delete(builder);
            if res != 0 || stream.is_null() {
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }

            let actual_rate = AAudioStream_getSampleRate(stream);
            let actual_format = AAudioStream_getFormat(stream);
            let actual_channels = AAudioStream_getChannelCount(stream);
            if actual_rate != SIDETONE_SAMPLE_RATE
                || !matches!(actual_format, AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I16)
                || !matches!(actual_channels, 1 | 2)
            {
                AAudioStream_close(stream);
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }
            (*ctx_ptr).actual_format.store(actual_format, Ordering::Release);
            (*ctx_ptr).actual_channels.store(actual_channels, Ordering::Release);

            let burst = AAudioStream_getFramesPerBurst(stream).max(64);
            let target_buf = burst.saturating_mul(2).min(SIDETONE_MAX_FRAMES as i32);
            let _ = AAudioStream_setBufferSizeInFrames(stream, target_buf);

            if AAudioStream_requestStart(stream) != 0 {
                AAudioStream_close(stream);
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }
            Some((stream, ctx_ptr))
        }
    }

    pub(super) fn open_stream(
        queue: Arc<SharedSidetoneQueue>,
    ) -> Option<(*mut AAudioStream, *mut SidetoneCallbackCtx)> {
        try_open_format(Arc::clone(&queue), AAUDIO_FORMAT_PCM_FLOAT)
            .or_else(|| try_open_format(queue, AAUDIO_FORMAT_PCM_I16))
    }

    pub(super) unsafe fn close_stream(
        stream: *mut AAudioStream,
        ctx_ptr: *mut SidetoneCallbackCtx,
    ) {
        if !stream.is_null() {
            AAudioStream_requestStop(stream);
            AAudioStream_close(stream);
        }
        if !ctx_ptr.is_null() {
            let _ = Box::from_raw(ctx_ptr);
        }
    }
}


/// Off-RT lifecycle controller for [`SidetoneOutputStream`] on Android.
///
/// The Phone Mic TX thread calls `set_active(bool)` (lock-free atomic fast-path
/// when the state is unchanged). A dedicated background thread performs all
/// blocking AAudio binder IPC (`openStream`, `requestStart`, `requestStop`,
/// `close`) with a `2 s` retry backoff on open failures and clears the queue
/// before reopening on disconnect.
#[cfg(target_os = "android")]
pub struct SidetoneOutputController {
    desired_active: std::sync::Arc<AtomicBool>,
    state: std::sync::Arc<(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "android")]
impl SidetoneOutputController {
    pub fn spawn(queue: std::sync::Arc<SharedSidetoneQueue>) -> Self {
        let desired_active = std::sync::Arc::new(AtomicBool::new(false));
        let state = std::sync::Arc::new((
            std::sync::Mutex::new((false, false)), // (desired, stop)
            std::sync::Condvar::new(),
        ));
        let state_bg = std::sync::Arc::clone(&state);
        let worker = std::thread::Builder::new()
            .name("as-ultra-sidetone-ctl".into())
            .spawn(move || {
                let mut stream: Option<SidetoneOutputStream> = None;
                let mut last_open_attempt: Option<std::time::Instant> = None;
                let (lock, cvar) = &*state_bg;
                loop {
                    let (want, stop) = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if guard.1 {
                                break *guard;
                            }
                            let needs_reopen =
                                stream.as_ref().is_some_and(SidetoneOutputStream::needs_reopen);
                            let retry_ready = last_open_attempt.is_none_or(|t| {
                                t.elapsed() >= std::time::Duration::from_secs(2)
                            });
                            let need_action = (guard.0
                                && (needs_reopen || (stream.is_none() && retry_ready)))
                                || (!guard.0 && stream.is_some());
                            if need_action {
                                break *guard;
                            }
                            let timeout = if guard.0 && stream.is_none() {
                                last_open_attempt
                                    .map(|t| {
                                        std::time::Duration::from_secs(2)
                                            .saturating_sub(t.elapsed())
                                            .max(std::time::Duration::from_millis(20))
                                    })
                                    .unwrap_or(std::time::Duration::from_millis(250))
                            } else if guard.0 || stream.is_some() {
                                std::time::Duration::from_millis(250)
                            } else {
                                std::time::Duration::from_secs(60)
                            };
                            guard = cvar
                                .wait_timeout(guard, timeout)
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                        }
                    };
                    if stop {
                        queue.request_clear();
                        stream = None;
                        break;
                    }
                    if want {
                        if stream
                            .as_ref()
                            .is_some_and(SidetoneOutputStream::needs_reopen)
                        {
                            queue.request_clear();
                            stream = None;
                        }
                        if stream.is_none()
                            && last_open_attempt.is_none_or(|t| {
                                t.elapsed() >= std::time::Duration::from_secs(2)
                            })
                        {
                            last_open_attempt = Some(std::time::Instant::now());
                            stream = SidetoneOutputStream::open(std::sync::Arc::clone(&queue));
                        }
                    } else {
                        if stream.is_some() {
                            queue.request_clear();
                            stream = None;
                        }
                        last_open_attempt = None;
                    }
                }
            })
            .ok();
        Self {
            desired_active,
            state,
            worker,
        }
    }

    /// Lock-free on steady state; notifies the control thread only on edges.
    #[inline]
    pub fn set_active(&self, active: bool) {
        if self.desired_active.swap(active, Ordering::AcqRel) == active {
            return;
        }
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.try_lock() {
            guard.0 = active;
            cvar.notify_one();
        } else {
            // Roll back only if no concurrent caller superseded `desired_active`.
            let _ = self.desired_active.compare_exchange(
                active,
                !active,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

#[cfg(target_os = "android")]
impl Drop for SidetoneOutputController {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = false;
            guard.1 = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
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

    #[test]
    fn shared_sidetone_queue_bounds_latency_and_preserves_stereo() {
        let q = SharedSidetoneQueue::new();
        assert!(q.is_empty());
        // Push an odd slice larger than SIDETONE_MAX_SAMPLES; capped cleanly & stereo-aligned.
        let mut big = vec![0.0f32; SIDETONE_MAX_SAMPLES + 5];
        for i in (0..big.len() - 1).step_by(2) {
            big[i] = 0.25;
            big[i + 1] = -0.25;
        }
        let last = big.len() - 1;
        big[last] = 0.99;
        let pushed = q.push_stereo(&big);
        assert_eq!(pushed, SIDETONE_MAX_SAMPLES);
        assert_eq!(q.len(), SIDETONE_MAX_SAMPLES);

        let mut out = [9.0f32; 6];
        assert_eq!(q.pop_into_zero_filled(&mut out), 6);
        assert_eq!(out, [0.25, -0.25, 0.25, -0.25, 0.25, -0.25]);

        // Clearing drops all pending samples and zero-fills output immediately.
        q.request_clear();
        let mut cleared = [1.0f32; 4];
        assert_eq!(q.pop_into_zero_filled(&mut cleared), 0);
        assert_eq!(cleared, [0.0; 4]);
        assert!(q.is_empty());
    }

    #[test]
    fn shared_sidetone_queue_sanitizes_non_finite_and_zero_fills_underrun() {
        let q = SharedSidetoneQueue::new();
        assert_eq!(q.push_stereo(&[f32::NAN, f32::INFINITY]), 2);
        let mut out = [1.0f32; 4];
        assert_eq!(q.pop_into_zero_filled(&mut out), 2);
        assert_eq!(out, [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn shared_sidetone_queue_clear_discards_samples_pushed_before_clear() {
        let q = SharedSidetoneQueue::new();
        assert_eq!(q.push_stereo(&[0.5, -0.5, 0.25, -0.25]), 4);
        q.request_clear();
        let mut out = [9.0f32; 4];
        assert_eq!(q.pop_into_zero_filled(&mut out), 0);
        assert_eq!(out, [0.0; 4]);
        // Subsequent pushes after clear are delivered cleanly.
        assert_eq!(q.push_stereo(&[0.125, -0.125]), 2);
        assert_eq!(q.pop_into_zero_filled(&mut out), 2);
        assert_eq!(out, [0.125, -0.125, 0.0, 0.0]);
    }

    #[test]
    fn shared_sidetone_queue_spsc_concurrent_push_pop_and_clear() {
        use std::sync::Arc;
        let q = Arc::new(SharedSidetoneQueue::new());
        let prod_q = Arc::clone(&q);
        let prod = std::thread::spawn(move || {
            let chunk = [0.25f32, -0.25, 0.5, -0.5, 0.125, -0.125, 0.75, -0.75];
            for i in 0..16 {
                let _ = prod_q.push_stereo(&chunk);
                if i == 7 {
                    prod_q.request_clear();
                }
                std::thread::yield_now();
            }
        });
        let cons = std::thread::spawn(move || {
            let mut out = [0.0f32; 8];
            for _ in 0..16 {
                let n = q.pop_into_zero_filled(&mut out);
                assert_eq!(n % 2, 0);
                assert!(out.iter().all(|s| s.is_finite()));
                std::thread::yield_now();
            }
        });
        prod.join().unwrap();
        cons.join().unwrap();
    }
}
