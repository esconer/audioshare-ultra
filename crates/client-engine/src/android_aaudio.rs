use super::*;
use core::ffi::c_void;

#[repr(C)]
pub struct AAudioStreamBuilder(c_void);
#[repr(C)]
pub struct AAudioStream(c_void);

const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
const AAUDIO_DIRECTION_INPUT: i32 = 1;
const AAUDIO_FORMAT_PCM_I16: i32 = 1;
const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
const AAUDIO_UNSPECIFIED: i32 = 0;
const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 0;
const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
const AAUDIO_PERFORMANCE_MODE_NONE: i32 = 10;
const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
const AAUDIO_USAGE_MEDIA: i32 = 1;
const AAUDIO_CONTENT_TYPE_MUSIC: i32 = 2;
const AAUDIO_SPATIALIZATION_BEHAVIOR_AUTO: i32 = 1;
const AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER: i32 = 2;
const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;

#[derive(Clone, Copy)]
struct AAudioProfile {
    sharing_mode: i32,
    performance_mode: i32,
    usage: i32,
    content_type: i32,
    spatialization_behavior: i32,
}

/// Raw path: exclusive MMAP first with MEDIA/MUSIC attributes for full
/// hardware media-volume loudness, and spatialization explicitly disabled.
/// Using GAME/SONIFICATION routed onto OEM low-gain UI/notification curves
/// (~6 dB quieter than music apps at 100% volume).
const RAW_PROFILE: AAudioProfile = AAudioProfile {
    sharing_mode: AAUDIO_SHARING_MODE_EXCLUSIVE,
    performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
    usage: AAUDIO_USAGE_MEDIA,
    content_type: AAUDIO_CONTENT_TYPE_MUSIC,
    spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER,
};

const RAW_SHARED_PROFILE: AAudioProfile = AAudioProfile {
    sharing_mode: AAUDIO_SHARING_MODE_SHARED,
    performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
    usage: AAUDIO_USAGE_MEDIA,
    content_type: AAUDIO_CONTENT_TYPE_MUSIC,
    spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER,
};

/// Dolby/system-effects path: the shared mixer is mandatory because
/// exclusive MMAP streams cannot be processed by AudioFlinger effects.
/// `PERFORMANCE_MODE_NONE` selects the normal mixer where OEM Dolby,
/// Dirac, and system equalizers live; the low-latency shared profile is
/// only a fallback for devices that reject `NONE`.
const DOLBY_PROFILE: AAudioProfile = AAudioProfile {
    sharing_mode: AAUDIO_SHARING_MODE_SHARED,
    performance_mode: AAUDIO_PERFORMANCE_MODE_NONE,
    usage: AAUDIO_USAGE_MEDIA,
    content_type: AAUDIO_CONTENT_TYPE_MUSIC,
    spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_AUTO,
};

const DOLBY_LOW_LATENCY_PROFILE: AAudioProfile = AAudioProfile {
    sharing_mode: AAUDIO_SHARING_MODE_SHARED,
    performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
    usage: AAUDIO_USAGE_MEDIA,
    content_type: AAUDIO_CONTENT_TYPE_MUSIC,
    spatialization_behavior: AAUDIO_SPATIALIZATION_BEHAVIOR_AUTO,
};

type SetI32Fn = unsafe extern "C" fn(*mut AAudioStreamBuilder, i32);
type SetBoolFn = unsafe extern "C" fn(*mut AAudioStreamBuilder, bool);

static AAUDIO_LIB_HANDLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Resolve an AAudio builder setter by name. Usage, content type, and
/// spatialization were added after the API 26 AAudio base, so a missing
/// symbol must degrade gracefully instead of blocking the stream open.
#[inline]
unsafe fn aaudio_builder_symbol(name: &[u8]) -> Option<*mut c_void> {
    let handle = *AAUDIO_LIB_HANDLE.get_or_init(|| {
        libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW) as usize
    });
    if handle == 0 {
        return None;
    }
    let sym = libc::dlsym(handle as *mut c_void, name.as_ptr() as *const libc::c_char);
    if sym.is_null() {
        None
    } else {
        Some(sym)
    }
}

#[inline]
unsafe fn apply_aaudio_profile(builder: *mut AAudioStreamBuilder, profile: AAudioProfile) {
    if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setUsage\0") {
        let f: SetI32Fn = core::mem::transmute(sym);
        f(builder, profile.usage);
    }
    if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setContentType\0") {
        let f: SetI32Fn = core::mem::transmute(sym);
        f(builder, profile.content_type);
    }
    if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setSpatializationBehavior\0")
    {
        let f: SetI32Fn = core::mem::transmute(sym);
        f(builder, profile.spatialization_behavior);
    }
    if let Some(sym) = aaudio_builder_symbol(b"AAudioStreamBuilder_setIsContentSpatialized\0") {
        let f: SetBoolFn = core::mem::transmute(sym);
        // The engine always supplies plain stereo PCM, never Ambisonic or
        // object audio. The behavior above decides whether the platform
        // spatializer is allowed to process it.
        f(builder, false);
    }
}

#[repr(C)]
struct APerformanceHintManager(c_void);
#[repr(C)]
struct APerformanceHintSession(c_void);

type AdpfGetManagerFn = unsafe extern "C" fn() -> *mut APerformanceHintManager;
type AdpfCreateSessionFn = unsafe extern "C" fn(
    *mut APerformanceHintManager,
    *const i32,
    usize,
    i64,
) -> *mut APerformanceHintSession;
type AdpfUpdateTargetFn = unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> i32;
type AdpfReportActualFn = unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> i32;
type AdpfCloseSessionFn = unsafe extern "C" fn(*mut APerformanceHintSession);

struct AdpfSymbols {
    get_manager: AdpfGetManagerFn,
    create_session: AdpfCreateSessionFn,
    update_target: AdpfUpdateTargetFn,
    report_actual: AdpfReportActualFn,
    close_session: AdpfCloseSessionFn,
}

static ADPF_SYMBOLS: std::sync::OnceLock<Option<AdpfSymbols>> = std::sync::OnceLock::new();

/// Resolve Android API 33+ ADPF (`<android/performance_hint.h>`) symbols from
/// `libandroid.so` via `dlsym` once per process. Returns `None` cleanly on older
/// Android releases without introducing any link-time dependency.
#[inline]
fn adpf_symbols() -> Option<&'static AdpfSymbols> {
    ADPF_SYMBOLS
        .get_or_init(|| unsafe {
            let handle = libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW);
            if handle.is_null() {
                return None;
            }
            let get_manager = libc::dlsym(handle, c"APerformanceHint_getManager".as_ptr());
            let create_session = libc::dlsym(handle, c"APerformanceHint_createSession".as_ptr());
            let update_target =
                libc::dlsym(handle, c"APerformanceHint_updateTargetWorkDuration".as_ptr());
            let report_actual =
                libc::dlsym(handle, c"APerformanceHint_reportActualWorkDuration".as_ptr());
            let close_session = libc::dlsym(handle, c"APerformanceHint_closeSession".as_ptr());
            if get_manager.is_null()
                || create_session.is_null()
                || update_target.is_null()
                || report_actual.is_null()
                || close_session.is_null()
            {
                return None;
            }
            Some(AdpfSymbols {
                get_manager: core::mem::transmute(get_manager),
                create_session: core::mem::transmute(create_session),
                update_target: core::mem::transmute(update_target),
                report_actual: core::mem::transmute(report_actual),
                close_session: core::mem::transmute(close_session),
            })
        })
        .as_ref()
}

/// RAII wrapper around an Android API 33+ `APerformanceHintSession`.
/// Never invoked inside the AAudio RT callback itself (binder IPC must stay
/// on the control/RX management path).
pub struct AdpfHintSession {
    session: *mut APerformanceHintSession,
    syms: &'static AdpfSymbols,
}

unsafe impl Send for AdpfHintSession {}

impl AdpfHintSession {
    /// Create a hint session covering `tids` with `initial_target_duration_ns`.
    /// Returns `None` on Android API < 33, invalid TIDs/durations, or when the
    /// HAL declines to create a session.
    pub fn create(tids: &[i32], initial_target_duration_ns: i64) -> Option<Self> {
        if tids.is_empty() || initial_target_duration_ns <= 0 {
            return None;
        }
        let syms = adpf_symbols()?;
        unsafe {
            let mgr = (syms.get_manager)();
            if mgr.is_null() {
                return None;
            }
            let session = (syms.create_session)(
                mgr,
                tids.as_ptr(),
                tids.len(),
                initial_target_duration_ns,
            );
            if session.is_null() {
                return None;
            }
            Some(Self { session, syms })
        }
    }

    #[inline]
    pub fn update_target_work_duration(&self, target_duration_ns: i64) -> bool {
        if target_duration_ns <= 0 {
            return false;
        }
        unsafe { (self.syms.update_target)(self.session, target_duration_ns) == 0 }
    }

    #[inline]
    pub fn report_actual_work_duration(&self, actual_duration_ns: i64) -> bool {
        if actual_duration_ns <= 0 {
            return false;
        }
        unsafe { (self.syms.report_actual)(self.session, actual_duration_ns) == 0 }
    }
}

impl Drop for AdpfHintSession {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe {
                (self.syms.close_session)(self.session);
            }
            self.session = core::ptr::null_mut();
        }
    }
}

type AAudioDataCallback = extern "C" fn(
    stream: *mut AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> i32;

type AAudioErrorCallback =
    extern "C" fn(stream: *mut AAudioStream, user_data: *mut c_void, error: i32);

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
        callback: AAudioDataCallback,
        user_data: *mut c_void,
    );
    fn AAudioStreamBuilder_setErrorCallback(
        builder: *mut AAudioStreamBuilder,
        callback: AAudioErrorCallback,
        user_data: *mut c_void,
    );
    fn AAudioStreamBuilder_openStream(
        builder: *mut AAudioStreamBuilder,
        stream: *mut *mut AAudioStream,
    ) -> i32;
    fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> i32;
    fn AAudioStream_getFramesPerBurst(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getFormat(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getBufferCapacityInFrames(stream: *mut AAudioStream) -> i32;
    // API 26 base getters used by the diagnostics report. Unlike the API
    // 36 mmap probe below these are safe to link directly.
    fn AAudioStream_getSharingMode(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getPerformanceMode(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getBufferSizeInFrames(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getXRunCount(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_setBufferSizeInFrames(stream: *mut AAudioStream, num_frames: i32) -> i32;
    fn AAudioStream_getFramesWritten(stream: *mut AAudioStream) -> i64;
    fn AAudioStream_getTimestamp(
        stream: *mut AAudioStream,
        clockid: i32,
        frame_position: *mut i64,
        time_nanoseconds: *mut i64,
    ) -> i32;
    fn AAudioStream_requestStart(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_requestStop(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_close(stream: *mut AAudioStream) -> i32;
}

#[repr(align(64))]
struct CachePadded<T>(T);

struct CallbackContext {
    fifo: Arc<BurstDecouplerRing>,
    // The AAudio data callback and the RX/error threads share this
    // context. A `&mut CallbackContext` in the callback would alias the
    // `&CallbackContext` used by `needs_reopen()`/the error callback, so
    // the RNG state is atomic and every access uses a shared reference.
    // Each cross-thread or frequently-mutated atomic sits on its own
    // 64-byte cache line to prevent false sharing on ARM big.LITTLE.
    dither_rng: CachePadded<AtomicU32>,
    disconnected: CachePadded<AtomicBool>,
    /// Incremented whenever `pop_exact_or_dither` returns `false` (partial
    /// or empty ring read) so the RX loop can arm a fade-in and widen the
    /// jitter cushion instead of letting silent underruns click.
    ring_underruns: CachePadded<AtomicU32>,
    /// Kernel TID of the AAudio output callback thread, captured once on the
    /// first callback so ADPF hint sessions can pin/boost the RT callback
    /// thread on big cores without ongoing syscall overhead.
    callback_tid: CachePadded<AtomicI32>,
    /// Monotonic lock-free count of completed/entered AAudio output callbacks.
    /// Polled by `CallbackStallWatchdog` to detect a wedged HAL callback thread.
    callback_count: CachePadded<AtomicU64>,
    /// Actual AAudio output format (`AAUDIO_FORMAT_PCM_FLOAT` or
    /// `AAUDIO_FORMAT_PCM_I16`) stored before `requestStart` so the RT
    /// callback safely matches the HAL buffer layout.
    actual_format: AtomicI32,
    /// Actual AAudio output channel count (1 or 2) stored before
    /// `requestStart`.
    actual_channels: AtomicI32,
    /// Chunked conversion scratch for PCM_I16 or mono HALs, moved off the
    /// RT callback stack. Accessed exclusively on the single AAudio output
    /// callback thread.
    scratch: core::cell::UnsafeCell<[f32; 512]>,
}

extern "C" fn aaudio_output_callback(
    _stream: *mut AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> i32 {
    if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
        return AAUDIO_CALLBACK_RESULT_CONTINUE;
    }
    unsafe {
        let ctx = &*(user_data as *const CallbackContext);
        ctx.callback_count.0.fetch_add(1, Ordering::Relaxed);
        if ctx.callback_tid.0.load(Ordering::Relaxed) == 0 {
            ctx.callback_tid.0.store(libc::gettid(), Ordering::Relaxed);
        }
        let format = ctx.actual_format.load(Ordering::Acquire);
        let channels = ctx.actual_channels.load(Ordering::Acquire);
        let frames = num_frames as usize;
        let mut rng = ctx.dither_rng.0.load(Ordering::Relaxed);
        if format == AAUDIO_FORMAT_PCM_FLOAT && channels == 2 {
            // Zero-copy fast path for standard stereo f32 AAudio streams.
            let total_samples = frames * 2;
            let out_slice =
                core::slice::from_raw_parts_mut(audio_data as *mut f32, total_samples);
            if !ctx.fifo.pop_exact_or_dither(out_slice, &mut rng) {
                ctx.ring_underruns.0.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            // Chunked zero-allocation conversion path for PCM_I16 or mono HALs.
            // Dispatch format/channels once outside the chunk loop and iterate
            // over disjoint slices so LLVM eliminates per-sample bounds checks.
            const CHUNK_FRAMES: usize = 256;
            let scratch = &mut *ctx.scratch.get();
            let mut had_underrun = false;
            match (format, channels) {
                (AAUDIO_FORMAT_PCM_I16, 2) => {
                    let out_i16 =
                        core::slice::from_raw_parts_mut(audio_data as *mut i16, frames * 2);
                    for dst in out_i16.chunks_mut(CHUNK_FRAMES * 2) {
                        let src = &mut scratch[..dst.len()];
                        if !ctx.fifo.pop_exact_or_dither(src, &mut rng) {
                            had_underrun = true;
                        }
                        convert_f32_to_i16_tpdf_slice(src, dst, &mut rng);
                    }
                }
                (AAUDIO_FORMAT_PCM_I16, 1) => {
                    let out_i16 =
                        core::slice::from_raw_parts_mut(audio_data as *mut i16, frames);
                    for dst in out_i16.chunks_mut(CHUNK_FRAMES) {
                        let src = &mut scratch[..dst.len() * 2];
                        if !ctx.fifo.pop_exact_or_dither(src, &mut rng) {
                            had_underrun = true;
                        }
                        convert_stereo_f32_to_mono_i16_tpdf_slice(src, dst, &mut rng);
                    }
                }
                (AAUDIO_FORMAT_PCM_FLOAT, 1) => {
                    let out_f32 =
                        core::slice::from_raw_parts_mut(audio_data as *mut f32, frames);
                    for dst in out_f32.chunks_mut(CHUNK_FRAMES) {
                        let src = &mut scratch[..dst.len() * 2];
                        if !ctx.fifo.pop_exact_or_dither(src, &mut rng) {
                            had_underrun = true;
                        }
                        downmix_stereo_to_mono_f32(src, dst);
                    }
                }
                _ => {}
            }
            if had_underrun {
                ctx.ring_underruns.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        ctx.dither_rng.0.store(rng, Ordering::Relaxed);
    }
    AAUDIO_CALLBACK_RESULT_CONTINUE
}

extern "C" fn aaudio_error_callback(
    _stream: *mut AAudioStream,
    user_data: *mut c_void,
    _error: i32,
) {
    if !user_data.is_null() {
        unsafe {
            let ctx = &*(user_data as *const CallbackContext);
            ctx.disconnected.0.store(true, Ordering::Release);
        }
    }
}

pub struct AAudioOutputGuard {
    stream: *mut AAudioStream,
    ctx_ptr: *mut CallbackContext,
    actual_sample_rate: u32,
    frames_per_burst: u32,
    /// Last HAL XRun count observed by the tuner. Advanced on every poll so
    /// one counter jump cannot re-trigger growth on subsequent polls.
    last_xrun_count: u32,
    /// Timestamp of the last observed XRun (or stream open / last shrink)
    /// enforcing the 20 s XRun-free cooldown before stepping down.
    last_xrun_at: Instant,
    /// Initial buffer size AAudio granted at open; shrink-back never goes
    /// below this floor.
    initial_buf_frames: i32,
    /// Buffer size AAudio actually granted at open (and after each growth/shrink).
    current_buf_frames: i32,
    /// HAL burst used to size the initial buffer and to step the tuner.
    burst_frames: i32,
    /// Ceiling for automatic growth: 4x burst, capped by effective capacity.
    max_auto_buf_frames: i32,
    /// True when the HAL granted `PERFORMANCE_MODE_NONE` (normal mixer).
    /// The tuner deliberately leaves that path at its double-buffered size.
    normal_mixer: bool,
    /// Sharing mode actually granted by AAudio (`0` = EXCLUSIVE, `1` = SHARED).
    granted_sharing_mode: i32,
}

unsafe impl Send for AAudioOutputGuard {}

impl AAudioOutputGuard {
    #[inline]
    pub fn is_exclusive(&self) -> bool {
        self.granted_sharing_mode == AAUDIO_SHARING_MODE_EXCLUSIVE
    }

    /// True when the active stream already holds at least 2x its HAL burst,
    /// matching the Bluetooth non-MMAP double-buffered target so a late
    /// `bt-route` notification does not trigger a redundant second reopen.
    #[inline]
    pub fn is_double_buffered(&self) -> bool {
        self.frames_per_burst > 0
            && i64::from(self.current_buf_frames) >= i64::from(self.frames_per_burst) * 2
    }

    #[inline]
    pub fn needs_reopen(&self) -> bool {
        if self.ctx_ptr.is_null() {
            return true;
        }
        unsafe { (*self.ctx_ptr).disconnected.0.load(Ordering::Acquire) }
    }

    /// Number of `BurstDecouplerRing` partial/empty reads observed by the
    /// AAudio data callback since this stream opened.
    #[inline]
    pub fn ring_underrun_count(&self) -> u32 {
        if self.ctx_ptr.is_null() {
            return 0;
        }
        unsafe { (*self.ctx_ptr).ring_underruns.0.load(Ordering::Relaxed) }
    }

    /// Kernel TID of the AAudio output callback thread (`0` until the first
    /// callback runs), for Android API 33+ ADPF hint session registration.
    #[inline]
    pub fn callback_tid(&self) -> i32 {
        if self.ctx_ptr.is_null() {
            return 0;
        }
        unsafe { (*self.ctx_ptr).callback_tid.0.load(Ordering::Relaxed) }
    }

    /// Monotonic lock-free count of AAudio output callback invocations since
    /// this stream opened.
    #[inline]
    pub fn callback_count(&self) -> u64 {
        if self.ctx_ptr.is_null() {
            return 0;
        }
        unsafe { (*self.ctx_ptr).callback_count.0.load(Ordering::Relaxed) }
    }

    /// The rate AAudio actually opened, which may be 44.1 kHz on an A2DP
    /// route even though the network stream is 48 kHz. The resampler must
    /// convert to this rate; assuming 48 kHz lets the DAC run dry.
    #[inline]
    pub fn sample_rate(&self) -> u32 {
        self.actual_sample_rate
    }

    #[inline]
    pub fn frames_per_burst(&self) -> u32 {
        self.frames_per_burst
    }

    /// HAL-reported underrun/overrun count since this stream started.
    #[inline]
    pub fn xrun_count(&self) -> u32 {
        if self.stream.is_null() {
            return 0;
        }
        unsafe { AAudioStream_getXRunCount(self.stream).max(0) as u32 }
    }

    /// XRun-driven low-latency buffer tuner.
    ///
    /// Low-latency streams open at 2x burst; the first HAL XRun grows the
    /// buffer by one burst, repeated up to 4x/effective capacity. The normal
    /// mixer path is left alone (its double-buffered size is already the
    /// safe floor for Dolby/A2DP). Returns `(prev, granted, xruns)` only
    /// when AAudio actually granted a larger buffer.
    pub fn tune_buffer_on_xrun(&mut self) -> Option<(i32, i32, u32)> {
        if self.stream.is_null() {
            return None;
        }
        let xruns = self.xrun_count();
        if xruns > self.last_xrun_count {
            self.last_xrun_at = Instant::now();
        }
        if let Some((prev, target)) = aaudio_latency_tuner_growth(
            xruns,
            &mut self.last_xrun_count,
            self.normal_mixer,
            self.burst_frames,
            self.current_buf_frames,
            self.max_auto_buf_frames,
        ) {
            let granted = unsafe { AAudioStream_setBufferSizeInFrames(self.stream, target) };
            if granted > prev {
                self.current_buf_frames = granted;
                audioshare_protocol::diagnostics::info(
                    "aaudio",
                    format!(
                        "LatencyTuner grew buffer {prev} -> {granted} frames (xruns={xruns})"
                    ),
                );
                return Some((prev, granted, xruns));
            }
            return None;
        }
        if let Some((prev, target)) = aaudio_shrink_target_frames(
            xruns,
            self.last_xrun_count,
            self.normal_mixer,
            self.burst_frames,
            self.current_buf_frames,
            self.initial_buf_frames,
            self.last_xrun_at.elapsed(),
        ) {
            self.last_xrun_at = Instant::now();
            let granted = unsafe { AAudioStream_setBufferSizeInFrames(self.stream, target) };
            if granted > 0 && granted < prev {
                self.current_buf_frames = granted;
                audioshare_protocol::diagnostics::info(
                    "aaudio",
                    format!(
                        "LatencyTuner shrank buffer {prev} -> {granted} frames (xruns={xruns})"
                    ),
                );
                return Some((prev, granted, xruns));
            }
        }
        None
    }

    /// Measure the downstream hardware/DAC pipeline latency from the
    /// difference between frames written and the frame position that
    /// AAudio reports as already presented to the hardware.
    pub fn measure_hardware_latency_ms(&self) -> Option<u16> {
        if self.stream.is_null() {
            return None;
        }
        unsafe {
            let mut frame_position: i64 = 0;
            let mut time_nanoseconds: i64 = 0;
            let result = AAudioStream_getTimestamp(
                self.stream,
                libc::CLOCK_MONOTONIC,
                &mut frame_position,
                &mut time_nanoseconds,
            );
            if result != 0 {
                return None;
            }
            let mut now_ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now_ts) != 0 {
                return None;
            }
            #[allow(clippy::unnecessary_cast)]
            let now_ns = (now_ts.tv_sec as i64)
                .saturating_mul(1_000_000_000)
                .saturating_add(now_ts.tv_nsec as i64);
            let written = AAudioStream_getFramesWritten(self.stream);
            pending_hardware_delay_ms(
                frame_position,
                time_nanoseconds,
                now_ns,
                written,
                self.actual_sample_rate,
            )
        }
    }

    /// Raw low-latency path, kept for callers that do not expose the
    /// Dolby toggle.
    pub fn open_low_latency(fifo: Arc<BurstDecouplerRing>) -> Option<Self> {
        Self::open_with_mode(fifo, false, false)
    }

    /// Open the output stream in one of two deliberately different modes:
    ///
    /// * `enable_dolby_effects = false`: exclusive MMAP first, MEDIA /
    ///   MUSIC attributes, spatialization never. This is the
    ///   lowest-latency path and bypasses AudioFlinger effects.
    /// * `enable_dolby_effects = true`: shared mixer with media / music
    ///   attributes and automatic spatialization so OEM Dolby Atmos,
    ///   Dirac, or the system equalizer can process the stream. The
    ///   normal mixer (`PERFORMANCE_MODE_NONE`) is tried first because
    ///   low-latency shared streams may still be excluded from effects.
    pub fn open_with_mode(
        fifo: Arc<BurstDecouplerRing>,
        enable_dolby_effects: bool,
        bt_active: bool,
    ) -> Option<Self> {
        if enable_dolby_effects {
            Self::open_internal(
                Arc::clone(&fifo),
                DOLBY_PROFILE,
                AAUDIO_FORMAT_PCM_FLOAT,
                bt_active,
            )
            .or_else(|| {
                Self::open_internal(
                    Arc::clone(&fifo),
                    DOLBY_LOW_LATENCY_PROFILE,
                    AAUDIO_FORMAT_PCM_FLOAT,
                    bt_active,
                )
            })
            .or_else(|| {
                Self::open_internal(fifo, DOLBY_PROFILE, AAUDIO_FORMAT_PCM_I16, bt_active)
            })
        } else {
            Self::open_internal(
                Arc::clone(&fifo),
                RAW_PROFILE,
                AAUDIO_FORMAT_PCM_FLOAT,
                bt_active,
            )
            .or_else(|| {
                Self::open_internal(
                    Arc::clone(&fifo),
                    RAW_PROFILE,
                    AAUDIO_FORMAT_PCM_I16,
                    bt_active,
                )
            })
            .or_else(|| {
                Self::open_internal(
                    Arc::clone(&fifo),
                    RAW_SHARED_PROFILE,
                    AAUDIO_FORMAT_PCM_FLOAT,
                    bt_active,
                )
            })
            .or_else(|| {
                Self::open_internal(fifo, RAW_SHARED_PROFILE, AAUDIO_FORMAT_PCM_I16, bt_active)
            })
        }
    }

    fn open_internal(
        fifo: Arc<BurstDecouplerRing>,
        profile: AAudioProfile,
        requested_format: i32,
        bt_active: bool,
    ) -> Option<Self> {
        unsafe {
            let mut builder: *mut AAudioStreamBuilder = core::ptr::null_mut();
            if AAudio_createStreamBuilder(&mut builder) != 0 || builder.is_null() {
                return None;
            }

            let ctx = Box::new(CallbackContext {
                fifo,
                dither_rng: CachePadded(AtomicU32::new(0x1357_9BDF)),
                disconnected: CachePadded(AtomicBool::new(false)),
                ring_underruns: CachePadded(AtomicU32::new(0)),
                callback_tid: CachePadded(AtomicI32::new(0)),
                callback_count: CachePadded(AtomicU64::new(0)),
                actual_format: AtomicI32::new(requested_format),
                actual_channels: AtomicI32::new(2),
                scratch: core::cell::UnsafeCell::new([0.0f32; 512]),
            });
            let ctx_ptr = Box::into_raw(ctx);

            AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_OUTPUT);
            AAudioStreamBuilder_setPerformanceMode(builder, profile.performance_mode);
            apply_aaudio_profile(builder, profile);
            AAudioStreamBuilder_setSharingMode(builder, profile.sharing_mode);
            // Do not force 48 kHz. AAudio chooses the route's native rate
            // when left unspecified, which is 44.1 kHz for many A2DP
            // codecs. Requesting 48 kHz there forces AudioFlinger to
            // resample through the normal mixer, where OEM effects live.
            AAudioStreamBuilder_setSampleRate(builder, AAUDIO_UNSPECIFIED);
            AAudioStreamBuilder_setChannelCount(builder, 2);
            AAudioStreamBuilder_setFormat(builder, requested_format);
            let normal_mixer_request = profile.performance_mode == AAUDIO_PERFORMANCE_MODE_NONE;
            let capacity_frames = aaudio_capacity_frames(normal_mixer_request);
            // On the normal-mixer/Dolby route AudioFlinger owns the ring;
            // forcing a capacity there is ignored at best and makes the
            // HAL reject the stream at worst. Let AAudio choose it and use
            // the granted capacity for the buffer-size decision instead.
            if !normal_mixer_request {
                AAudioStreamBuilder_setBufferCapacityInFrames(builder, capacity_frames);
            }
            AAudioStreamBuilder_setDataCallback(
                builder,
                aaudio_output_callback,
                ctx_ptr as *mut c_void,
            );
            AAudioStreamBuilder_setErrorCallback(
                builder,
                aaudio_error_callback,
                ctx_ptr as *mut c_void,
            );

            let mut stream: *mut AAudioStream = core::ptr::null_mut();
            let res = AAudioStreamBuilder_openStream(builder, &mut stream);
            AAudioStreamBuilder_delete(builder);

            if res != 0 || stream.is_null() {
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }

            // Accept both PCM_FLOAT and PCM_I16, and 1 or 2 channels;
            // reject only truly unsupported layouts so the callback never
            // reads/writes past the HAL buffer.
            let actual_format = AAudioStream_getFormat(stream);
            let actual_channels = AAudioStream_getChannelCount(stream);
            let format_ok = matches!(
                actual_format,
                AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I16
            );
            let channels_ok = actual_channels == 1 || actual_channels == 2;
            if !format_ok || !channels_ok {
                eprintln!(
                    "AAudio output: unsupported format={} channels={}; closing stream",
                    actual_format, actual_channels
                );
                AAudioStream_close(stream);
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }
            (*ctx_ptr)
                .actual_format
                .store(actual_format, Ordering::Release);
            (*ctx_ptr)
                .actual_channels
                .store(actual_channels, Ordering::Release);

            let actual_rate = AAudioStream_getSampleRate(stream);
            let actual_sample_rate = if actual_rate >= 8_000 {
                actual_rate as u32
            } else {
                SAMPLE_RATE
            };

            // A2DP bursts are already 10-20 ms. Use one burst there and
            // start small speaker/USB bursts at 2x (the XRun tuner grows
            // them if the HAL ever underruns), otherwise the old fixed 3x
            // policy stacked another 30-60 ms of AAudio buffer on Bluetooth.
            // Use the capacity the HAL actually granted, not just the
            // requested one: a device that grants less than `capacity_frames`
            // cannot honour the larger buffer size and rejects it.
            let raw_burst = AAudioStream_getFramesPerBurst(stream);
            let granted_cap = AAudioStream_getBufferCapacityInFrames(stream);
            let cap_for_burst = if granted_cap > 0 {
                granted_cap
            } else {
                capacity_frames
            };
            // Trust the profile we *requested* for Dolby/normal-mixer mode,
            // and also double-buffer (2x burst, e.g. 1764/2048 at 44.1 kHz
            // A2DP) whenever Bluetooth is active on a non-MMAP stream so
            // AudioFlinger gets scheduling headroom instead of running
            // single-buffered. Exclusive MMAP hardware paths remain untouched.
            let granted_sharing_mode = AAudioStream_getSharingMode(stream);
            let granted_performance_mode = AAudioStream_getPerformanceMode(stream);
            let effective_normal_mixer = aaudio_is_effective_normal_mixer(
                normal_mixer_request,
                granted_performance_mode,
            );
            // API 36: AAudioStream_isMMapUsed is not in the API 26 NDK
            // surface. Resolve it by dlsym ONLY so this library never
            // carries a direct link dependency on a symbol absent on older
            // devices. A missing symbol falls back to `!is_exclusive` for
            // Bluetooth double-buffering and reports "unknown" in logs.
            let mmap_used = if let Some(sym) =
                aaudio_builder_symbol(b"AAudioStream_isMMapUsed\0")
            {
                let f: unsafe extern "C" fn(*mut AAudioStream) -> bool =
                    core::mem::transmute(sym);
                Some(f(stream))
            } else {
                None
            };
            let double_buffer = aaudio_should_double_buffer(
                effective_normal_mixer,
                bt_active,
                mmap_used,
                granted_sharing_mode == AAUDIO_SHARING_MODE_EXCLUSIVE,
            );
            if let Some(target_frames) =
                aaudio_buffer_frames_for_profile(raw_burst, cap_for_burst, double_buffer)
            {
                AAudioStream_setBufferSizeInFrames(stream, target_frames);
            }

            // Snapshot the live values the XRun tuner steps from. Read the
            // size AAudio actually granted rather than trusting our request,
            // and cap automatic growth at 4x burst / effective capacity.
            let current_buf_frames = AAudioStream_getBufferSizeInFrames(stream);
            let max_auto_buf_frames = raw_burst.saturating_mul(4).min(cap_for_burst);
            let initial_xrun_count = AAudioStream_getXRunCount(stream).max(0) as u32;

            if AAudioStream_requestStart(stream) != 0 {
                AAudioStream_close(stream);
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }

            audioshare_protocol::diagnostics::info(
                "aaudio",
                format!(
                    "output started: rate={}Hz burst={} buf={}/{} sharing={} perf={} mmap={}",
                    actual_sample_rate,
                    raw_burst,
                    current_buf_frames,
                    cap_for_burst,
                    granted_sharing_mode,
                    granted_performance_mode,
                    match mmap_used {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "unknown",
                    }
                ),
            );

            Some(Self {
                stream,
                ctx_ptr,
                actual_sample_rate,
                frames_per_burst: raw_burst.max(0) as u32,
                last_xrun_count: initial_xrun_count,
                last_xrun_at: Instant::now(),
                initial_buf_frames: current_buf_frames,
                current_buf_frames,
                burst_frames: raw_burst,
                max_auto_buf_frames,
                normal_mixer: effective_normal_mixer,
                granted_sharing_mode,
            })
        }
    }
}

impl Drop for AAudioOutputGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.stream.is_null() {
                AAudioStream_requestStop(self.stream);
                AAudioStream_close(self.stream);
            }
            if !self.ctx_ptr.is_null() {
                let _ = Box::from_raw(self.ctx_ptr);
            }
        }
    }
}

/// `AAUDIO_INPUT_PRESET_VOICE_RECOGNITION` (Android API 28+): clean voice capture
/// with normal hardware preamp gain and without aggressive OEM call AEC/NS fighting
/// PC-side RNNoise. Avoids `VOICE_PERFORMANCE` (10), which routes to raw/unprocessed
/// `-20..-26 dB` MMAP on Qualcomm/OnePlus OxygenOS HALs.
const AAUDIO_INPUT_PRESET_VOICE_RECOGNITION: i32 = 6;

/// Returns the AAudio input preset used for `LOW_LATENCY` microphone capture profiles.
#[inline]
pub(crate) const fn aaudio_input_preset_for_capture() -> i32 {
    AAUDIO_INPUT_PRESET_VOICE_RECOGNITION
}

struct InputContext {
    fifo: Arc<BurstDecouplerRing>,
    wake_thread: Option<std::thread::Thread>,
    wake_threshold_samples: usize,
    disconnected: CachePadded<AtomicBool>,
    /// Granted AAudio sample format (`AAUDIO_FORMAT_PCM_FLOAT` or
    /// `AAUDIO_FORMAT_PCM_I16`). Many Android capture HALs only grant I16.
    actual_format: i32,
    /// Granted channel count (`1` or `2`). Stereo captures are downmixed
    /// to mono in the callback before stereo expansion/resampling.
    actual_channels: usize,
    /// True when the granted mic rate differs from the 48 kHz network rate
    /// (e.g. a BT HFP headset mic opens at 16 kHz or 44.1 kHz).
    needs_resample: bool,
    /// Accessed exclusively on the single AAudio input callback thread.
    resampler: core::cell::UnsafeCell<ClockDriftResampler>,
    /// Mono conversion scratch for PCM_I16 / stereo-to-mono capture.
    mono_scratch: core::cell::UnsafeCell<[f32; 2048]>,
    /// Mono->stereo/resample scratch, moved off the callback stack. An
    /// RT audio callback must not reserve 16 KB of stack per invocation;
    /// keeping it in the heap-allocated context also makes the buffer
    /// lifetime explicit for AAudio's callback thread.
    scratch: core::cell::UnsafeCell<[f32; 4096]>,
}

extern "C" fn aaudio_input_callback(
    _stream: *mut AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> i32 {
    if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
        return AAUDIO_CALLBACK_RESULT_CONTINUE;
    }
    unsafe {
        let ctx = &*(user_data as *const InputContext);
        let total_frames = num_frames as usize;
        let channels = ctx.actual_channels.clamp(1, 2);
        if ctx.actual_format == AAUDIO_FORMAT_PCM_FLOAT && channels == 1 {
            let mono = core::slice::from_raw_parts(audio_data as *const f32, total_frames);
            audioshare_protocol::dsp::push_mono_mic_chunk(
                &ctx.fifo,
                mono,
                &mut *ctx.resampler.get(),
                ctx.needs_resample,
                &mut *ctx.scratch.get(),
            );
        } else {
            let mono_buf = &mut *ctx.mono_scratch.get();
            let mut offset = 0usize;
            while offset < total_frames {
                let chunk = (total_frames - offset).min(mono_buf.len());
                if ctx.actual_format == AAUDIO_FORMAT_PCM_FLOAT {
                    let src = core::slice::from_raw_parts(
                        audio_data as *const f32,
                        total_frames * channels,
                    );
                    downmix_stereo_to_mono_f32(
                        &src[offset * channels..(offset + chunk) * channels],
                        &mut mono_buf[..chunk],
                    );
                } else {
                    let src = core::slice::from_raw_parts(
                        audio_data as *const i16,
                        total_frames * channels,
                    );
                    convert_i16_to_mono_f32(
                        &src[offset * channels..(offset + chunk) * channels],
                        channels,
                        &mut mono_buf[..chunk],
                    );
                }
                audioshare_protocol::dsp::push_mono_mic_chunk(
                    &ctx.fifo,
                    &mono_buf[..chunk],
                    &mut *ctx.resampler.get(),
                    ctx.needs_resample,
                    &mut *ctx.scratch.get(),
                );
                offset += chunk;
            }
        }
        if let Some(ref wake) = ctx.wake_thread {
            if ctx.fifo.available_samples() >= ctx.wake_threshold_samples {
                wake.unpark();
            }
        }
    }
    AAUDIO_CALLBACK_RESULT_CONTINUE
}

extern "C" fn aaudio_input_error_callback(
    _stream: *mut AAudioStream,
    user_data: *mut c_void,
    _error: i32,
) {
    if !user_data.is_null() {
        unsafe {
            let ctx = &*(user_data as *const InputContext);
            ctx.disconnected.0.store(true, Ordering::Release);
        }
    }
}

pub struct AAudioInputGuard {
    stream: *mut AAudioStream,
    ctx_ptr: *mut InputContext,
}

unsafe impl Send for AAudioInputGuard {}

impl AAudioInputGuard {
    #[inline]
    pub fn needs_reopen(&self) -> bool {
        if self.ctx_ptr.is_null() {
            return true;
        }
        unsafe { (*self.ctx_ptr).disconnected.0.load(Ordering::Acquire) }
    }

    /// Open a low-latency microphone stream and expand it to the stereo
    /// ring consumed by `PhoneMicTransmitter`. Falls back cleanly across
    /// exclusive/shared, float/i16, and low-latency/normal capture paths
    /// so Android HALs that only grant PCM_I16 or normal mode still stream.
    pub fn open_low_latency_mic(fifo: Arc<BurstDecouplerRing>) -> Option<Self> {
        Self::open_low_latency_mic_with_wake(fifo, None, 0)
    }

    /// Variant of `open_low_latency_mic` that unparks `wake_thread` when
    /// captured samples reach `wake_threshold_samples`.
    pub fn open_low_latency_mic_with_wake(
        fifo: Arc<BurstDecouplerRing>,
        wake_thread: Option<std::thread::Thread>,
        wake_threshold_samples: usize,
    ) -> Option<Self> {
        let attempts = [
            (
                AAUDIO_SHARING_MODE_EXCLUSIVE,
                AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                AAUDIO_FORMAT_PCM_FLOAT,
                SAMPLE_RATE as i32,
            ),
            // Many Android HALs only grant Exclusive MMAP capture on PCM_I16.
            (
                AAUDIO_SHARING_MODE_EXCLUSIVE,
                AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                AAUDIO_FORMAT_PCM_I16,
                SAMPLE_RATE as i32,
            ),
            (
                AAUDIO_SHARING_MODE_SHARED,
                AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                AAUDIO_FORMAT_PCM_FLOAT,
                SAMPLE_RATE as i32,
            ),
            (
                AAUDIO_SHARING_MODE_SHARED,
                AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                AAUDIO_FORMAT_PCM_I16,
                SAMPLE_RATE as i32,
            ),
            (
                AAUDIO_SHARING_MODE_SHARED,
                AAUDIO_PERFORMANCE_MODE_NONE,
                AAUDIO_FORMAT_PCM_I16,
                SAMPLE_RATE as i32,
            ),
            // Last resort for 16 kHz BT HFP / 44.1 kHz-only capture HALs that
            // reject explicit 48 kHz; `open_internal` resamples the granted rate.
            (
                AAUDIO_SHARING_MODE_SHARED,
                AAUDIO_PERFORMANCE_MODE_NONE,
                AAUDIO_FORMAT_PCM_I16,
                AAUDIO_UNSPECIFIED,
            ),
        ];
        for (sharing, perf, fmt, rate) in attempts {
            if let Some(guard) = Self::open_internal(
                Arc::clone(&fifo),
                wake_thread.clone(),
                wake_threshold_samples,
                sharing,
                perf,
                fmt,
                rate,
            ) {
                return Some(guard);
            }
        }
        audioshare_protocol::diagnostics::error(
            "aaudio-in",
            "Failed to open AAudio microphone input across all fallback profiles",
        );
        None
    }

    fn open_internal(
        fifo: Arc<BurstDecouplerRing>,
        wake_thread: Option<std::thread::Thread>,
        wake_threshold_samples: usize,
        sharing_mode: i32,
        perf_mode: i32,
        format: i32,
        requested_rate: i32,
    ) -> Option<Self> {
        unsafe {
            let mut builder: *mut AAudioStreamBuilder = core::ptr::null_mut();
            if AAudio_createStreamBuilder(&mut builder) != 0 || builder.is_null() {
                return None;
            }

            let ctx = Box::new(InputContext {
                fifo,
                wake_thread,
                wake_threshold_samples,
                disconnected: CachePadded(AtomicBool::new(false)),
                actual_format: format,
                actual_channels: 1,
                needs_resample: false,
                resampler: core::cell::UnsafeCell::new(ClockDriftResampler::new()),
                mono_scratch: core::cell::UnsafeCell::new([0.0f32; 2048]),
                scratch: core::cell::UnsafeCell::new([0.0f32; 4096]),
            });
            let ctx_ptr = Box::into_raw(ctx);

            AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_INPUT);
            AAudioStreamBuilder_setPerformanceMode(builder, perf_mode);
            AAudioStreamBuilder_setSharingMode(builder, sharing_mode);
            if perf_mode == AAUDIO_PERFORMANCE_MODE_LOW_LATENCY {
                if let Some(sym) =
                    aaudio_builder_symbol(b"AAudioStreamBuilder_setInputPreset\0")
                {
                    let set_preset: SetI32Fn = core::mem::transmute(sym);
                    set_preset(builder, aaudio_input_preset_for_capture());
                }
            }
            AAudioStreamBuilder_setSampleRate(builder, requested_rate);
            AAudioStreamBuilder_setChannelCount(builder, 1);
            AAudioStreamBuilder_setFormat(builder, format);
            AAudioStreamBuilder_setDataCallback(
                builder,
                aaudio_input_callback,
                ctx_ptr as *mut c_void,
            );
            AAudioStreamBuilder_setErrorCallback(
                builder,
                aaudio_input_error_callback,
                ctx_ptr as *mut c_void,
            );

            let mut stream: *mut AAudioStream = core::ptr::null_mut();
            let res = AAudioStreamBuilder_openStream(builder, &mut stream);
            AAudioStreamBuilder_delete(builder);

            if res != 0 || stream.is_null() {
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }

            let actual_format = AAudioStream_getFormat(stream);
            let actual_channels = AAudioStream_getChannelCount(stream);
            if (actual_format != AAUDIO_FORMAT_PCM_FLOAT
                && actual_format != AAUDIO_FORMAT_PCM_I16)
                || (actual_channels != 1 && actual_channels != 2)
            {
                audioshare_protocol::diagnostics::warn(
                    "aaudio-in",
                    format!(
                        "Unsupported input format={actual_format} channels={actual_channels}; closing"
                    ),
                );
                AAudioStream_close(stream);
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }
            (*ctx_ptr).actual_format = actual_format;
            (*ctx_ptr).actual_channels = actual_channels as usize;

            // A BT HFP headset mic may be granted 16 kHz (or 44.1 kHz)
            // even though the network stream is fixed at 48 kHz. Verify
            // the granted rate and resample on the callback path.
            let granted_rate = AAudioStream_getSampleRate(stream);
            if granted_rate >= 8_000 && granted_rate as u32 != SAMPLE_RATE {
                (*ctx_ptr).needs_resample = true;
                (*(*ctx_ptr).resampler.get())
                    .set_sample_rates(granted_rate as u32, SAMPLE_RATE);
            }

            let burst = AAudioStream_getFramesPerBurst(stream);
            if burst > 0 {
                let granted_cap = AAudioStream_getBufferCapacityInFrames(stream);
                let cap_for_burst = if granted_cap > 0 {
                    granted_cap
                } else {
                    burst.saturating_mul(3).max(256)
                };
                if let Some(target_frames) =
                    aaudio_buffer_frames_for_burst(burst, cap_for_burst)
                {
                    AAudioStream_setBufferSizeInFrames(stream, target_frames);
                }
            }

            if AAudioStream_requestStart(stream) != 0 {
                AAudioStream_close(stream);
                let _ = Box::from_raw(ctx_ptr);
                return None;
            }
            audioshare_protocol::diagnostics::info(
                "aaudio-in",
                format!(
                    "opened mic rate={granted_rate}Hz fmt={actual_format} ch={actual_channels} burst={burst} sharing={sharing_mode} perf={perf_mode}"
                ),
            );
            Some(Self { stream, ctx_ptr })
        }
    }
}

impl Drop for AAudioInputGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.stream.is_null() {
                AAudioStream_requestStop(self.stream);
                AAudioStream_close(self.stream);
            }
            if !self.ctx_ptr.is_null() {
                let _ = Box::from_raw(self.ctx_ptr);
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn guard_with_buf(frames_per_burst: u32, current_buf_frames: i32) -> AAudioOutputGuard {
        AAudioOutputGuard {
            stream: core::ptr::null_mut(),
            ctx_ptr: core::ptr::null_mut(),
            actual_sample_rate: 48_000,
            frames_per_burst,
            last_xrun_count: 0,
            last_xrun_at: Instant::now(),
            initial_buf_frames: current_buf_frames,
            current_buf_frames,
            burst_frames: frames_per_burst as i32,
            max_auto_buf_frames: current_buf_frames,
            normal_mixer: false,
            granted_sharing_mode: AAUDIO_SHARING_MODE_SHARED,
        }
    }

    #[test]
    fn test_is_double_buffered_boundaries_and_overflow_safety() {
        assert!(!guard_with_buf(0, 0).is_double_buffered());
        assert!(!guard_with_buf(0, 384).is_double_buffered());
        assert!(!guard_with_buf(192, -1).is_double_buffered());
        assert!(!guard_with_buf(192, 383).is_double_buffered());
        assert!(guard_with_buf(192, 384).is_double_buffered());
        assert!(guard_with_buf(192, 576).is_double_buffered());
        // Overflow guard: values above i32::MAX / 2 must never wrap negative.
        assert!(!guard_with_buf((i32::MAX as u32) / 2 + 1, 192).is_double_buffered());
        assert!(!guard_with_buf(u32::MAX, i32::MAX).is_double_buffered());
    }

    #[test]
    fn test_aaudio_input_preset_uses_voice_recognition() {
        assert_eq!(aaudio_input_preset_for_capture(), 6);
        assert_eq!(
            aaudio_input_preset_for_capture(),
            AAUDIO_INPUT_PRESET_VOICE_RECOGNITION
        );
    }
}
