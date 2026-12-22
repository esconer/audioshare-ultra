//! Steady-state zero-allocation proof tests for AudioShare RX & DSP hot paths.
//!
//! Uses a lock-free `#[global_allocator]` wrapping `std::alloc::System` with
//! `AtomicUsize` per-thread filtering (`pthread_self` / `GetCurrentThreadId`)
//! and allocation counters (zero TLS, zero locks inside `alloc` / `realloc` /
//! `dealloc`). A dedicated sanity self-check proves that a deliberate heap
//! allocation inside the measurement window is actually observed so the harness
//! cannot pass vacuously.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use audioshare_client_engine::{
    vu_peak_percent, LateDropCushionTracker, RxCore, RxCoreConfig,
};
use audioshare_protocol::bundle::{pack_bundle, unpack_bundle};
use audioshare_protocol::crypto::{CipherSuite, SessionKey, AEAD_TAG_LEN, NONCE_SALT_LEN};
use audioshare_protocol::dsp::ClockDriftResampler;
use audioshare_protocol::lpc_lossless::{
    decode_lossless_subframe, encode_lossless_subframe, MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::sync_and_eq::NoiseShapedQuantizer;
use audioshare_protocol::wire::{
    CodecMode, ParsedPacket, WireHeader, HEADER_AAD_LEN, HEADER_LEN,
};
use audioshare_protocol::{SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

/// Steady-state iterations per hot-path proof (strictly >= 500).
const STEADY_STATE_ITERS: usize = 1000;
const WARMUP_ITERS: usize = 64;

/// Lock-free global allocating wrapper for heap-allocation counting.
struct CountingAllocator;

static TRACKED_THREAD: AtomicUsize = AtomicUsize::new(0);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static REALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL_ALLOC: CountingAllocator = CountingAllocator;

/// Returns a nonzero OS thread identifier without using TLS, locks, or heap
/// allocation so it is safe to call from inside `GlobalAlloc`.
#[inline]
fn current_thread_id() -> usize {
    #[cfg(unix)]
    {
        extern "C" {
            fn pthread_self() -> usize;
        }
        // SAFETY: `pthread_self` is async-signal-safe, allocation-free, and
        // returns a nonzero identifier for the calling POSIX thread.
        unsafe { pthread_self() }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        // SAFETY: `GetCurrentThreadId` is allocation-free and returns the
        // calling thread's identifier.
        unsafe { GetCurrentThreadId() as usize }
    }
    #[cfg(not(any(unix, windows)))]
    {
        1
    }
}

// SAFETY: Every call delegates directly to `std::alloc::System` with the exact
// same layout/pointer contract. Only lock-free atomic loads/adds and
// allocation-free `current_thread_id()` calls are performed; no TLS, locks, or
// allocations occur inside the allocator hooks.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let tracked = TRACKED_THREAD.load(Ordering::Relaxed);
        if tracked != 0 && tracked == current_thread_id() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let tracked = TRACKED_THREAD.load(Ordering::Relaxed);
        if tracked != 0 && tracked == current_thread_id() {
            REALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// Runs `f` inside a lock-free, per-thread allocation-counting window and
/// returns `(allocs, reallocs)` for the calling thread only.
fn measure_allocs<R>(f: impl FnOnce() -> R) -> (usize, usize) {
    let tid = current_thread_id();
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    REALLOC_COUNT.store(0, Ordering::SeqCst);
    TRACKED_THREAD.store(tid, Ordering::SeqCst);
    let _res = black_box(f());
    TRACKED_THREAD.store(0, Ordering::SeqCst);
    let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    let reallocs = REALLOC_COUNT.load(Ordering::SeqCst);
    (allocs, reallocs)
}

fn fill_stereo_test_f32(buf: &mut [f32; SUBFRAME_STEREO_SAMPLES], seed_offset: usize) {
    for frame in 0..SUBFRAME_FRAMES {
        let t = ((frame + seed_offset) as f32) * (1.0 / 48_000.0);
        let l = (t * 440.0 * std::f32::consts::TAU).sin() * 0.45;
        let r = (t * 660.0 * std::f32::consts::TAU).sin() * 0.35;
        buf[frame * 2] = l;
        buf[frame * 2 + 1] = r;
    }
}

fn fill_stereo_test_i16(buf: &mut [i16; SUBFRAME_STEREO_SAMPLES], seed_offset: usize) {
    for frame in 0..SUBFRAME_FRAMES {
        let t = ((frame + seed_offset) as f32) * (1.0 / 48_000.0);
        let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 14_000.0) as i16;
        let r = ((t * 660.0 * std::f32::consts::TAU).sin() * 11_000.0) as i16;
        buf[frame * 2] = l;
        buf[frame * 2 + 1] = r;
    }
}

fn build_encrypted_audio_datagram(
    key: &SessionKey,
    seq: u16,
    tx_timestamp_us: u32,
    plaintext: &[u8],
    out_datagram: &mut [u8],
) -> usize {
    let header = WireHeader {
        mode: CodecMode::StudioLosslessLpc,
        subframe_count: 1,
        encrypted: true,
        sequence: seq,
        tx_timestamp_us,
        primary_len: plaintext.len() as u16,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 1,
        header_crc16: 0,
    };
    let mut hdr_bytes = [0u8; HEADER_LEN];
    header.encode(&mut hdr_bytes);
    let hdr_16: [u8; HEADER_AAD_LEN] = hdr_bytes[..HEADER_AAD_LEN]
        .try_into()
        .expect("16-byte AAD slice");

    let payload_end = HEADER_LEN + plaintext.len();
    out_datagram[..HEADER_LEN].copy_from_slice(&hdr_bytes);
    out_datagram[HEADER_LEN..payload_end].copy_from_slice(plaintext);

    let (salt, tag) =
        key.encrypt_audio_in_place(&hdr_16, &header, &mut out_datagram[HEADER_LEN..payload_end]);
    out_datagram[payload_end..payload_end + NONCE_SALT_LEN].copy_from_slice(&salt);
    out_datagram[payload_end + NONCE_SALT_LEN..payload_end + NONCE_SALT_LEN + AEAD_TAG_LEN]
        .copy_from_slice(&tag);
    payload_end + NONCE_SALT_LEN + AEAD_TAG_LEN
}

fn sanity_self_check_counts_deliberate_allocation() {
    let (allocs, reallocs) = measure_allocs(|| {
        let boxed = black_box(Box::new(1u64));
        black_box(*boxed)
    });
    assert!(
        allocs >= 1,
        "CountingAllocator must observe deliberate Box::new(1u64); got allocs={allocs}, reallocs={reallocs}"
    );
}

fn clock_drift_resampler_nominal_and_active_drift_zero_alloc() {
    let mut input = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    fill_stereo_test_f32(&mut input, 0);
    let mut output = [0.0f32; 512];

    // 1. Nominal unity fast path (ratio = 1.0)
    let mut resampler_nominal = ClockDriftResampler::new();
    resampler_nominal.base_ratio = 1.0;
    resampler_nominal.ratio = 1.0;
    for _ in 0..WARMUP_ITERS {
        let n = resampler_nominal.process(black_box(&input), &mut output);
        black_box(n);
    }
    let (allocs, reallocs) = measure_allocs(|| {
        let mut total = 0usize;
        for _ in 0..STEADY_STATE_ITERS {
            total += resampler_nominal.process(black_box(&input), &mut output);
        }
        black_box(total)
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "ClockDriftResampler nominal 1.0 path allocated"
    );

    // 2. Active drift ratio path (ratio = 1.0005) + DLL clock loop updates
    let mut resampler_drift = ClockDriftResampler::new();
    resampler_drift.base_ratio = 1.0;
    resampler_drift.ratio = 1.0005;
    for _ in 0..WARMUP_ITERS {
        resampler_drift.update_clock_loop(4.1, 4.0);
        let n = resampler_drift.process(black_box(&input), &mut output);
        black_box(n);
    }
    let (allocs, reallocs) = measure_allocs(|| {
        let mut total = 0usize;
        for _ in 0..STEADY_STATE_ITERS {
            resampler_drift.update_clock_loop(4.1, 4.0);
            total += resampler_drift.process(black_box(&input), &mut output);
        }
        black_box(total)
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "ClockDriftResampler active drift 1.0005 path allocated"
    );
}

fn noise_shaped_quantizer_zero_alloc() {
    let mut quantizer = NoiseShapedQuantizer::new();
    let mut src = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut dst = [0i16; SUBFRAME_STEREO_SAMPLES];
    fill_stereo_test_f32(&mut src, 12);

    for _ in 0..WARMUP_ITERS {
        let peak = quantizer.quantize_stereo_subframe(black_box(&src), &mut dst);
        black_box(peak);
    }
    let (allocs, reallocs) = measure_allocs(|| {
        let mut peak_acc = 0i32;
        for _ in 0..STEADY_STATE_ITERS {
            peak_acc += quantizer.quantize_stereo_subframe(black_box(&src), &mut dst) as i32;
        }
        black_box(peak_acc)
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "NoiseShapedQuantizer::quantize_stereo_subframe allocated"
    );
}

fn lpc_lossless_encode_decode_roundtrip_zero_alloc() {
    let mut pcm_in = [0i16; SUBFRAME_STEREO_SAMPLES];
    let mut pcm_out = [0i16; SUBFRAME_STEREO_SAMPLES];
    let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    fill_stereo_test_i16(&mut pcm_in, 37);

    for _ in 0..WARMUP_ITERS {
        let len = encode_lossless_subframe(black_box(&pcm_in), &mut encoded);
        decode_lossless_subframe(&encoded[..len], &mut pcm_out).expect("lossless decode warmup");
        assert_eq!(pcm_in, pcm_out);
    }

    let (allocs, reallocs) = measure_allocs(|| {
        let mut ok_count = 0usize;
        for _ in 0..STEADY_STATE_ITERS {
            let len = encode_lossless_subframe(black_box(&pcm_in), &mut encoded);
            if decode_lossless_subframe(&encoded[..len], &mut pcm_out).is_ok() {
                ok_count += 1;
            }
            black_box(&pcm_out[0]);
        }
        ok_count
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "lpc_lossless encode/decode round-trip allocated"
    );
}

fn bundle_pack_unpack_zero_alloc() {
    let frame_a = [0x11u8; 64];
    let frame_b = [0x22u8; 48];
    let frame_c = [0x33u8; 32];
    let frames: [&[u8]; 3] = [&frame_a, &frame_b, &frame_c];
    let mut bundle_buf = [0u8; 512];

    for _ in 0..WARMUP_ITERS {
        let n = pack_bundle(&frames, &mut bundle_buf).expect("pack_bundle warmup");
        let unpacked = unpack_bundle(&bundle_buf[..n]).expect("unpack_bundle warmup");
        assert_eq!(unpacked.as_slice().len(), 3);
    }

    let (allocs, reallocs) = measure_allocs(|| {
        let mut count = 0usize;
        for _ in 0..STEADY_STATE_ITERS {
            if let Ok(n) = pack_bundle(black_box(&frames), &mut bundle_buf) {
                if let Ok(unpacked) = unpack_bundle(&bundle_buf[..n]) {
                    count += unpacked.as_slice().len();
                }
            }
        }
        black_box(count)
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "bundle pack/unpack hot path allocated"
    );
}

fn crypto_chacha20_and_aes128_gcm_decrypt_parse_zero_alloc() {
    let plaintext = [0x5Au8; 160];
    let mut template = [0u8; 512];
    let mut scratch = [0u8; 512];

    for suite in [CipherSuite::ChaCha20Poly1305, CipherSuite::Aes128Gcm] {
        let tx_key = SessionKey::from_pin_with_suite("4829", suite);
        let rx_key = tx_key.clone();
        let pkt_len = build_encrypted_audio_datagram(&tx_key, 42, 123_456, &plaintext, &mut template);

        for _ in 0..WARMUP_ITERS {
            scratch[..pkt_len].copy_from_slice(&template[..pkt_len]);
            let parsed = ParsedPacket::parse_and_decrypt(&mut scratch[..pkt_len], Some(&rx_key))
                .expect("decrypt+parse warmup");
            assert_eq!(parsed.primary_payload, &plaintext[..]);
        }

        let (allocs, reallocs) = measure_allocs(|| {
            let mut verified = 0usize;
            for _ in 0..STEADY_STATE_ITERS {
                scratch[..pkt_len].copy_from_slice(&template[..pkt_len]);
                if let Ok(parsed) =
                    ParsedPacket::parse_and_decrypt(&mut scratch[..pkt_len], Some(&rx_key))
                {
                    verified += parsed.primary_payload.len();
                }
            }
            black_box(verified)
        });
        assert_eq!(
            (allocs, reallocs),
            (0, 0),
            "ParsedPacket::parse_and_decrypt allocated for suite {suite:?}"
        );
    }
}

fn client_engine_rx_core_and_clock_helpers_zero_alloc() {
    let start = Instant::now();
    let config = RxCoreConfig::production(4.0, false);
    let mut rx = RxCore::new(config, 48_000, start);
    let mut tracker = LateDropCushionTracker::new();
    let mut subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    fill_stereo_test_f32(&mut subframe, 7);

    // Warm up RxCore and clock helper state.
    for i in 0..WARMUP_ITERS {
        let now = start + Duration::from_micros((i as u64) * 2_500);
        let seq = i as u16;
        rx.observe_pkt_subframe_count(1);
        let _ = rx.observe_packet_timing(i as u32 * 2_500, i as u32 * 2_500, true, false, 1.0, now, true);
        let _ = rx.resample_and_push(&subframe);
        let _ = rx.step_clock_sample(false, 4.0, 1.0, 0.5, 0.0, now);
        tracker.record_played_concealed(seq);
        let _ = tracker.consume_missed_late_arrival(seq, seq.wrapping_add(1));
        tracker.credit_expand_from_late_packet(1, false);
        tracker.record_played_primary(seq);
        let _ = vu_peak_percent(&subframe);
    }

    let (allocs, reallocs) = measure_allocs(|| {
        let mut acc = 0usize;
        for i in 0..STEADY_STATE_ITERS {
            let now = start + Duration::from_micros(((i + WARMUP_ITERS) as u64) * 2_500);
            let seq = (i + WARMUP_ITERS) as u16;
            rx.observe_pkt_subframe_count(1);
            let spike = rx.observe_packet_timing(
                seq as u32 * 2_500,
                seq as u32 * 2_500,
                true,
                false,
                1.0,
                now,
                true,
            );
            let (written, pushed) = rx.resample_and_push(black_box(&subframe));
            let _ = rx.step_clock_sample(false, 4.0, 1.0, 0.5, 0.0, now);
            tracker.record_played_concealed(seq);
            let _ = tracker.consume_missed_late_arrival(seq, seq.wrapping_add(1));
            tracker.credit_expand_from_late_packet(1, false);
            tracker.record_played_primary(seq);
            acc = acc
                .wrapping_add(written)
                .wrapping_add(pushed)
                .wrapping_add(vu_peak_percent(&subframe) as usize)
                .wrapping_add(spike as usize);
        }
        black_box(acc)
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "client-engine RxCore / LateDropCushionTracker / vu_peak_percent allocated"
    );
}

#[test]
fn steady_state_rx_and_dsp_hot_paths_perform_zero_heap_allocations() {
    // Runs sequentially inside a single `libtest` test thread with per-thread
    // `TRACKED_THREAD` filtering so `libtest`'s parent runner thread cannot
    // pollute the counts.
    sanity_self_check_counts_deliberate_allocation();
    clock_drift_resampler_nominal_and_active_drift_zero_alloc();
    noise_shaped_quantizer_zero_alloc();
    lpc_lossless_encode_decode_roundtrip_zero_alloc();
    bundle_pack_unpack_zero_alloc();
    crypto_chacha20_and_aes128_gcm_decrypt_parse_zero_alloc();
    client_engine_rx_core_and_clock_helpers_zero_alloc();
}
