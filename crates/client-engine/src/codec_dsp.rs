use super::*;

#[derive(Clone)]
pub struct OpusPacketSlot {
    pub seq: Option<u16>,
    pub len: u16,
    pub data: [u8; MAX_OPUS_NATIVE_FRAME_BYTES],
    /// True when this subframe/frame was recovered from an Opus RED blob in
    /// a neighbour's FEC field instead of arriving as primary audio.
    /// Pop-time accounting uses it to count recovery as FEC, never as
    /// a played primary frame (mirrors the ADPCM FEC path).
    pub from_red: bool,
}

impl Default for OpusPacketSlot {
    fn default() -> Self {
        Self {
            seq: None,
            len: 0,
            data: [0u8; MAX_OPUS_NATIVE_FRAME_BYTES],
            from_red: false,
        }
    }
}

/// Zero-allocation 3-subframe decoded tail queue for native 5.0 ms (2 sf)
/// and 10.0 ms (4 sf) Opus frames decoded at playhead pop time.
pub struct OpusDecodedTail {
    bufs: [[f32; SUBFRAME_STEREO_SAMPLES]; 3],
    native_scratch: [f32; super::OPUS_FRAME_10MS_STEREO_SAMPLES],
    meta: [Option<(u16, bool)>; 3],
    pub last_native_end_seq: Option<u16>,
}

impl Default for OpusDecodedTail {
    fn default() -> Self {
        Self::new()
    }
}

impl OpusDecodedTail {
    pub const fn new() -> Self {
        Self {
            bufs: [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 3],
            native_scratch: [0.0f32; super::OPUS_FRAME_10MS_STEREO_SAMPLES],
            meta: [None; 3],
            last_native_end_seq: None,
        }
    }

    #[inline]
    pub fn native_scratch_mut(&mut self) -> &mut [f32; super::OPUS_FRAME_10MS_STEREO_SAMPLES] {
        &mut self.native_scratch
    }

    #[inline]
    pub fn commit_native_scratch(
        &mut self,
        seq: u16,
        sf_count: usize,
        from_red: bool,
        out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    ) {
        out_f32.copy_from_slice(&self.native_scratch[..SUBFRAME_STEREO_SAMPLES]);
        self.clear();
        for k in 1..sf_count {
            let start = k * SUBFRAME_STEREO_SAMPLES;
            if k - 1 < 3 {
                self.bufs[k - 1].copy_from_slice(
                    &self.native_scratch[start..start + SUBFRAME_STEREO_SAMPLES],
                );
                self.meta[k - 1] = Some((seq.wrapping_add(k as u16), from_red));
            }
        }
        self.last_native_end_seq = Some(seq.wrapping_add((sf_count - 1) as u16));
    }

    #[inline]
    pub fn clear(&mut self) {
        self.meta = [None; 3];
        self.last_native_end_seq = None;
    }

    #[inline]
    pub fn has_seq(&self, seq: u16) -> bool {
        self.meta.iter().any(|m| matches!(m, Some((s, _)) if *s == seq))
    }

    #[inline]
    pub fn pop_seq(
        &mut self,
        seq: u16,
        out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    ) -> Option<bool> {
        for i in 0..3 {
            if let Some((s, from_red)) = self.meta[i] {
                if s == seq {
                    out.copy_from_slice(&self.bufs[i]);
                    self.meta[i] = None;
                    return Some(from_red);
                }
            }
        }
        None
    }
}

/// Update `last_played` at the playhead and return `true` if and only if
/// `cur_slot_mode` is a real decoded frame whose codec differs from the
/// previously played codec (e.g. `Lossless16Bit` <-> `OpusRld`).
///
/// Missing/PLC slots pass `None` and leave `last_played` unchanged so CELT PLC
/// keeps tracking the active playhead codec across short drops.
#[inline]
pub fn detect_playhead_codec_switch(
    last_played: &mut Option<CodecMode>,
    cur_slot_mode: Option<CodecMode>,
) -> bool {
    let Some(cur) = cur_slot_mode else {
        return false;
    };
    // Only crossing the OpusRld 2.5 ms lookahead boundary shifts phase.
    // Lossless, RawPcm16, VBR, and ADPCM FEC all share 0.0 ms lookahead, so
    // an FEC heal on a Lossless stream must not trigger a 48-frame DC splice.
    let switched = matches!(
        *last_played,
        Some(prev) if (prev == CodecMode::OpusRld) != (cur == CodecMode::OpusRld)
    );
    *last_played = Some(cur);
    switched
}

/// Post-volume output peak level in percent (0..=100), with a sqrt curve to
/// match the host's VU meter. Pure so the live loop cannot allocate.
#[inline]
pub fn vu_peak_percent(samples: &[f32]) -> u8 {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    (peak.clamp(0.0, 1.0).sqrt() * 100.0).min(100.0) as u8
}

/// Generate a 1-LSB triangular-PDF dither value in `[-1.0, +1.0]` using a
/// fast xorshift32 PRNG so 16-bit DAC quantization noise stays uncorrelated.
#[inline]
pub(super) fn next_tpdf_lsb(rng: &mut u32) -> f32 {
    let mut x = *rng;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *rng = x.max(1);
    // Sum the two independent 16-bit uniforms in integer domain (0..=131_070,
    // exact in f32's 24-bit significand) to save an int->float conversion and
    // three FP ops per sample while preserving the exact [-1.0, +1.0] TPDF.
    (((x & 0xFFFF) + (x >> 16)) as f32) * (1.0 / 65535.0) - 1.0
}

#[inline]
pub(super) fn quantize_f32_to_i16_tpdf(s: f32, rng: &mut u32) -> i16 {
    let scaled = s.clamp(-1.0, 1.0) * 32767.0 + next_tpdf_lsb(rng);
    // Rust's float-to-int cast saturates to [i16::MIN, i16::MAX] and maps NaN -> 0.
    scaled.round() as i16
}

/// Convert interleaved `f32` samples to `i16` with TPDF dither in a single
/// bounds-check-free pass, keeping the PRNG state in a local register.
/// Clamps `+/-Inf` to full scale and maps `NaN` safely to `0`.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn convert_f32_to_i16_tpdf_slice(src: &[f32], dst: &mut [i16], rng: &mut u32) {
    let mut local_rng = *rng;
    for (out, &s) in dst.iter_mut().zip(src.iter()) {
        *out = quantize_f32_to_i16_tpdf(s, &mut local_rng);
    }
    *rng = local_rng;
}

/// Downmix interleaved stereo `f32` frames (`src.len() == 2 * dst.len()`) to
/// mono `i16` with TPDF dither in a single bounds-check-free pass.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn convert_stereo_f32_to_mono_i16_tpdf_slice(
    src: &[f32],
    dst: &mut [i16],
    rng: &mut u32,
) {
    let mut local_rng = *rng;
    for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
        let mono = 0.5 * (frame[0] + frame[1]);
        *out = quantize_f32_to_i16_tpdf(mono, &mut local_rng);
    }
    *rng = local_rng;
}

/// Downmix interleaved stereo `f32` frames (`src.len() == 2 * dst.len()`) to
/// mono `f32` in a single bounds-check-free pass.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn downmix_stereo_to_mono_f32(src: &[f32], dst: &mut [f32]) {
    for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
        *out = 0.5 * (frame[0] + frame[1]);
    }
}

/// Convert mono or interleaved stereo `i16` input frames into mono `f32`
/// without per-sample channel branching or bounds checks.
#[cfg(any(target_os = "android", test))]
#[inline]
pub(super) fn convert_i16_to_mono_f32(src: &[i16], channels: usize, dst: &mut [f32]) {
    const INV_I16: f32 = 1.0 / 32768.0;
    const HALF_INV_I16: f32 = 0.5 / 32768.0;
    if channels == 2 {
        for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
            *out = (f32::from(frame[0]) + f32::from(frame[1])) * HALF_INV_I16;
        }
    } else {
        for (out, &s) in dst.iter_mut().zip(src.iter()) {
            *out = f32::from(s) * INV_I16;
        }
    }
}

#[cfg(not(target_os = "android"))]
#[inline]
pub(super) fn quantize_f32_to_u16_tpdf(s: f32, rng: &mut u32) -> u16 {
    if !s.is_finite() {
        return 32768;
    }
    let scaled = s.clamp(-1.0, 1.0) * 32767.0 + 32768.0 + next_tpdf_lsb(rng);
    // Rust's float-to-int cast saturates to [0, u16::MAX].
    scaled.round() as u16
}

#[cfg(not(target_os = "android"))]
#[inline]
pub(super) fn quantize_f32_to_f64_clamped(s: f32, _rng: &mut u32) -> f64 {
    if s.is_finite() {
        f64::from(s.clamp(-1.0, 1.0))
    } else {
        0.0
    }
}

/// Apply the host master volume without a per-subframe step discontinuity.
///
/// A PC volume key changes `host_volume` between two 2.5 ms subframes; applying
/// the new gain instantly leaves a click at the boundary. Ramp the gain over a
/// few milliseconds instead (0.01 per 48 kHz sample is a ~2 ms time constant),
/// and snap back to exact unity once settled so an unused gain stage stays
/// bit-transparent.
#[inline]
pub(super) fn apply_host_volume(samples: &mut [f32], smoothed: &mut f32, target: f32) {
    if (target - 1.0).abs() <= 0.005 && (*smoothed - 1.0).abs() <= 0.001 {
        *smoothed = 1.0;
        return;
    }
    let mut gain = *smoothed;
    // Steady-state non-unity volume (the common case whenever PC volume != 100%):
    // once within the 1e-5 snap threshold, the first frame would snap to `target`
    // anyway, so multiply in a branchless auto-vectorizable loop.
    if (gain - target).abs() <= 1e-5 {
        *smoothed = target;
        let even_len = samples.len() & !1;
        for s in &mut samples[..even_len] {
            *s *= target;
        }
        return;
    }
    for frame in samples.as_chunks_mut::<2>().0 {
        gain += 0.01 * (target - gain);
        if (gain - target).abs() <= 1e-5 {
            gain = target;
        }
        frame[0] *= gain;
        frame[1] *= gain;
    }
    *smoothed = gain;
}


/// Decode a `CodecMode::RawPcm16` payload.
///
/// The lossless encoder's raw fallback is a tagged 481-byte frame
/// (`TAG_RAW_PCM16` + 480 bytes). A raw-mode sender may also omit the tag and
/// send exactly 480 bytes. Accept both so the mode is not tied to one
/// historical framing choice.
pub fn decode_raw_pcm16_payload(payload: &[u8], out: &mut [f32; SUBFRAME_STEREO_SAMPLES]) -> bool {
    if payload.len() == SUBFRAME_STEREO_SAMPLES * 2 {
        const INV_I16_SCALE: f32 = 1.0 / 32768.0;
        for (dst, &bytes) in out.iter_mut().zip(payload.as_chunks::<2>().0) {
            *dst = (i16::from_le_bytes(bytes) as f32) * INV_I16_SCALE;
        }
        return true;
    }

    let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    if decode_lossless_subframe(payload, &mut pcm_i16).is_ok() {
        audioshare_protocol::lpc_lossless::i16_subframe_to_f32(&pcm_i16, out);
        return true;
    }
    false
}

/// Detects a CELT inter-frame band-energy (`oldBandE`) runaway right after
/// consecutive PLC frames (where a channel hard-rails at `>= 0.999` across
/// `>= 4` samples in a single 2.5 ms subframe).
#[inline]
pub fn opus_post_plc_rail_blowup(subframe: &[f32]) -> bool {
    let mut clipped_l = 0usize;
    let mut clipped_r = 0usize;
    for pair in subframe.as_chunks::<2>().0 {
        clipped_l += usize::from(pair[0].abs() >= 0.999);
        clipped_r += usize::from(pair[1].abs() >= 0.999);
    }
    clipped_l >= 4 || clipped_r >= 4
}

/// True when a compressed packet's primary payload is Opus RLD.
///
/// The header mode is authoritative for current hosts. The payload tag check
/// also covers a packet whose header was switched to `CompressedLowDelay`
/// after an Opus encode failure mid-bundle: its first subframe may still be
/// Opus, and splicing zero-lookahead ADPCM FEC into that stream would jump
/// the waveform by one subframe.
#[inline]
pub fn primary_is_opus(mode: CodecMode, primary_payload: &[u8]) -> bool {
    if mode == CodecMode::OpusRld {
        return true;
    }
    if primary_payload.first() == Some(&BUNDLE_MAGIC) {
        return unpack_bundle(primary_payload)
            .ok()
            .and_then(|u| u.as_slice().first().copied())
            .and_then(|sub0| sub0.first().copied())
            == Some(TAG_OPUS_RLD);
    }
    primary_payload.get(2) == Some(&TAG_OPUS_RLD)
}

/// Returns `true` when `encoded` is a tagged 2.5 ms single-frame CELT Opus
/// payload (`config >= 16`, `(config & 3) == 0`, single frame `c == 0`).
#[inline]
pub(super) fn opus_frame_is_2_5ms(encoded: &[u8]) -> bool {
    if encoded.len() < 2 || encoded[0] != TAG_OPUS_RLD {
        return false;
    }
    let toc = encoded[1];
    let config = toc >> 3;
    config >= 16 && (config & 3) == 0 && (toc & 3) == 0
}

/// Decode a buffered Opus ring slot (native 2.5 ms, 5.0 ms, or 10.0 ms) at
/// playhead pop time. For 5.0 ms (2 sf) or 10.0 ms (4 sf) native frames, the
/// first subframe is returned in `out_f32` and the remaining 1..=3 subframes
/// are queued into `opus_tail` so subsequent playhead pops stay inside Opus
/// without resetting the stateful CELT decoder.
pub(super) fn decode_opus_ring_slot(
    decoder: &mut OpusStreamDecoder,
    seq: u16,
    encoded: &[u8],
    from_red: bool,
    opus_tail: &mut OpusDecodedTail,
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if opus_frame_is_2_5ms(encoded) && encoded.len() <= MAX_OPUS_SUBFRAME_BYTES {
        opus_tail.last_native_end_seq = None;
        return decoder.decode_subframe_at_seq(seq, encoded, out_f32);
    }

    if let Some(prev_end) = opus_tail.last_native_end_seq {
        if (seq.wrapping_sub(prev_end) as i16) <= 0 {
            return false;
        }
    }

    let Some(frames) =
        decoder.decode_frame_at_seq(seq, encoded, opus_tail.native_scratch_mut())
    else {
        return false;
    };
    let sf_count = frames / SUBFRAME_FRAMES;
    if sf_count == 0 || sf_count > 4 {
        return false;
    }
    opus_tail.commit_native_scratch(seq, sf_count, from_red, out_f32);
    true
}

/// Number of skipped Opus subframes immediately preceding `new_play_seq`
/// decoded into a fresh `OpusStreamDecoder` to warm CELT MDCT overlap and
/// band-energy predictors after a `> 4` subframe playhead jump.
pub(super) const OPUS_SKIP_WARMUP_SUBFRAMES: u16 = 4;

/// Returns `true` when at least one non-empty Opus payload exists in the
/// warmup window `[warm_start, new_play_seq)` so lossless or empty-gap skips
/// avoid allocating a fresh `OpusStreamDecoder`.
#[inline]
pub(super) fn has_opus_warmup_slot(warm_start: u16, new_play_seq: u16, opus_ring: &[OpusPacketSlot]) -> bool {
    let mut w = warm_start;
    while w != new_play_seq {
        let idx = (w as usize) & (RING_SLOTS - 1);
        if opus_ring[idx].seq == Some(w) && opus_ring[idx].len > 0 {
            return true;
        }
        w = w.wrapping_add(1);
    }
    false
}

/// Decide whether an Opus RED-recovered slot at `next_play_seq` should be held
/// briefly for an in-flight primary packet before decoding RED.
///
/// Shared by `refill_poll` and the refill loop so the RX thread sleeps cleanly
/// in `wait_udp_readable` whenever the refill loop will hold for the primary.
#[inline]
pub(super) fn should_hold_opus_red_slot(
    has_opus_tail: bool,
    has_opus_ring: bool,
    opus_ring_from_red: bool,
    owd_gradient_ms_x10: i16,
) -> bool {
    !has_opus_tail && has_opus_ring && opus_ring_from_red && owd_gradient_ms_x10 <= 20
}

/// Snap a backlog-trim target sequence to a populated packet boundary so
/// native multi-subframe Opus frames (5 ms = 2 sf, 10 ms = 4 sf) are never
/// split mid-frame into synthetic WSOLA PLC.
///
/// Scans forward across `[target..=latest_rx_seq]` (bounded by 3 subframes)
/// for the first populated `sequencer` or `opus_ring` slot. If `target` lands
/// inside a trailing multi-subframe packet (`target <= latest_rx_seq` with no
/// populated slot ahead), steps back up to 3 subframes (strictly after
/// `old_play_seq`) to land on that packet's populated `opus_ring` or
/// `sequencer` base sequence; never skips past `latest_rx_seq`.
#[inline]
pub(super) fn snap_trim_target_to_packet_boundary(
    old_play_seq: u16,
    target: u16,
    latest_rx_seq: u16,
    sequencer: &ZeroJitterSequencer,
    opus_ring: &[OpusPacketSlot],
) -> u16 {
    let max_forward = (latest_rx_seq.wrapping_sub(target) as i16).min(3);
    if max_forward < 0 {
        return target;
    }
    for step in 0..=(max_forward as u16) {
        let probe = target.wrapping_add(step);
        let idx = (probe as usize) & (RING_SLOTS - 1);
        if !sequencer.is_slot_missing(probe) || opus_ring[idx].seq == Some(probe) {
            return probe;
        }
    }
    for back in 1u16..=3 {
        let probe = target.wrapping_sub(back);
        if (probe.wrapping_sub(old_play_seq) as i16) <= 0 {
            break;
        }
        let idx = (probe as usize) & (RING_SLOTS - 1);
        if opus_ring[idx].seq == Some(probe) || !sequencer.is_slot_missing(probe) {
            return probe;
        }
    }
    target
}

/// Invalidate every skipped slot across `[old_play_seq, new_play_seq)` in the
/// sequencer, Opus ring, and per-slot codec-mode table. When a jump skips more
/// than 4 subframes (>10 ms), pre-scan the last 4 skipped slots for a valid
/// Opus payload, reuse the existing `OpusStreamDecoder` in place via `reset()`
/// (falling back to `OpusStreamDecoder::new()` only if absent or reset fails),
/// then warm-recover CELT MDCT overlap and band-energy predictors before
/// clearing all skipped slots.
#[inline]
pub fn clear_skipped_playhead_slots(
    old_play_seq: u16,
    new_play_seq: u16,
    sequencer: &ZeroJitterSequencer,
    opus_ring: &mut [OpusPacketSlot],
    slot_codec_mode: &mut [Option<(u16, CodecMode)>],
    opus_decoder: &mut Option<OpusStreamDecoder>,
) {
    let skipped = new_play_seq.wrapping_sub(old_play_seq) as i16;
    if skipped <= 0 {
        return;
    }
    if skipped > 4 {
        let warmup = (skipped as u16).min(OPUS_SKIP_WARMUP_SUBFRAMES);
        let warm_start = new_play_seq.wrapping_sub(warmup);
        if has_opus_warmup_slot(warm_start, new_play_seq, opus_ring) {
            let mut warmed_decoder = match opus_decoder.take() {
                Some(mut dec) => {
                    if dec.reset() {
                        Some(dec)
                    } else {
                        OpusStreamDecoder::new()
                    }
                }
                None => OpusStreamDecoder::new(),
            };
            let mut warmed = false;
            if let Some(dec) = warmed_decoder.as_mut() {
                let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut w = warm_start;
                while w != new_play_seq {
                    let idx = (w as usize) & (RING_SLOTS - 1);
                    if opus_ring[idx].seq == Some(w) {
                        let len = opus_ring[idx].len as usize;
                        if len > 0 {
                            let payload = &opus_ring[idx].data[..len];
                            let ok = if opus_frame_is_2_5ms(payload)
                                && len <= MAX_OPUS_SUBFRAME_BYTES
                            {
                                dec.decode_subframe_at_seq(w, payload, &mut discard)
                            } else {
                                let mut native_discard = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
                                dec.decode_frame_at_seq(w, payload, &mut native_discard)
                                    .is_some()
                            };
                            if ok {
                                warmed = true;
                            }
                        }
                    }
                    w = w.wrapping_add(1);
                }
            }
            *opus_decoder = if warmed { warmed_decoder } else { None };
        } else {
            *opus_decoder = None;
        }
    }
    let mut s = old_play_seq;
    while s != new_play_seq {
        sequencer.clear_slot(s);
        let idx = (s as usize) & (RING_SLOTS - 1);
        if opus_ring[idx].seq == Some(s) {
            opus_ring[idx].seq = None;
            opus_ring[idx].from_red = false;
        }
        if matches!(slot_codec_mode[idx], Some((seq_tag, _)) if seq_tag == s) {
            slot_codec_mode[idx] = None;
        }
        s = s.wrapping_add(1);
    }
}

/// Reset client RX stream state when 400 consecutive live-edge empty ticks
/// (1000 ms) trigger a PLC burst resync.
///
/// Uses `BurstDecouplerRing::request_clear()` so any buffered silence/audio is
/// invalidated immediately for `available_samples()` and discarded atomically
/// on the consumer thread without racing `read_idx`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn reset_on_plc_burst_resync(
    telemetry: &ClientTelemetry,
    sequencer: &mut ZeroJitterSequencer,
    burst_fifo: &BurstDecouplerRing,
    resampler: &mut ClockDriftResampler,
    clock_anchor: &mut ClockSetpointAnchor,
    opus_decoder: &mut Option<OpusStreamDecoder>,
    opus_ring: &mut [OpusPacketSlot],
    slot_codec_mode: &mut [Option<(u16, CodecMode)>],
) {
    telemetry.stream_resyncs.fetch_add(1, Ordering::Relaxed);
    telemetry.prebuffer_ready.store(false, Ordering::Relaxed);
    telemetry.buffered_audio_us.store(0, Ordering::Relaxed);
    telemetry.client_vu_peak_pct.store(0, Ordering::Relaxed);
    telemetry.client_vu_peak_lr_packed.store(0, Ordering::Relaxed);
    sequencer.reset();
    burst_fifo.request_clear();
    *opus_decoder = None;
    resampler.reset_clock_controller();
    resampler.reset_filter_state();
    telemetry.clock_drift_ppm.store(0, Ordering::Relaxed);
    clock_anchor.reset();
    clear_opus_ring_and_modes(opus_ring, slot_codec_mode);
}


/// Poll atomic diagnostic tone triggers (`ping_chime_trigger` and
/// `channel_check_trigger`) and arm the corresponding generators for `role`.
#[inline]
pub(super) fn poll_diagnostic_tone_triggers(
    telemetry: &ClientTelemetry,
    role: audioshare_protocol::sync_and_eq::ChannelRole,
    ping_chime: &mut audioshare_protocol::sync_and_eq::PingChimeGenerator,
    channel_check: &mut audioshare_protocol::sync_and_eq::ChannelCheckGenerator,
    last_channel_check_seq: &mut u32,
) {
    if telemetry.ping_chime_trigger.load(Ordering::Relaxed)
        && telemetry.ping_chime_trigger.swap(false, Ordering::AcqRel)
    {
        ping_chime.trigger(role);
    }
    let check_seq = telemetry.channel_check_trigger.load(Ordering::Acquire);
    if check_seq != *last_channel_check_seq {
        *last_channel_check_seq = check_seq;
        channel_check.trigger(role);
    }
}

/// Poll diagnostic triggers and synthesize zero-base subframes into `burst_fifo`
/// during Smart DTX silence or pre-stream standby without advancing `next_play_seq`.
#[allow(clippy::too_many_arguments)]
pub(super) fn refill_diagnostic_tones_during_standby(
    telemetry: &ClientTelemetry,
    ping_chime: &mut audioshare_protocol::sync_and_eq::PingChimeGenerator,
    channel_check: &mut audioshare_protocol::sync_and_eq::ChannelCheckGenerator,
    last_channel_check_seq: &mut u32,
    resampler: &mut ClockDriftResampler,
    resampled_out: &mut [f32],
    burst_fifo: &BurstDecouplerRing,
    fifo_watermark: usize,
    one_subframe_samples: usize,
    last_pushed_sample: &mut [f32; 2],
) -> usize {
    let role = audioshare_protocol::sync_and_eq::ChannelRole::from_u8(
        telemetry.channel_role.load(Ordering::Relaxed),
    );
    poll_diagnostic_tone_triggers(
        telemetry,
        role,
        ping_chime,
        channel_check,
        last_channel_check_seq,
    );
    let mut synthesized = 0usize;
    while (ping_chime.is_active() || channel_check.is_active())
        && burst_fifo.available_samples() < fifo_watermark
        && burst_fifo
            .capacity_samples()
            .saturating_sub(burst_fifo.available_samples())
            >= one_subframe_samples + 32
    {
        let mut raw_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        ping_chime.mix_into_subframe(&mut raw_subframe);
        channel_check.mix_into_subframe(&mut raw_subframe);

        let vu_lr = vu_peak_lr_packed(&raw_subframe);
        let (vu_l, vu_r) = unpack_vu_lr(vu_lr);
        telemetry
            .client_vu_peak_lr_packed
            .store(vu_lr, Ordering::Relaxed);
        telemetry
            .client_vu_peak_pct
            .store(vu_l.max(vu_r), Ordering::Relaxed);

        let written_frames = resampler.process(&raw_subframe, resampled_out);
        soft_limit_post_resample(&mut resampled_out[..written_frames * 2]);
        if written_frames > 0 {
            *last_pushed_sample = [
                resampled_out[written_frames * 2 - 2],
                resampled_out[written_frames * 2 - 1],
            ];
        }
        let pushed = burst_fifo.push_samples(&resampled_out[..written_frames * 2]);
        if pushed == 0 {
            break;
        }
        synthesized += 1;
    }
    if synthesized > 0 && !ping_chime.is_active() && !channel_check.is_active() {
        telemetry
            .client_vu_peak_lr_packed
            .store(0, Ordering::Relaxed);
        telemetry.client_vu_peak_pct.store(0, Ordering::Relaxed);
    }
    synthesized
}

#[inline]
pub(super) fn clear_opus_ring_and_modes(
    opus_ring: &mut [OpusPacketSlot],
    slot_codec_mode: &mut [Option<(u16, CodecMode)>],
) {
    slot_codec_mode.fill(None);
    for slot in opus_ring {
        slot.seq = None;
        slot.from_red = false;
    }
}


/// Decode a compressed-mode primary payload by its self-identifying tag.
///
/// The host can switch between the pure-Rust VBR codec and Opus live, so the
/// tag is authoritative even when the wire header says
/// `CompressedLowDelay` or `OpusRld`. Dropping the Opus decoder when a
/// non-Opus payload arrives prevents stale codec history from leaking across
/// a backend switch or a stream resync.
///
/// When the payload is Opus, any sequence gap is concealed by the codec's own
/// CELT PLC and delivered straight into the sequencer. Opus RLD carries a
/// 2.5 ms lookahead, so those PLC frames are phase-aligned with the primary
/// stream; the zero-lookahead IMA-ADPCM FEC backup is not (it would jump the
/// waveform by one subframe), so the caller skips that backup for Opus.
pub fn decode_compressed_payload(
    payload: &[u8],
    seq: u16,
    opus_decoder: &mut Option<OpusStreamDecoder>,
    sequencer: &ZeroJitterSequencer,
    next_play_seq: u16,
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if payload.first() == Some(&TAG_OPUS_RLD) {
        if opus_decoder.is_none() {
            *opus_decoder = OpusStreamDecoder::new();
        }
        return opus_decoder
            .as_mut()
            .map(|decoder| {
                decoder.decode_subframe_with_plc(seq, payload, out, |missed_seq, plc_pcm| {
                    // Only fill slots that are still ahead of the playhead and
                    // genuinely empty. A late primary copy may arrive later and
                    // is allowed to replace this concealment.
                    if (missed_seq.wrapping_sub(next_play_seq) as i16) >= 0
                        && sequencer.is_slot_missing(missed_seq)
                    {
                        sequencer.try_heal_with_fec(missed_seq, plc_pcm);
                    }
                })
            })
            .unwrap_or(false);
    }

    // A non-Opus frame means the host switched back to VBR (or sent a legacy
    // ADPCM frame). Reset the Opus decoder so a later switch starts clean.
    *opus_decoder = None;
    if payload.first() == Some(&TAG_VBR_BFP) {
        decode_vbr_subframe_to_f32(payload, out)
    } else {
        // Legacy fallback: older hosts used a raw 124-byte IMA-ADPCM frame as
        // the compressed primary payload. The FEC decoder also reads those.
        decode_fec_subframe_to_f32(payload, out)
    }
}

/// Heal one missing sequencer slot from a 124-byte ADPCM FEC frame.
///
/// Only slots still ahead of the playhead and genuinely missing are touched;
/// a late primary copy can always replace the concealment afterwards.
#[inline]
pub(super) fn heal_fec_slot(
    sequencer: &ZeroJitterSequencer,
    seq: u16,
    next_play_seq: u16,
    payload: &[u8],
    slot_codec_mode: Option<&mut [Option<(u16, CodecMode)>]>,
) {
    let delta = seq.wrapping_sub(next_play_seq) as i16;
    if delta < 0 || delta >= RING_SLOTS as i16 || !sequencer.is_slot_missing(seq) {
        return;
    }
    let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let is_lpc_red = payload.first() == Some(&TAG_LPC_RED);
    let decoded = if is_lpc_red {
        decode_lpc_red_to_f32(payload, &mut pcm_f32)
    } else if decode_fec_subframe_to_f32(payload, &mut pcm_f32) {
        // Legacy 4-bit IMA ADPCM FEC exhibits high-frequency staircase
        // quantization steps (especially at frame onset and when upsampled to
        // 96 kHz). One zero-phase 3-tap symmetric [0.15, 0.70, 0.15] pass
        // removes Nyquist staircase clicks while preserving audio-band phase
        // and amplitude (< 0.01 dB loss at 1 kHz).
        let mut prev_l = pcm_f32[0];
        let mut prev_r = pcm_f32[1];
        for i in 1..(SUBFRAME_FRAMES - 1) {
            let cur_l = pcm_f32[i * 2];
            let cur_r = pcm_f32[i * 2 + 1];
            let next_l = pcm_f32[(i + 1) * 2];
            let next_r = pcm_f32[(i + 1) * 2 + 1];
            pcm_f32[i * 2] = 0.15 * prev_l + 0.70 * cur_l + 0.15 * next_l;
            pcm_f32[i * 2 + 1] = 0.15 * prev_r + 0.70 * cur_r + 0.15 * next_r;
            prev_l = cur_l;
            prev_r = cur_r;
        }
        true
    } else {
        false
    };
    if decoded {
        // `ZeroJitterSequencer::pop_next` performs an 8-frame raised-cosine
        // boundary splice on every `STATUS_HEALED_BY_FEC` entry and exit so
        // lossless <-> LPC-RED / ADPCM transitions never click.
        sequencer.try_heal_with_fec(seq, &pcm_f32);
        if let Some(modes) = slot_codec_mode {
            let idx = (seq as usize) & (RING_SLOTS - 1);
            if idx < modes.len() {
                let mode = if is_lpc_red {
                    CodecMode::StudioLosslessLpc
                } else {
                    CodecMode::CompressedLowDelay
                };
                modes[idx] = Some((seq, mode));
            }
        }
    }
}

/// Heal every complete FEC frame in one FEC field.
///
/// Supports both variable-length stateless Hybrid LPC-RED (`TAG_LPC_RED`)
/// backups and legacy 124-byte ADPCM FEC frames (`step = 1` single or
/// `step = 2` interleaved paired fields). A trailing partial frame is ignored.
pub(super) fn heal_fec_field(
    sequencer: &ZeroJitterSequencer,
    base_seq: u16,
    next_play_seq: u16,
    payload: &[u8],
    first_back: u16,
    step: u16,
    mut slot_codec_mode: Option<&mut [Option<(u16, CodecMode)>]>,
) {
    if payload.first() == Some(&TAG_LPC_RED) {
        heal_fec_slot(
            sequencer,
            base_seq.wrapping_sub(first_back),
            next_play_seq,
            payload,
            slot_codec_mode,
        );
        return;
    }
    let mut remaining = payload;
    let mut back = first_back;
    while remaining.len() >= ADPCM_FEC_BYTES {
        let (chunk, tail) = remaining.split_at(ADPCM_FEC_BYTES);
        heal_fec_slot(
            sequencer,
            base_seq.wrapping_sub(back),
            next_play_seq,
            chunk,
            slot_codec_mode.as_deref_mut(),
        );
        remaining = tail;
        back = back.wrapping_add(step);
    }
}

/// Heal the slots covered by a packet's two FEC fields.
///
/// Normal framing carries one 124-byte frame per field (`N-1` and `N-2`).
/// Four-subframe 2.4 GHz framing carries two frames per field, interleaved:
/// `fec_n1 = [N-1, N-3]` and `fec_n2 = [N-2, N-4]`, so dropping a whole
/// 10 ms packet no longer leaves all four subframes unrecoverable. The
/// interleaving is a compatibility contract: the first frame of each field
/// keeps its legacy N-1/N-2 meaning, so an older client that only knows the
/// 124-byte layout still heals the right slots. A contiguous
/// `[N-1,N-2]`/`[N-3,N-4]` layout would make old clients place N-3 audio in
/// N-2's slot. A trailing partial frame is ignored.
#[allow(dead_code)]
pub(super) fn heal_packet_fec(
    base_seq: u16,
    next_play_seq: u16,
    fec_n1: &[u8],
    fec_n2: &[u8],
    sequencer: &ZeroJitterSequencer,
) {
    heal_packet_fec_with_modes(base_seq, next_play_seq, fec_n1, fec_n2, sequencer, None);
}

pub fn heal_packet_fec_with_modes(
    base_seq: u16,
    next_play_seq: u16,
    fec_n1: &[u8],
    fec_n2: &[u8],
    sequencer: &ZeroJitterSequencer,
    mut slot_codec_mode: Option<&mut [Option<(u16, CodecMode)>]>,
) {
    let paired = fec_n1.first() != Some(&TAG_LPC_RED)
        && fec_n2.first() != Some(&TAG_LPC_RED)
        && fec_n1.len() >= ADPCM_FEC_BYTES * 2;
    let step = if paired { 2 } else { 1 };
    heal_fec_field(
        sequencer,
        base_seq,
        next_play_seq,
        fec_n1,
        1,
        step,
        slot_codec_mode.as_deref_mut(),
    );
    heal_fec_field(
        sequencer,
        base_seq,
        next_play_seq,
        fec_n2,
        2,
        step,
        slot_codec_mode,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use audioshare_protocol::opus_codec::OpusStreamEncoder;

    #[test]
    fn clear_skipped_playhead_slots_reuses_and_warms_existing_opus_decoder() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let s = ((i as f32) * 0.1).sin() * 8_000.0;
            pcm[i * 2] = s as i16;
            pcm[i * 2 + 1] = -s as i16;
        }
        let mut encoded = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let enc_len = encoder
            .encode_subframe(&pcm, 128, &mut encoded)
            .expect("encode 2.5ms Opus subframe");

        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
        let mut slot_codec_mode = vec![None; RING_SLOTS];
        let mut opus_decoder = OpusStreamDecoder::new();
        assert!(opus_decoder.is_some(), "expected initial OpusStreamDecoder");

        let old_play_seq = 10u16;
        let new_play_seq = 16u16; // skipped = 6 > 4
        let warm_seq = new_play_seq.wrapping_sub(1);
        let warm_idx = (warm_seq as usize) & (RING_SLOTS - 1);
        opus_ring[warm_idx].seq = Some(warm_seq);
        opus_ring[warm_idx].len = enc_len as u16;
        opus_ring[warm_idx].data[..enc_len].copy_from_slice(&encoded[..enc_len]);
        slot_codec_mode[warm_idx] = Some((warm_seq, CodecMode::OpusRld));

        clear_skipped_playhead_slots(
            old_play_seq,
            new_play_seq,
            &sequencer,
            &mut opus_ring,
            &mut slot_codec_mode,
            &mut opus_decoder,
        );

        assert!(
            opus_decoder.is_some(),
            "existing OpusStreamDecoder must be reset, warmed, and preserved"
        );
        assert_eq!(opus_ring[warm_idx].seq, None);
        assert_eq!(slot_codec_mode[warm_idx], None);
    }

    #[test]
    fn reset_on_plc_burst_resync_clears_resampler_filter_and_drift() {
        let telemetry = ClientTelemetry::new();
        telemetry.clock_drift_ppm.store(420, Ordering::Relaxed);

        let mut sequencer = ZeroJitterSequencer::new();
        let burst_fifo = BurstDecouplerRing::new();
        let mut resampler = ClockDriftResampler::new();
        resampler.base_ratio = 1.0;
        resampler.ratio = 1.0025;

        // Prime resampler history with non-zero signal at a non-unity ratio.
        let nonzero = [0.75f32; SUBFRAME_STEREO_SAMPLES];
        let mut out = [0.0f32; 512];
        let primed = resampler.process(&nonzero, &mut out);
        assert!(primed > 0);
        assert!(out[..primed * 2].iter().any(|&s| s != 0.0));

        let mut clock_anchor = ClockSetpointAnchor::default();
        let mut opus_decoder = OpusStreamDecoder::new();
        let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
        let mut slot_codec_mode = vec![None; RING_SLOTS];

        reset_on_plc_burst_resync(
            &telemetry,
            &mut sequencer,
            &burst_fifo,
            &mut resampler,
            &mut clock_anchor,
            &mut opus_decoder,
            &mut opus_ring,
            &mut slot_codec_mode,
        );

        assert_eq!(telemetry.clock_drift_ppm.load(Ordering::Relaxed), 0);
        assert!(opus_decoder.is_none());

        // Processing silence with a non-unity ratio must emit strictly zero samples
        // once filter history (hist_l / hist_r) and phase have been reset.
        resampler.ratio = 1.0025;
        let silence = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        out.fill(1.0);
        let written = resampler.process(&silence, &mut out);
        assert!(written > 0);
        assert!(
            out[..written * 2].iter().all(|&s| s == 0.0),
            "expected zero output after reset_filter_state(), found stale filter energy"
        );
    }
}


