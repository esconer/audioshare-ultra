//! Loopback audio capture, preview sink, wakeup signaling, and capture pacing/DSP helpers.

use std::cell::UnsafeCell;
#[cfg(not(target_os = "android"))]
use std::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(target_os = "android")]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_os = "android"))]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "android"))]
use audioshare_protocol::dsp::{downmix_to_stereo, BurstDecouplerRing, ClockDriftResampler};
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::opus_codec::OpusRedHistory;
use audioshare_protocol::wire::CodecMode;
#[cfg(not(target_os = "android"))]
use audioshare_protocol::SAMPLE_RATE;
use audioshare_protocol::{SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};
#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

#[cfg(target_os = "linux")]
use crate::promote_thread_realtime;
use crate::HostEngine;

#[repr(align(64))]
pub(crate) struct CachePadded<T>(pub(crate) T);

/// Bit 0 marks an active consumer thread registration writing `waiter`.
const WAITER_WRITING: usize = 1;
/// Bits `1..` count active `notify()` / check readers holding shared access to `waiter`.
const WAITER_READER_INC: usize = 2;

/// Wait-free producer wakeup from OS audio capture callbacks to consumer RT loops.
/// Uses a token-based `Thread::unpark` / `park_timeout` primitive paired with a
/// cache-line-isolated atomic sequence counter and an atomic reader-count /
/// writer-bit slot for consumer registration:
/// - `notify()` is strictly wait-free (bounded O(1) atomic ops, zero locks,
///   zero retry loops, zero heap allocations).
/// - `seq` and `waiter_state` sit on separate 64-byte cache lines to eliminate
///   false sharing between the RT callback producer and consumer thread.
/// - `SeqCst` ordering across `seq.fetch_add` / `waiter_state.fetch_add` in
///   `notify()` and `waiter_state.fetch_sub` / `seq.load` after registration in
///   `wait_bounded()` guarantees zero lost wakeups even when consumer
///   re-registration collides directly with `notify()`.
pub(crate) struct CaptureWakeup {
    pub(crate) seq: CachePadded<AtomicU64>,
    waiter_state: CachePadded<AtomicUsize>,
    waiter: UnsafeCell<Option<std::thread::Thread>>,
}

// SAFETY: Access to `waiter` is synchronized by `waiter_state`:
// - Readers increment `waiter_state` by `WAITER_READER_INC` with `SeqCst` and
//   only read `&*self.waiter.get()` when `WAITER_WRITING` is clear.
// - Writers only set `WAITER_WRITING` via CAS from `0` (zero readers, zero
//   other writers), write `*self.waiter.get()`, and clear `WAITER_WRITING` with
//   `SeqCst`.
unsafe impl Send for CaptureWakeup {}
unsafe impl Sync for CaptureWakeup {}

impl CaptureWakeup {
    pub fn new() -> Self {
        Self {
            seq: CachePadded(AtomicU64::new(0)),
            waiter_state: CachePadded(AtomicUsize::new(0)),
            waiter: UnsafeCell::new(None),
        }
    }

    #[inline]
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn notify(&self) {
        // N1: Bump sequence before reading the waiter slot.
        self.seq.0.fetch_add(1, Ordering::SeqCst);
        // N2: Wait-free reader entry (single atomic fetch_add, never spins).
        // Pairs in SeqCst total order with W3 (fetch_sub(WAITER_WRITING)) so
        // if we observe WAITER_WRITING != 0 and skip unpark(), the registering
        // consumer's W4 (seq.load(SeqCst)) is guaranteed to observe N1.
        let prev = self
            .waiter_state
            .0
            .fetch_add(WAITER_READER_INC, Ordering::SeqCst);
        if prev & WAITER_WRITING == 0 {
            // SAFETY: WAITER_WRITING was 0 when we entered as a reader; any
            // writer must CAS from 0 to WAITER_WRITING so it cannot run while
            // our reader count is non-zero.
            let waiter = unsafe { &*self.waiter.get() };
            if let Some(ref thread) = *waiter {
                thread.unpark();
            }
        }
        self.waiter_state
            .0
            .fetch_sub(WAITER_READER_INC, Ordering::Release);
    }

    #[inline]
    fn ensure_waiter_registered(&self) {
        let current_id = std::thread::current().id();
        let prev = self
            .waiter_state
            .0
            .fetch_add(WAITER_READER_INC, Ordering::Acquire);
        let matches = if prev & WAITER_WRITING == 0 {
            // SAFETY: WAITER_WRITING was 0 on entry; reader count prevents writers.
            let waiter = unsafe { &*self.waiter.get() };
            waiter.as_ref().map(|t| t.id()) == Some(current_id)
        } else {
            false
        };
        self.waiter_state
            .0
            .fetch_sub(WAITER_READER_INC, Ordering::Release);
        if matches {
            return;
        }
        // Slow path: runs only on the first wait of a new consumer thread.
        loop {
            if self
                .waiter_state
                .0
                .compare_exchange_weak(0, WAITER_WRITING, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                // SAFETY: CAS succeeded from 0, so we have exclusive access.
                unsafe {
                    *self.waiter.get() = Some(std::thread::current());
                }
                // W3: Release write and establish SeqCst order with N2 in notify().
                self.waiter_state
                    .0
                    .fetch_sub(WAITER_WRITING, Ordering::SeqCst);
                return;
            }
            std::hint::spin_loop();
        }
    }

    #[inline]
    pub fn wait_bounded(&self, seen_seq: u64, max_wait: Duration) {
        if self.seq.0.load(Ordering::Acquire) != seen_seq {
            return;
        }
        self.ensure_waiter_registered();
        let deadline = Instant::now() + max_wait;
        loop {
            // W4: SeqCst load paired with N1/N2/W3 guarantees no lost wakeup.
            if self.seq.0.load(Ordering::SeqCst) != seen_seq {
                return;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            if remaining.is_zero() {
                return;
            }
            std::thread::park_timeout(remaining);
        }
    }

    #[inline]
    pub fn current_seq(&self) -> u64 {
        self.seq.0.load(Ordering::Acquire)
    }
}


#[cfg(not(target_os = "android"))]
pub(crate) struct ClientPreviewSink;

/// Preallocated stereo scratch size for one portable preview resampling pass.
/// Callbacks larger than this are served in several fixed chunks so the
/// real-time callback never has to grow a buffer.
#[cfg(not(target_os = "android"))]
pub(crate) const PREVIEW_CHUNK_FRAMES: usize = 4096;
/// Frames per pass while converting a f32 pull into an integer or f64 device
/// format. Sized so `f32_scratch` is allocated once per stream.
#[cfg(not(target_os = "android"))]
pub(crate) const PREVIEW_CONVERT_CHUNK_FRAMES: usize = 1024;

/// Portable pull source shared by every CPAL sample format.
///
/// The network FIFO is always 48 kHz stereo. A 48 kHz stereo output endpoint
/// pops it directly (the original fast path); every other endpoint rate or
/// channel count runs through [`ClockDriftResampler`] and a channel remapper.
/// Buffers and the dither RNG live here so CPAL callbacks do not allocate.
#[cfg(not(target_os = "android"))]
pub(crate) struct PreviewPull {
    pub(crate) fifo: Arc<BurstDecouplerRing>,
    pub(crate) resampler: ClockDriftResampler,
    pub(crate) out_channels: usize,
    pub(crate) out_rate: u32,
    pub(crate) dither_rng: u32,
    pub(crate) observed_cb_frames: Option<Arc<AtomicUsize>>,
    pub(crate) stereo_in: Vec<f32>,
    pub(crate) stereo_out: Vec<f32>,
    pub(crate) f32_scratch: Vec<f32>,
}

#[cfg(not(target_os = "android"))]
impl PreviewPull {
    pub(crate) fn new(
        fifo: Arc<BurstDecouplerRing>,
        out_channels: usize,
        out_rate: u32,
        observed_cb_frames: Option<Arc<AtomicUsize>>,
        sample_format: cpal::SampleFormat,
    ) -> Self {
        let out_channels = out_channels.max(1);
        let mut resampler = ClockDriftResampler::new();
        resampler.set_output_sample_rate(out_rate);
        // The 48 kHz stereo fast path pops straight into the caller's buffer
        // and never touches the remap/resampler scratch. Skip those ~64 KB of
        // per-stream allocations entirely. Likewise, `F32` callbacks write
        // directly into the output slice and never need `f32_scratch`.
        let needs_remap_scratch = !(out_channels == 2 && out_rate == SAMPLE_RATE);
        let needs_convert_scratch = sample_format != cpal::SampleFormat::F32;
        Self {
            fifo,
            resampler,
            out_channels,
            out_rate,
            dither_rng: 12345,
            observed_cb_frames,
            stereo_in: if needs_remap_scratch {
                vec![0.0; PREVIEW_CHUNK_FRAMES * 2]
            } else {
                Vec::new()
            },
            stereo_out: if needs_remap_scratch {
                vec![0.0; PREVIEW_CHUNK_FRAMES * 2 + 32]
            } else {
                Vec::new()
            },
            f32_scratch: if needs_convert_scratch {
                vec![0.0; PREVIEW_CONVERT_CHUNK_FRAMES * out_channels]
            } else {
                Vec::new()
            },
        }
    }

    #[inline]
    pub(crate) fn note_cb_frames(&self, samples: usize) {
        if let Some(observed) = &self.observed_cb_frames {
            let frames = samples / self.out_channels.max(1);
            // The decoupler is a 48 kHz FIFO. Report the callback duration in
            // 48 kHz-equivalent frames so a 44.1/32 kHz endpoint does not
            // under-size the cushion (and a 96/192 kHz endpoint does not
            // over-size it). Round to nearest to keep a 240-frame 48 kHz
            // callback exactly 240.
            let frames_48k = if self.out_rate == SAMPLE_RATE {
                frames
            } else {
                ((frames as u64 * SAMPLE_RATE as u64 + self.out_rate as u64 / 2)
                    / self.out_rate as u64) as usize
            };
            observed.store(frames_48k, Ordering::Relaxed);
        }
    }

    /// Remap one stereo pass into `dst`, whose length is
    /// `frames * out_channels`.
    pub(crate) fn remap_stereo(
        src: &[f32],
        produced: usize,
        dst: &mut [f32],
        frames: usize,
        out_channels: usize,
    ) {
        for frame in 0..frames {
            if frame >= produced {
                dst[frame * out_channels..(frame + 1) * out_channels].fill(0.0);
                continue;
            }
            let l = src[frame * 2];
            let r = src[frame * 2 + 1];
            if out_channels == 1 {
                // Mono endpoints receive the average of L/R, not just the
                // left channel, so centred dialogue stays at full level.
                dst[frame] = (l + r) * 0.5;
            } else {
                dst[frame * out_channels] = l;
                dst[frame * out_channels + 1] = r;
                // Extra surround/height channels carry silence rather than a
                // duplicated feed, which would create a comb-filtered phantom
                // centre on a >2-channel endpoint.
                dst[frame * out_channels + 2..(frame + 1) * out_channels].fill(0.0);
            }
        }
    }

    /// Fill `frames` interleaved output frames. `dst` must be exactly
    /// `frames * out_channels` long.
    pub(crate) fn pull_chunk(&mut self, dst: &mut [f32], frames: usize) {
        debug_assert_eq!(dst.len(), frames * self.out_channels);
        if frames == 0 {
            return;
        }
        if self.out_rate == SAMPLE_RATE {
            self.fifo
                .pop_exact_or_dither(&mut self.stereo_in[..frames * 2], &mut self.dither_rng);
            Self::remap_stereo(&self.stereo_in, frames, dst, frames, self.out_channels);
            return;
        }

        self.resampler.process_from_ring(
            &self.fifo,
            &mut self.dither_rng,
            &mut self.stereo_out[..frames * 2],
        );
        Self::remap_stereo(&self.stereo_out, frames, dst, frames, self.out_channels);
    }

    /// Pull one callback worth of interleaved f32 samples.
    pub(crate) fn pull(&mut self, dst: &mut [f32]) {
        let frames = dst.len() / self.out_channels;
        if frames == 0 {
            return;
        }
        if self.out_channels == 2 && self.out_rate == SAMPLE_RATE {
            self.fifo.pop_exact_or_dither(dst, &mut self.dither_rng);
            return;
        }
        let ratio = self.resampler.ratio.max(1e-9);
        let max_in_frames = self.stereo_in.len() / 2;
        let max_frames = ((max_in_frames.saturating_sub(1)) as f64 / ratio)
            .floor()
            .max(1.0) as usize;
        let chunk_cap = max_frames.min(PREVIEW_CHUNK_FRAMES);
        let mut offset = 0usize;
        while offset < frames {
            let chunk = (frames - offset).min(chunk_cap);
            self.pull_chunk(
                &mut dst[offset * self.out_channels..(offset + chunk) * self.out_channels],
                chunk,
            );
            offset += chunk;
        }
    }

    pub(crate) fn fill_f32(&mut self, out: &mut [f32]) {
        self.note_cb_frames(out.len());
        self.pull(out);
    }

    pub(crate) fn fill_converted<T>(&mut self, out: &mut [T], mut convert: impl FnMut(f32) -> T) {
        self.note_cb_frames(out.len());
        let channels = self.out_channels;
        let frames = out.len() / channels;
        // `take` lets `pull` borrow `self` mutably while we write the scratch
        // slice; the same allocation is put back for the next callback.
        let mut f32_scratch = std::mem::take(&mut self.f32_scratch);
        if f32_scratch.is_empty() {
            f32_scratch.resize(PREVIEW_CONVERT_CHUNK_FRAMES * channels, 0.0);
        }
        let chunk_frames = (f32_scratch.len() / channels).max(1);
        let mut frame = 0usize;
        while frame < frames {
            let chunk = (frames - frame).min(chunk_frames);
            let samples = chunk * channels;
            self.pull(&mut f32_scratch[..samples]);
            for (dst, &src) in out[frame * channels..(frame + chunk) * channels]
                .iter_mut()
                .zip(f32_scratch[..samples].iter())
            {
                *dst = convert(src);
            }
            frame += chunk;
        }
        self.f32_scratch = f32_scratch;
    }

    pub(crate) fn fill_i16(&mut self, out: &mut [i16]) {
        if self.out_channels == 2 && self.out_rate == SAMPLE_RATE {
            self.note_cb_frames(out.len());
            ClientPreviewSink::fill_i16_output(
                &self.fifo,
                out,
                &mut self.dither_rng,
                &mut self.f32_scratch,
            );
            return;
        }
        self.fill_converted(out, |sample| {
            (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
        });
    }

    pub(crate) fn fill_u16(&mut self, out: &mut [u16]) {
        self.fill_converted(out, |sample| {
            if !sample.is_finite() {
                32768
            } else {
                ((sample.clamp(-1.0, 1.0) * 32768.0 + 32768.0).round()).clamp(0.0, 65535.0) as u16
            }
        });
    }

    pub(crate) fn fill_i32(&mut self, out: &mut [i32]) {
        self.fill_converted(out, |sample| {
            (f64::from(sample.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32
        });
    }

    pub(crate) fn fill_f64(&mut self, out: &mut [f64]) {
        self.fill_converted(out, |sample| {
            if sample.is_finite() {
                f64::from(sample.clamp(-1.0, 1.0))
            } else {
                0.0
            }
        });
    }
}

/// Rank Windows/desktop virtual-cable playback endpoint names so VB-Audio
/// Virtual Cable works regardless of whether Windows names the endpoint
/// `"CABLE Input (VB-Audio Virtual Cable)"`, `"Speakers (VB-Audio Virtual Cable)"`,
/// or `"CABLE In 16 Ch (VB-Audio Virtual Cable)"`. Lower values are preferred
/// (standard 2-ch VB-Cable input before 16-ch or generic virtual cables).
#[inline]
pub fn vbcable_output_match_priority(name: &str) -> Option<u8> {
    let lower = name.to_ascii_lowercase();
    let is_16ch = lower.contains("16 ch") || lower.contains("16ch");
    if lower.contains("cable input") && !is_16ch {
        Some(0)
    } else if lower.contains("vb-audio virtual cable") && !is_16ch {
        Some(1)
    } else if lower.contains("cable in") {
        Some(2)
    } else if lower.contains("vb-audio") || lower.contains("voicemeeter") {
        Some(3)
    } else {
        None
    }
}

/// Find the best available VB-Cable / virtual-cable playback endpoint name on
/// this machine using [`vbcable_output_match_priority`].
#[cfg(not(target_os = "android"))]
pub fn find_vbcable_output_device_name() -> Option<String> {
    let host = cpal::default_host();
    let devices = host.output_devices().ok()?;
    let mut best: Option<(u8, String)> = None;
    for dev in devices {
        let Ok(name) = dev.name() else {
            continue;
        };
        if let Some(prio) = vbcable_output_match_priority(&name) {
            if best.as_ref().map(|(p, _)| prio < *p).unwrap_or(true) {
                best = Some((prio, name));
            }
        }
    }
    best.map(|(_, name)| name)
}

#[cfg(not(target_os = "android"))]
impl ClientPreviewSink {
    #[allow(dead_code)]
    pub fn spawn(fifo: Arc<BurstDecouplerRing>) -> Result<cpal::Stream, String> {
        Self::spawn_preferred_with_cb_frames(fifo, None, None)
    }

    pub(crate) fn fill_i16_output(
        fifo: &BurstDecouplerRing,
        out: &mut [i16],
        dither_rng: &mut u32,
        scratch: &mut [f32],
    ) {
        // Reuse the caller's heap scratch instead of a 16 KB stack array.
        // CPAL callbacks can span several chunks on PulseAudio/ALSA.
        debug_assert!(
            !scratch.is_empty(),
            "fill_i16_output needs a non-empty scratch buffer"
        );
        let mut offset = 0usize;
        while offset < out.len() {
            let chunk = (out.len() - offset).min(scratch.len());
            fifo.pop_exact_or_dither(&mut scratch[..chunk], dither_rng);
            for (dst, &s) in out[offset..offset + chunk]
                .iter_mut()
                .zip(scratch[..chunk].iter())
            {
                *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            }
            offset += chunk;
        }
    }

    /// Spawn playback on the first output device whose name contains
    /// `preferred_name` (e.g. "CABLE Input"), falling back to the default.
    #[allow(dead_code)]
    pub fn spawn_preferred(
        fifo: Arc<BurstDecouplerRing>,
        preferred_name: Option<&str>,
    ) -> Result<cpal::Stream, String> {
        Self::spawn_preferred_with_cb_frames(fifo, preferred_name, None)
    }

    /// Portable variant of [`Self::spawn_preferred`] that also reports the
    /// observed native callback size in 48 kHz-equivalent frames (the clock
    /// rate of the network FIFO) to `observed_cb_frames`.
    pub fn spawn_preferred_with_cb_frames(
        fifo: Arc<BurstDecouplerRing>,
        preferred_name: Option<&str>,
        observed_cb_frames: Option<Arc<AtomicUsize>>,
    ) -> Result<cpal::Stream, String> {
        Self::spawn_preferred_strict_with_cb_frames(fifo, preferred_name, false, observed_cb_frames)
            .map(|(stream, _)| stream)
    }

    /// Spawn a CPAL output sink with error reporting (`stream_error` atomic)
    /// and optional strict matching (`require_preferred = true` fails cleanly
    /// instead of silently falling back to Default PC Speakers — critical for
    /// `VirtualMicForCalls` so call audio never feeds back into PC speakers).
    pub(crate) fn spawn_preferred_strict_with_cb_frames(
        fifo: Arc<BurstDecouplerRing>,
        preferred_name: Option<&str>,
        require_preferred: bool,
        observed_cb_frames: Option<Arc<AtomicUsize>>,
    ) -> Result<(cpal::Stream, Arc<AtomicBool>), String> {
        let host = cpal::default_host();
        let preferred = preferred_name.and_then(|needle| {
            let needle_lower = needle.to_ascii_lowercase();
            let devices: Vec<cpal::Device> = host.output_devices().ok()?.collect();
            devices
                .iter()
                .find(|device| {
                    device
                        .name()
                        .map(|name| name.eq_ignore_ascii_case(needle))
                        .unwrap_or(false)
                })
                .or_else(|| {
                    devices.iter().find(|device| {
                        device
                            .name()
                            .map(|name| name.to_ascii_lowercase().contains(&needle_lower))
                            .unwrap_or(false)
                    })
                })
                .cloned()
        });
        let dev = if require_preferred {
            preferred.ok_or_else(|| {
                format!(
                    "Required output device '{}' not found",
                    preferred_name.unwrap_or("<none>")
                )
            })?
        } else {
            preferred
                .or_else(|| host.default_output_device())
                .ok_or("No output device")?
        };
        let default_cfg = dev.default_output_config().map_err(|e| e.to_string())?;
        let sample_format = default_cfg.sample_format();
        match sample_format {
            cpal::SampleFormat::I16
            | cpal::SampleFormat::U16
            | cpal::SampleFormat::I32
            | cpal::SampleFormat::F32
            | cpal::SampleFormat::F64 => {}
            other => {
                return Err(format!(
                    "Unsupported output sample format {other:?}; \
                     supported formats are I16, U16, I32, F32 and F64"
                ))
            }
        }
        let dev_rate = default_cfg.sample_rate().0.max(1);
        let dev_channels = default_cfg.channels().max(1);

        let low_lat_cfg = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Fixed(240),
        };
        let stereo_default_cfg = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Default,
        };
        let native_fallback_cfg = cpal::StreamConfig {
            channels: dev_channels,
            sample_rate: cpal::SampleRate(dev_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let stream_error = Arc::new(AtomicBool::new(false));
        let build_for_cfg = |cfg: &cpal::StreamConfig| -> Result<cpal::Stream, String> {
            let out_channels = cfg.channels.max(1) as usize;
            let out_rate = cfg.sample_rate.0;
            let make_pull = || {
                PreviewPull::new(
                    Arc::clone(&fifo),
                    out_channels,
                    out_rate,
                    observed_cb_frames.clone(),
                    sample_format,
                )
            };
            let err_flag = Arc::clone(&stream_error);
            let on_err = move |_err| {
                err_flag.store(true, Ordering::Release);
            };
            macro_rules! build_out {
                ($ty:ty, $method:ident) => {{
                    let mut pull = make_pull();
                    dev.build_output_stream(
                        cfg,
                        move |out: &mut [$ty], _: &cpal::OutputCallbackInfo| pull.$method(out),
                        on_err,
                        None,
                    )
                    .map_err(|e| e.to_string())
                }};
            }
            match sample_format {
                cpal::SampleFormat::I16 => build_out!(i16, fill_i16),
                cpal::SampleFormat::U16 => build_out!(u16, fill_u16),
                cpal::SampleFormat::I32 => build_out!(i32, fill_i32),
                cpal::SampleFormat::F64 => build_out!(f64, fill_f64),
                cpal::SampleFormat::F32 => build_out!(f32, fill_f32),
                other => Err(format!(
                    "Unsupported output sample format {other:?}; \
                     supported formats are I16, U16, I32, F32 and F64"
                )),
            }
        };

        let stream = build_for_cfg(&low_lat_cfg)
            .or_else(|_| build_for_cfg(&stereo_default_cfg))
            .or_else(|_| build_for_cfg(&native_fallback_cfg))
            .map_err(|e| format!("Failed to build preview output stream: {e}"))?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((stream, stream_error))
    }
}


/// Smooth pacing gap for capture-fed packets: 85% of the nominal 2.5 ms
/// per-subframe interval. OS callbacks often deliver 10-20 ms of audio at
/// once; spacing packets slightly faster than real time spreads the burst
/// across the callback period while keeping the capture clock in charge.
pub(crate) const CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US: u64 = 2_125;

/// Faster catch-up pacing when the capture ring holds more than 20 ms (8
/// subframes). The added drain rate prevents a callback backlog from becoming
/// permanent latency without dumping the whole burst in under 2 ms.
pub(crate) const CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US: u64 = 1_100;
pub(crate) const CAPTURE_CATCHUP_BACKLOG_SUBFRAMES: usize = 8;
pub(crate) const CAPTURE_CATCHUP_BACKLOG_GAMING_SUBFRAMES: usize = 4;

/// DTX heartbeat cadence. The heartbeat keeps the receiver's NAT mapping and
/// clock alive while the host is silent; it must not depend on the sequence
/// number, because framing can switch between 1- and 2-subframe packets.
pub(crate) const DTX_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(200);

#[inline]
pub(crate) fn dtx_heartbeat_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= DTX_HEARTBEAT_INTERVAL
}

#[inline]
pub(crate) fn capture_min_gap_us_for_mode(
    subframes_per_pkt: usize,
    remaining_subframes: usize,
    gaming_lock: bool,
) -> u64 {
    let count = subframes_per_pkt.max(1) as u64;
    let threshold = if gaming_lock {
        CAPTURE_CATCHUP_BACKLOG_GAMING_SUBFRAMES
    } else {
        CAPTURE_CATCHUP_BACKLOG_SUBFRAMES
    };
    if remaining_subframes > threshold {
        count * CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US
    } else {
        count * CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US
    }
}

#[cfg(test)]
#[inline]
pub(crate) fn capture_min_gap_us(subframes_per_pkt: usize, remaining_subframes: usize) -> u64 {
    capture_min_gap_us_for_mode(subframes_per_pkt, remaining_subframes, false)
}


/// Platform capture-idle threshold before synthesizing silence packets.
/// Windows WASAPI callbacks jitter 10-22 ms and need 80 ms headroom; Linux
/// PipeWire delivers 2.5-5 ms chunks so 40 ms avoids starving clients on pauses.
#[inline]
pub(crate) const fn default_capture_idle_ms(is_windows: bool) -> u64 {
    if is_windows { 80 } else { 40 }
}

/// Decide whether the TX loop should encode 24-bit Master lossless frames.
/// Explicit `StudioLossless24Bit` is always honored; `SmartAuto` promotion to
/// 24-bit is strictly gated on `cached_all_usb` so a newly joined/unmuted Wi-Fi
/// client can never receive 24-bit Master packets even before the next 1 s sweep.
#[inline]
pub(crate) const fn should_use_pcm24(
    profile: QualityProfile,
    dynamic_codec_mode: CodecMode,
    cached_all_usb: bool,
    promoter_is_master_24bit: bool,
) -> bool {
    matches!(profile, QualityProfile::StudioLossless24Bit)
        || (matches!(profile, QualityProfile::SmartAuto)
            && matches!(dynamic_codec_mode, CodecMode::StudioLosslessLpc)
            && cached_all_usb
            && promoter_is_master_24bit)
}

/// Reset all predictive/redundancy histories across a capture-ring overflow trim
/// so no stale pre-gap ADPCM FEC, `TAG_LPC_RED`, Opus RED, or lookahead PCM
/// state can leak across the dropped discontinuity.
#[inline]
pub(crate) fn reset_capture_overflow_history(
    fec_hist_len: &mut usize,
    lpc_red_hist_len: &mut usize,
    opus_red: &mut OpusRedHistory,
    has_prev_subframe: &mut bool,
    prev_f32_subframe: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    *fec_hist_len = 0;
    *lpc_red_hist_len = 0;
    opus_red.clear();
    *has_prev_subframe = false;
    prev_f32_subframe.fill(0.0);
}


/// Drain a non-blocking PCM fd into `ring`.
///
/// One 2.5 ms stereo f32 subframe is 960 bytes. Partial reads are
/// reassembled across loop iterations before the samples are pushed. The
/// 50 ms `poll` timeout is deliberately short: it rechecks `stream_active`,
/// `running` and `sink_generation` even when the sink is completely silent,
/// which is the fix for the old blocking `read_exact` loop hanging forever
/// on a source that never produced a full subframe.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pump_pcm_fd_nonblocking(
    fd: std::os::fd::RawFd,
    ring: &BurstDecouplerRing,
    wakeup: &CaptureWakeup,
    heartbeat_ms: &AtomicU64,
    running: &AtomicBool,
    stream_active: &AtomicBool,
    sink_generation: &AtomicU64,
    generation: u64,
    start_epoch: Instant,
) {
    const SUBFRAME_BYTES: usize = SUBFRAME_STEREO_SAMPLES * 4; // 960
    const MAX_DRAIN_SUBFRAMES: usize = 4;
    let mut byte_buf = [0u8; SUBFRAME_BYTES * MAX_DRAIN_SUBFRAMES];
    let mut f32_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut filled = 0usize;

    // Make the descriptor non-blocking for callers that did not set it.
    // An already non-blocking fd is left as-is.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    while stream_active.load(Ordering::Relaxed)
        && running.load(Ordering::Relaxed)
        && sink_generation.load(Ordering::Acquire) == generation
    {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc == 0 {
            // Timeout: recheck the stop/generation flags (silent sink).
            continue;
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
            && pfd.revents & libc::POLLIN == 0
        {
            break;
        }
        if pfd.revents & libc::POLLIN == 0 {
            continue;
        }

        // Drain up to 4 complete 960 B subframes per poll() wakeup so a 10 ms
        // PipeWire quantum empties cleanly without multiple poll()/notify() hops.
        let n = unsafe {
            libc::read(
                fd,
                byte_buf[filled..].as_mut_ptr() as *mut libc::c_void,
                byte_buf.len() - filled,
            )
        };
        if n > 0 {
            filled += n as usize;
            let mut processed = 0usize;
            while filled - processed >= SUBFRAME_BYTES {
                for (dst, chunk) in f32_buf.iter_mut().zip(
                    byte_buf[processed..processed + SUBFRAME_BYTES]
                        .as_chunks::<4>()
                        .0,
                ) {
                    *dst = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                }
                ring.push_samples(&f32_buf);
                processed += SUBFRAME_BYTES;
            }
            if processed > 0 {
                byte_buf.copy_within(processed..filled, 0);
                filled -= processed;
                heartbeat_ms.store(start_epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                wakeup.notify();
            }
            continue;
        }
        if n == 0 {
            // EOF: writer closed the pipe.
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted
            || err.kind() == std::io::ErrorKind::WouldBlock
        {
            continue;
        }
        break;
    }
}

/// Heap-owned per-stream scratch for the CPAL capture callbacks. The old code
/// allocated `stereo_buf` + `f32_tmp` + `resampled` (~32 KB) on every callback
/// stack; one set is allocated up front and moved into the closure instead.
#[cfg(not(target_os = "android"))]
pub(crate) struct LoopbackCaptureScratch {
    pub(crate) stereo_buf: Box<[f32; 2048]>,
    pub(crate) f32_tmp: Box<[f32; 2048]>,
    pub(crate) resampled: Box<[f32; 4096]>,
}

#[cfg(not(target_os = "android"))]
impl LoopbackCaptureScratch {
    pub(crate) fn new() -> Box<Self> {
        Box::new(Self {
            stereo_buf: Box::new([0.0; 2048]),
            f32_tmp: Box::new([0.0; 2048]),
            resampled: Box::new([0.0; 4096]),
        })
    }
}

/// Convert a `Duration` into a relative Windows `SetWaitableTimer` due time
/// (negative 100-nanosecond ticks). Clamps zero to `-1` (smallest non-zero
/// relative wait) and saturates large durations at `-i64::MAX` so negation
/// never overflows `i64`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) fn duration_to_win_relative_due_time_100ns(duration: Duration) -> i64 {
    let ticks_100ns = duration.as_nanos() / 100;
    let clamped = ticks_100ns.clamp(1, i64::MAX as u128) as i64;
    -clamped
}

/// Validate whether a `winmm` `timeBeginPeriod` return code succeeded
/// (`TIMERR_NOERROR == 0`). Only successful acquisitions may call
/// `timeEndPeriod` on drop so a failed call never underflows the process timer
/// period reference count.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) const fn is_win_time_begin_period_ok(rc: u32) -> bool {
    rc == 0
}

/// RAII guard for Windows `timeBeginPeriod(period_ms)` / `timeEndPeriod(period_ms)`.
/// Pairs `timeEndPeriod` strictly with successful (`TIMERR_NOERROR == 0`)
/// acquisitions so drop can never leak or decrement an unrelated caller's count.
#[cfg(target_os = "windows")]
pub(crate) struct WinTimerPeriodGuard {
    period_ms: u32,
}

#[cfg(target_os = "windows")]
impl WinTimerPeriodGuard {
    pub(crate) fn acquire(period_ms: u32) -> Option<Self> {
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(u_period: u32) -> u32;
        }
        // SAFETY: `timeBeginPeriod` is thread-safe and ref-counted per process.
        let rc = unsafe { timeBeginPeriod(period_ms) };
        is_win_time_begin_period_ok(rc).then_some(Self { period_ms })
    }
}

#[cfg(target_os = "windows")]
impl Drop for WinTimerPeriodGuard {
    fn drop(&mut self) {
        #[link(name = "winmm")]
        extern "system" {
            fn timeEndPeriod(u_period: u32) -> u32;
        }
        // SAFETY: `self` is only constructed after `timeBeginPeriod(self.period_ms)`
        // returned `TIMERR_NOERROR (0)`.
        unsafe {
            let _ = timeEndPeriod(self.period_ms);
        }
    }
}

/// RAII silent WASAPI render stream that keeps the Windows loopback clock
/// active between tracks or while audio playback is paused, preventing WASAPI
/// from suspending loopback callbacks when no other render client is active.
#[cfg(target_os = "windows")]
pub struct WasapiSilentKeepalive {
    pub(crate) _stream: cpal::Stream,
}

#[cfg(target_os = "windows")]
impl WasapiSilentKeepalive {
    pub(crate) fn start(device: &cpal::Device, supported_cfg: &cpal::SupportedStreamConfig) -> Option<Self> {
        let stream_cfg = cpal::StreamConfig {
            channels: supported_cfg.channels(),
            sample_rate: supported_cfg.sample_rate(),
            buffer_size: cpal::BufferSize::Default,
        };
        let stream = match supported_cfg.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [f32], _| data.fill(0.0),
                |_| {},
                None,
            ),
            cpal::SampleFormat::I16 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [i16], _| data.fill(0),
                |_| {},
                None,
            ),
            cpal::SampleFormat::U16 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [u16], _| data.fill(0x8000),
                |_| {},
                None,
            ),
            cpal::SampleFormat::I32 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [i32], _| data.fill(0),
                |_| {},
                None,
            ),
            cpal::SampleFormat::F64 => device.build_output_stream(
                &stream_cfg,
                |data: &mut [f64], _| data.fill(0.0),
                |_| {},
                None,
            ),
            _ => return None,
        }
        .ok()?;
        stream.play().ok()?;
        Some(Self { _stream: stream })
    }
}

#[cfg(not(target_os = "android"))]
pub enum HostCaptureStream {
    #[cfg(target_os = "linux")]
    Process {
        stream_active: Arc<AtomicBool>,
        child_pid: Arc<std::sync::atomic::AtomicU32>,
        child_exited: Arc<AtomicBool>,
        /// True when the capture thread drives a non-blocking `poll` reader.
        /// In that mode the thread owns the child and is joined on drop, so no
        /// detached stale-PID SIGTERM thread is needed.
        uses_nonblocking_poll: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    },
    #[cfg(target_os = "windows")]
    WindowsProcess(crate::app_routing::WindowsProcessLoopbackStream),
    Cpal {
        _stream: cpal::Stream,
        #[cfg(target_os = "windows")]
        _silent_keepalive: Option<WasapiSilentKeepalive>,
        #[cfg(target_os = "windows")]
        _timer_period: Option<WinTimerPeriodGuard>,
    },
}

#[cfg(not(target_os = "android"))]
impl Drop for HostCaptureStream {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let HostCaptureStream::Process {
            stream_active,
            child_pid,
            child_exited,
            uses_nonblocking_poll,
            handle,
        } = self
        {
            stream_active.store(false, Ordering::SeqCst);
            if uses_nonblocking_poll.load(Ordering::SeqCst) {
                // The capture loop rechecks the stop flag every 50 ms poll
                // timeout, so this join is bounded. The loop kills/waits its
                // own child before returning.
                if let Some(handle) = handle.take() {
                    let _ = handle.join();
                }
            } else if !child_exited.load(Ordering::Acquire) {
                // Legacy path: Never SIGTERM a PID that was already reaped:
                // the OS may have recycled it for an unrelated process.
                let pid = child_pid.load(Ordering::Relaxed);
                if pid != 0 {
                    unsafe {
                        libc::kill(pid as i32, libc::SIGTERM);
                    }
                }
            }
        }
    }
}


#[cfg(target_os = "linux")]
static PULSE_SIMPLE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
pub(crate) struct PulseSimpleInFlightGuard {
    flag: &'static AtomicBool,
}

#[cfg(target_os = "linux")]
impl PulseSimpleInFlightGuard {
    pub(crate) fn try_acquire() -> Option<Self> {
        Self::try_acquire_flag(&PULSE_SIMPLE_IN_FLIGHT)
    }

    pub(crate) fn try_acquire_flag(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self { flag })
    }
}

#[cfg(target_os = "linux")]
impl Drop for PulseSimpleInFlightGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl HostEngine {
    #[cfg(target_os = "linux")]
    pub(crate) fn spawn_linux_parec_monitor(
        ring: Arc<BurstDecouplerRing>,
        wakeup: Arc<CaptureWakeup>,
        heartbeat_ms: Arc<AtomicU64>,
        running: Arc<AtomicBool>,
        start_epoch: Instant,
    ) -> Result<HostCaptureStream, String> {
        use std::process::{Command, Stdio};

        let stream_active = Arc::new(AtomicBool::new(true));
        let child_pid = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let child_exited = Arc::new(AtomicBool::new(false));
        let uses_nonblocking_poll = Arc::new(AtomicBool::new(true));

        let capture_active = Arc::clone(&stream_active);
        let capture_pid = Arc::clone(&child_pid);
        let capture_exited = Arc::clone(&child_exited);
        let capture_nonblocking = Arc::clone(&uses_nonblocking_poll);
        let capture_running = Arc::clone(&running);
        let capture_ring = Arc::clone(&ring);
        let capture_wakeup = Arc::clone(&wakeup);
        let capture_heartbeat = Arc::clone(&heartbeat_ms);

        let handle = std::thread::Builder::new()
            .name("as-ultra-linux-parec".into())
            .spawn(move || {
                promote_thread_realtime();

                fn query_default_monitor(running: &AtomicBool) -> Option<String> {
                    if let Some(out) = crate::discovery_and_os::pactl_output_with_timeout(
                        &["get-default-source"],
                        Duration::from_millis(500),
                        Some(running),
                    ) {
                        if out.status.success() {
                            let src = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            if src == "AudioShare_Ultra.monitor" {
                                return Some(src);
                            }
                        }
                    }
                    crate::discovery_and_os::pactl_output_with_timeout(
                        &["get-default-sink"],
                        Duration::from_millis(500),
                        Some(running),
                    )
                    .and_then(|o| {
                        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        if s.is_empty() {
                            None
                        } else {
                            Some(format!("{}.monitor", s))
                        }
                    })
                }

                // Watch default-sink changes via event-driven `pactl subscribe`
                // on a dedicated, non-real-time thread (joined cleanly when
                // `_sink_monitor` drops). Never spawn `pactl` from the RT
                // capture thread: a 10-100ms subprocess stall would drop audio.
                let initial_monitor = query_default_monitor(&capture_active)
                    .unwrap_or_else(|| "@DEFAULT_MONITOR@".to_string());
                let query_active = Arc::clone(&capture_active);
                let _sink_monitor = crate::hal::LinuxPactlSubscribeMonitor::start(
                    Arc::clone(&capture_running),
                    Arc::clone(&capture_active),
                    initial_monitor,
                    move || query_default_monitor(&query_active),
                );
                let latest_monitor = _sink_monitor.endpoint_name_handle();
                let sink_generation = _sink_monitor.generation_handle();

                let mut consecutive_empty_exits: u32 = 0;
                while capture_active.load(Ordering::SeqCst)
                    && capture_running.load(Ordering::Relaxed)
                {
                    let generation = sink_generation.load(Ordering::Acquire);
                    let current_monitor = latest_monitor
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .unwrap_or_else(|| "@DEFAULT_MONITOR@".to_string());
                    capture_exited.store(false, Ordering::Release);

                    // 1. Preferred: PipeWire/PulseAudio `parec` captured at
                    //    low latency. A non-blocking poll reader drains its
                    //    stdout so a silent sink cannot wedge the thread.
                    let child = Command::new("parec")
                        .env("PIPEWIRE_LATENCY", "120/48000")
                        .args([
                            "--raw",
                            "--format=float32le",
                            "--rate=48000",
                            "--channels=2",
                            "--latency-msec=3",
                            "--process-time-msec=2",
                            &format!("--device={}", current_monitor),
                        ])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn();

                    match child {
                        Ok(mut child) => {
                            capture_nonblocking.store(true, Ordering::SeqCst);
                            capture_pid.store(child.id(), Ordering::Relaxed);
                            let spawned_at = Instant::now();
                            let hb_before = capture_heartbeat.load(Ordering::Relaxed);
                            if let Some(stdout) = child.stdout.take() {
                                use std::os::fd::AsRawFd;
                                pump_pcm_fd_nonblocking(
                                    stdout.as_raw_fd(),
                                    &capture_ring,
                                    &capture_wakeup,
                                    &capture_heartbeat,
                                    &capture_running,
                                    &capture_active,
                                    &sink_generation,
                                    generation,
                                    start_epoch,
                                );
                            }
                            capture_pid.store(0, Ordering::Relaxed);
                            // The capture thread owns the child: no detached
                            // stale-PID kill thread is needed.
                            let _ = child.kill();
                            let _ = child.wait();
                            capture_exited.store(true, Ordering::Release);
                            // If `parec` died immediately without emitting any
                            // samples (e.g. broken pipewire-pulse shim), try
                            // the in-process libpulse-simple fallback instead
                            // of tight-loop respawning `parec` 20x/sec.
                            if capture_heartbeat.load(Ordering::Relaxed) != hb_before
                                || sink_generation.load(Ordering::Acquire) != generation
                            {
                                consecutive_empty_exits = 0;
                            }
                            if spawned_at.elapsed() < Duration::from_millis(200)
                                && capture_heartbeat.load(Ordering::Relaxed) == hb_before
                                && capture_active.load(Ordering::SeqCst)
                                && capture_running.load(Ordering::Relaxed)
                                && sink_generation.load(Ordering::Acquire) == generation
                            {
                                consecutive_empty_exits = consecutive_empty_exits.saturating_add(1);
                                capture_nonblocking.store(false, Ordering::SeqCst);
                                if capture_active.load(Ordering::SeqCst)
                                    && capture_running.load(Ordering::Relaxed)
                                {
                                    let _ = Self::try_inprocess_pulse_simple_capture(
                                        &current_monitor,
                                        &capture_ring,
                                        &capture_wakeup,
                                        &capture_heartbeat,
                                        &capture_running,
                                        &capture_active,
                                        start_epoch,
                                        &sink_generation,
                                        generation,
                                    );
                                }
                                capture_nonblocking.store(true, Ordering::SeqCst);
                            }
                        }
                        Err(_) => {
                            // 2. Fallback: direct in-process
                            //    libpulse-simple.so.0 only when `parec` could
                            //    not be spawned at all. `pa_simple_read` is
                            //    blocking on a silent sink, so mark the thread
                            //    non-joinable on Drop to prevent stop() deadlock.
                            capture_nonblocking.store(false, Ordering::SeqCst);
                            let ran_pulse = capture_active.load(Ordering::SeqCst)
                                && capture_running.load(Ordering::Relaxed)
                                && Self::try_inprocess_pulse_simple_capture(
                                    &current_monitor,
                                    &capture_ring,
                                    &capture_wakeup,
                                    &capture_heartbeat,
                                    &capture_running,
                                    &capture_active,
                                    start_epoch,
                                    &sink_generation,
                                    generation,
                                );
                            capture_nonblocking.store(true, Ordering::SeqCst);
                            if ran_pulse
                                && capture_active.load(Ordering::Relaxed)
                                && capture_running.load(Ordering::Relaxed)
                            {
                                let mut rem = Duration::from_millis(50);
                                while !rem.is_zero()
                                    && capture_active.load(Ordering::SeqCst)
                                    && capture_running.load(Ordering::Relaxed)
                                {
                                    let step = rem.min(Duration::from_millis(25));
                                    std::thread::sleep(step);
                                    rem = rem.saturating_sub(step);
                                }
                            }
                        }
                    }

                    if capture_active.load(Ordering::SeqCst)
                        && capture_running.load(Ordering::Relaxed)
                        && sink_generation.load(Ordering::Acquire) == generation
                    {
                        let backoff_ms =
                            (50u64 << consecutive_empty_exits.saturating_sub(1).min(6)).min(2_000);
                        let mut rem = Duration::from_millis(backoff_ms);
                        while !rem.is_zero()
                            && capture_active.load(Ordering::SeqCst)
                            && capture_running.load(Ordering::Relaxed)
                            && sink_generation.load(Ordering::Acquire) == generation
                        {
                            let step = rem.min(Duration::from_millis(25));
                            std::thread::sleep(step);
                            rem = rem.saturating_sub(step);
                        }
                    }
                }

                capture_active.store(false, Ordering::Release);
            })
            .map_err(|e| format!("Failed to spawn parec reader thread: {}", e))?;

        Ok(HostCaptureStream::Process {
            stream_active,
            child_pid,
            child_exited,
            uses_nonblocking_poll,
            handle: Some(handle),
        })
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_inprocess_pulse_simple_capture(
        monitor_name: &str,
        ring: &Arc<BurstDecouplerRing>,
        wakeup: &Arc<CaptureWakeup>,
        heartbeat_ms: &Arc<AtomicU64>,
        running: &Arc<AtomicBool>,
        stream_active: &Arc<AtomicBool>,
        start_epoch: Instant,
        sink_generation: &Arc<AtomicU64>,
        generation: u64,
    ) -> bool {
        #[repr(C)]
        struct PaSampleSpec {
            format: i32,
            rate: u32,
            channels: u8,
        }
        #[repr(C)]
        struct PaBufferAttr {
            maxlength: u32,
            tlength: u32,
            prebuf: u32,
            minreq: u32,
            fragsize: u32,
        }
        type FnPaSimpleNew = unsafe extern "C" fn(
            *const i8,
            *const i8,
            i32,
            *const i8,
            *const i8,
            *const PaSampleSpec,
            *const core::ffi::c_void,
            *const PaBufferAttr,
            *mut i32,
        ) -> *mut core::ffi::c_void;
        type FnPaSimpleRead =
            unsafe extern "C" fn(*mut core::ffi::c_void, *mut u8, usize, *mut i32) -> i32;
        type FnPaSimpleFree = unsafe extern "C" fn(*mut core::ffi::c_void);

        // Bound blocking `pa_simple_read` fallback to at most one in-flight
        // session so repeated start/stop cycles while a silent monitor sink
        // wedges `pa_simple_read` cannot leak unbounded RT threads and
        // PulseAudio client handles.
        let Some(_in_flight_guard) = PulseSimpleInFlightGuard::try_acquire() else {
            return false;
        };

        static PULSE_SIMPLE_LIB: OnceLock<usize> = OnceLock::new();

        unsafe {
            let lib_addr = *PULSE_SIMPLE_LIB.get_or_init(|| {
                libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_LAZY) as usize
            });
            if lib_addr == 0 {
                return false;
            }
            let lib = lib_addr as *mut core::ffi::c_void;
            let p_new = libc::dlsym(lib, c"pa_simple_new".as_ptr());
            let p_read = libc::dlsym(lib, c"pa_simple_read".as_ptr());
            let p_free = libc::dlsym(lib, c"pa_simple_free".as_ptr());
            if p_new.is_null() || p_read.is_null() || p_free.is_null() {
                return false;
            }
            let pa_new: FnPaSimpleNew = core::mem::transmute(p_new);
            let pa_read: FnPaSimpleRead = core::mem::transmute(p_read);
            let pa_free: FnPaSimpleFree = core::mem::transmute(p_free);

            let dev_cstr = if monitor_name.is_empty() || monitor_name == "@DEFAULT_MONITOR@" {
                None
            } else {
                std::ffi::CString::new(monitor_name).ok()
            };
            let dev_ptr = dev_cstr
                .as_ref()
                .map(|c| c.as_ptr())
                .unwrap_or(core::ptr::null());

            let ss = PaSampleSpec {
                format: 5, // PA_SAMPLE_FLOAT32LE = 5
                rate: 48_000,
                channels: 2,
            };
            let attr = PaBufferAttr {
                // CRITICAL: Must be >= 64KB so PipeWire/PulseAudio 10-20ms app quantums
                // never overflow the server ringbuffer while we drain 960B (2.5ms) fragments!
                maxlength: 65_536,
                tlength: u32::MAX,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: (SUBFRAME_STEREO_SAMPLES * 4) as u32, // Exact 2.5ms (960B) DMA fragment!
            };
            let mut err = 0i32;
            let handle = pa_new(
                core::ptr::null(),
                c"AudioShare Ultra".as_ptr(),
                2, // PA_STREAM_RECORD = 2
                dev_ptr,
                c"2.5ms Lossless Monitor".as_ptr(),
                &ss,
                core::ptr::null(),
                &attr,
                &mut err,
            );
            if handle.is_null() {
                return false;
            }

            let mut f32_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            while stream_active.load(Ordering::SeqCst) && running.load(Ordering::Relaxed) {
                if pa_read(
                    handle,
                    f32_buf.as_mut_ptr() as *mut u8,
                    SUBFRAME_STEREO_SAMPLES * 4,
                    &mut err,
                ) < 0
                {
                    break;
                }
                heartbeat_ms.store(start_epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                ring.push_samples(&f32_buf);
                wakeup.notify();
                // The watcher thread resolves sink changes off this
                // real-time path; reopening is cheap once it signals.
                if sink_generation.load(Ordering::Acquire) != generation {
                    break;
                }
            }
            pa_free(handle);
            true
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn spawn_loopback_capture(
        ring: Arc<BurstDecouplerRing>,
        wakeup: Arc<CaptureWakeup>,
        heartbeat_ms: Arc<AtomicU64>,
        stream_error: Arc<AtomicBool>,
        running: Arc<AtomicBool>,
        start_epoch: Instant,
    ) -> Result<HostCaptureStream, String> {
        #[cfg(not(target_os = "linux"))]
        let _ = &running;
        #[cfg(target_os = "linux")]
        {
            // Spawn native PipeWire / PulseAudio 3ms desktop speaker monitor stream (`@DEFAULT_MONITOR@`)
            if let Ok(stream) = Self::spawn_linux_parec_monitor(
                Arc::clone(&ring),
                Arc::clone(&wakeup),
                Arc::clone(&heartbeat_ms),
                Arc::clone(&running),
                start_epoch,
            ) {
                return Ok(stream);
            }
        }

        let host = cpal::default_host();

        #[cfg(target_os = "windows")]
        let device = host
            .default_output_device()
            .ok_or_else(|| "No Windows audio output endpoint found".to_string())?;

        #[cfg(not(target_os = "windows"))]
        let device = host
            .default_input_device()
            .ok_or_else(|| "No Linux audio capture endpoint found".to_string())?;

        let supported_cfg = if cfg!(target_os = "windows") {
            device
                .default_output_config()
                .map_err(|e| format!("Output config error: {}", e))?
        } else {
            device
                .default_input_config()
                .map_err(|e| format!("Input config error: {}", e))?
        };

        let channels = supported_cfg.channels() as usize;
        let src_rate = supported_cfg.sample_rate().0;
        let sample_format = supported_cfg.sample_format();
        if !matches!(
            sample_format,
            cpal::SampleFormat::I8
                | cpal::SampleFormat::U8
                | cpal::SampleFormat::I16
                | cpal::SampleFormat::U16
                | cpal::SampleFormat::I32
                | cpal::SampleFormat::U32
                | cpal::SampleFormat::F32
                | cpal::SampleFormat::F64
        ) {
            return Err(format!(
                "Unsupported loopback capture sample format {sample_format:?}"
            ));
        }

        stream_error.store(false, Ordering::Relaxed);

        let build_for_buf = |buffer_size: cpal::BufferSize| -> Result<cpal::Stream, cpal::BuildStreamError> {
            let stream_cfg = cpal::StreamConfig {
                channels: channels as u16,
                sample_rate: cpal::SampleRate(src_rate),
                buffer_size,
            };

            // Use our 4-Point Hermite Cubic Fractional Interpolator for alias-free 44.1k/96k -> 48k conversion
            let mut host_resampler = audioshare_protocol::dsp::ClockDriftResampler::new();
            // Configure exact input->output rates so the anti-aliasing LPF engages
            // automatically for 96/192 kHz capture endpoints.
            host_resampler.set_sample_rates(src_rate, SAMPLE_RATE);
            // Ensure `chunk_frames` never produces more than 2000 output stereo
            // frames into the 4096-sample `resampled` buffer when `src_rate < 48kHz`.
            let ratio_cap = ((2000.0 * host_resampler.ratio).floor() as usize).max(1);

            // One heap allocation per stream, moved into the callback closure: no
            // 32 KB of stack scratch is laid down on every audio callback.
            macro_rules! build_cap {
                ($ty:ty, |$s:ident| $conv:expr) => {
                    build_cap!(@inner $ty, |src, tmp| {
                        for (d, &$s) in tmp[..src.len()].iter_mut().zip(src) {
                            *d = $conv;
                        }
                        &tmp[..src.len()]
                    })
                };
                (@inner $ty:ty, |$src:ident, $tmp:ident| $prep:expr) => {{
                    let heartbeat = Arc::clone(&heartbeat_ms);
                    let ring_buf = Arc::clone(&ring);
                    let err_flag = Arc::clone(&stream_error);
                    let wakeup = Arc::clone(&wakeup);
                    let mut scratch = LoopbackCaptureScratch::new();
                    device.build_input_stream(
                        &stream_cfg,
                        move |data: &[$ty], _: &cpal::InputCallbackInfo| {
                            heartbeat.store(
                                start_epoch.elapsed().as_millis() as u64,
                                Ordering::Relaxed,
                            );
                            let ch = channels.max(1);
                            let in_frames = data.len() / ch;
                            let max_chunk_frames = (2048 / ch).min(1024).min(ratio_cap).max(1);
                            let mut frame_offset = 0usize;
                            while frame_offset < in_frames {
                                let chunk_frames =
                                    (in_frames - frame_offset).min(max_chunk_frames);
                                let $src = &data
                                    [frame_offset * ch..(frame_offset + chunk_frames) * ch];
                                let $tmp = &mut scratch.f32_tmp[..];
                                let f32_src: &[f32] = $prep;
                                downmix_to_stereo(
                                    f32_src,
                                    ch,
                                    &mut scratch.stereo_buf[..chunk_frames * 2],
                                );
                                if src_rate == SAMPLE_RATE {
                                    ring_buf.push_samples(&scratch.stereo_buf[..chunk_frames * 2]);
                                } else {
                                    let out_frames = host_resampler.process(
                                        &scratch.stereo_buf[..chunk_frames * 2],
                                        &mut scratch.resampled[..],
                                    );
                                    ring_buf.push_samples(&scratch.resampled[..out_frames * 2]);
                                }
                                frame_offset += chunk_frames;
                            }
                            if in_frames > 0 {
                                wakeup.notify();
                            }
                        },
                        move |_| {
                            err_flag.store(true, Ordering::Release);
                        },
                        None,
                    )
                }};
            }
            match sample_format {
                cpal::SampleFormat::I8 => build_cap!(i8, |s| (s as f32) * (1.0 / 128.0)),
                cpal::SampleFormat::U8 => build_cap!(u8, |s| ((s as f32) - 128.0) * (1.0 / 128.0)),
                cpal::SampleFormat::I16 => build_cap!(i16, |s| (s as f32) * (1.0 / 32768.0)),
                cpal::SampleFormat::U16 => build_cap!(u16, |s| ((s as f32) - 32768.0) * (1.0 / 32768.0)),
                cpal::SampleFormat::I32 => build_cap!(i32, |s| i32_capture_to_f32(s)),
                cpal::SampleFormat::U32 => build_cap!(u32, |s| u32_capture_to_f32(s)),
                cpal::SampleFormat::F64 => build_cap!(f64, |s| s as f32),
                cpal::SampleFormat::F32 => build_cap!(@inner f32, |src, _tmp| src),
                _ => {
                    // Validated above; cpal's enum is non-exhaustive.
                    unreachable!("unsupported loopback capture sample format");
                }
            }
        };

        let stream = build_for_buf(cpal::BufferSize::Fixed(120))
            .or_else(|_| build_for_buf(cpal::BufferSize::Fixed(240)))
            .or_else(|_| build_for_buf(cpal::BufferSize::Default))
            .map_err(|e| format!("Failed to build loopback stream: {}", e))?;

        #[cfg(target_os = "windows")]
        let _timer_period = WinTimerPeriodGuard::acquire(1);

        #[cfg(target_os = "windows")]
        let _silent_keepalive = WasapiSilentKeepalive::start(&device, &supported_cfg);

        stream
            .play()
            .map_err(|e| format!("Failed to start loopback stream: {}", e))?;
        Ok(HostCaptureStream::Cpal {
            _stream: stream,
            #[cfg(target_os = "windows")]
            _silent_keepalive,
            #[cfg(target_os = "windows")]
            _timer_period,
        })
    }

}

/// Classify whether a subframe peak exceeds the Smart DTX silence floor:
/// `-100 dBFS` (`1.0e-5`) for 24-bit Master, `-88.0 dBFS` (`4.0e-5`) for 16-bit/compressed.
#[inline]
pub(crate) fn is_subframe_audio_active(peak_f32: f32, use_pcm24: bool) -> bool {
    if use_pcm24 {
        peak_f32 > 1.0e-5
    } else {
        peak_f32 > 4.0e-5
    }
}

/// Apply a smooth raised-cosine fade-in across `frames` stereo frames (e.g.
/// 32 frames = 0.67 ms at 48 kHz) after a capture ring overflow discard so the
/// receiver hears zero click across the discontinuity.
#[inline]
pub(crate) fn apply_raised_cosine_fade_in(pcm: &mut [f32; SUBFRAME_STEREO_SAMPLES], frames: usize) {
    let n = frames.min(SUBFRAME_FRAMES);
    if n == 0 {
        return;
    }
    for i in 0..n {
        let alpha = (i as f32) / (n as f32);
        let w = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
        pcm[i * 2] *= w;
        pcm[i * 2 + 1] *= w;
    }
}

/// Convert a 32-bit PCM capture sample into the protocol's ±1.0 f32 domain.
/// `i32::MIN` maps exactly to -1.0 and `i32::MAX` rounds to +1.0.
///
/// The cpal capture path is desktop-only; Android uses AAudio instead.
#[cfg_attr(target_os = "android", allow(dead_code))]
#[inline]
pub(crate) fn i32_capture_to_f32(sample: i32) -> f32 {
    ((sample as f64) * (1.0 / 2_147_483_648.0)) as f32
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[inline]
pub(crate) fn u32_capture_to_f32(sample: u32) -> f32 {
    (((sample as f64) - 2_147_483_648.0) * (1.0 / 2_147_483_648.0)) as f32
}

#[cfg(test)]
mod win_rt_tests {
    use super::*;

    #[test]
    fn win_relative_due_time_clamps_zero_and_converts_subms() {
        assert_eq!(duration_to_win_relative_due_time_100ns(Duration::ZERO), -1);
        assert_eq!(
            duration_to_win_relative_due_time_100ns(Duration::from_nanos(50)),
            -1
        );
        assert_eq!(
            duration_to_win_relative_due_time_100ns(Duration::from_nanos(100)),
            -1
        );
        assert_eq!(
            duration_to_win_relative_due_time_100ns(Duration::from_micros(2500)),
            -25_000
        );
        assert_eq!(
            duration_to_win_relative_due_time_100ns(Duration::from_millis(1)),
            -10_000
        );
    }

    #[test]
    fn win_relative_due_time_saturates_without_overflow() {
        assert_eq!(
            duration_to_win_relative_due_time_100ns(Duration::MAX),
            -i64::MAX
        );
    }

    #[test]
    fn win_time_begin_period_only_accepts_timerr_noerror() {
        assert!(is_win_time_begin_period_ok(0));
        assert!(!is_win_time_begin_period_ok(1));
        assert!(!is_win_time_begin_period_ok(97)); // TIMERR_NOCANDO
        assert!(!is_win_time_begin_period_ok(u32::MAX));
    }
}

