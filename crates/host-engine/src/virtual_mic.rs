#[cfg(target_os = "linux")]
use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::dsp::{BurstDecouplerRing, ClockDriftResampler, TruePeakLimiter};
use audioshare_protocol::latency::DESKTOP_OUTPUT_BUFFER_MS;
use audioshare_protocol::lpc_lossless::{
    decode_fec_subframe_to_f32, decode_lossless_pcm24_to_f32, decode_lossless_subframe,
    decode_lpc_red_to_f32, decode_vbr_subframe_to_f32, ADPCM_FEC_BYTES, TAG_LPC_RED, TAG_VBR_BFP,
};
use audioshare_protocol::opus_codec::{
    unpack_opus_red_blob, OpusStreamDecoder, MAX_OPUS_NATIVE_FRAME_BYTES,
    OPUS_FRAME_10MS_STEREO_SAMPLES, TAG_OPUS_RED, TAG_OPUS_RLD,
};
use audioshare_protocol::sequencer::{
    ZeroJitterSequencer, RING_SLOTS, STATUS_EMPTY, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
};
pub use audioshare_protocol::sync_and_eq::{
    apply_mic_input_gain_in_place, mic_input_gain_db_to_linear, MicInputGainSmoother,
    MicPickupMode, MIC_GATE_THRESHOLD_DEFAULT_DB, MIC_GATE_THRESHOLD_MAX_DB,
    MIC_GATE_THRESHOLD_MIN_DB, MIC_INPUT_GAIN_DEFAULT_DB, MIC_INPUT_GAIN_MAX_DB,
    MIC_INPUT_GAIN_MIN_DB,
};
use audioshare_protocol::sync_and_eq::GroupSyncEstimator;
use audioshare_protocol::wire::{
    is_legacy_v2_feedback, is_legacy_v2_packet, ClientFeedbackPacket, CodecMode, MicConfigPacket,
    ParsedPacket, CONTROL_FEEDBACK_LEN, MIC_CONFIG_LEN, MIC_CONFIG_MAGIC,
};
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

use crate::configure_realtime_udp_socket;

pub const PHONE_MIC_PORT: u16 = 65532;

/// Minimum decoupler cushion (6 subframes = 15 ms); scales up automatically if
/// the OS output callback period is larger (e.g. 1024 frames = 8.5 subframes).
const MIC_FIFO_MIN_TARGET_SUBFRAMES: f32 = 6.0;
/// Upper bound so a pathologically large callback cannot add unbounded call
/// latency. 20 subframes = 50 ms.
const MIC_FIFO_MAX_TARGET_SUBFRAMES: f32 = 20.0;

/// Compute the decoupler cushion from the native output callback size,
/// expressed in 48 kHz-equivalent frames.
///
/// Covering one full OS callback plus 3 subframes (7.5 ms) of network jitter
/// margin keeps the FIFO from underrunning on the next pull. The 240-frame
/// (5 ms) low-latency callback stays at the 15 ms floor; 1024/2048-frame
/// desktop callbacks grow to ~11.5/20 subframes instead of draining dry.
#[inline]
fn mic_fifo_target_subframes(observed_cb_frames: usize) -> f32 {
    let cb_subframes = observed_cb_frames as f32 / SUBFRAME_FRAMES as f32;
    (cb_subframes + 3.0).clamp(MIC_FIFO_MIN_TARGET_SUBFRAMES, MIC_FIFO_MAX_TARGET_SUBFRAMES)
}

/// Unaligned local delay reported back to a Party Host phone in
/// `PlayOnPcSpeakers` mode so PC speakers and peer phones lock in phase.
/// `VirtualMicForCalls` always reports 0 ms and never adds room-alignment
/// delay to a video call.
#[inline]
fn pc_receiver_effective_delay_ms(mode: PhoneRxRoutingMode, base_target_subframes: f32) -> u16 {
    if mode != PhoneRxRoutingMode::PlayOnPcSpeakers {
        return 0;
    }
    // Each subframe beyond the 4-subframe (10 ms) base cushion adds 2.5 ms of
    // FIFO delay; the desktop output backend contributes a fixed buffer.
    let excess_fifo_ms = ((base_target_subframes.ceil() as u32).saturating_sub(4) * 5) / 2;
    let output_ms = DESKTOP_OUTPUT_BUFFER_MS.round() as u32;
    (excess_fifo_ms + output_ms).min(255) as u16
}

/// Apply Party Host group-sync alignment (`stream_id * 2` ms) for PC speaker
/// playback while keeping the video-call Virtual Mic latency untouched.
#[inline]
fn aligned_pc_receiver_target_subframes(
    mode: PhoneRxRoutingMode,
    base_target: f32,
    max_group_delay_ms: u16,
    local_delay_ms: u16,
) -> f32 {
    if mode != PhoneRxRoutingMode::PlayOnPcSpeakers || max_group_delay_ms == 0 {
        return base_target;
    }
    let sync = GroupSyncEstimator::new();
    sync.aligned_target_subframes(base_target, max_group_delay_ms, local_delay_ms)
        .clamp(MIC_FIFO_MIN_TARGET_SUBFRAMES, 64.0)
}

/// Rolling FEC/loss rate in permille for one feedback window. Recovered or
/// lost subframes count against the total number of played subframes.
#[inline]
fn fb_fec_rate_permille(primary_frames: u32, recovered_or_lost: u32) -> u16 {
    let total = (primary_frames + recovered_or_lost).max(1);
    ((recovered_or_lost * 1000) / total).min(1000) as u16
}

/// Build the signed AEAD v2 feedback datagram a PC `PlayOnPcSpeakers` receiver
/// sends back to the Party Host. Shared by the RX loop and the loopback test so
/// the wire encoding under test is exactly the one used in production.
fn build_pc_feedback(
    key: Option<&SessionKey>,
    feedback_seq: u32,
    fec_rate_permille: u16,
    hardware_delay_ms: u16,
    out: &mut [u8; CONTROL_FEEDBACK_LEN],
) {
    let packet = ClientFeedbackPacket {
        fec_rate_permille,
        bluetooth_delay_ms: 0,
        client_volume: 100,
        requested_mode: 0,
        hardware_delay_ms,
        feedback_seq,
        auth_tag: [0u8; 16],
        ..Default::default()
    };
    packet.encode_signed(key, out);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneRxRoutingMode {
    /// Routes phone mic into a dedicated Virtual Microphone for Zoom / Discord / Google Meet calls (no self-echo!)
    VirtualMicForCalls = 0,
    /// Plays incoming phone audio directly on PC Speakers / Headphones (Phone-to-PC media streaming!)
    PlayOnPcSpeakers = 1,
}

/// Number of buffered subframes between the highest received sequence and the
/// next sequence to play, using wrapping 16-bit arithmetic.
fn buffered_subframes(latest_seq: u16, next_seq: u16) -> i16 {
    (latest_seq.wrapping_add(1).wrapping_sub(next_seq) as i16).max(0)
}

/// Pure backoff state for CPAL sink reopen attempts. Unit-testable without OS audio hardware.
#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Debug, Default)]
struct SinkReopenState {
    pending: bool,
    last_attempt: Option<Instant>,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl SinkReopenState {
    const BACKOFF: Duration = Duration::from_millis(500);

    fn mark_failed(&mut self) {
        self.pending = true;
    }

    fn due(&self, now: Instant) -> bool {
        self.pending
            && self
                .last_attempt
                .map(|t| now.saturating_duration_since(t) >= Self::BACKOFF)
                .unwrap_or(true)
    }

    fn record_attempt(&mut self, now: Instant, succeeded: bool) {
        self.last_attempt = Some(now);
        if succeeded {
            self.pending = false;
        }
    }
}

/// Record a live sink failure (`sink_failed` or `pacat_dead`), arming reopen
/// backoff and immediately clearing `pull_sink_active` even if the 500 ms
/// backoff window has not elapsed yet.
#[cfg_attr(target_os = "android", allow(dead_code))]
#[inline]
fn on_sink_failure(sink_reopen: &mut SinkReopenState, pull_sink_active: &mut bool) {
    sink_reopen.mark_failed();
    *pull_sink_active = false;
}

/// Reset both the clock-drift controller and the sinc/anti-aliasing filter
/// state when an audio sink reopens so stale pre-reopen audio never leaks
/// into the post-reopen stream.
#[cfg_attr(target_os = "android", allow(dead_code))]
#[inline]
fn reset_resampler_on_sink_reopen(resampler: &mut ClockDriftResampler) {
    resampler.reset_clock_controller();
    resampler.reset_filter_state();
}

/// Unload PulseAudio/PipeWire virtual-mic modules and restore `@DEFAULT_SOURCE@`
/// if startup aborts after creating them.
#[cfg(target_os = "linux")]
fn cleanup_linux_virtual_mic_setup(
    prev_src: Option<String>,
    src_mod: Option<String>,
    sink_mod: Option<String>,
) {
    if let Some(prev) = prev_src {
        let cur = crate::discovery_and_os::pactl_command()
            .arg("get-default-source")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if cur.is_empty() || cur == "AudioShare_Phone_Mic" {
            let _ = crate::discovery_and_os::pactl_command()
                .args(["set-default-source", &prev])
                .output();
        }
    }
    if let Some(id) = src_mod {
        let _ = crate::discovery_and_os::pactl_command()
            .args(["unload-module", &id])
            .output();
    }
    if let Some(id) = sink_mod {
        let _ = crate::discovery_and_os::pactl_command()
            .args(["unload-module", &id])
            .output();
    }
}

/// RAII guard for Linux virtual-mic PulseAudio/PipeWire setup. Unless
/// `.disarm()` is called once startup completes, dropping the guard on any
/// early `?` error unloads the created modules and restores `@DEFAULT_SOURCE@`.
#[cfg(target_os = "linux")]
struct LinuxVirtualMicSetupGuard<F: FnOnce(Option<String>, Option<String>, Option<String>)> {
    prev_default_source: Option<String>,
    source_module_id: Option<String>,
    sink_module_id: Option<String>,
    cleanup: Option<F>,
}

#[cfg(target_os = "linux")]
impl<F: FnOnce(Option<String>, Option<String>, Option<String>)> LinuxVirtualMicSetupGuard<F> {
    fn new(
        prev_default_source: Option<String>,
        source_module_id: Option<String>,
        sink_module_id: Option<String>,
        cleanup: F,
    ) -> Self {
        Self {
            prev_default_source,
            source_module_id,
            sink_module_id,
            cleanup: Some(cleanup),
        }
    }

    fn disarm(mut self) -> (Option<String>, Option<String>, Option<String>) {
        self.cleanup = None;
        (
            self.sink_module_id.take(),
            self.source_module_id.take(),
            self.prev_default_source.take(),
        )
    }
}

#[cfg(target_os = "linux")]
impl<F: FnOnce(Option<String>, Option<String>, Option<String>)> Drop
    for LinuxVirtualMicSetupGuard<F>
{
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup(
                self.prev_default_source.take(),
                self.source_module_id.take(),
                self.sink_module_id.take(),
            );
        }
    }
}

/// Phone-mic playhead rule: advance only when the slot contained audio or a
/// newer packet is already buffered.
///
/// The receiver ticks from the PC `Instant` clock. If the PC clock runs faster
/// than the phone (or a brief Wi-Fi pause leaves the timer running), blindly
/// incrementing `next_seq` walks the playhead ahead of `latest_seq`; every
/// later phone packet is then rejected as "past" even though it is the newest
/// audio available. Holding the playhead while the slot is empty and no newer
/// packet exists lets the phone sequence catch up.
#[inline]
fn should_advance_mic_playhead(status: u32, latest_seq: u16, next_seq: u16) -> bool {
    status != audioshare_protocol::sequencer::STATUS_EMPTY
        || (latest_seq.wrapping_sub(next_seq) as i16) >= 0
}

/// True when the tick loop should wait instead of queueing concealment into a
/// pull-driven phone-mic sink.
///
/// At the live edge (`latest_seq < next_seq`) no newer packet exists yet, so
/// the slot is late rather than lost. A hardware/CPAL sink pulls from the
/// decoupler, and one full subframe of real audio covers the next 2.5 ms tick;
/// hold the playhead instead of placing PLC in front of the packet that is
/// still in flight. Once less than one subframe remains, conceal so the sink
/// never starves.
#[inline]
fn should_hold_mic_live_edge(
    pull_sink_active: bool,
    slot_missing: bool,
    latest_seq: u16,
    next_seq: u16,
    fifo_samples: usize,
) -> bool {
    pull_sink_active
        && slot_missing
        && (latest_seq.wrapping_sub(next_seq) as i16) < 0
        && fifo_samples >= SUBFRAME_STEREO_SAMPLES
}

/// True when the first length-prefixed subframe in a primary bundle is Opus.
///
/// ADPCM FEC must never heal an Opus stream: Opus carries its own 2.5 ms
/// lookahead/PLC state, so splicing a zero-lookahead ADPCM frame into the
/// stream would jump the waveform by one subframe.
#[inline]
fn primary_bundle_is_opus(primary: &[u8]) -> bool {
    primary.get(2) == Some(&TAG_OPUS_RLD)
}

/// Heal one sequencer slot from a 124-byte ADPCM FEC frame. Only slots still
/// ahead of the playhead and genuinely missing are touched; a late primary
/// copy can always replace the concealment afterwards.
#[inline]
fn heal_fec_slot(sequencer: &ZeroJitterSequencer, seq: u16, next_seq: u16, payload: &[u8]) {
    if (seq.wrapping_sub(next_seq) as i16).is_negative() || !sequencer.is_slot_missing(seq) {
        return;
    }
    let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    if decode_fec_subframe_to_f32(payload, &mut pcm_f32) {
        sequencer.try_heal_with_fec(seq, &pcm_f32);
    }
}

/// Heal every complete 124-byte frame in one FEC field. `first_back` is the
/// distance of the first frame from the packet base and `step` is the distance
/// between frames (1 for a legacy single-frame field, 2 for paired fields). A
/// trailing partial frame is ignored.
fn heal_fec_field(
    sequencer: &ZeroJitterSequencer,
    base_seq: u16,
    next_seq: u16,
    payload: &[u8],
    first_back: u16,
    step: u16,
) {
    if payload.first() == Some(&TAG_LPC_RED) {
        let seq = base_seq.wrapping_sub(first_back);
        if !(seq.wrapping_sub(next_seq) as i16).is_negative() && sequencer.is_slot_missing(seq) {
            let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            if decode_lpc_red_to_f32(payload, &mut pcm_f32) {
                sequencer.try_heal_with_fec(seq, &pcm_f32);
            }
        }
        return;
    }
    let mut remaining = payload;
    let mut back = first_back;
    while remaining.len() >= ADPCM_FEC_BYTES {
        let (chunk, tail) = remaining.split_at(ADPCM_FEC_BYTES);
        heal_fec_slot(sequencer, base_seq.wrapping_sub(back), next_seq, chunk);
        remaining = tail;
        back = back.wrapping_add(step);
    }
}

/// Heal the slots covered by a packet's two FEC fields.
///
/// Normal framing carries one 124-byte frame per field (`N-1` and `N-2`).
/// Four-subframe 2.4 GHz framing carries 248 bytes per field, interleaved:
/// `fec_n1 = [N-1, N-3]` and `fec_n2 = [N-2, N-4]`, so losing one whole 10 ms
/// packet no longer leaves all four subframes unrecoverable. The interleaving
/// is a compatibility contract: the first frame of each field keeps its legacy
/// N-1/N-2 meaning, so older receivers still heal the correct slots.
fn heal_packet_fec(
    base_seq: u16,
    next_seq: u16,
    fec_n1: &[u8],
    fec_n2: &[u8],
    sequencer: &ZeroJitterSequencer,
) {
    let paired = fec_n1.len() >= ADPCM_FEC_BYTES * 2;
    let step = if paired { 2 } else { 1 };
    heal_fec_field(sequencer, base_seq, next_seq, fec_n1, 1, step);
    heal_fec_field(sequencer, base_seq, next_seq, fec_n2, 2, step);
}

/// Raw Opus payload buffered by sequence number. Decoding happens at playhead
/// pop time so a reordered Wi-Fi packet is never fed out of order into the
/// stateful CELT MDCT/PLC predictor (mirrors the client engine's `opus_ring`).
/// Inspect a tagged `[TAG_OPUS_RLD][toc...]` payload's RFC 6716 CELT TOC byte
/// and return how many 2.5 ms subframe quanta it spans (`1` = 2.5 ms,
/// `2` = 5.0 ms, `4` = 10.0 ms).
#[inline]
fn opus_tagged_subframe_span(payload: &[u8]) -> u8 {
    if payload.len() < 2 || payload[0] != TAG_OPUS_RLD {
        return 1;
    }
    let toc = payload[1];
    let config = toc >> 3;
    let code = toc & 0x03;
    if config >= 16 && code == 0 {
        match config & 0x03 {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => 1,
        }
    } else {
        1
    }
}

#[derive(Clone, Copy)]
struct OpusPacketSlot {
    seq: Option<u16>,
    len: u16,
    /// Number of 2.5 ms subframe quanta spanned by this Opus frame (`1`, `2`,
    /// or `4`). `0` marks a continuation slot owned by an earlier native 5 ms
    /// or 10 ms head frame.
    span: u8,
    /// True once the head native 5 ms / 10 ms frame has decoded this
    /// continuation slot's PCM into `continuation_pcm`.
    continuation_ready: bool,
    continuation_pcm: [f32; SUBFRAME_STEREO_SAMPLES],
    data: [u8; MAX_OPUS_NATIVE_FRAME_BYTES],
    /// True when this payload was recovered from an Opus RED redundancy blob
    /// instead of arriving as a primary subframe. The playhead counts these as
    /// FEC-healed, never as primary audio.
    from_red: bool,
}

impl OpusPacketSlot {
    const EMPTY: Self = Self {
        seq: None,
        len: 0,
        span: 0,
        continuation_ready: false,
        continuation_pcm: [0.0f32; SUBFRAME_STEREO_SAMPLES],
        data: [0u8; MAX_OPUS_NATIVE_FRAME_BYTES],
        from_red: false,
    };

    #[inline]
    fn clear(&mut self) {
        self.seq = None;
        self.len = 0;
        self.span = 0;
        self.continuation_ready = false;
        self.from_red = false;
    }
}

/// Status for a successfully decoded Opus slot at the playhead.
///
/// RED-recovered frames carry real encoded audio, but they are recovered
/// payloads, so they must be tallied as FEC-healed instead of primary. This
/// receiver's only pop-time telemetry is the `fb_primary_frames` /
/// `fb_recovered_or_lost` pair that feeds the Party Host FEC-permille feedback;
/// every non-primary status lands in `fb_recovered_or_lost`. If a dedicated
/// `HostTelemetry::fec_healed_frames` counter is added here later, `from_red`
/// at this pop site is where to increment it.
#[inline]
fn opus_pop_status(from_red: bool) -> u32 {
    if from_red {
        STATUS_HEALED_BY_FEC
    } else {
        STATUS_PRIMARY_LOSSLESS
    }
}

/// Heal missing `opus_ring` slots from one Opus RED blob carried in a
/// `WireHeader` FEC field.
///
/// Mirrors the client engine's receiver: only slots at or ahead of the
/// playhead, inside the ring window, not already backed by a primary frame,
/// and small enough for the fixed slot buffer are filled. Inserted slots are
/// flagged `from_red = true` so they are counted as FEC-healed, not primary,
/// when the playhead pops them.
fn heal_opus_red_slots(
    red_blob: &[u8],
    next_seq: u16,
    sequencer: &ZeroJitterSequencer,
    opus_ring: &mut [OpusPacketSlot],
) {
    if red_blob.first() != Some(&TAG_OPUS_RED) {
        return;
    }
    let _ = unpack_opus_red_blob(red_blob, |red_seq, red_payload| {
        let span = opus_tagged_subframe_span(red_payload);
        let delta = red_seq.wrapping_sub(next_seq) as i16;
        if delta < 0
            || i32::from(delta) + i32::from(span) > RING_SLOTS as i32
            || red_payload.len() > MAX_OPUS_NATIVE_FRAME_BYTES
        {
            return;
        }
        let head_idx = (red_seq as usize) & (RING_SLOTS - 1);
        // A primary copy (or an earlier RED heal) already in the slot always
        // wins: never overwrite it or count the same recovery twice.
        if opus_ring[head_idx].seq == Some(red_seq) || sequencer.has_primary(red_seq) {
            return;
        }
        let len = red_payload.len();
        {
            let slot = &mut opus_ring[head_idx];
            slot.data[..len].copy_from_slice(red_payload);
            slot.len = len as u16;
            slot.span = span;
            slot.continuation_ready = false;
            slot.seq = Some(red_seq);
            slot.from_red = true;
        }
        for k in 1..span {
            let cont_seq = red_seq.wrapping_add(k as u16);
            let cidx = (cont_seq as usize) & (RING_SLOTS - 1);
            if opus_ring[cidx].seq == Some(cont_seq) || sequencer.has_primary(cont_seq) {
                continue;
            }
            let cslot = &mut opus_ring[cidx];
            cslot.seq = Some(cont_seq);
            cslot.len = 0;
            cslot.span = 0;
            cslot.continuation_ready = false;
            cslot.from_red = true;
        }
    });
}

/// Track decoded PCM level and a returned latency-sonar chirp. Shared by the
/// arrival-time (non-Opus) and pop-time (Opus) decode paths so peak metering
/// stays correct when Opus frames are decoded at the playhead.
#[inline]
fn note_pcm_level(
    pcm: &[f32; SUBFRAME_STEREO_SAMPLES],
    peak: &std::sync::atomic::AtomicU64,
    chirp: &std::sync::atomic::AtomicU64,
) {
    let mut max_peak = 0.0f32;
    for &v in pcm.iter() {
        max_peak = max_peak.max(v.abs());
    }
    peak.store((max_peak * 100.0).min(100.0) as u64, Ordering::Relaxed);
    if audioshare_protocol::sync_and_eq::LatencySonar::detect_chirp_return(pcm) {
        let now_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        chirp.store(now_us, Ordering::Relaxed);
    }
}

/// Decode every length-prefixed subframe in a primary bundle.
///
/// The phone transmitter may bundle up to four 2.5 ms subframes per datagram.
/// Each decoded subframe is reported with its index so the caller can map it
/// to `base_seq + index`; reading only index 0 drops half of the audio in the
/// two-subframe Party Mode / PhoneAudioCaster path.
///
/// `base_seq` and `opus_decoder` are needed for the stateful Opus backend:
/// Opus must see frames in stream order, so the tagged payload is decoded with
/// `decode_subframe_with_plc`. The other codecs are self-identifying and stay
/// stateless.
///
/// `on_plc` receives every CELT concealment frame generated for a sequence gap,
/// phase-aligned with the Opus lookahead, so the caller can heal empty
/// sequencer slots. It must run before `on_subframe` for the frame that
/// exposed the gap; the packet's own audio is reported afterwards.
///
/// `on_opus` receives `(seq, raw_payload)` before any stateful decoding. When
/// it returns `true` the frame has been buffered for decode-at-pop (or is a
/// late duplicate that must be dropped) and is skipped here; returning `false`
/// keeps the original decode-immediately behaviour used by the unit tests.
fn decode_primary_bundle(
    primary: &[u8],
    subframe_count: u8,
    base_seq: u16,
    mut opus_decoder: Option<&mut Option<OpusStreamDecoder>>,
    mut on_plc: impl FnMut(u16, &[f32; SUBFRAME_STEREO_SAMPLES]),
    mut on_subframe: impl FnMut(usize, &[f32; SUBFRAME_STEREO_SAMPLES]),
    mut on_opus: impl FnMut(u16, &[u8]) -> bool,
) -> usize {
    let mut cursor = 0usize;
    let mut decoded = 0usize;
    for sub_idx in 0..subframe_count as usize {
        if cursor + 2 > primary.len() {
            break;
        }
        let sub_len = u16::from_be_bytes([primary[cursor], primary[cursor + 1]]) as usize;
        cursor += 2;
        if sub_len == 0 || cursor + sub_len > primary.len() {
            break;
        }

        let payload = &primary[cursor..cursor + sub_len];
        let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let seq = base_seq.wrapping_add(sub_idx as u16);
        let ok = if payload.first() == Some(&TAG_OPUS_RLD) {
            // Decode-at-pop: hand raw Opus bytes to the caller before touching
            // the stateful CELT decoder. A buffered (or deliberately dropped
            // late) frame must never advance the MDCT predictor out of order.
            if on_opus(seq, payload) {
                cursor += sub_len;
                continue;
            }
            // Opus is stateful, so a decoder must be supplied. Without one,
            // treat the frame as undecodable instead of guessing a codec.
            if let Some(decoder_slot) = opus_decoder.as_deref_mut() {
                if decoder_slot.is_none() {
                    *decoder_slot = OpusStreamDecoder::new();
                }
                if opus_tagged_subframe_span(payload) > 1 {
                    let mut native_pcm = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
                    let frames_opt = decoder_slot
                        .as_mut()
                        .and_then(|decoder| decoder.decode_frame_at_seq(seq, payload, &mut native_pcm));
                    if let Some(frames) = frames_opt {
                        let subframes = frames / SUBFRAME_FRAMES;
                        for k in 0..subframes {
                            let start = k * SUBFRAME_STEREO_SAMPLES;
                            pcm_f32.copy_from_slice(
                                &native_pcm[start..start + SUBFRAME_STEREO_SAMPLES],
                            );
                            on_subframe(sub_idx + k, &pcm_f32);
                            decoded += 1;
                        }
                        cursor += sub_len;
                        continue;
                    }
                    false
                } else {
                    decoder_slot
                        .as_mut()
                        .map(|decoder| {
                            decoder.decode_subframe_with_plc(seq, payload, &mut pcm_f32, &mut on_plc)
                        })
                        .unwrap_or(false)
                }
            } else {
                false
            }
        } else {
            // A non-Opus payload means the host switched back to VBR or
            // lossless. Drop the Opus decoder so a later switch starts with
            // clean MDCT/band-energy state instead of stale history.
            if let Some(decoder_slot) = opus_decoder.as_deref_mut() {
                *decoder_slot = None;
            }
            if payload.first() == Some(&TAG_VBR_BFP) {
                // The Party host switches between lossless and VBR without
                // changing the header's mode. A VBR subframe is
                // self-identifying through its tag, so sniff every payload
                // instead of trusting one codec mode for the whole stream.
                decode_vbr_subframe_to_f32(payload, &mut pcm_f32)
            } else if decode_lossless_pcm24_to_f32(payload, &mut pcm_f32) {
                true
            } else {
                let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
                if decode_lossless_subframe(payload, &mut pcm_i16).is_ok() {
                    for (dst, &s) in pcm_f32.iter_mut().zip(pcm_i16.iter()) {
                        *dst = (s as f32) * (1.0 / 32768.0);
                    }
                    true
                } else {
                    false
                }
            }
        };
        if ok {
            on_subframe(sub_idx, &pcm_f32);
            decoded += 1;
        }
        cursor += sub_len;
    }
    decoded
}

/// RNNoise frame size (480 samples = 10 ms @ 48 kHz).
const RNNOISE_FRAME_SIZE: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
/// Click-free Push-To-Talk ramp length: 5 ms @ 48 kHz = 240 frames.
const PTT_RAMP_FRAMES: u16 = 240;
/// Standard RNNoise float PCM16 scale (`[-32768.0, 32767.0]`).
const RNNOISE_PCM_SCALE: f32 = 32768.0;
const RNNOISE_PCM_INV_SCALE: f32 = 1.0 / 32768.0;

#[inline]
fn sanitize_audio_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn to_rnnoise_pcm(s: f32) -> f32 {
    (sanitize_audio_sample(s) * RNNOISE_PCM_SCALE).clamp(-32768.0, 32767.0)
}

/// Knee threshold for gentle pre-RNNoise soft-knee saturation.
/// Signals at or below `0.75` (~-2.5 dBFS) pass through bit-exact unchanged.
const PRE_RNNOISE_SOFT_KNEE: f32 = 0.75;
/// Asymptotic ceiling below `1.0` so `to_rnnoise_pcm` never brickwall-clips at `±1.0`.
const PRE_RNNOISE_SOFT_CEILING: f32 = 0.985;
const PRE_RNNOISE_SOFT_HEADROOM: f32 = PRE_RNNOISE_SOFT_CEILING - PRE_RNNOISE_SOFT_KNEE;

/// Gentle soft-knee saturator applied after pre-RNNoise input boost when boost is active.
///
/// Bit-exact identity for `|s| <= 0.75`; smoothly compresses hot peaks toward `0.985` via
/// `knee + headroom * tanh((|s| - knee) / headroom)` to preserve waveform curvature for
/// RNNoise instead of flat-top brickwall clipping at `±1.0`.
#[inline]
pub fn soft_limit_pre_rnnoise_in_place(samples: &mut [f32]) {
    for sample in samples.iter_mut() {
        let s = *sample;
        if !s.is_finite() {
            *sample = 0.0;
            continue;
        }
        let abs = s.abs();
        if abs > PRE_RNNOISE_SOFT_KNEE {
            let compressed = PRE_RNNOISE_SOFT_KNEE
                + PRE_RNNOISE_SOFT_HEADROOM
                    * ((abs - PRE_RNNOISE_SOFT_KNEE) / PRE_RNNOISE_SOFT_HEADROOM).tanh();
            *sample = compressed.copysign(s);
        }
    }
}

#[inline]
fn from_rnnoise_pcm(y: f32) -> f32 {
    if y.is_finite() {
        (y * RNNOISE_PCM_INV_SCALE).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn ptt_half_cosine_gain(ramp_pos: u16) -> f32 {
    if ramp_pos == 0 {
        0.0
    } else if ramp_pos >= PTT_RAMP_FRAMES {
        1.0
    } else {
        let phase = ramp_pos as f32 / PTT_RAMP_FRAMES as f32;
        0.5 * (1.0 - (core::f32::consts::PI * phase).cos())
    }
}

/// Pure-Rust RNNoise denoiser (`nnnoiseless::DenoiseState`) + click-free
/// host-side Push-To-Talk (PTT) gate for `PhoneMicReceiver`.
///
/// - When both RNNoise and PTT mode are disabled (default), processing is a
///   zero-latency, bit-exact passthrough with zero heap allocation.
/// - When RNNoise is enabled, incoming 48 kHz mono or stereo frames are
///   buffered into 480-sample (10 ms) blocks, sanitized against non-finite
///   values, scaled to RNNoise's `[-32768.0, 32767.0]` range, denoised via
///   `nnnoiseless::DenoiseState`, and converted back to clamped `[-1.0, 1.0]`
///   finite floats. Toggling RNNoise off resets internal state and buffers so
///   stale audio never leaks when re-enabled.
/// - When PTT mode is enabled, gain smoothly ramps over 5 ms (240 frames @
///   48 kHz) via a half-cosine envelope between exact `0.0` (inactive) and
///   `1.0` (active).
#[doc(hidden)]
pub struct PhoneMicVoiceProcessor {
    denoise_l: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    denoise_r: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    in_l: [f32; RNNOISE_FRAME_SIZE],
    in_r: [f32; RNNOISE_FRAME_SIZE],
    out_l: [f32; RNNOISE_FRAME_SIZE],
    out_r: [f32; RNNOISE_FRAME_SIZE],
    scratch: [f32; RNNOISE_FRAME_SIZE],
    frame_pos: usize,
    rnnoise_was_enabled: bool,
    ptt_ramp_pos: u16,
    pending_vad_prob: f32,
    last_vad_prob: f32,
    input_gain_smoother: MicInputGainSmoother,
}

impl PhoneMicVoiceProcessor {
    pub fn new() -> Self {
        Self {
            denoise_l: None,
            denoise_r: None,
            in_l: [0.0; RNNOISE_FRAME_SIZE],
            in_r: [0.0; RNNOISE_FRAME_SIZE],
            out_l: [0.0; RNNOISE_FRAME_SIZE],
            out_r: [0.0; RNNOISE_FRAME_SIZE],
            scratch: [0.0; RNNOISE_FRAME_SIZE],
            frame_pos: 0,
            rnnoise_was_enabled: false,
            ptt_ramp_pos: PTT_RAMP_FRAMES,
            pending_vad_prob: 0.0,
            last_vad_prob: 0.0,
            input_gain_smoother: MicInputGainSmoother::new(),
        }
    }

    /// Clear RNNoise state and ring buffers without disturbing PTT gate state.
    pub(crate) fn reset_denoiser(&mut self) {
        self.denoise_l = None;
        self.denoise_r = None;
        self.in_l.fill(0.0);
        self.in_r.fill(0.0);
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        self.scratch.fill(0.0);
        self.frame_pos = 0;
        self.rnnoise_was_enabled = false;
        self.pending_vad_prob = 0.0;
        self.last_vad_prob = 0.0;
    }

    /// Snap the pre-RNNoise input-gain smoother to the active boost setting at
    /// hard session boundaries (PIN change, stream epoch switch, idle standby).
    pub(crate) fn snap_input_gain_to_db(&mut self, target_gain_db: i8) {
        self.input_gain_smoother.snap_to_db(target_gain_db);
    }

    /// Process interleaved 48 kHz stereo (`[L, R, ...]`) audio in place.
    pub fn process_stereo_in_place(
        &mut self,
        samples: &mut [f32],
        rnnoise_enabled: bool,
        ptt_mode_enabled: bool,
        ptt_active: bool,
    ) {
        self.process_interleaved_in_place(samples, 2, rnnoise_enabled, ptt_mode_enabled, ptt_active);
    }

    /// Process 48 kHz mono audio in place.
    #[cfg(test)]
    pub(crate) fn process_mono_in_place(
        &mut self,
        samples: &mut [f32],
        rnnoise_enabled: bool,
        ptt_mode_enabled: bool,
        ptt_active: bool,
    ) {
        self.process_interleaved_in_place(samples, 1, rnnoise_enabled, ptt_mode_enabled, ptt_active);
    }

    fn process_interleaved_in_place(
        &mut self,
        samples: &mut [f32],
        channels: usize,
        rnnoise_enabled: bool,
        ptt_mode_enabled: bool,
        ptt_active: bool,
    ) {
        if !rnnoise_enabled && self.rnnoise_was_enabled {
            self.reset_denoiser();
        }

        // Zero-overhead, zero-latency bit-exact passthrough when both features
        // are disabled and any previous PTT fade-in has completed.
        if !rnnoise_enabled && !ptt_mode_enabled && self.ptt_ramp_pos >= PTT_RAMP_FRAMES {
            return;
        }

        if rnnoise_enabled {
            if !self.rnnoise_was_enabled {
                self.reset_denoiser();
                self.rnnoise_was_enabled = true;
            }
            match channels {
                1 => {
                    self.last_vad_prob = self.pending_vad_prob;
                    let state_l = self
                        .denoise_l
                        .get_or_insert_with(nnnoiseless::DenoiseState::new);
                    for sample in samples.iter_mut() {
                        let pos = self.frame_pos;
                        self.in_l[pos] = to_rnnoise_pcm(*sample);
                        *sample = self.out_l[pos];
                        self.frame_pos = pos + 1;
                        if self.frame_pos == RNNOISE_FRAME_SIZE {
                            let vad = state_l.process_frame(&mut self.scratch, &self.in_l);
                            self.pending_vad_prob = if vad.is_finite() {
                                vad.clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            for (dst, &src) in self.out_l.iter_mut().zip(self.scratch.iter()) {
                                *dst = from_rnnoise_pcm(src);
                            }
                            self.frame_pos = 0;
                        }
                    }
                }
                2 => {
                    self.last_vad_prob = self.pending_vad_prob;
                    let state_l = self
                        .denoise_l
                        .get_or_insert_with(nnnoiseless::DenoiseState::new);
                    let state_r = self
                        .denoise_r
                        .get_or_insert_with(nnnoiseless::DenoiseState::new);
                    for frame in samples.as_chunks_mut::<2>().0 {
                        let pos = self.frame_pos;
                        self.in_l[pos] = to_rnnoise_pcm(frame[0]);
                        self.in_r[pos] = to_rnnoise_pcm(frame[1]);
                        frame[0] = self.out_l[pos];
                        frame[1] = self.out_r[pos];
                        self.frame_pos = pos + 1;
                        if self.frame_pos == RNNOISE_FRAME_SIZE {
                            let vad_l = state_l.process_frame(&mut self.scratch, &self.in_l);
                            for (dst, &src) in self.out_l.iter_mut().zip(self.scratch.iter()) {
                                *dst = from_rnnoise_pcm(src);
                            }
                            let vad_r = state_r.process_frame(&mut self.scratch, &self.in_r);
                            for (dst, &src) in self.out_r.iter_mut().zip(self.scratch.iter()) {
                                *dst = from_rnnoise_pcm(src);
                            }
                            let vad = vad_l.max(vad_r);
                            self.pending_vad_prob = if vad.is_finite() {
                                vad.clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            self.frame_pos = 0;
                        }
                    }
                }
                _ => {}
            }
        }

        let ptt_open = !ptt_mode_enabled || ptt_active;
        if ptt_mode_enabled || self.ptt_ramp_pos < PTT_RAMP_FRAMES {
            match channels {
                1 => {
                    for sample in samples.iter_mut() {
                        if ptt_open {
                            self.ptt_ramp_pos =
                                self.ptt_ramp_pos.saturating_add(1).min(PTT_RAMP_FRAMES);
                        } else {
                            self.ptt_ramp_pos = self.ptt_ramp_pos.saturating_sub(1);
                        }
                        let gain = ptt_half_cosine_gain(self.ptt_ramp_pos);
                        if gain == 0.0 {
                            *sample = 0.0;
                        } else if gain == 1.0 {
                            if !sample.is_finite() {
                                *sample = 0.0;
                            }
                        } else {
                            let s = if sample.is_finite() { *sample } else { 0.0 };
                            *sample = s * gain;
                        }
                    }
                }
                2 => {
                    for frame in samples.as_chunks_mut::<2>().0 {
                        if ptt_open {
                            self.ptt_ramp_pos =
                                self.ptt_ramp_pos.saturating_add(1).min(PTT_RAMP_FRAMES);
                        } else {
                            self.ptt_ramp_pos = self.ptt_ramp_pos.saturating_sub(1);
                        }
                        let gain = ptt_half_cosine_gain(self.ptt_ramp_pos);
                        if gain == 0.0 {
                            frame[0] = 0.0;
                            frame[1] = 0.0;
                        } else if gain == 1.0 {
                            if !frame[0].is_finite() {
                                frame[0] = 0.0;
                            }
                            if !frame[1].is_finite() {
                                frame[1] = 0.0;
                            }
                        } else {
                            let l = if frame[0].is_finite() { frame[0] } else { 0.0 };
                            let r = if frame[1].is_finite() { frame[1] } else { 0.0 };
                            frame[0] = l * gain;
                            frame[1] = r * gain;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn ptt_gain(&self) -> f32 {
        ptt_half_cosine_gain(self.ptt_ramp_pos)
    }

    pub fn last_vad_prob(&self) -> f32 {
        self.last_vad_prob
    }

    pub(crate) fn is_ptt_fully_muted(&self) -> bool {
        self.ptt_ramp_pos == 0
    }
}

impl Default for PhoneMicVoiceProcessor {
    fn default() -> Self {
        Self::new()
    }
}

/// Default speaker-bleed ducking attenuation floor in dB (S3 recommendation).
pub const BLEED_DUCK_DEFAULT_DB: f32 = 15.0;
/// Minimum configurable speaker-bleed ducking attenuation in dB.
pub const BLEED_DUCK_MIN_DB: f32 = 12.0;
/// Maximum configurable speaker-bleed ducking attenuation in dB.
pub const BLEED_DUCK_MAX_DB: f32 = 18.0;
/// Default 10%-90% attack time in milliseconds (smooth duck-down ramp).
pub const BLEED_DUCK_ATTACK_MS: f32 = 5.0;
/// Default 10%-90% release time in milliseconds (fast near-end speech snap-back).
pub const BLEED_DUCK_RELEASE_MS: f32 = 5.0;
/// Far-end PC playback RMS threshold (~-36.5 dBFS) required to engage ducking.
pub const BLEED_DUCK_PC_RMS_THRESHOLD: f32 = 0.015;
/// RNNoise VAD probability threshold above which near-end speech releases ducking.
pub const BLEED_DUCK_VAD_SPEECH_THRESHOLD: f32 = 0.35;
/// Near-end RMS fallback (~-20.9 dBFS) above which speech releases ducking even
/// when RNNoise VAD is unavailable or low-confidence on tonal speech.
pub const BLEED_DUCK_NEAR_ENERGY_SPEECH_RMS: f32 = 0.09;
/// Stale timeout for published PC loopback RMS: if the PC TX loop stops for
/// longer than this, `pc_loopback_rms()` decays cleanly to `0.0`.
const PC_LOOPBACK_RMS_STALE_MS: u64 = 100;

/// Latest PC loopback RMS packed via `f32::to_bits()`, clamped to `[0.0, 1.0]`.
static PC_LOOPBACK_RMS_BITS: AtomicU32 = AtomicU32::new(0);
/// Monotonic timestamp (ms since `PC_LOOPBACK_EPOCH`) of the last RMS update.
static PC_LOOPBACK_RMS_UPDATED_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn pc_loopback_monotonic_ms() -> u64 {
    static PC_LOOPBACK_EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = PC_LOOPBACK_EPOCH.get_or_init(Instant::now);
    // Offset by 1 so 0 remains the sentinel "never updated".
    (epoch.elapsed().as_millis() as u64).saturating_add(1)
}

/// Sanitize and clamp a raw RMS reading into `[0.0, 1.0]`.
#[inline]
fn sanitize_unit_rms(rms: f32) -> f32 {
    if rms.is_finite() && rms > 0.0 {
        rms.min(1.0)
    } else {
        0.0
    }
}

/// Publish the latest far-end PC loopback RMS (lock-free, zero allocation).
/// Non-finite or negative values sanitize to `0.0`.
#[inline]
pub fn set_pc_loopback_rms(rms: f32) {
    let clean = sanitize_unit_rms(rms);
    PC_LOOPBACK_RMS_BITS.store(clean.to_bits(), Ordering::Relaxed);
    PC_LOOPBACK_RMS_UPDATED_MS.store(pc_loopback_monotonic_ms(), Ordering::Relaxed);
}

/// Read the latest far-end PC loopback RMS, decaying cleanly to `0.0` if the
/// publisher has gone stale for more than `PC_LOOPBACK_RMS_STALE_MS` (100 ms).
#[inline]
pub fn pc_loopback_rms() -> f32 {
    let updated_ms = PC_LOOPBACK_RMS_UPDATED_MS.load(Ordering::Relaxed);
    if updated_ms == 0 {
        return 0.0;
    }
    let now_ms = pc_loopback_monotonic_ms();
    if now_ms.saturating_sub(updated_ms) > PC_LOOPBACK_RMS_STALE_MS {
        return 0.0;
    }
    sanitize_unit_rms(f32::from_bits(PC_LOOPBACK_RMS_BITS.load(Ordering::Relaxed)))
}

/// Compute a 1-pole exponential coefficient using the 10%-90% step convention
/// (`exp(-2.2 / (ms * 0.001 * sample_rate_hz))`).
#[inline]
fn exp_coeff_10_90_ms(ms: f32, sample_rate_hz: f32) -> f32 {
    let safe_ms = if ms.is_finite() { ms.max(0.1) } else { 5.0 };
    let safe_sr = if sample_rate_hz.is_finite() {
        sample_rate_hz.max(8_000.0)
    } else {
        48_000.0
    };
    (-2.2 / (safe_ms * 0.001 * safe_sr)).exp().clamp(0.0, 0.999999)
}

/// Zero-allocation sidechain ducker that attenuates phone-mic speaker bleed
/// during far-end PC playback when the near-end user is not speaking.
///
/// Uses S3's tuned defaults: `-15.0 dB` floor (configurable `12..=18 dB`),
/// `5.0 ms` smooth exponential attack & release (`~4.6 ms` release from
/// `-15 dB` back to `-1 dB`), zero heap allocation, and strict NaN/Inf safety.
#[derive(Debug, Clone, Copy)]
pub struct SpeakerBleedDucker {
    min_gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
    current_gain: f32,
}

impl SpeakerBleedDucker {
    /// Construct a ducker with S3 default tuning (`-15 dB`, `5 ms` attack/release).
    #[inline]
    pub fn new(sample_rate_hz: f32) -> Self {
        Self::with_params(
            sample_rate_hz,
            BLEED_DUCK_DEFAULT_DB,
            BLEED_DUCK_ATTACK_MS,
            BLEED_DUCK_RELEASE_MS,
        )
    }

    /// Construct a ducker with configurable attenuation (`12..=18 dB`) and
    /// 10%-90% exponential attack/release times in milliseconds.
    #[inline]
    pub fn with_params(
        sample_rate_hz: f32,
        duck_db: f32,
        attack_ms: f32,
        release_ms: f32,
    ) -> Self {
        let clamped_db = if duck_db.is_finite() {
            duck_db.clamp(BLEED_DUCK_MIN_DB, BLEED_DUCK_MAX_DB)
        } else {
            BLEED_DUCK_DEFAULT_DB
        };
        let min_gain = 10.0f32.powf(-clamped_db / 20.0).clamp(0.01, 1.0);
        Self {
            min_gain,
            attack_coeff: exp_coeff_10_90_ms(attack_ms, sample_rate_hz),
            release_coeff: exp_coeff_10_90_ms(release_ms, sample_rate_hz),
            current_gain: 1.0,
        }
    }

    /// Minimum linear gain applied when fully ducked (strictly in `[0.01, 1.0]`).
    #[inline]
    pub fn min_gain(&self) -> f32 {
        self.min_gain
    }

    /// Current smoothed linear gain (strictly finite in `[min_gain, 1.0]`).
    #[inline]
    pub fn current_gain(&self) -> f32 {
        self.current_gain
    }

    /// Reset envelope gain to unity (`1.0`).
    #[inline]
    pub fn reset(&mut self) {
        self.current_gain = 1.0;
    }

    /// Decide whether ducking should engage for a given far-end PC RMS,
    /// optional RNNoise VAD speech probability, and near-end frame RMS.
    #[inline]
    pub fn should_duck(pc_rms: f32, vad_prob: Option<f32>, near_rms: f32) -> bool {
        let safe_pc = sanitize_unit_rms(pc_rms);
        if safe_pc <= BLEED_DUCK_PC_RMS_THRESHOLD {
            return false;
        }
        let safe_near = sanitize_unit_rms(near_rms);
        let vad_says_speech = match vad_prob {
            Some(p) if p.is_finite() => p >= BLEED_DUCK_VAD_SPEECH_THRESHOLD,
            _ => false,
        };
        let energy_says_speech = safe_near >= BLEED_DUCK_NEAR_ENERGY_SPEECH_RMS;
        !(vad_says_speech || energy_says_speech)
    }

    /// Advance the gain envelope by one stereo frame.
    #[inline]
    fn step_gain(&mut self, target_gain: f32) -> f32 {
        let safe_target = if target_gain.is_finite() {
            target_gain.clamp(self.min_gain, 1.0)
        } else {
            1.0
        };
        let prev = if self.current_gain.is_finite() {
            self.current_gain.clamp(self.min_gain, 1.0)
        } else {
            1.0
        };
        let coeff = if safe_target < prev {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        let next = safe_target + coeff * (prev - safe_target);
        let safe_next = if next.is_finite() {
            next.clamp(self.min_gain, 1.0)
        } else {
            1.0
        };
        self.current_gain = safe_next;
        safe_next
    }

    /// Apply speaker-bleed ducking in place to interleaved stereo PCM.
    /// When `enabled` is `false`, performs a bit-exact pass-through and resets
    /// internal gain to `1.0`. Returns the ending linear gain.
    #[inline]
    pub fn process_stereo_in_place(
        &mut self,
        samples: &mut [f32],
        enabled: bool,
        pc_rms: f32,
        vad_prob: Option<f32>,
    ) -> f32 {
        if !enabled {
            self.current_gain = 1.0;
            return 1.0;
        }
        let mut sum_sq = 0.0f32;
        let mut count = 0usize;
        for &s in samples.iter() {
            if s.is_finite() {
                sum_sq += s * s;
                count += 1;
            }
        }
        let near_rms = if count > 0 {
            (sum_sq / count as f32).sqrt()
        } else {
            0.0
        };
        let target_gain = if Self::should_duck(pc_rms, vad_prob, near_rms) {
            self.min_gain
        } else {
            1.0
        };
        for pair in samples.as_chunks_mut::<2>().0 {
            let g = self.step_gain(target_gain);
            pair[0] *= g;
            pair[1] *= g;
        }
        self.current_gain
    }
}

#[allow(clippy::too_many_arguments)]
fn push_one_subframe(
    next_seq: &mut u16,
    latest_seq: u16,
    mode: PhoneRxRoutingMode,
    sequencer: &mut ZeroJitterSequencer,
    mic_gate: &mut audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate,
    pickup_mode: MicPickupMode,
    gate_threshold_db: i8,
    input_gain_db: i8,
    voice_processor: &mut PhoneMicVoiceProcessor,
    rnnoise_enabled: bool,
    ptt_mode_enabled: bool,
    ptt_active: bool,
    bleed_ducker: &mut SpeakerBleedDucker,
    bleed_ducking_enabled: bool,
    limiter: &mut TruePeakLimiter,
    resampler: &mut ClockDriftResampler,
    resampled_out: &mut [f32],
    mic_fifo: &BurstDecouplerRing,
    opus_decoder: &mut Option<OpusStreamDecoder>,
    opus_ring: &mut [OpusPacketSlot],
    opus_stream_active: &mut bool,
    peak: &AtomicU64,
    chirp: &AtomicU64,
) -> u32 {
    let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let play_seq = *next_seq;
    let opus_idx = (play_seq as usize) & (RING_SLOTS - 1);
    let has_opus_slot = opus_ring[opus_idx].seq == Some(play_seq);
    let status = if has_opus_slot {
        // Strict in-order decode at the playhead. Raw payloads were buffered
        // on arrival, so the stateful CELT decoder never sees a reordered or
        // duplicate frame. Native 5 ms (span=2) and 10 ms (span=4) frames
        // decode once at their head sequence and populate continuation slots
        // for the remaining 2.5 ms quanta.
        let slot_span = opus_ring[opus_idx].span;
        let from_red = opus_ring[opus_idx].from_red;
        let cont_ready = opus_ring[opus_idx].continuation_ready;
        if slot_span == 0 && cont_ready {
            frame.copy_from_slice(&opus_ring[opus_idx].continuation_pcm);
            opus_ring[opus_idx].clear();
            *opus_stream_active = true;
            note_pcm_level(&frame, peak, chirp);
            sequencer.finalize_external_frame(&mut frame, false);
            opus_pop_status(from_red)
        } else if slot_span == 0 {
            // Orphaned continuation slot (e.g. playhead trimmed past its head):
            // clear and fall back to CELT PLC / sequencer without dropping Opus.
            opus_ring[opus_idx].clear();
            let plc_ok = opus_decoder
                .as_mut()
                .map(|decoder| decoder.decode_plc(play_seq, &mut frame))
                .unwrap_or(false);
            if plc_ok {
                note_pcm_level(&frame, peak, chirp);
                sequencer.finalize_external_frame(&mut frame, true);
                STATUS_EMPTY
            } else {
                sequencer.pop_next(play_seq, &mut frame)
            }
        } else {
            let len = (opus_ring[opus_idx].len as usize).min(MAX_OPUS_NATIVE_FRAME_BYTES);
            let mut raw_buf = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
            raw_buf[..len].copy_from_slice(&opus_ring[opus_idx].data[..len]);
            opus_ring[opus_idx].clear();
            if opus_decoder.is_none() {
                *opus_decoder = OpusStreamDecoder::new();
            }
            let decoded_ok = if slot_span > 1 {
                let mut native_pcm = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
                if let Some(frames) = opus_decoder
                    .as_mut()
                    .and_then(|decoder| decoder.decode_frame_at_seq(play_seq, &raw_buf[..len], &mut native_pcm))
                {
                    let subframes = (frames / SUBFRAME_FRAMES).max(1);
                    frame.copy_from_slice(&native_pcm[..SUBFRAME_STEREO_SAMPLES]);
                    for k in 1..subframes {
                        let cont_seq = play_seq.wrapping_add(k as u16);
                        let cidx = (cont_seq as usize) & (RING_SLOTS - 1);
                        let start = k * SUBFRAME_STEREO_SAMPLES;
                        let cslot = &mut opus_ring[cidx];
                        cslot.seq = Some(cont_seq);
                        cslot.len = 0;
                        cslot.span = 0;
                        cslot.from_red = from_red;
                        cslot.continuation_ready = true;
                        cslot
                            .continuation_pcm
                            .copy_from_slice(&native_pcm[start..start + SUBFRAME_STEREO_SAMPLES]);
                    }
                    true
                } else {
                    false
                }
            } else {
                opus_decoder
                    .as_mut()
                    .map(|decoder| {
                        decoder.decode_subframe_at_seq(play_seq, &raw_buf[..len], &mut frame)
                    })
                    .unwrap_or(false)
            };
            let switching_to_opus = !*opus_stream_active;
            *opus_stream_active = true;
            if decoded_ok {
                note_pcm_level(&frame, peak, chirp);
                if switching_to_opus {
                    sequencer.arm_declick();
                }
                // Splice with the sequencer's predictor/history so a following
                // WSOLA or FEC frame does not click at the codec boundary.
                sequencer.finalize_external_frame(&mut frame, false);
                opus_pop_status(from_red)
            } else {
                sequencer.pop_next(play_seq, &mut frame)
            }
        }
    } else if *opus_stream_active
        && sequencer.is_slot_missing(play_seq)
        && opus_decoder.is_some()
        && should_advance_mic_playhead(STATUS_EMPTY, latest_seq, play_seq)
    {
        // Playhead miss on an Opus stream where `next_seq` will actually
        // advance past `play_seq`: phase-locked CELT PLC instead of WSOLA.
        // When pinned at the live edge (`latest_seq < play_seq`), we must NOT
        // call `decode_plc(play_seq)` because that advances `decoder.last_seq`
        // to `play_seq` and causes the arriving real Opus frame `play_seq` to
        // be rejected as duplicate (`delta <= 0`).
        let plc_ok = opus_decoder
            .as_mut()
            .map(|decoder| decoder.decode_plc(play_seq, &mut frame))
            .unwrap_or(false);
        if plc_ok {
            note_pcm_level(&frame, peak, chirp);
            sequencer.finalize_external_frame(&mut frame, true);
            STATUS_EMPTY
        } else {
            sequencer.pop_next(play_seq, &mut frame)
        }
    } else {
        // Existing single-codec rebuild path (lossless / VBR / ADPCM FEC):
        // the sequencer holds the decoded PCM produced on arrival.
        if *opus_stream_active && !sequencer.is_slot_missing(play_seq) {
            sequencer.arm_declick();
        }
        let st = sequencer.pop_next(play_seq, &mut frame);
        if st != STATUS_EMPTY {
            // Rebuilding a non-Opus frame closes the Opus epoch; drop stale
            // MDCT state so a later switch cannot hit the 16-bit wrap lockout.
            *opus_stream_active = false;
            *opus_decoder = None;
        }
        st
    };
    if should_advance_mic_playhead(status, latest_seq, play_seq) {
        *next_seq = play_seq.wrapping_add(1);
    }
    if mode == PhoneRxRoutingMode::VirtualMicForCalls {
        if rnnoise_enabled {
            // Run only the 80 Hz rumble HPF before RNNoise so quiet far-field
            // speech is never pre-chopped; apply smoothed optional pre-RNNoise
            // input boost (bit-exact no-op when 0 dB and settled at unity),
            // gently soft-limit hot boosted peaks so `to_rnnoise_pcm` never
            // brickwall-clips at ±1.0, then adaptive gate + VAD-guided AGC
            // after RNNoise (frozen when PTT is muted).
            mic_gate.process_highpass_only(&mut frame);
            let boost_active = input_gain_db > MIC_INPUT_GAIN_MIN_DB
                || voice_processor.input_gain_smoother.current_gain() > 1.0 + 1e-6;
            voice_processor
                .input_gain_smoother
                .apply_in_place(&mut frame, input_gain_db);
            if boost_active {
                soft_limit_pre_rnnoise_in_place(&mut frame);
            }
            voice_processor.process_stereo_in_place(
                &mut frame,
                true,
                ptt_mode_enabled,
                ptt_active,
            );
            if !ptt_mode_enabled || ptt_active {
                mic_gate.process_gate_and_agc(
                    &mut frame,
                    pickup_mode,
                    gate_threshold_db,
                    Some(voice_processor.last_vad_prob()),
                );
            } else if !voice_processor.is_ptt_fully_muted() {
                mic_gate.apply_frozen_gain(&mut frame);
            }
        } else {
            let boost_active = input_gain_db > MIC_INPUT_GAIN_MIN_DB
                || voice_processor.input_gain_smoother.current_gain() > 1.0 + 1e-6;
            if boost_active {
                mic_gate.process_highpass_only(&mut frame);
                voice_processor
                    .input_gain_smoother
                    .apply_in_place(&mut frame, input_gain_db);
                if !ptt_mode_enabled || ptt_active {
                    mic_gate.process_gate_and_agc(&mut frame, pickup_mode, gate_threshold_db, None);
                } else if !voice_processor.is_ptt_fully_muted() {
                    mic_gate.apply_frozen_gain(&mut frame);
                }
            } else if !ptt_mode_enabled || ptt_active {
                mic_gate.process_with_config(&mut frame, pickup_mode, gate_threshold_db, None);
            } else {
                mic_gate.process_highpass_only(&mut frame);
                if !voice_processor.is_ptt_fully_muted() {
                    mic_gate.apply_frozen_gain(&mut frame);
                }
            }
            voice_processor.process_stereo_in_place(
                &mut frame,
                false,
                ptt_mode_enabled,
                ptt_active,
            );
        }
        let vad_prob = if rnnoise_enabled {
            Some(voice_processor.last_vad_prob())
        } else {
            None
        };
        bleed_ducker.process_stereo_in_place(
            &mut frame,
            bleed_ducking_enabled,
            pc_loopback_rms(),
            vad_prob,
        );
    } else {
        voice_processor.process_stereo_in_place(
            &mut frame,
            rnnoise_enabled,
            ptt_mode_enabled,
            ptt_active,
        );
    }
    limiter.process_in_place(&mut frame);

    let frames = resampler.process(&frame, resampled_out);
    if frames > 0 {
        mic_fifo.push_samples(&resampled_out[..frames * 2]);
    }
    // Reported so the caller can tally primary vs. recovered/lost subframes
    // for the periodic Party Host loss-feedback packet.
    status
}

/// Feeds the received phone-mic PCM into a PulseAudio/PipeWire null sink with
/// `pacat`, while `module-remap-source` exposes that sink's monitor as the
/// `AudioShare_Phone_Mic` recording device.
#[cfg(target_os = "linux")]
struct LinuxVirtualMicOutput {
    child: Child,
    writer: Option<std::thread::JoinHandle<()>>,
    running: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    wakeup: Arc<crate::CaptureWakeup>,
}

#[cfg(target_os = "linux")]
impl LinuxVirtualMicOutput {
    fn start(fifo: Arc<BurstDecouplerRing>, wakeup: Arc<crate::CaptureWakeup>) -> Option<Self> {
        let mut child = Command::new("pacat")
            .args([
                "--playback",
                "--device=AudioShare_Phone_Mic_Sink",
                "--format=float32le",
                "--rate=48000",
                "--channels=2",
                "--raw",
                "--latency-msec=8",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };

        // Shrink the Linux kernel pipe buffer from its 64 KiB default (~170 ms of
        // stereo f32 @ 48 kHz) down to a single 4 KiB page (~10.7 ms) so burst
        // writes into pacat cannot accumulate hidden pipe bufferbloat.
        {
            use std::os::unix::io::AsRawFd;
            let _ = unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
        }

        // Dedicated per-instance stop flag: dropping a dead LinuxVirtualMicOutput
        // to respawn pacat must NEVER clear PhoneMicReceiver::running.
        let running = Arc::new(AtomicBool::new(true));
        let writer_running = Arc::clone(&running);
        let exited = Arc::new(AtomicBool::new(false));
        let writer_exited = Arc::clone(&exited);
        let writer_wakeup = Arc::clone(&wakeup);
        let writer = match std::thread::Builder::new()
            .name("as-ultra-phone-mic-sink".into())
            .spawn(move || {
                let _rt_guard = crate::RealtimeThreadGuard::enter();
                let mut rng = 0x2468_ACE0u32;
                let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut bytes = [0u8; SUBFRAME_STEREO_SAMPLES * 4];
                while writer_running.load(Ordering::Relaxed) {
                    if fifo.available_samples() >= SUBFRAME_STEREO_SAMPLES {
                        fifo.pop_exact_or_dither(&mut frame, &mut rng);
                        for (i, sample) in frame.iter().enumerate() {
                            bytes[i * 4..i * 4 + 4].copy_from_slice(&sample.to_le_bytes());
                        }
                        if stdin.write_all(&bytes).is_err() {
                            break;
                        }
                    } else {
                        let seen = writer_wakeup.current_seq();
                        if writer_running.load(Ordering::Relaxed)
                            && fifo.available_samples() < SUBFRAME_STEREO_SAMPLES
                        {
                            writer_wakeup.wait_bounded(seen, Duration::from_millis(10));
                        }
                    }
                }
                writer_exited.store(true, Ordering::Release);
            }) {
            Ok(handle) => handle,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        };

        Some(Self {
            child,
            writer: Some(writer),
            running,
            exited,
            wakeup,
        })
    }

    #[inline]
    fn has_exited(&mut self) -> bool {
        self.exited.load(Ordering::Acquire) || matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxVirtualMicOutput {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        self.wakeup.notify();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
    }
}

#[inline]
fn session_key_from_pin(pin: Option<&str>) -> Option<SessionKey> {
    pin.map(str::trim)
        .filter(|pin| !pin.is_empty())
        .map(SessionKey::from_pin)
}

#[inline]
fn wait_udp_readable(socket: &UdpSocket, timeout: Duration) {
    if timeout.is_zero() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ts = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: timeout.subsec_nanos() as libc::c_long,
        };
        let _ = unsafe { libc::ppoll(&mut pfd, 1, &ts, core::ptr::null()) };
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        use std::os::fd::AsRawFd;
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let _ = unsafe { libc::poll(&mut pfd, 1, ms) };
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[repr(C)]
        struct FdSet {
            fd_count: u32,
            fd_array: [usize; 64],
        }
        #[repr(C)]
        struct Timeval {
            tv_sec: i32,
            tv_usec: i32,
        }
        #[link(name = "ws2_32")]
        extern "system" {
            fn select(
                nfds: i32,
                readfds: *mut FdSet,
                writefds: *mut core::ffi::c_void,
                exceptfds: *mut core::ffi::c_void,
                timeout: *const Timeval,
            ) -> i32;
        }
        let mut readfds = FdSet {
            fd_count: 1,
            fd_array: [0; 64],
        };
        readfds.fd_array[0] = socket.as_raw_socket() as usize;
        let tv = Timeval {
            tv_sec: timeout.as_secs() as i32,
            tv_usec: timeout.subsec_micros() as i32,
        };
        let _ = unsafe {
            select(
                0,
                &mut readfds,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                &tv,
            )
        };
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = socket;
        std::thread::sleep(timeout);
    }
}

pub struct PhoneMicReceiver {
    running: Arc<AtomicBool>,
    /// Shared with the RX thread so a PIN edit in the desktop UI applies to
    /// already-running receivers instead of only to the next start.
    session_key: Arc<Mutex<Option<SessionKey>>>,
    /// Bumped when `session_key` changes so the RX thread refreshes its cached
    /// key only on mutation instead of locking on every tick.
    key_version: Arc<AtomicU64>,
    pub mic_packets_received: Arc<AtomicU64>,
    pub mic_peak_level_pct: Arc<AtomicU64>,
    pub last_chirp_rx_timestamp_us: Arc<AtomicU64>,
    /// Incremented whenever a wire v3 packet fails PIN/AEAD verification
    /// so the Desktop GUI can surface a clear PIN mismatch warning instead of
    /// silently displaying `0 pkts`.
    pub auth_failures: Arc<AtomicU64>,
    /// Incremented whenever a legacy protocol v2 (`0xA4` / `ASULCTR2`) packet
    /// arrives on the phone-mic receiver so Desktop GUI can render the v2/v3
    /// version-mismatch banner.
    pub legacy_v2_mismatch_packets: Arc<AtomicU64>,
    rnnoise_enabled: Arc<AtomicBool>,
    speaker_bleed_ducking: Arc<AtomicBool>,
    ptt_mode_enabled: Arc<AtomicBool>,
    ptt_active: Arc<AtomicBool>,
    pickup_mode: Arc<AtomicU8>,
    gate_threshold_db: Arc<AtomicI8>,
    input_gain_db: Arc<AtomicI8>,
    remote_config_gen: Arc<AtomicU64>,
    host_config_gen: Arc<AtomicU64>,
    /// Human-readable output endpoint the receiver routed to (e.g.
    /// `"Speakers (VB-Audio Virtual Cable)"`, `"AudioShare_Phone_Mic"`, or
    /// `"Default PC Speakers"`).
    pub output_device_name: String,
    #[cfg(target_os = "linux")]
    pactl_mic_module_id: Option<String>,
    #[cfg(target_os = "linux")]
    pactl_mic_source_module_id: Option<String>,
    #[cfg(target_os = "linux")]
    prev_default_source: Option<String>,
    /// Bridges `adb reverse tcp:65532 tcp:65532` into the local UDP receiver
    /// socket so USB-connected phones can share their microphone without Wi-Fi
    /// or Windows Firewall rules, even when PC->Phone Broadcast is stopped.
    adb_usb_watcher: Option<crate::discovery_and_os::AdbUsbWatcher>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Parse `pactl list short modules` output and return
/// `(stale_remap_source_ids, stale_null_sink_ids)` for any orphaned
/// `AudioShare_Phone_Mic` / `AudioShare_Phone_Mic_Sink` modules left behind
/// by a previous crashed or `SIGKILL`ed host process.
#[cfg(target_os = "linux")]
fn find_stale_phone_mic_module_ids(modules_short_output: &str) -> (Vec<String>, Vec<String>) {
    let mut remap_ids = Vec::new();
    let mut sink_ids = Vec::new();
    for line in modules_short_output.lines() {
        let mut parts = line.split_whitespace();
        let Some(id) = parts.next() else {
            continue;
        };
        let Some(module_name) = parts.next() else {
            continue;
        };
        let args: Vec<&str> = parts.collect();
        if module_name == "module-remap-source"
            && args.contains(&"source_name=AudioShare_Phone_Mic")
        {
            remap_ids.push(id.to_string());
        } else if module_name == "module-null-sink"
            && args.contains(&"sink_name=AudioShare_Phone_Mic_Sink")
        {
            sink_ids.push(id.to_string());
        }
    }
    (remap_ids, sink_ids)
}

#[cfg(target_os = "linux")]
fn pactl_short_output_contains_name(short_output: &str, expected_name: &str) -> bool {
    short_output
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(expected_name))
}

#[cfg(target_os = "linux")]
fn pactl_entity_exists(kind: &str, name: &str) -> bool {
    crate::discovery_and_os::pactl_stdout(&["list", "short", kind])
        .map(|s| pactl_short_output_contains_name(&s, name))
        .unwrap_or(false)
}

/// Wait for the PhoneMicReceiver worker thread to report whether its audio
/// output sink opened. On `RecvTimeoutError::Timeout`, `open_sink()` is still
/// blocked and never polls `running`, so we detach `handle` instead of calling
/// `handle.join()` (which would hang indefinitely and defeat the 4 s timeout).
fn await_sink_ready_or_abort(
    sink_ready_rx: &std::sync::mpsc::Receiver<Result<(), String>>,
    running: &AtomicBool,
    handle: std::thread::JoinHandle<()>,
    timeout: Duration,
    output_device_name: &str,
) -> Result<std::thread::JoinHandle<()>, String> {
    match sink_ready_rx.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(err)) => {
            running.store(false, Ordering::Release);
            let _ = handle.join();
            Err(format!(
                "Failed to open output device '{}': {}",
                output_device_name, err
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            running.store(false, Ordering::Release);
            let _ = handle.join();
            Err(format!(
                "Timed out opening output device '{}'",
                output_device_name
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            running.store(false, Ordering::Release);
            // Detach the blocked worker thread so startup fails fast instead
            // of deadlocking behind a hung WASAPI/ALSA/PulseAudio device open.
            drop(handle);
            Err(format!(
                "Timed out opening output device '{}'",
                output_device_name
            ))
        }
    }
}

/// Compute how many extra group-sync padding subframes to push into the output
/// FIFO, subtracting audio already queued in both the sequencer (`buf_depth`)
/// and the output FIFO (`fifo_now_sf`) so prebuffer re-entry after DTX/rebase
/// never stacks duplicate Bluetooth group-sync silence onto an unemptied FIFO.
#[inline]
pub fn group_sync_pad_subframes(target_depth: i16, buf_depth: i16, fifo_now_sf: i16) -> usize {
    (i32::from(target_depth) - (i32::from(buf_depth) + i32::from(fifo_now_sf))).max(0) as usize
}

/// Decides whether an incoming packet's `stream_epoch` (`WireHeader::stream_id`
/// in `VirtualMicForCalls` mode) indicates a fresh transmitter restart that
/// should immediately reset `ReplayWindow` and decoder state.
///
/// - Only applies to `PhoneRxRoutingMode::VirtualMicForCalls`; `PlayOnPcSpeakers`
///   uses `stream_id` for group-sync delay (`max_group_delay_ms = stream_id * 2`).
/// - Legacy senders emit `incoming_epoch == 0` and keep the 1.5 s idle timeout fallback.
/// - Same non-zero epoch returns `false` so replays within a session stay rejected.
#[inline]
const fn should_reset_for_stream_epoch(
    mode: PhoneRxRoutingMode,
    initialized: bool,
    last_epoch: u8,
    incoming_epoch: u8,
) -> bool {
    matches!(mode, PhoneRxRoutingMode::VirtualMicForCalls)
        && initialized
        && incoming_epoch != 0
        && incoming_epoch != last_epoch
}

const SUPERSEDED_EPOCH_CAPACITY: usize = 16;

/// Fixed-size zero-alloc ring tracking recently superseded `stream_epoch`
/// values in `VirtualMicForCalls` mode so a delayed or replayed packet from
/// an old transmitter session cannot trigger a spurious reconnect reset or
/// overwrite the active `last_stream_epoch`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SupersededEpochRing {
    epochs: [u8; SUPERSEDED_EPOCH_CAPACITY],
    write_idx: usize,
    len: usize,
}

impl SupersededEpochRing {
    #[inline]
    const fn new() -> Self {
        Self {
            epochs: [0u8; SUPERSEDED_EPOCH_CAPACITY],
            write_idx: 0,
            len: 0,
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.epochs = [0u8; SUPERSEDED_EPOCH_CAPACITY];
        self.write_idx = 0;
        self.len = 0;
    }

    #[inline]
    fn contains(&self, epoch: u8) -> bool {
        if epoch == 0 {
            return false;
        }
        let mut i = 0;
        while i < self.len {
            if self.epochs[i] == epoch {
                return true;
            }
            i += 1;
        }
        false
    }

    #[inline]
    fn record(&mut self, epoch: u8) {
        if epoch == 0 || self.contains(epoch) {
            return;
        }
        self.epochs[self.write_idx] = epoch;
        self.write_idx = (self.write_idx + 1) % SUPERSEDED_EPOCH_CAPACITY;
        if self.len < SUPERSEDED_EPOCH_CAPACITY {
            self.len += 1;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamEpochAction {
    Continue,
    DropSuperseded,
    ResetAndSwitch,
}

#[inline]
fn classify_stream_epoch(
    mode: PhoneRxRoutingMode,
    initialized: bool,
    last_epoch: u8,
    incoming_epoch: u8,
    superseded_epochs: &SupersededEpochRing,
) -> StreamEpochAction {
    if !should_reset_for_stream_epoch(mode, initialized, last_epoch, incoming_epoch) {
        StreamEpochAction::Continue
    } else if superseded_epochs.contains(incoming_epoch) {
        StreamEpochAction::DropSuperseded
    } else {
        StreamEpochAction::ResetAndSwitch
    }
}

/// Tracks the 500 ms Party Host feedback measurement window so fresh session
/// initialization and 1.5 s idle standby always clear stale loss counters and
/// restart the 500 ms window cleanly.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ReplayWindow {
    initialized: bool,
    max_seq: u16,
    bitmap: u64,
}

impl ReplayWindow {
    /// Checks and records an audio packet sequence number in a 64-packet
    /// sliding window using signed 16-bit modular arithmetic.
    /// Returns `true` if accepted, `false` if duplicate or older than 63 packets.
    fn check_and_record(&mut self, seq: u16) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        let delta = seq.wrapping_sub(self.max_seq) as i16;
        if delta > 0 {
            let shift = delta as u32;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.max_seq = seq;
            true
        } else if delta >= -63 {
            let shift = (-delta) as u32;
            let bit = 1u64 << shift;
            if (self.bitmap & bit) != 0 {
                false
            } else {
                self.bitmap |= bit;
                true
            }
        } else {
            false
        }
    }

    /// Checks a `SilenceHeartbeat` sequence number.
    /// Strictly older heartbeats (`delta < 0`) are always rejected, even during
    /// `dtx_silent`. Equal `seq` (`delta == 0`) is permitted while `dtx_silent`
    /// is already true so repeated DTX keepalive heartbeats stay alive.
    /// Strictly newer heartbeats (`delta > 0`) advance the window.
    fn check_and_record_heartbeat(&mut self, seq: u16, dtx_silent: bool) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        let delta = seq.wrapping_sub(self.max_seq) as i16;
        if delta < 0 {
            return false;
        }
        if delta == 0 {
            return dtx_silent;
        }
        let shift = delta as u32;
        self.bitmap = if shift >= 64 {
            1
        } else {
            (self.bitmap << shift) | 1
        };
        self.max_seq = seq;
        true
    }
}

#[derive(Debug, Clone, Copy)]
struct PcFeedbackWindow {
    primary_frames: u32,
    recovered_or_lost: u32,
    last_sent: Instant,
}

impl PcFeedbackWindow {
    fn new(now: Instant) -> Self {
        Self {
            primary_frames: 0,
            recovered_or_lost: 0,
            last_sent: now,
        }
    }

    fn reset(&mut self, now: Instant) {
        self.primary_frames = 0;
        self.recovered_or_lost = 0;
        self.last_sent = now;
    }

    fn record_status(&mut self, status: u32) {
        if status == STATUS_PRIMARY_LOSSLESS {
            self.primary_frames = self.primary_frames.saturating_add(1);
        } else {
            self.recovered_or_lost = self.recovered_or_lost.saturating_add(1);
        }
    }

    fn take_if_due(&mut self, now: Instant) -> Option<u16> {
        if now.saturating_duration_since(self.last_sent) < Duration::from_millis(500) {
            return None;
        }
        self.last_sent = now;
        let rate = fb_fec_rate_permille(self.primary_frames, self.recovered_or_lost);
        self.primary_frames = 0;
        self.recovered_or_lost = 0;
        Some(rate)
    }
}

/// Returns `true` when an incoming authenticated phone-to-host `MicConfigPacket`
/// carries a strictly newer non-zero `config_seq` than the last accepted value.
/// Intentionally does NOT bypass sequence monotonicity on `src_addr` changes
/// because the HMAC tag does not bind the UDP source address.
#[inline]
pub(crate) fn should_accept_phone_mic_config(config_seq: u32, last_phone_cfg_seq: u32) -> bool {
    config_seq != 0
        && (last_phone_cfg_seq == 0
            || (config_seq.wrapping_sub(last_phone_cfg_seq) as i32) > 0)
}

impl PhoneMicReceiver {
    pub fn start(port: u16) -> Result<Self, String> {
        Self::start_with_mode(port, PhoneRxRoutingMode::VirtualMicForCalls)
    }

    pub fn start_with_mode(port: u16, mode: PhoneRxRoutingMode) -> Result<Self, String> {
        Self::start_with_mode_and_pin(port, mode, None)
    }

    /// Start the receiver with an optional pairing PIN. When set, incoming
    /// phone-mic datagrams are ChaCha20-encrypted and MAC-authenticated, so
    /// the receiver must decrypt before parsing the codec payload.
    pub fn start_with_mode_and_pin(
        port: u16,
        mode: PhoneRxRoutingMode,
        pin: Option<&str>,
    ) -> Result<Self, String> {
        #[cfg(target_os = "windows")]
        let windows_vbcable_name: Option<String> = if mode == PhoneRxRoutingMode::VirtualMicForCalls
        {
            match crate::find_vbcable_output_device_name() {
                Some(name) => Some(name),
                None => {
                    return Err(
                        "VB-Cable output device not found. Install VB-Audio Virtual Cable for Virtual Mic mode, or switch to 'Play on PC Speakers'."
                            .into(),
                    );
                }
            }
        } else {
            None
        };

        #[cfg(target_os = "windows")]
        let output_device_name = windows_vbcable_name
            .clone()
            .unwrap_or_else(|| "Default PC Speakers".to_string());
        #[cfg(target_os = "linux")]
        let output_device_name = if mode == PhoneRxRoutingMode::VirtualMicForCalls {
            "AudioShare_Phone_Microphone".to_string()
        } else {
            "Default PC Speakers".to_string()
        };
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let output_device_name = "Default Output".to_string();

        let session_key = Arc::new(Mutex::new(session_key_from_pin(pin)));
        let key_version = Arc::new(AtomicU64::new(0));
        let socket = UdpSocket::bind(("0.0.0.0", port))
            .map_err(|e| format!("Failed to bind Phone Mic UDP port {}: {}", port, e))?;
        configure_realtime_udp_socket(&socket)
            .map_err(|e| format!("Failed to configure Phone Mic socket: {}", e))?;
        let _ = socket.set_nonblocking(true);

        #[cfg(target_os = "linux")]
        let (pactl_mic_module_id, pactl_mic_source_module_id, prev_default_source) =
            if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                use crate::discovery_and_os::{pactl_run, pactl_stdout, pactl_stdout_trimmed};
                let prev_src = pactl_stdout_trimmed(&["get-default-source"])
                    .filter(|s| s != "AudioShare_Phone_Mic");

                // 0. Clean up any orphaned AudioShare_Phone_Mic modules left
                //    behind by an unclean shutdown (`SIGKILL` / crash) so
                //    startup is idempotent and never creates duplicate `.2` nodes.
                if let Some(mods_out) = pactl_stdout(&["list", "short", "modules"]) {
                    let (stale_remaps, stale_sinks) = find_stale_phone_mic_module_ids(&mods_out);
                    for id in stale_remaps.iter().chain(stale_sinks.iter()) {
                        pactl_run(&["unload-module", id]);
                    }
                }

                // 1. Create (or reuse if externally managed) underlying null sink
                //    to receive the phone's audio stream silently.
                let (sink_ready, sink_id) =
                    if pactl_entity_exists("sinks", "AudioShare_Phone_Mic_Sink") {
                        (true, None)
                    } else {
                        let id = pactl_stdout_trimmed(&[
                            "load-module",
                            "module-null-sink",
                            "sink_name=AudioShare_Phone_Mic_Sink",
                            "sink_properties=device.description=AudioShare_Phone_Sink",
                        ]);
                        (id.is_some(), id)
                    };

                // 2. Create (or reuse) a true non-monitor Virtual Microphone (`module-remap-source`)
                //    so Zoom, Discord, Google Meet, Teams & Chrome show it as a real Microphone Input!
                let (remap_ready, remap_id) = if !sink_ready {
                    (false, None)
                } else if pactl_entity_exists("sources", "AudioShare_Phone_Mic") {
                    (true, None)
                } else {
                    let id = pactl_stdout_trimmed(&[
                        "load-module",
                        "module-remap-source",
                        "master=AudioShare_Phone_Mic_Sink.monitor",
                        "source_name=AudioShare_Phone_Mic",
                        "source_properties=device.description=AudioShare_Phone_Microphone",
                    ]);
                    (id.is_some(), id)
                };

                if !sink_ready || !remap_ready {
                    for id in remap_id.as_deref().into_iter().chain(sink_id.as_deref()) {
                        pactl_run(&["unload-module", id]);
                    }
                    return Err(
                        "Failed to create Linux Virtual Microphone via pactl (ensure PulseAudio or PipeWire-Pulse is running, or switch to 'Play on PC Speakers')."
                            .into(),
                    );
                }

                // Do not overwrite `AudioShare_Ultra.monitor` if Linux per-app
                // capture is currently isolating an application.
                if prev_src.as_deref() != Some("AudioShare_Ultra.monitor") {
                    let _ = crate::discovery_and_os::pactl_command()
                        .args(["set-default-source", "AudioShare_Phone_Mic"])
                        .output();
                }
                (sink_id, remap_id, prev_src)
            } else {
                (None, None, None)
            };
        #[cfg(target_os = "linux")]
        let linux_setup_guard = LinuxVirtualMicSetupGuard::new(
            prev_default_source,
            pactl_mic_source_module_id,
            pactl_mic_module_id,
            cleanup_linux_virtual_mic_setup,
        );

        let running = Arc::new(AtomicBool::new(true));
        let mic_packets_received = Arc::new(AtomicU64::new(0));
        let mic_peak_level_pct = Arc::new(AtomicU64::new(0));
        let last_chirp_rx_timestamp_us = Arc::new(AtomicU64::new(0));
        let auth_failures = Arc::new(AtomicU64::new(0));
        let legacy_v2_mismatch_packets = Arc::new(AtomicU64::new(0));
        let rnnoise_enabled = Arc::new(AtomicBool::new(false));
        let speaker_bleed_ducking = Arc::new(AtomicBool::new(false));
        let ptt_mode_enabled = Arc::new(AtomicBool::new(false));
        let ptt_active = Arc::new(AtomicBool::new(false));
        let pickup_mode = Arc::new(AtomicU8::new(MicPickupMode::Auto.as_u8()));
        let gate_threshold_db = Arc::new(AtomicI8::new(MIC_GATE_THRESHOLD_DEFAULT_DB));
        let input_gain_db = Arc::new(AtomicI8::new(MIC_INPUT_GAIN_DEFAULT_DB));
        let remote_config_gen = Arc::new(AtomicU64::new(0));
        let host_config_gen = Arc::new(AtomicU64::new(0));
        // Default to the low-latency 240-frame callback the sink asks for,
        // expressed in 48 kHz-equivalent frames. `ClientPreviewSink`
        // overwrites this with the backend's real callback duration as soon
        // as the first pull happens.
        let observed_cb_frames = Arc::new(AtomicUsize::new(240));

        let mic_fifo = Arc::new(BurstDecouplerRing::new());

        let run_clone = Arc::clone(&running);
        let pkts_clone = Arc::clone(&mic_packets_received);
        let peak_clone = Arc::clone(&mic_peak_level_pct);
        let chirp_clone = Arc::clone(&last_chirp_rx_timestamp_us);
        let auth_fail_clone = Arc::clone(&auth_failures);
        let v2_mismatch_clone = Arc::clone(&legacy_v2_mismatch_packets);
        let rnnoise_thread = Arc::clone(&rnnoise_enabled);
        let speaker_bleed_ducking_thread = Arc::clone(&speaker_bleed_ducking);
        let ptt_mode_thread = Arc::clone(&ptt_mode_enabled);
        let ptt_active_thread = Arc::clone(&ptt_active);
        let pickup_mode_thread = Arc::clone(&pickup_mode);
        let gate_thresh_thread = Arc::clone(&gate_threshold_db);
        let input_gain_thread = Arc::clone(&input_gain_db);
        let remote_config_gen_thread = Arc::clone(&remote_config_gen);
        let host_config_gen_thread = Arc::clone(&host_config_gen);
        let mic_fifo_thread = Arc::clone(&mic_fifo);
        let session_key_thread = Arc::clone(&session_key);
        let key_version_thread = Arc::clone(&key_version);
        let (sink_ready_tx, sink_ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let handle = std::thread::Builder::new()
            .name("as-ultra-phone-mic-rx".into())
            .spawn(move || {
                let _rt_guard = crate::RealtimeThreadGuard::enter();
                let mut sequencer = ZeroJitterSequencer::new();
                // +6 dB is a voice-mic pre-amp. Music cast to PC speakers must
                // stay at unity gain and only use the true-peak ceiling.
                let preamp_db = if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                    6.0
                } else {
                    0.0
                };
                let mut limiter = TruePeakLimiter::new(preamp_db);
                let mut mic_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
                let mut voice_processor = PhoneMicVoiceProcessor::new();
                let mut bleed_ducker = SpeakerBleedDucker::new(audioshare_protocol::SAMPLE_RATE as f32);

                // Helper to open (and reopen on hotplug/sleep-resume error) the
                // CPAL output sink. VirtualMicForCalls uses `require_preferred = true`
                // so it NEVER silently falls back to PC Speakers and howls.
                #[cfg(target_os = "linux")]
                let linux_mic_wakeup = Arc::new(crate::CaptureWakeup::new());
                #[cfg(target_os = "linux")]
                let notify_linux_mic = |active: bool| {
                    if active {
                        linux_mic_wakeup.notify();
                    }
                };
                #[cfg(target_os = "linux")]
                let mut linux_output = if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                    LinuxVirtualMicOutput::start(
                        Arc::clone(&mic_fifo_thread),
                        Arc::clone(&linux_mic_wakeup),
                    )
                } else {
                    None
                };
                #[cfg(target_os = "linux")]
                let mut linux_output_active = linux_output.is_some();

                #[cfg(not(target_os = "android"))]
                let open_sink = |linux_out_active: bool| -> Result<Option<(cpal::Stream, Arc<AtomicBool>)>, String> {
                    #[cfg(not(target_os = "linux"))]
                    let _ = linux_out_active;
                    #[cfg(target_os = "linux")]
                    {
                        if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                            if linux_out_active {
                                Ok(None)
                            } else {
                                crate::ClientPreviewSink::spawn_preferred_strict_with_cb_frames(
                                    Arc::clone(&mic_fifo_thread),
                                    Some("AudioShare_Phone_Mic_Sink"),
                                    true,
                                    Some(Arc::clone(&observed_cb_frames)),
                                )
                                .map(Some)
                            }
                        } else {
                            Ok(
                                crate::ClientPreviewSink::spawn_preferred_strict_with_cb_frames(
                                    Arc::clone(&mic_fifo_thread),
                                    None,
                                    false,
                                    Some(Arc::clone(&observed_cb_frames)),
                                )
                                .ok(),
                            )
                        }
                    }
                    #[cfg(target_os = "windows")]
                    {
                        if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                            let target_name = crate::find_vbcable_output_device_name()
                                .or_else(|| windows_vbcable_name.clone());
                            crate::ClientPreviewSink::spawn_preferred_strict_with_cb_frames(
                                Arc::clone(&mic_fifo_thread),
                                target_name.as_deref(),
                                true,
                                Some(Arc::clone(&observed_cb_frames)),
                            )
                            .map(Some)
                        } else {
                            Ok(
                                crate::ClientPreviewSink::spawn_preferred_strict_with_cb_frames(
                                    Arc::clone(&mic_fifo_thread),
                                    None,
                                    false,
                                    Some(Arc::clone(&observed_cb_frames)),
                                )
                                .ok(),
                            )
                        }
                    }
                    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
                    {
                        Ok(
                            crate::ClientPreviewSink::spawn_preferred_strict_with_cb_frames(
                                Arc::clone(&mic_fifo_thread),
                                None,
                                false,
                                Some(Arc::clone(&observed_cb_frames)),
                            )
                            .ok(),
                        )
                    }
                };

                #[cfg(not(target_os = "android"))]
                let mut mic_out: Option<(cpal::Stream, Arc<AtomicBool>)> = match open_sink({
                    #[cfg(target_os = "linux")]
                    {
                        linux_output_active
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        false
                    }
                }) {
                    Ok(s) => {
                        let _ = sink_ready_tx.send(Ok(()));
                        s
                    }
                    Err(err) => {
                        let _ = sink_ready_tx.send(Err(err));
                        return;
                    }
                };
                #[cfg(target_os = "android")]
                {
                    let _ = sink_ready_tx.send(Ok(()));
                }
                #[cfg(not(target_os = "android"))]
                let mut sink_reopen = SinkReopenState::default();
                #[cfg(not(target_os = "android"))]
                {
                    #[cfg(target_os = "linux")]
                    let initial_sink_missing = mic_out.is_none() && !linux_output_active;
                    #[cfg(not(target_os = "linux"))]
                    let initial_sink_missing = mic_out.is_none();
                    if initial_sink_missing {
                        sink_reopen.mark_failed();
                    }
                }

                #[cfg(target_os = "linux")]
                let mut pull_sink_active = mic_out.is_some() || linux_output_active;
                #[cfg(all(not(target_os = "android"), not(target_os = "linux")))]
                let mut pull_sink_active = mic_out.is_some();
                #[cfg(target_os = "android")]
                let pull_sink_active = false;

                let mut recv_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
                let mut last_phone_cfg_addr: Option<SocketAddr> = None;
                let mut last_phone_cfg_seq: u32 = 0;
                let mut host_cfg_seq: u32 = 0;
                let mut last_sent_host_cfg_gen: u64 = 0;
                let mut last_host_cfg_sync = Instant::now() - Duration::from_secs(2);
                let mut initialized = false;
                let mut replay_window = ReplayWindow::default();
                let mut last_stream_epoch: u8 = 0;
                let mut superseded_epochs = SupersededEpochRing::new();
                let mut prebuffer_ready = false;
                let mut dtx_silent = false;
                let mut next_seq: u16 = 0;
                let mut latest_seq: u16 = 0;
                let mut next_tick = Instant::now() + Duration::from_micros(2500);
                let mut resampler = ClockDriftResampler::new();
                let mut opus_decoder: Option<OpusStreamDecoder> = None;
                // Raw Opus payloads are buffered by sequence and decoded at
                // playhead pop time, mirroring ClientEngine, so Wi-Fi
                // reordering cannot desynchronise the stateful CELT decoder.
                let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
                let mut opus_stream_active = false;
                // Peak meter falls back to zero once no audio has arrived for
                // a quarter second (DTX, disconnect, or stalled sender).
                let mut last_packet_arrival = Instant::now();
                let mut resampled_out = [0.0f32; SUBFRAME_STEREO_SAMPLES + 16];
                // Party Host feedback: remember where audio came from, the
                // group delay advertised in its stream_id, and the per-window
                // loss counters reported back every 500 ms.
                let mut last_sender_addr: Option<SocketAddr> = None;
                let mut max_group_delay_ms: u16 = 0;
                let mut feedback_window = PcFeedbackWindow::new(Instant::now());
                // Seed the feedback sequence from wall-clock 250 ms epoch ticks
                // so restarting the PC PhoneMicReceiver on static port 65532
                // never replays a Party Host's old-session sequence: ticks are
                // >2x the 500 ms feedback send rate, so every restart starts
                // strictly ahead of the host's replay high-water mark (wraps
                // every ~34 years).
                let wall_clock_ticks = (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    / 250) as u32;
                let mut feedback_seq: u32 = wall_clock_ticks.max(1);
                let mut last_target_depth: i16 = 0;
                let mut key_version_seen = key_version_thread.load(Ordering::Acquire);
                let mut key_for_batch = session_key_thread
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone();

                while run_clone.load(Ordering::Relaxed) {
                    // PIN edits from the UI land between batches; only lock
                    // when `key_version` changes instead of on every tick.
                    let current_key_version = key_version_thread.load(Ordering::Acquire);
                    if current_key_version != key_version_seen {
                        key_for_batch = session_key_thread
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .clone();
                        key_version_seen = current_key_version;
                        initialized = false;
                        prebuffer_ready = false;
                        dtx_silent = false;
                        max_group_delay_ms = 0;
                        last_target_depth = 0;
                        replay_window = ReplayWindow::default();
                        last_stream_epoch = 0;
                        superseded_epochs.clear();
                        last_phone_cfg_seq = 0;
                        last_phone_cfg_addr = None;
                        last_sender_addr = None;
                        sequencer.reset();
                        opus_decoder = None;
                        opus_stream_active = false;
                        for slot in &mut opus_ring {
                            slot.clear();
                        }
                        resampler = ClockDriftResampler::new();
                        voice_processor.reset_denoiser();
                        voice_processor.snap_input_gain_to_db(input_gain_thread.load(Ordering::Relaxed));
                        feedback_window.reset(Instant::now());
                    }
                    // Size the decoupler target to cover at least one full OS
                    // callback period plus 3 subframes (7.5 ms) of network
                    // jitter margin. The sink reports the backend's real
                    // callback size, so a 1024/2048-frame desktop callback
                    // automatically gets a deeper cushion than 5 ms AAudio.
                    let cb_frames = observed_cb_frames.load(Ordering::Relaxed);
                    let base_target_subframes = mic_fifo_target_subframes(cb_frames);
                    let local_delay_ms =
                        pc_receiver_effective_delay_ms(mode, base_target_subframes);
                    // BT Party group sync may inflate target_subframes up to 64,
                    // but only the base cushion belongs in the sequencer. The
                    // extra group-alignment depth is injected as a one-shot
                    // FIFO pad once prebuffer completes, mirroring ClientEngine.
                    let base_depth = base_target_subframes.ceil() as i16;
                    let cb_subframes = cb_frames as f32 / SUBFRAME_FRAMES as f32;

                    // Cap per-tick UDP drains so a burst or flood cannot starve
                    // the 2.5 ms playhead tick loop.
                    const MAX_RX_PACKETS_PER_TICK: usize = 128;
                    let mut rx_drained = 0usize;
                    while rx_drained < MAX_RX_PACKETS_PER_TICK {
                        let Ok((len, src_addr)) = socket.recv_from(&mut recv_buf) else {
                            break;
                        };
                        rx_drained += 1;
                        if len == MIC_CONFIG_LEN && &recv_buf[..8] == MIC_CONFIG_MAGIC {
                            match MicConfigPacket::decode_verified(
                                &recv_buf[..len],
                                key_for_batch.as_ref(),
                            ) {
                                Some(cfg) if !cfg.from_host => {
                                    if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                                        let fresh = should_accept_phone_mic_config(
                                            cfg.config_seq,
                                            last_phone_cfg_seq,
                                        );
                                        if fresh {
                                            last_phone_cfg_addr = Some(src_addr);
                                            last_phone_cfg_seq = cfg.config_seq;
                                            let next_mode = MicPickupMode::from_u8(cfg.pickup_mode);
                                            let next_db = cfg.gate_threshold_db.clamp(
                                                MIC_GATE_THRESHOLD_MIN_DB,
                                                MIC_GATE_THRESHOLD_MAX_DB,
                                            );
                                            pickup_mode_thread
                                                .store(next_mode.as_u8(), Ordering::Relaxed);
                                            gate_thresh_thread.store(next_db, Ordering::Relaxed);
                                            rnnoise_thread
                                                .store(cfg.rnnoise_enabled, Ordering::Relaxed);
                                            remote_config_gen_thread.fetch_add(1, Ordering::Release);
                                        }
                                        if fresh || last_phone_cfg_addr == Some(src_addr) {
                                            host_cfg_seq = host_cfg_seq.wrapping_add(1).max(1);
                                            let echo = MicConfigPacket {
                                                pickup_mode: pickup_mode_thread
                                                    .load(Ordering::Relaxed),
                                                gate_threshold_db: gate_thresh_thread
                                                    .load(Ordering::Relaxed),
                                                rnnoise_enabled: rnnoise_thread
                                                    .load(Ordering::Relaxed),
                                                from_host: true,
                                                config_seq: host_cfg_seq,
                                                auth_tag: [0u8; 16],
                                            };
                                            let mut out = [0u8; MIC_CONFIG_LEN];
                                            echo.encode_signed(key_for_batch.as_ref(), &mut out);
                                            let _ = socket.send_to(&out, src_addr);
                                            last_host_cfg_sync = Instant::now();
                                        }
                                    }
                                }
                                Some(_) => {}
                                None => {
                                    if key_for_batch.is_some() {
                                        auth_fail_clone.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                            continue;
                        }
                        let parsed =
                            match ParsedPacket::parse_and_decrypt(
                                &mut recv_buf[..len],
                                key_for_batch.as_ref(),
                            ) {
                                Ok(parsed) => parsed,
                                // AuthenticationFailed is WireError's ONLY
                                // PIN/AEAD variant: bad tag, encrypted packet
                                // with no key, or plaintext while a key is set
                                // (wire.rs:379,397,400). All other variants are
                                // structural corruption and must not be counted.
                                Err(audioshare_protocol::wire::WireError::AuthenticationFailed) => {
                                    auth_fail_clone.fetch_add(1, Ordering::Relaxed);
                                    continue;
                                }
                                Err(_) => {
                                    if is_legacy_v2_packet(&recv_buf[..len])
                                        || is_legacy_v2_feedback(&recv_buf[..len])
                                    {
                                        v2_mismatch_clone.fetch_add(1, Ordering::Relaxed);
                                    }
                                    continue;
                                }
                            };
                        {
                            let base_seq = parsed.header.sequence;
                            let is_heartbeat = parsed.header.mode == CodecMode::SilenceHeartbeat;
                            let incoming_epoch = if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                                parsed.header.stream_id
                            } else {
                                0
                            };
                            match classify_stream_epoch(
                                mode,
                                initialized,
                                last_stream_epoch,
                                incoming_epoch,
                                &superseded_epochs,
                            ) {
                                StreamEpochAction::Continue => {}
                                StreamEpochAction::DropSuperseded => {
                                    // Delayed or replayed packet from an old
                                    // superseded session: drop immediately
                                    // without resetting replay/sequencer/decoder
                                    // state or overwriting `last_stream_epoch`.
                                    continue;
                                }
                                StreamEpochAction::ResetAndSwitch => {
                                    superseded_epochs.record(last_stream_epoch);
                                    reset_replay_window_on_idle_standby(&mut replay_window);
                                    sequencer.reset();
                                    resampler.reset_clock_window();
                                    voice_processor.reset_denoiser();
                                    voice_processor.snap_input_gain_to_db(input_gain_thread.load(Ordering::Relaxed));
                                    opus_decoder = None;
                                    opus_stream_active = false;
                                    for slot in &mut opus_ring {
                                        slot.clear();
                                    }
                                    next_seq = base_seq;
                                    latest_seq = base_seq;
                                    prebuffer_ready = false;
                                    dtx_silent = false;
                                    feedback_window.reset(Instant::now());
                                    last_stream_epoch = incoming_epoch;
                                }
                            }
                            let accepted = if is_heartbeat {
                                replay_window.check_and_record_heartbeat(base_seq, dtx_silent)
                            } else if dtx_silent
                                && replay_window.initialized
                                && (base_seq.wrapping_sub(replay_window.max_seq) as i16) < 0
                            {
                                false
                            } else {
                                replay_window.check_and_record(base_seq)
                            };
                            if !accepted {
                                // Reject duplicate/replayed/too-old packets before
                                // mutating sender, delay, telemetry, or receiver state.
                                continue;
                            }
                            last_sender_addr = Some(src_addr);
                            if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                                last_stream_epoch = incoming_epoch;
                                max_group_delay_ms = 0;
                            } else {
                                max_group_delay_ms = (parsed.header.stream_id as u16) * 2;
                            }
                            // PC speakers phase-align with the slowest peer phone;
                            // the call virtual mic keeps its fixed low-latency target.
                            let target_subframes = aligned_pc_receiver_target_subframes(
                                mode,
                                base_target_subframes,
                                max_group_delay_ms,
                                local_delay_ms,
                            );
                            let target_depth = target_subframes.ceil() as i16;
                            pkts_clone.fetch_add(1, Ordering::Relaxed);
                            last_packet_arrival = Instant::now();
                            if !initialized {
                                next_seq = base_seq;
                                latest_seq = base_seq;
                                initialized = true;
                                feedback_window.reset(last_packet_arrival);
                            }

                            // DTX heartbeat: the host stopped sending audio
                            // but kept the NAT mapping and clock alive. Drop
                            // every held slot and park the playhead here on
                            // entry (`!dtx_silent -> dtx_silent`), so repeated
                            // keepalives don't churn decoder/feedback state.
                            if is_heartbeat {
                                if !dtx_silent {
                                    sequencer.reset();
                                    voice_processor.reset_denoiser();
                                    opus_decoder = None;
                                    for slot in &mut opus_ring {
                                        slot.clear();
                                    }
                                    opus_stream_active = false;
                                    peak_clone.store(0, Ordering::Relaxed);
                                    prebuffer_ready = false;
                                    dtx_silent = true;
                                    feedback_window.reset(last_packet_arrival);
                                }
                                next_seq = base_seq;
                                latest_seq = base_seq;
                                continue;
                            }

                            // The phone transmitter can restart (or the phone
                            // can reconnect) with a new sequence base. Rebase
                            // immediately instead of waiting for the playhead
                            // to walk through hundreds of empty subframes.
                            let seq_delta = base_seq.wrapping_sub(next_seq) as i16;
                            // A BT peer with >130 ms group delay inflates the
                            // sequencer target to ~64 subframes. A fixed 48
                            // resync threshold would wipe the sequencer as soon
                            // as packet 49 arrives, while prebuffer is still
                            // waiting on base_depth -> permanent silence. Scale
                            // the threshold with the live FIFO depth, capped to
                            // the ring capacity so a stalled stream still
                            // rebases rather than drifting into a wrap.
                            let fifo_now_sf = resampler
                                .samples_to_subframes(mic_fifo_thread.available_samples())
                                as i16;
                            let resync_ahead = 48i16
                                .max(fifo_now_sf + 16)
                                .min((audioshare_protocol::sequencer::RING_SLOTS as i16) - 4);
                            if dtx_silent || seq_delta > resync_ahead || seq_delta < -160 {
                                dtx_silent = false;
                                sequencer.reset();
                                resampler.reset_clock_window();
                                voice_processor.reset_denoiser();
                                opus_decoder = None;
                                for slot in &mut opus_ring {
                                    slot.clear();
                                }
                                next_seq = base_seq;
                                latest_seq = base_seq;
                                prebuffer_ready = false;
                                feedback_window.reset(last_packet_arrival);
                            }

                            // Opus carries its own lookahead/PLC state; an
                            // ADPCM FEC backup is phase-shifted by one
                            // subframe, so only heal VBR/lossless streams.
                            // Four-subframe framing sends 248-byte paired
                            // fields `[N-1,N-3]` / `[N-2,N-4]`; the legacy
                            // 124-byte layout heals just N-1/N-2.
                            if !primary_bundle_is_opus(parsed.primary_payload) {
                                heal_packet_fec(
                                    base_seq,
                                    next_seq,
                                    parsed.fec_n1_payload,
                                    parsed.fec_n2_payload,
                                    &sequencer,
                                );
                            }

                            // Decode every bundled subframe, not just index 0.
                            // Party Mode / PhoneAudioCaster sends two
                            // subframes per datagram; reading only the first
                            // one discarded 50% of the audio.
                            let bundle_is_opus = primary_bundle_is_opus(parsed.primary_payload);
                            if bundle_is_opus {
                                opus_stream_active = true;
                            } else {
                                for sub_idx in 0..parsed.header.subframe_count {
                                    let s = base_seq.wrapping_add(sub_idx as u16);
                                    if (s.wrapping_sub(next_seq) as i16) >= 0 {
                                        let idx = (s as usize) & (RING_SLOTS - 1);
                                        opus_ring[idx].clear();
                                    }
                                }
                            }
                            let mut opus_latest = latest_seq;
                            // Pass `None` for `opus_decoder` on arrival: Opus
                            // payloads are always buffered in `opus_ring` and
                            // decoded at playhead pop time (`push_one_subframe`),
                            // which drops `opus_decoder` and `opus_stream_active`
                            // at the exact playhead boundary instead of 15-40 ms
                            // early while Opus frames remain queued in `opus_ring`.
                            decode_primary_bundle(
                                parsed.primary_payload,
                                parsed.header.subframe_count,
                                base_seq,
                                None,
                                |missed_seq, plc_pcm| {
                                    // Opus PLC is phase-aligned with the
                                    // lookahead, so it can fill an empty slot
                                    // directly. A late primary copy still wins
                                    // because it arrives as a normal push.
                                    if (missed_seq.wrapping_sub(next_seq) as i16) >= 0
                                        && sequencer.is_slot_missing(missed_seq)
                                    {
                                        sequencer.try_heal_with_fec(missed_seq, plc_pcm);
                                    }
                                },
                                |sub_idx, pcm_f32| {
                                    note_pcm_level(pcm_f32, &peak_clone, &chirp_clone);
                                    let s = base_seq.wrapping_add(sub_idx as u16);
                                    if (s.wrapping_sub(next_seq) as i16) >= 0 {
                                        sequencer.push_primary(s, pcm_f32);
                                    }
                                    if (s.wrapping_sub(latest_seq) as i16) > 0 {
                                        latest_seq = s;
                                    }
                                },
                                |s, payload| {
                                    // Buffer raw Opus payloads by sequence for
                                    // strict in-order decode at the playhead.
                                    // Native 5 ms (sf=2) and 10 ms (sf=4) frames
                                    // carry a single length-prefixed payload at
                                    // `base_seq` and reserve `span - 1`
                                    // continuation slots so playhead advance,
                                    // buffer depth, and RED healing stay aligned.
                                    let span = opus_tagged_subframe_span(payload);
                                    let delta = s.wrapping_sub(next_seq) as i16;
                                    if delta >= 0
                                        && i32::from(delta) + i32::from(span) <= RING_SLOTS as i32
                                        && payload.len() <= MAX_OPUS_NATIVE_FRAME_BYTES
                                    {
                                        let head_idx = (s as usize) & (RING_SLOTS - 1);
                                        let overwrite_head = opus_ring[head_idx].seq != Some(s)
                                            || opus_ring[head_idx].from_red
                                            || opus_ring[head_idx].span != span;
                                        if overwrite_head {
                                            let len = payload.len();
                                            {
                                                let slot = &mut opus_ring[head_idx];
                                                slot.data[..len].copy_from_slice(&payload[..len]);
                                                slot.len = len as u16;
                                                slot.span = span;
                                                slot.continuation_ready = false;
                                                slot.seq = Some(s);
                                                // A primary always wins over any RED
                                                // heal that previously occupied the slot.
                                                slot.from_red = false;
                                            }
                                            sequencer.clear_slot(s);
                                            for k in 1..span {
                                                let cont_seq = s.wrapping_add(k as u16);
                                                let cidx = (cont_seq as usize) & (RING_SLOTS - 1);
                                                let cslot = &mut opus_ring[cidx];
                                                cslot.seq = Some(cont_seq);
                                                cslot.len = 0;
                                                cslot.span = 0;
                                                cslot.continuation_ready = false;
                                                cslot.from_red = false;
                                                sequencer.clear_slot(cont_seq);
                                            }
                                        }
                                        let end_seq = s.wrapping_add(span.saturating_sub(1) as u16);
                                        if (end_seq.wrapping_sub(opus_latest) as i16) > 0 {
                                            opus_latest = end_seq;
                                        }
                                    }
                                    // Opus is always handled here (buffered or
                                    // dropped), never decoded on arrival.
                                    true
                                },
                            );
                            if (opus_latest.wrapping_sub(latest_seq) as i16) > 0 {
                                latest_seq = opus_latest;
                            }

                            // Opus RED: the phone transmitter piggybacks the
                            // exact prior packets ([P-1]/[P-2]) in the FEC
                            // fields while OpusRld is active. Now that this
                            // packet's primaries are buffered, heal any still
                            // empty slots at or ahead of the playhead from
                            // both blobs. A late primary still wins, and the
                            // healed slots are flagged so they are counted as
                            // FEC-healed (never primary) at pop time.
                            if parsed.header.mode == CodecMode::OpusRld {
                                for red_blob in
                                    [parsed.fec_n1_payload, parsed.fec_n2_payload]
                                {
                                    heal_opus_red_slots(
                                        red_blob,
                                        next_seq,
                                        &sequencer,
                                        &mut opus_ring,
                                    );
                                }
                            }

                            // Keep only the planned cushion (one callback plus
                            // jitter margin) if a burst pushed the backlog far
                            // past it, then start playback once that cushion is
                            // actually buffered.
                            let mut buf_depth = buffered_subframes(latest_seq, next_seq);
                            // Only the base cushion is held in the sequencer;
                            // the BT group-sync extra is padded into the FIFO
                            // after prebuffer so the seq_delta resync window is
                            // never forced past the fixed 48-subframe guard.
                            let max_depth = base_depth + 8;
                            if buf_depth > max_depth {
                                let new_next_seq = latest_seq
                                    .wrapping_add(1)
                                    .wrapping_sub(base_depth as u16);
                                let mut s = next_seq;
                                while s != new_next_seq {
                                    sequencer.clear_slot(s);
                                    let idx = (s as usize) & (RING_SLOTS - 1);
                                    if opus_ring[idx].seq == Some(s) {
                                        opus_ring[idx].clear();
                                    }
                                    s = s.wrapping_add(1);
                                }
                                next_seq = new_next_seq;
                                buf_depth = base_depth;
                                sequencer.arm_declick();
                            }
                            let target_jumped = target_depth >= last_target_depth + 4;
                            if !prebuffer_ready && buf_depth >= base_depth {
                                prebuffer_ready = true;
                                last_target_depth = target_depth;
                                sequencer.arm_fade_in();
                                let fifo_now_sf = resampler
                                    .samples_to_subframes(mic_fifo_thread.available_samples())
                                    as i16;
                                let group_extra =
                                    group_sync_pad_subframes(target_depth, buf_depth, fifo_now_sf);
                                if group_extra > 0 {
                                    let mut rem = resampler.subframes_to_samples(group_extra);
                                    let mut pad = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                                    let mut rng = 0x7F4A_7C15u32;
                                    while rem > 0 {
                                        let step = rem.min(pad.len()) & !1;
                                        if step == 0 {
                                            break;
                                        }
                                        audioshare_protocol::dsp::inject_bluetooth_keepalive_dither(
                                            &mut pad[..step], &mut rng,
                                        );
                                        let pushed = mic_fifo_thread.push_samples(&pad[..step]);
                                        rem = rem.saturating_sub(pushed);
                                        if pushed < step {
                                            break;
                                        }
                                    }
                                    #[cfg(target_os = "linux")]
                                    notify_linux_mic(linux_output_active);
                                }
                            } else if prebuffer_ready && target_jumped {
                                // A Bluetooth peer joined mid-stream: pad the
                                // FIFO immediately to the new group-sync depth
                                // instead of forcing the ±400 ppm clock loop to
                                // take ~5.8 minutes to build 140 ms of delay.
                                last_target_depth = target_depth;
                                let fifo_now_sf = resampler
                                    .samples_to_subframes(mic_fifo_thread.available_samples())
                                    as i16;
                                let need_extra =
                                    group_sync_pad_subframes(target_depth, buf_depth, fifo_now_sf);
                                if need_extra > 0 {
                                    let mut rem = resampler.subframes_to_samples(need_extra);
                                    let mut pad = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                                    let mut rng = 0x7F4A_7C15u32;
                                    while rem > 0 {
                                        let step = rem.min(pad.len()) & !1;
                                        if step == 0 {
                                            break;
                                        }
                                        audioshare_protocol::dsp::inject_bluetooth_keepalive_dither(
                                            &mut pad[..step], &mut rng,
                                        );
                                        let pushed = mic_fifo_thread.push_samples(&pad[..step]);
                                        rem = rem.saturating_sub(pushed);
                                        if pushed < step {
                                            break;
                                        }
                                    }
                                    #[cfg(target_os = "linux")]
                                    notify_linux_mic(linux_output_active);
                                    sequencer.arm_fade_in();
                                }
                            } else if prebuffer_ready {
                                last_target_depth = target_depth;
                            }
                        }
                    }

                    // Report PC speaker delay & link loss back to the Party Host
                    // phone every 500 ms so PC speakers stay phase-locked with
                    // peer phones and trigger adaptive bitrate/10 ms framing if
                    // Wi-Fi drops packets. The call virtual mic never sends it.
                    if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                        let cur_host_gen = host_config_gen_thread.load(Ordering::Acquire);
                        let host_dirty = cur_host_gen != last_sent_host_cfg_gen;
                        let periodic_due = initialized
                            && last_host_cfg_sync.elapsed() >= Duration::from_secs(1);
                        if host_dirty || periodic_due {
                            if let Some(sender) = last_sender_addr.or(last_phone_cfg_addr) {
                                host_cfg_seq = host_cfg_seq.wrapping_add(1).max(1);
                                let sync_pkt = MicConfigPacket {
                                    pickup_mode: pickup_mode_thread.load(Ordering::Relaxed),
                                    gate_threshold_db: gate_thresh_thread.load(Ordering::Relaxed),
                                    rnnoise_enabled: rnnoise_thread.load(Ordering::Relaxed),
                                    from_host: true,
                                    config_seq: host_cfg_seq,
                                    auth_tag: [0u8; 16],
                                };
                                let mut out = [0u8; MIC_CONFIG_LEN];
                                sync_pkt.encode_signed(key_for_batch.as_ref(), &mut out);
                                let _ = socket.send_to(&out, sender);
                                last_sent_host_cfg_gen = cur_host_gen;
                                last_host_cfg_sync = Instant::now();
                            }
                        }
                    }

                    if mode == PhoneRxRoutingMode::PlayOnPcSpeakers && initialized && !dtx_silent {
                        if let Some(fec_permille) = feedback_window.take_if_due(Instant::now()) {
                            if let Some(sender) = last_sender_addr {
                                feedback_seq = feedback_seq.wrapping_add(1);
                                let mut fb_bytes = [0u8; CONTROL_FEEDBACK_LEN];
                                build_pc_feedback(
                                    key_for_batch.as_ref(),
                                    feedback_seq,
                                    fec_permille,
                                    local_delay_ms,
                                    &mut fb_bytes,
                                );
                                let _ = socket.send_to(&fb_bytes, sender);
                            }
                        }
                    }

                    // A silent sender (or a disconnected phone) must not leave
                    // the peak meter frozen at the last real audio level.
                    let idle_for = last_packet_arrival.elapsed();
                    if idle_for >= Duration::from_millis(250) {
                        peak_clone.store(0, Ordering::Relaxed);
                    }
                    // After 1.5 s with no incoming packets, transition cleanly
                    // to idle standby so the receiver does not burn 400 Hz CPU
                    // on endless WSOLA PLC, wind the resampler to -400 ppm,
                    // spam feedback to a dead phone, or drop up to 400 ms when
                    // the phone restarts at seq=0.
                    if initialized && idle_for >= Duration::from_millis(1500) {
                        initialized = false;
                        prebuffer_ready = false;
                        dtx_silent = false;
                        last_sender_addr = None;
                        last_phone_cfg_addr = None;
                        // Keep `last_phone_cfg_seq` across audio-idle standby (cleared only on
                        // `key_version` change) so previously captured `MicConfigPacket`s cannot
                        // be replayed while the PIN-derived key stays active. Android seeds
                        // `mic_cfg_seq` from wall-clock 1 ms epoch ticks on reconnect.
                        max_group_delay_ms = 0;
                        last_target_depth = 0;
                        reset_replay_window_on_idle_standby(&mut replay_window);
                        last_stream_epoch = 0;
                        superseded_epochs.clear();
                        sequencer.reset();
                        opus_decoder = None;
                        opus_stream_active = false;
                        for slot in &mut opus_ring {
                            slot.clear();
                        }
                        resampler = ClockDriftResampler::new();
                        voice_processor.reset_denoiser();
                        voice_processor.snap_input_gain_to_db(input_gain_thread.load(Ordering::Relaxed));
                        feedback_window.reset(Instant::now());
                    }

                    // Auto-recover the CPAL output stream if Windows/OS
                    // invalidates the endpoint (sleep/resume, rate change,
                    // headphone switch in PC Speakers mode).
                    #[cfg(not(target_os = "android"))]
                    {
                        let sink_failed = mic_out
                            .as_ref()
                            .map(|(_, err)| err.load(Ordering::Acquire))
                            .unwrap_or(false);
                        if sink_failed {
                            mic_out = None;
                            on_sink_failure(&mut sink_reopen, &mut pull_sink_active);
                        }
                        #[cfg(target_os = "linux")]
                        {
                            let pacat_dead = linux_output
                                .as_mut()
                                .map(|o| o.has_exited())
                                .unwrap_or(false);
                            if pacat_dead {
                                linux_output = None;
                                linux_output_active = false;
                                on_sink_failure(&mut sink_reopen, &mut pull_sink_active);
                            }
                        }
                        // `now` is defined below; use a distinct name.
                        let reopen_now = Instant::now();
                        #[cfg(target_os = "linux")]
                        let need_reopen = mic_out.is_none() && !linux_output_active;
                        #[cfg(not(target_os = "linux"))]
                        let need_reopen = mic_out.is_none();
                        if need_reopen && sink_reopen.due(reopen_now) {
                            mic_fifo_thread.clear_when_quiescent();
                            #[cfg(target_os = "linux")]
                            if mode == PhoneRxRoutingMode::VirtualMicForCalls {
                                linux_output = LinuxVirtualMicOutput::start(
                                    Arc::clone(&mic_fifo_thread),
                                    Arc::clone(&linux_mic_wakeup),
                                );
                                linux_output_active = linux_output.is_some();
                            }
                            // open_sink() returns the final Option<(Stream, Arc<AtomicBool>)>:
                            // Ok(None) is legitimate on Linux (pacat) / fallback paths.
                            match open_sink({
                                #[cfg(target_os = "linux")]
                                {
                                    linux_output_active
                                }
                                #[cfg(not(target_os = "linux"))]
                                {
                                    false
                                }
                            }) {
                                Ok(reopened) => {
                                    mic_out = reopened;
                                    #[cfg(target_os = "linux")]
                                    let sink_live = mic_out.is_some() || linux_output_active;
                                    #[cfg(not(target_os = "linux"))]
                                    let sink_live = mic_out.is_some();
                                    if sink_live {
                                        reset_resampler_on_sink_reopen(&mut resampler);
                                    }
                                    // PlayOnPcSpeakers maps transient open failures to Ok(None);
                                    // stay armed with 500 ms backoff until a real sink opens.
                                    sink_reopen.record_attempt(reopen_now, sink_live);
                                }
                                Err(_) => {
                                    sink_reopen.record_attempt(reopen_now, false);
                                }
                            }
                            #[cfg(target_os = "linux")]
                            {
                                pull_sink_active = mic_out.is_some() || linux_output_active;
                            }
                            #[cfg(not(target_os = "linux"))]
                            {
                                pull_sink_active = mic_out.is_some();
                            }
                        }
                    }

                    let target_subframes = aligned_pc_receiver_target_subframes(
                        mode,
                        base_target_subframes,
                        max_group_delay_ms,
                        local_delay_ms,
                    );
                    // In pull-sink mode the FIFO oscillates by one callback
                    // burst below `target_subframes`; center the clock-loop
                    // setpoint at the sawtooth midpoint so both +ppm and -ppm
                    // drift track without bias.
                    let clock_setpoint = if pull_sink_active {
                        (target_subframes - 0.5 * cb_subframes).max(1.0)
                    } else {
                        target_subframes
                    };
                    let fifo_watermark = resampler
                        .subframes_to_samples(target_subframes.ceil() as usize)
                        .min(
                            mic_fifo_thread
                                .capacity_samples()
                                .saturating_sub(SUBFRAME_STEREO_SAMPLES + 16),
                        );

                    let now = Instant::now();
                    // Do not let `next_tick` accumulate while the receiver is
                    // still prebuffering. Otherwise the first ready loop can
                    // walk every missed tick at CPU speed and fill the
                    // decoupler with PLC.
                    if !initialized || !prebuffer_ready {
                        next_tick = now + Duration::from_micros(2500);
                    }

                    if initialized && prebuffer_ready && pull_sink_active {
                        // When a hardware-clocked CPAL sink is pulling bursts
                        // from `mic_fifo_thread`, immediately transfer ready
                        // subframes so the decoupler holds the full
                        // `fifo_watermark` cushion before the next callback.
                        // Opus frames live in the decode-at-pop ring, not in
                        // the sequencer, so check both sources here.
                        while mic_fifo_thread.available_samples() < fifo_watermark
                            && (!sequencer.is_slot_missing(next_seq)
                                || opus_ring[(next_seq as usize) & (RING_SLOTS - 1)].seq
                                    == Some(next_seq))
                        {
                            let st = push_one_subframe(
                                &mut next_seq,
                                latest_seq,
                                mode,
                                &mut sequencer,
                                &mut mic_gate,
                                MicPickupMode::from_u8(pickup_mode_thread.load(Ordering::Relaxed)),
                                gate_thresh_thread.load(Ordering::Relaxed),
                                input_gain_thread.load(Ordering::Relaxed),
                                &mut voice_processor,
                                rnnoise_thread.load(Ordering::Relaxed),
                                ptt_mode_thread.load(Ordering::Relaxed),
                                ptt_active_thread.load(Ordering::Relaxed),
                                &mut bleed_ducker,
                                speaker_bleed_ducking_thread.load(Ordering::Relaxed),
                                &mut limiter,
                                &mut resampler,
                                &mut resampled_out,
                                &mic_fifo_thread,
                                &mut opus_decoder,
                                &mut opus_ring,
                                &mut opus_stream_active,
                                &peak_clone,
                                &chirp_clone,
                            );
                            feedback_window.record_status(st);
                            let observed = buffered_subframes(latest_seq, next_seq) as f32
                                + resampler
                                    .samples_to_subframes(mic_fifo_thread.available_samples());
                            #[cfg(target_os = "linux")]
                            notify_linux_mic(linux_output_active);
                            resampler.update_clock_loop(observed, clock_setpoint);
                            next_tick = now + Duration::from_micros(2500);
                        }
                    }

                    // A long stall (thread suspend, blocked sink, GC pause)
                    // must not release a catch-up burst of PLC subframes at
                    // CPU speed. Re-anchor instead of banking stale ticks.
                    if now.duration_since(next_tick) > Duration::from_millis(25) {
                        next_tick = now;
                    }

                    while now >= next_tick {
                        next_tick += Duration::from_micros(2500);
                        if initialized && prebuffer_ready {
                            if mic_fifo_thread.available_samples() >= fifo_watermark {
                                // Re-anchor rather than banking every tick the
                                // sink was full; a later dip must not release a
                                // catch-up burst.
                                next_tick = now + Duration::from_micros(2500);
                                break;
                            }
                            let play_slot_missing = sequencer.is_slot_missing(next_seq)
                                && opus_ring[(next_seq as usize) & (RING_SLOTS - 1)].seq
                                    != Some(next_seq);
                            if should_hold_mic_live_edge(
                                pull_sink_active,
                                play_slot_missing,
                                latest_seq,
                                next_seq,
                                mic_fifo_thread.available_samples(),
                            ) {
                                next_tick = now + Duration::from_micros(2500);
                                break;
                            }
                            let st = push_one_subframe(
                                &mut next_seq,
                                latest_seq,
                                mode,
                                &mut sequencer,
                                &mut mic_gate,
                                MicPickupMode::from_u8(pickup_mode_thread.load(Ordering::Relaxed)),
                                gate_thresh_thread.load(Ordering::Relaxed),
                                input_gain_thread.load(Ordering::Relaxed),
                                &mut voice_processor,
                                rnnoise_thread.load(Ordering::Relaxed),
                                ptt_mode_thread.load(Ordering::Relaxed),
                                ptt_active_thread.load(Ordering::Relaxed),
                                &mut bleed_ducker,
                                speaker_bleed_ducking_thread.load(Ordering::Relaxed),
                                &mut limiter,
                                &mut resampler,
                                &mut resampled_out,
                                &mic_fifo_thread,
                                &mut opus_decoder,
                                &mut opus_ring,
                                &mut opus_stream_active,
                                &peak_clone,
                                &chirp_clone,
                            );
                            feedback_window.record_status(st);
                            let observed = buffered_subframes(latest_seq, next_seq) as f32
                                + resampler
                                    .samples_to_subframes(mic_fifo_thread.available_samples());
                            #[cfg(target_os = "linux")]
                            notify_linux_mic(linux_output_active);
                            resampler.update_clock_loop(observed, clock_setpoint);
                        }
                    }

                    let wait_dur = if initialized && prebuffer_ready {
                        next_tick
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(2))
                    } else if initialized {
                        Duration::from_millis(2)
                    } else {
                        // Idle waiting for first phone packet: poll() still wakes
                        // immediately on UDP arrival, cutting idle wakeups 500 -> 20 Hz.
                        Duration::from_millis(50)
                    };
                    wait_udp_readable(&socket, wait_dur);
                }
            })
            .map_err(|e| format!("Failed to spawn PhoneMicReceiver thread: {}", e))?;

        let handle = await_sink_ready_or_abort(
            &sink_ready_rx,
            &running,
            handle,
            Duration::from_secs(4),
            &output_device_name,
        )?;

        #[cfg(not(target_os = "android"))]
        let adb_usb_watcher = if port == PHONE_MIC_PORT {
            Some(crate::discovery_and_os::AdbUsbWatcher::start(port))
        } else {
            None
        };
        #[cfg(target_os = "android")]
        let adb_usb_watcher = None;

        #[cfg(target_os = "linux")]
        let (pactl_mic_module_id, pactl_mic_source_module_id, prev_default_source) =
            linux_setup_guard.disarm();

        Ok(Self {
            running,
            session_key,
            key_version,
            mic_packets_received,
            mic_peak_level_pct,
            last_chirp_rx_timestamp_us,
            auth_failures,
            legacy_v2_mismatch_packets,
            rnnoise_enabled,
            speaker_bleed_ducking,
            ptt_mode_enabled,
            ptt_active,
            pickup_mode,
            gate_threshold_db,
            input_gain_db,
            remote_config_gen,
            host_config_gen,
            output_device_name,
            #[cfg(target_os = "linux")]
            pactl_mic_module_id,
            #[cfg(target_os = "linux")]
            pactl_mic_source_module_id,
            #[cfg(target_os = "linux")]
            prev_default_source,
            adb_usb_watcher,
            handle: Some(handle),
        })
    }

    /// Update the PIN used to decrypt phone-mic datagrams. The RX thread
    /// snapshots this value every tick, so toggling encryption takes effect
    /// within one subframe without restarting the receiver.
    /// Count of legacy protocol v2 (`0xA4` / `ASULCTR2`) packets detected on
    /// this phone-mic receiver.
    pub fn legacy_v2_mismatch_count(&self) -> u64 {
        self.legacy_v2_mismatch_packets.load(Ordering::Relaxed)
    }

    /// True once at least one legacy protocol v2 packet has been detected.
    pub fn has_legacy_v2_mismatch(&self) -> bool {
        self.legacy_v2_mismatch_count() > 0
    }

    /// Enable or disable pure-Rust RNNoise (`nnnoiseless`) voice denoising.
    /// Defaults to `false` (0 ms added latency, bit-exact passthrough).
    pub fn set_rnnoise_enabled(&self, enabled: bool) {
        self.rnnoise_enabled.store(enabled, Ordering::Relaxed);
        self.host_config_gen.fetch_add(1, Ordering::Release);
    }

    /// Returns whether RNNoise voice denoising is currently enabled.
    pub fn is_rnnoise_enabled(&self) -> bool {
        self.rnnoise_enabled.load(Ordering::Relaxed)
    }

    /// Enable or disable lock-free PC speaker-bleed sidechain ducking on the
    /// virtual microphone. Defaults to `false` (bit-exact pass-through).
    pub fn set_speaker_bleed_ducking(&self, enabled: bool) {
        self.speaker_bleed_ducking.store(enabled, Ordering::Relaxed);
    }

    /// Returns whether PC speaker-bleed sidechain ducking is currently enabled.
    pub fn is_speaker_bleed_ducking_enabled(&self) -> bool {
        self.speaker_bleed_ducking.load(Ordering::Relaxed)
    }

    /// Enable or disable host-side Push-To-Talk (PTT) gating.
    /// Defaults to `false` (unity-gain passthrough).
    pub fn set_ptt_mode(&self, enabled: bool) {
        self.ptt_mode_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns whether host-side Push-To-Talk (PTT) mode is currently enabled.
    pub fn is_ptt_mode(&self) -> bool {
        self.ptt_mode_enabled.load(Ordering::Relaxed)
    }

    /// Set whether Push-To-Talk is currently active (transmitting).
    /// Only gates audio when `is_ptt_mode()` is `true`.
    pub fn set_ptt_active(&self, active: bool) {
        self.ptt_active.store(active, Ordering::Relaxed);
    }

    /// Returns whether Push-To-Talk is currently active.
    pub fn is_ptt_active(&self) -> bool {
        self.ptt_active.load(Ordering::Relaxed)
    }

    /// Set the Virtual Microphone pickup / noise-gate / AGC profile.
    pub fn set_pickup_mode(&self, mode: MicPickupMode) {
        self.pickup_mode.store(mode.as_u8(), Ordering::Relaxed);
        self.host_config_gen.fetch_add(1, Ordering::Release);
    }

    /// Returns the active Virtual Microphone pickup profile.
    pub fn pickup_mode(&self) -> MicPickupMode {
        MicPickupMode::from_u8(self.pickup_mode.load(Ordering::Relaxed))
    }

    /// Set the manual noise-gate threshold in dBFS (clamped `-65..=-30`, used in Close mode).
    pub fn set_gate_threshold_db(&self, db: i8) {
        let clamped = db.clamp(MIC_GATE_THRESHOLD_MIN_DB, MIC_GATE_THRESHOLD_MAX_DB);
        self.gate_threshold_db.store(clamped, Ordering::Relaxed);
        self.host_config_gen.fetch_add(1, Ordering::Release);
    }

    /// Monotonic counter incremented whenever a verified remote Phone -> PC
    /// `MicConfigPacket` updates pickup mode, gate threshold, or RNNoise.
    pub fn remote_config_gen(&self) -> u64 {
        self.remote_config_gen.load(Ordering::Acquire)
    }

    /// Returns the configured manual noise-gate threshold in dBFS.
    pub fn gate_threshold_db(&self) -> i8 {
        self.gate_threshold_db.load(Ordering::Relaxed)
    }

    /// Set the pre-RNNoise virtual microphone input boost in dB (clamped `0..=24`).
    pub fn set_input_gain_db(&self, db: i8) {
        let clamped = db.clamp(MIC_INPUT_GAIN_MIN_DB, MIC_INPUT_GAIN_MAX_DB);
        self.input_gain_db.store(clamped, Ordering::Relaxed);
    }

    /// Returns the configured pre-RNNoise virtual microphone input boost in dB.
    pub fn input_gain_db(&self) -> i8 {
        self.input_gain_db.load(Ordering::Relaxed)
    }

    pub fn set_encryption_pin(&self, pin: Option<&str>) {
        self.set_session_key(session_key_from_pin(pin));
    }

    /// Install an already-derived session key (e.g. the single key shared by
    /// all engines from the GUI). The RX thread snapshots it once per tick, so
    /// this takes effect within one subframe without restarting the receiver.
    pub fn set_session_key(&self, key: Option<SessionKey>) {
        let mut guard = self
            .session_key
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(ref mut old) = *guard {
            old.zeroize();
        }
        *guard = key;
        drop(guard);
        self.key_version.fetch_add(1, Ordering::AcqRel);
        self.auth_failures.store(0, Ordering::Relaxed);
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        drop(self.adb_usb_watcher.take());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(mut key) = self
            .session_key
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            key.zeroize();
        }
        #[cfg(target_os = "linux")]
        {
            // RX thread already stopped and dropped `linux_output` before join().
            if let Some(prev_src) = self.prev_default_source.take() {
                let current_src = crate::discovery_and_os::pactl_command()
                    .arg("get-default-source")
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default();
                if current_src.is_empty() || current_src == "AudioShare_Phone_Mic" {
                    let _ = crate::discovery_and_os::pactl_command()
                        .args(["set-default-source", &prev_src])
                        .output();
                }
            }
            if let Some(id) = self.pactl_mic_source_module_id.take() {
                let _ = crate::discovery_and_os::pactl_command().args(["unload-module", &id]).output();
            }
            if let Some(id) = self.pactl_mic_module_id.take() {
                let _ = crate::discovery_and_os::pactl_command().args(["unload-module", &id]).output();
            }
        }
    }
}

impl Drop for PhoneMicReceiver {
    fn drop(&mut self) {
        self.stop();
    }
}

#[inline]
fn reset_replay_window_on_idle_standby(replay_window: &mut ReplayWindow) {
    *replay_window = ReplayWindow::default();
}

#[cfg(test)]
mod tests {
    #[test]
    fn phone_mic_config_seq_rejects_replays_regardless_of_source_addr() {
        use super::should_accept_phone_mic_config;
        assert!(!should_accept_phone_mic_config(0, 0));
        assert!(should_accept_phone_mic_config(1, 0));
        assert!(!should_accept_phone_mic_config(1, 1));
        assert!(!should_accept_phone_mic_config(1, 5));
        assert!(should_accept_phone_mic_config(6, 5));
        // Wraparound across u32::MAX -> 1 stays monotonic.
        assert!(should_accept_phone_mic_config(1, u32::MAX));
        assert!(!should_accept_phone_mic_config(u32::MAX, 1));
    }

    use super::*;
    use audioshare_protocol::lpc_lossless::{
        encode_lossless_pcm24_subframe, encode_lossless_subframe, encode_vbr_subframe,
        MAX_LOSSLESS_PCM24_BYTES, MAX_LOSSLESS_SUBFRAME_BYTES, TAG_VBR_BFP,
    };
    use audioshare_protocol::opus_codec::{OpusStreamEncoder, MAX_OPUS_SUBFRAME_BYTES};
    use audioshare_protocol::wire::{pack_datagram_with_key, WireHeader};
    use audioshare_protocol::SAMPLE_RATE;

    #[test]
    fn test_sink_reopen_state_retries_after_failures_and_clears_on_success() {
        let mut state = SinkReopenState::default();
        let t0 = Instant::now();
        state.mark_failed();
        assert!(state.due(t0), "first failure is immediately due (no last_attempt yet)");

        state.record_attempt(t0, false);
        assert!(!state.due(t0 + Duration::from_millis(499)));
        assert!(state.due(t0 + Duration::from_millis(500)));

        let t1 = t0 + Duration::from_millis(500);
        state.record_attempt(t1, false);
        assert!(state.pending, "must stay armed across consecutive failures");
        assert!(!state.due(t1 + Duration::from_millis(499)));
        assert!(state.due(t1 + Duration::from_millis(500)));

        let t2 = t1 + Duration::from_millis(500);
        state.record_attempt(t2, true);
        assert!(!state.pending);
        assert!(!state.due(t2 + Duration::from_secs(10)));

        // A later pacat/sink exit re-arms reopen immediately and enforces 500 ms backoff.
        state.mark_failed();
        assert!(state.due(t2 + Duration::from_secs(10)));
        let t3 = t2 + Duration::from_secs(10);
        state.record_attempt(t3, false);
        assert!(state.pending);
        assert!(!state.due(t3 + Duration::from_millis(499)));
        assert!(state.due(t3 + Duration::from_millis(500)));
    }

    #[test]
    fn test_phone_mic_aead_salt_rotation_preserves_continuity_with_zero_auth_failures() {
        use audioshare_protocol::crypto::SessionKey;
        use audioshare_protocol::lpc_lossless::{
            encode_lossless_subframe, MAX_LOSSLESS_SUBFRAME_BYTES,
        };
        use audioshare_protocol::wire::{
            pack_datagram_with_key, CodecMode, ParsedPacket, WireHeader,
        };
        use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_STEREO_SAMPLES};

        let mut tx_key = SessionKey::from_pin("4829");
        let rx_key = SessionKey::from_pin("4829"); // receiver key is never rotated

        let pcm = [1200i16; SUBFRAME_STEREO_SAMPLES];
        let mut prim = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let prim_len = encode_lossless_subframe(&pcm, &mut prim);

        // WireHeader has no Default: spell out all fields.
        let hdr_before = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: false,
            sequence: 100,
            tx_timestamp_us: 1_000_000,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };

        // 1. Pre-rotation datagram must decrypt with the unchanged receiver key.
        let mut dgram_before = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len_before = pack_datagram_with_key(
            hdr_before,
            &prim[..prim_len],
            &[],
            &[],
            Some(&tx_key),
            &mut dgram_before,
        )
        .expect("pre-rotation pack must succeed");
        let parsed_before =
            ParsedPacket::parse_and_decrypt(&mut dgram_before[..len_before], Some(&rx_key))
                .expect("pre-rotation unpack must succeed");
        assert_eq!(parsed_before.header.sequence, 100);

        // 2. Prove rotation via the public encrypt API (session_salt is private).
        let mut hdr_bytes = [0u8; audioshare_protocol::wire::HEADER_LEN];
        hdr_before.encode(&mut hdr_bytes);
        let mut hdr16 = [0u8; audioshare_protocol::wire::HEADER_AAD_LEN];
        hdr16.copy_from_slice(&hdr_bytes[..audioshare_protocol::wire::HEADER_AAD_LEN]);
        let mut probe = [0x5Au8; 8];
        let (salt_before, _) = tx_key.encrypt_audio_in_place(&hdr16, &hdr_before, &mut probe);
        tx_key.rotate_session_salt();
        probe = [0x5Au8; 8];
        let (salt_after, _) = tx_key.encrypt_audio_in_place(&hdr16, &hdr_before, &mut probe);
        assert_ne!(salt_before, salt_after, "rotation must change the session salt");

        // 3. Post-rotation datagram must decrypt with the SAME receiver key.
        let hdr_after = WireHeader {
            sequence: 101,
            tx_timestamp_us: 1_002_500,
            ..hdr_before
        };
        let mut dgram_after = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len_after = pack_datagram_with_key(
            hdr_after,
            &prim[..prim_len],
            &[],
            &[],
            Some(&tx_key),
            &mut dgram_after,
        )
        .expect("post-rotation pack must succeed");
        let parsed_after =
            ParsedPacket::parse_and_decrypt(&mut dgram_after[..len_after], Some(&rx_key))
                .expect("post-rotation unpack must succeed with 0 auth failures");
        assert_eq!(parsed_after.header.sequence, 101);
        assert!(parsed_after.header.sequence > parsed_before.header.sequence);
    }

    #[test]
    fn test_pull_sink_holds_live_edge_until_real_audio_is_nearly_drained() {
        // No newer packet has arrived; the slot at `next_seq` is missing.
        assert!(should_hold_mic_live_edge(
            true,
            true,
            4,
            5,
            SUBFRAME_STEREO_SAMPLES
        ));
        // One sample short of a full subframe: conceal instead of starving.
        assert!(!should_hold_mic_live_edge(
            true,
            true,
            4,
            5,
            SUBFRAME_STEREO_SAMPLES - 1
        ));
        // Without a pull sink the timer is the only producer, so keep ticking.
        assert!(!should_hold_mic_live_edge(
            false,
            true,
            4,
            5,
            SUBFRAME_STEREO_SAMPLES
        ));
        // A newer packet is already buffered; the slot is recoverable through
        // the normal refill loop rather than being at the live edge.
        assert!(!should_hold_mic_live_edge(
            true,
            true,
            5,
            5,
            SUBFRAME_STEREO_SAMPLES
        ));
        // The slot is present and can simply be popped.
        assert!(!should_hold_mic_live_edge(
            true,
            false,
            4,
            5,
            SUBFRAME_STEREO_SAMPLES
        ));
    }

    #[test]
    fn test_session_key_from_pin_trims_and_ignores_blank_pins() {
        assert!(session_key_from_pin(None).is_none());
        assert!(session_key_from_pin(Some("")).is_none());
        assert!(session_key_from_pin(Some("   ")).is_none());
        assert!(session_key_from_pin(Some(" 4829 ")).is_some());
        assert!(session_key_from_pin(Some(" 4829 ")) == Some(SessionKey::from_pin("4829")));
    }

    #[test]
    fn test_decode_primary_bundle_returns_every_bundled_subframe() {
        let mut first = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut second = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            first[i] = ((i as i32 * 97) % 30_000 - 15_000) as i16;
            second[i] = ((i as i32 * 53) % 20_000 - 10_000) as i16;
        }

        let mut enc1 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let mut enc2 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len1 = encode_lossless_subframe(&first, &mut enc1);
        let len2 = encode_lossless_subframe(&second, &mut enc2);

        let mut bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 2 + 4];
        let mut cursor = 0usize;
        for (enc, len) in [(&enc1, len1), (&enc2, len2)] {
            bundle[cursor..cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
            cursor += 2;
            bundle[cursor..cursor + len].copy_from_slice(&enc[..len]);
            cursor += len;
        }

        let mut decoded = Vec::new();
        let count = decode_primary_bundle(
            &bundle[..cursor],
            2,
            0,
            None,
            |_, _| {},
            |idx, pcm| {
                let mut samples = [0i16; SUBFRAME_STEREO_SAMPLES];
                for (dst, &s) in samples.iter_mut().zip(pcm.iter()) {
                    *dst = (s * 32768.0).round() as i16;
                }
                decoded.push((idx, samples));
            },
            |_, _| false,
        );

        assert_eq!(count, 2);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].0, 0);
        assert_eq!(decoded[1].0, 1);
        assert_eq!(decoded[0].1, first);
        assert_eq!(decoded[1].1, second);
    }

    #[test]
    fn test_pin_encrypted_phone_mic_datagram_decrypts_and_decodes() {
        let key = SessionKey::from_pin("4829");
        let wrong_key = SessionKey::from_pin("0000");

        let pcm = [1234i16; SUBFRAME_STEREO_SAMPLES];
        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let enc_len = encode_lossless_subframe(&pcm, &mut enc);
        let mut bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
        bundle[0..2].copy_from_slice(&(enc_len as u16).to_be_bytes());
        bundle[2..2 + enc_len].copy_from_slice(&enc[..enc_len]);

        let header = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: true,
            sequence: 7,
            tx_timestamp_us: 42_000,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let mut datagram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len = pack_datagram_with_key(
            header,
            &bundle[..2 + enc_len],
            &[],
            &[],
            Some(&key),
            &mut datagram,
        )
        .unwrap();

        let mut forged = datagram;
        assert!(
            ParsedPacket::parse_and_decrypt(&mut forged[..len], Some(&wrong_key)).is_err(),
            "wrong PIN must not decrypt phone-mic audio"
        );

        let parsed =
            ParsedPacket::parse_and_decrypt(&mut datagram[..len], Some(&key)).expect("decrypt");
        let mut decoded = 0usize;
        decode_primary_bundle(
            parsed.primary_payload,
            1,
            7,
            None,
            |_, _| {},
            |_, _| decoded += 1,
            |_, _| false,
        );
        assert_eq!(decoded, 1);
    }

    #[test]
    fn test_decode_primary_bundle_rejects_truncated_length_prefix() {
        let mut short = [0u8; 4];
        short[0..2].copy_from_slice(&100u16.to_be_bytes());
        let count = decode_primary_bundle(
            &short,
            1,
            0,
            None,
            |_, _| {},
            |_, _| panic!("must not decode"),
            |_, _| false,
        );
        assert_eq!(count, 0);
    }

    #[test]
    fn test_primary_bundle_is_opus_reads_first_length_prefixed_tag() {
        let mut opus = [0u8; 3];
        opus[0..2].copy_from_slice(&1u16.to_be_bytes());
        opus[2] = TAG_OPUS_RLD;
        assert!(primary_bundle_is_opus(&opus));

        let vbr = [0u8, 1, TAG_VBR_BFP];
        assert!(!primary_bundle_is_opus(&vbr));
        assert!(!primary_bundle_is_opus(&[0, 1]));
        assert!(!primary_bundle_is_opus(&[]));
    }

    #[test]
    fn test_decode_primary_bundle_resets_opus_decoder_on_non_opus() {
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = i as f32 / SAMPLE_RATE as f32;
            pcm_i16[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm_i16[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encode_vbr_subframe(&pcm_i16, 256, &mut enc);
        let mut bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
        bundle[0..2].copy_from_slice(&(len as u16).to_be_bytes());
        bundle[2..2 + len].copy_from_slice(&enc[..len]);

        let mut decoder = Some(OpusStreamDecoder::new().expect("create Opus decoder"));
        let count = decode_primary_bundle(
            &bundle[..2 + len],
            1,
            0,
            Some(&mut decoder),
            |_, _| {},
            |_, _| {},
            |_, _| false,
        );
        assert_eq!(count, 1, "VBR payload must still decode");
        assert!(
            decoder.is_none(),
            "a non-Opus payload must drop stale Opus state"
        );
    }

    #[test]
    fn test_decode_primary_bundle_handles_tagged_vbr() {
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
            let t = i as f32 / 48_000.0;
            pcm_i16[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm_i16[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        }

        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encode_vbr_subframe(&pcm_i16, 256, &mut enc);
        assert_eq!(enc[0], TAG_VBR_BFP);

        let mut bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
        bundle[0..2].copy_from_slice(&(len as u16).to_be_bytes());
        bundle[2..2 + len].copy_from_slice(&enc[..len]);

        let mut peak = 0.0f32;
        let count = decode_primary_bundle(
            &bundle[..2 + len],
            1,
            0,
            None,
            |_, _| {},
            |idx, pcm| {
                assert_eq!(idx, 0);
                for &v in pcm {
                    peak = peak.max(v.abs());
                }
            },
            |_, _| false,
        );
        assert_eq!(count, 1, "tagged VBR payload must decode");
        assert!(peak > 0.05, "decoded music must not be silence");
    }

    #[test]
    fn test_decode_primary_bundle_handles_24bit_payload() {
        let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (i, sample) in pcm_f32.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE as f32;
            // The tiny linear term guarantees a non-zero 8-bit LSB plane so
            // the encoder emits the true 24-bit extension instead of falling
            // back to the 16-bit payload.
            *sample = (t * 880.0 * std::f32::consts::TAU).sin() * 0.4 + (i as f32) * 0.000_000_1;
        }

        let mut enc = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let len = encode_lossless_pcm24_subframe(&pcm_f32, &mut enc);
        assert!(
            len > MAX_LOSSLESS_SUBFRAME_BYTES,
            "payload must carry the 24-bit LSB plane, len={len}"
        );

        let mut bundle = [0u8; MAX_LOSSLESS_PCM24_BYTES + 2];
        bundle[0..2].copy_from_slice(&(len as u16).to_be_bytes());
        bundle[2..2 + len].copy_from_slice(&enc[..len]);

        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let count = decode_primary_bundle(
            &bundle[..2 + len],
            1,
            42,
            None,
            |_, _| {},
            |idx, pcm| {
                assert_eq!(idx, 0);
                decoded = *pcm;
            },
            |_, _| false,
        );
        assert_eq!(count, 1, "24-bit payload must decode");
        for (i, (&got, &source)) in decoded.iter().zip(pcm_f32.iter()).enumerate() {
            let q = (source.clamp(-1.0, 1.0) * 8_388_608.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0);
            let expected = q / 8_388_608.0;
            assert!(
                (got - expected).abs() < 1e-6,
                "sample {i}: decoded {got} != expected {expected}"
            );
        }
    }

    #[test]
    fn test_decode_primary_bundle_handles_opus_payload() {
        fn tone(frame_index: usize) -> [i16; SUBFRAME_STEREO_SAMPLES] {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((frame_index * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
                let l = (t * 440.0 * std::f32::consts::TAU).sin() * 0.25;
                let r = (t * 554.37 * std::f32::consts::TAU).sin() * 0.25;
                pcm[i * 2] = (l * 32767.0) as i16;
                pcm[i * 2 + 1] = (r * 32767.0) as i16;
            }
            pcm
        }

        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut payloads = [[0u8; MAX_OPUS_SUBFRAME_BYTES]; 2];
        let mut lens = [0usize; 2];
        for (frame_index, (payload, len)) in payloads.iter_mut().zip(lens.iter_mut()).enumerate() {
            *len = encoder
                .encode_subframe(&tone(frame_index), 128, payload)
                .expect("encode Opus subframe");
            assert_eq!(payload[0], TAG_OPUS_RLD);
        }

        let mut bundle = [0u8; (MAX_OPUS_SUBFRAME_BYTES + 2) * 2];
        let mut cursor = 0usize;
        for (payload, &len) in payloads.iter().zip(lens.iter()) {
            bundle[cursor..cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
            cursor += 2;
            bundle[cursor..cursor + len].copy_from_slice(&payload[..len]);
            cursor += len;
        }

        let mut decoder = Some(OpusStreamDecoder::new().expect("create Opus decoder"));
        let mut frames = Vec::new();
        let count = decode_primary_bundle(
            &bundle[..cursor],
            2,
            100,
            Some(&mut decoder),
            |_, _| {},
            |idx, pcm| frames.push((idx, *pcm)),
            |_, _| false,
        );
        assert_eq!(
            count, 2,
            "both Opus subframes must decode through the bundle"
        );
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].0, 0);
        assert_eq!(frames[1].0, 1);
        // Restricted-low-delay Opus has one 2.5 ms frame of lookahead, so the
        // second decoded frame reconstructs the first tone instead of silence.
        let peak = frames[1].1.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            peak > 0.02,
            "second Opus frame must carry real audio, peak={peak}"
        );
    }

    #[test]
    fn test_decode_primary_bundle_delivers_opus_plc_for_missing_slot() {
        fn tone(frame_index: usize) -> [i16; SUBFRAME_STEREO_SAMPLES] {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = ((frame_index * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
                let l = (t * 440.0 * std::f32::consts::TAU).sin() * 0.25;
                let r = (t * 554.37 * std::f32::consts::TAU).sin() * 0.25;
                pcm[i * 2] = (l * 32767.0) as i16;
                pcm[i * 2 + 1] = (r * 32767.0) as i16;
            }
            pcm
        }

        // Materialize frames 99, 100 and 101 so the decoder has real history
        // and a real future frame around the lost slot.
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut payloads = [[0u8; MAX_OPUS_SUBFRAME_BYTES]; 3];
        let mut lens = [0usize; 3];
        for frame_index in 0..3 {
            lens[frame_index] = encoder
                .encode_subframe(&tone(frame_index), 128, &mut payloads[frame_index])
                .expect("encode Opus subframe");
        }

        let mut decoder = Some(OpusStreamDecoder::new().expect("create Opus decoder"));
        let mut primed = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decoder.as_mut().unwrap().decode_subframe_at_seq(
            99,
            &payloads[0][..lens[0]],
            &mut primed
        ));

        // Packet 100 was lost; packet 101 arrives with the next frame.
        let mut bundle = [0u8; MAX_OPUS_SUBFRAME_BYTES + 2];
        bundle[0..2].copy_from_slice(&(lens[2] as u16).to_be_bytes());
        bundle[2..2 + lens[2]].copy_from_slice(&payloads[2][..lens[2]]);

        let mut plc = Vec::new();
        let mut decoded = Vec::new();
        let count = decode_primary_bundle(
            &bundle[..2 + lens[2]],
            1,
            101,
            Some(&mut decoder),
            |missed_seq, pcm| plc.push((missed_seq, *pcm)),
            |idx, pcm| decoded.push((idx, *pcm)),
            |_, _| false,
        );

        assert_eq!(count, 1);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].0, 0);
        assert_eq!(plc.len(), 1, "one lost slot must produce one PLC frame");
        assert_eq!(plc[0].0, 100, "PLC must land on the missing sequence");
        let plc_peak = plc[0].1.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(plc[0].1.iter().all(|sample| sample.is_finite()));
        assert!(
            plc_peak > 0.001,
            "PLC frame must not be silent, peak={plc_peak}"
        );
    }

    #[test]
    fn test_mic_clock_resampler_depth_conversion() {
        let resampler = ClockDriftResampler::new();
        let one = resampler.samples_to_subframes(SUBFRAME_STEREO_SAMPLES);
        assert!((one - 1.0).abs() < 1e-6);
        let target_subframes = mic_fifo_target_subframes(240);
        assert!((target_subframes - MIC_FIFO_MIN_TARGET_SUBFRAMES).abs() < 1e-6);
        let target_samples = SUBFRAME_STEREO_SAMPLES * target_subframes as usize;
        let target = resampler.samples_to_subframes(target_samples);
        assert!((target - target_subframes).abs() < 1e-6);
        // A 10 ms default desktop callback drains four subframes in one pull;
        // the cushion must cover at least that plus the poll interval.
        assert!(
            target_subframes >= 6.0,
            "mic FIFO target must absorb a 10-15 ms callback burst"
        );
    }

    #[test]
    fn test_mic_fifo_target_scales_with_callback_size() {
        // 5 ms low-latency callback: 2 subframes + 3 margin = 5, floored at 6.
        assert!((mic_fifo_target_subframes(240) - 6.0).abs() < 1e-6);
        // 1024 frames = 8.53 subframes -> 11.53 subframes of cushion.
        let expected_1024 = 1024.0 / SUBFRAME_FRAMES as f32 + 3.0;
        assert!((mic_fifo_target_subframes(1024) - expected_1024).abs() < 1e-6);
        // 2048 frames would ask for 20.07 subframes; clamp to the 50 ms ceiling.
        assert!((mic_fifo_target_subframes(2048) - MIC_FIFO_MAX_TARGET_SUBFRAMES).abs() < 1e-6);
        assert!((mic_fifo_target_subframes(8192) - MIC_FIFO_MAX_TARGET_SUBFRAMES).abs() < 1e-6);
        // The floor still applies to tiny callback sizes and the result is
        // monotonic between 240 and 1024 frames.
        assert!((mic_fifo_target_subframes(64) - MIC_FIFO_MIN_TARGET_SUBFRAMES).abs() < 1e-6);
        assert!(mic_fifo_target_subframes(512) <= mic_fifo_target_subframes(1024));
    }

    #[test]
    fn test_phone_mic_playhead_holds_when_pc_clock_runs_ahead() {
        use audioshare_protocol::sequencer::{
            STATUS_EMPTY, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
        };

        // The PC tick found an empty slot and no newer packet: hold so the
        // phone can catch up instead of running the playhead ahead forever.
        assert!(!should_advance_mic_playhead(STATUS_EMPTY, 99, 100));
        // A newer packet is already buffered: skip the hole.
        assert!(should_advance_mic_playhead(STATUS_EMPTY, 100, 100));
        // Real and FEC audio always advance.
        assert!(should_advance_mic_playhead(
            STATUS_PRIMARY_LOSSLESS,
            50,
            100
        ));
        assert!(should_advance_mic_playhead(STATUS_HEALED_BY_FEC, 50, 100));
        // 16-bit wrap: latest 65535 with next 0 means next is one ahead.
        assert!(!should_advance_mic_playhead(STATUS_EMPTY, 65535, 0));
    }

    #[test]
    fn test_buffered_subframes_handles_wraparound() {
        assert_eq!(buffered_subframes(0, 0), 1);
        assert_eq!(buffered_subframes(2, 0), 3);
        assert_eq!(buffered_subframes(0, 1), 0);
        assert_eq!(buffered_subframes(65535, 0), 0);
        assert_eq!(buffered_subframes(0, 65535), 2);
    }

    #[test]
    fn test_post_dtx_rebase_logic() {
        // Without dtx_silent, a gap of 20 subframes (seq_delta = 20) falls
        // within the normal window (seq_delta <= 48) and does NOT rebase.
        let mut dtx_silent = false;
        let base_seq = 180u16;
        let mut next_seq = 160u16;
        let mut latest_seq = 160u16;
        let mut prebuffer_ready = true;

        let seq_delta = base_seq.wrapping_sub(next_seq) as i16;
        assert_eq!(seq_delta, 20);
        let would_rebase_without_dtx = dtx_silent || !(-32..=48).contains(&seq_delta);
        assert!(!would_rebase_without_dtx);

        // With dtx_silent set by SilenceHeartbeat, it MUST trigger rebase
        dtx_silent = true;
        let should_rebase = dtx_silent || !(-32..=48).contains(&seq_delta);
        assert!(should_rebase);

        if should_rebase {
            dtx_silent = false;
            next_seq = base_seq;
            latest_seq = base_seq;
            prebuffer_ready = false;
        }

        assert!(!dtx_silent);
        assert_eq!(next_seq, 180);
        assert_eq!(latest_seq, 180);
        assert!(!prebuffer_ready);
    }

    #[test]
    fn test_pc_party_speaker_group_sync_aligns_while_call_mic_stays_zero_delay() {
        // 240-frame callback -> 6-subframe floor (excess 2.5 ms) + 5 ms output
        // buffer -> 10 ms of unaligned local delay.
        let local_ms = pc_receiver_effective_delay_ms(PhoneRxRoutingMode::PlayOnPcSpeakers, 6.0);
        assert_eq!(local_ms, 10);
        assert_eq!(
            pc_receiver_effective_delay_ms(PhoneRxRoutingMode::VirtualMicForCalls, 6.0),
            0
        );
        // Delay is capped at 255 ms for a pathologically deep FIFO.
        assert_eq!(
            pc_receiver_effective_delay_ms(PhoneRxRoutingMode::PlayOnPcSpeakers, 104.0),
            255
        );

        // A Bluetooth peer reports 150 ms via stream_id*2: the PC adds
        // (150 - 10) / 2.5 = 56 subframes on top of its 6-subframe base.
        let aligned = aligned_pc_receiver_target_subframes(
            PhoneRxRoutingMode::PlayOnPcSpeakers,
            6.0,
            150,
            local_ms,
        );
        assert!(
            (aligned - 62.0).abs() < 0.01,
            "expected 62 subframes, got {aligned}"
        );

        // With no group delay advertised the base target is unchanged.
        assert_eq!(
            aligned_pc_receiver_target_subframes(
                PhoneRxRoutingMode::PlayOnPcSpeakers,
                6.0,
                0,
                local_ms,
            ),
            6.0
        );

        // Video-call virtual mic must NEVER add room-sync delay.
        let call_target = aligned_pc_receiver_target_subframes(
            PhoneRxRoutingMode::VirtualMicForCalls,
            6.0,
            150,
            0,
        );
        assert_eq!(call_target, 6.0);
        assert_eq!(
            pc_receiver_effective_delay_ms(PhoneRxRoutingMode::VirtualMicForCalls, 64.0),
            0
        );

        // Per-window loss counters feed the FEC permille field.
        assert_eq!(fb_fec_rate_permille(95, 5), 50);
        assert_eq!(fb_fec_rate_permille(0, 0), 0);
        assert_eq!(fb_fec_rate_permille(0, 1), 1000);
    }

    #[test]
    fn test_pc_party_bt_group_sync_does_not_deadlock_resync() {
        // Hardware-free regression: exercises the pure arithmetic that used to
        // lock PC speakers in permanent silence when a BT earbud peer with a
        // >130 ms group delay joined a Party. The full UDP/tick loop needs a
        // live socket and audio sink, so only the decisive clamp/prebuffer
        // behaviour is unit-tested here.
        let ring_cap = audioshare_protocol::sequencer::RING_SLOTS as i16;
        assert_eq!(ring_cap, 256);

        let base_target = mic_fifo_target_subframes(240); // 6.0 (5 ms callback floor)
        let base_depth = base_target.ceil() as i16;
        assert_eq!(base_depth, 6);
        let local_ms =
            pc_receiver_effective_delay_ms(PhoneRxRoutingMode::PlayOnPcSpeakers, base_target);
        let target_depth = aligned_pc_receiver_target_subframes(
            PhoneRxRoutingMode::PlayOnPcSpeakers,
            base_target,
            150, // BT peer advertises 150 ms via stream_id * 2
            local_ms,
        )
        .ceil() as i16;
        assert_eq!(target_depth, 62);
        assert!(
            target_depth > 48,
            "regression precondition: the stale 48-subframe guard would fire"
        );

        // Only the base cushion lives in the sequencer; the BT alignment extra
        // is injected into the FIFO after prebuffer completes.
        let group_extra = (target_depth - base_depth).max(0) as usize;
        assert_eq!(group_extra, 56);

        // Prebuffer must flip at base_depth (6), well before the old target
        // (62) and before the 48-subframe resync guard could wipe the stream.
        let mut prebuffer_ready = false;
        for buf_depth in 0..=target_depth {
            if !prebuffer_ready && buf_depth >= base_depth {
                prebuffer_ready = true;
            }
            if buf_depth == base_depth || buf_depth == 48 {
                assert!(
                    prebuffer_ready,
                    "prebuffer must be ready by buf_depth={buf_depth}"
                );
            }
        }
        assert!(prebuffer_ready);

        // Clamped resync threshold: floor 48, scaled by the live FIFO depth,
        // capped at RING_SLOTS - 4 so a stalled stream still rebases before a
        // 16-bit sequence wrap.
        let resync_ahead = |fifo_now_sf: i16| -> i16 {
            48i16.max(fifo_now_sf + 16).min(ring_cap - 4)
        };
        assert_eq!(resync_ahead(0), 48);
        assert_eq!(resync_ahead(20), 48);
        assert_eq!(resync_ahead(40), 56);
        assert_eq!(resync_ahead(60), 76);
        assert!(
            resync_ahead(60) >= target_depth,
            "a deep BT cushion must not be resynced mid-prebuffer"
        );
        assert_eq!(resync_ahead(500), ring_cap - 4); // capped to ring capacity - 4

        // At the base cushion the guard stays at the 48 floor, far above the
        // 6-packet prebuffer, so the fill phase never trips a reset.
        assert!(base_depth < resync_ahead(base_depth));
    }

    #[test]
    fn test_pc_feedback_loopback_is_signed_and_replay_protected() {
        use audioshare_protocol::wire::{feedback_is_replay, ClientFeedbackPacket};

        // "Host phone" socket receives feedback; "PC receiver" socket sends it.
        let host = UdpSocket::bind("127.0.0.1:0").expect("bind loopback host socket");
        let pc = UdpSocket::bind("127.0.0.1:0").expect("bind loopback pc socket");
        host.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let host_addr = host.local_addr().expect("host local addr");

        // A single SessionKey instance is shared by signer and verifier: the
        // per-session nonce salt is drawn once at derivation time.
        let key = SessionKey::from_pin("4829");
        let feedback_seq = 7u32;
        let hardware_delay_ms =
            pc_receiver_effective_delay_ms(PhoneRxRoutingMode::PlayOnPcSpeakers, 6.0);

        let mut fb_bytes = [0u8; CONTROL_FEEDBACK_LEN];
        build_pc_feedback(
            Some(&key),
            feedback_seq,
            50,
            hardware_delay_ms,
            &mut fb_bytes,
        );
        pc.send_to(&fb_bytes, host_addr).expect("send feedback");

        let mut buf = [0u8; 64];
        let (len, from) = host.recv_from(&mut buf).expect("receive feedback");
        assert_eq!(from, pc.local_addr().expect("pc local addr"));
        assert_eq!(len, CONTROL_FEEDBACK_LEN);

        let decoded = ClientFeedbackPacket::decode_verified(&buf[..len], Some(&key))
            .expect("signed AEAD v2 feedback must verify");
        assert_eq!(decoded.feedback_seq, feedback_seq);
        assert_eq!(decoded.hardware_delay_ms, hardware_delay_ms);
        assert_eq!(decoded.fec_rate_permille, 50);
        assert_eq!(decoded.client_volume, 100);
        assert_eq!(decoded.bluetooth_delay_ms, 0);
        assert_eq!(decoded.requested_mode, 0);

        // A different PIN cannot forge/verify the tag.
        let wrong_key = SessionKey::from_pin("0000");
        assert!(ClientFeedbackPacket::decode_verified(&buf[..len], Some(&wrong_key)).is_none());

        // Replay gate: authenticated seq <= last_seq is rejected.
        assert!(!feedback_is_replay(
            true,
            decoded.feedback_seq,
            decoded.feedback_seq - 1
        ));
        assert!(feedback_is_replay(
            true,
            decoded.feedback_seq,
            decoded.feedback_seq
        ));
        assert!(feedback_is_replay(
            true,
            decoded.feedback_seq - 1,
            decoded.feedback_seq
        ));
        // Unencrypted LAN feedback carries no sequence guarantee.
        assert!(!feedback_is_replay(false, 1, 5));
    }

    #[test]
    fn test_heal_packet_fec_interleaved_paired_fields() {
        use audioshare_protocol::lpc_lossless::encode_fec_subframe;
        use audioshare_protocol::sequencer::STATUS_HEALED_BY_FEC;

        fn tone(seed: usize) -> [i16; SUBFRAME_STEREO_SAMPLES] {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = i as f32 / SAMPLE_RATE as f32;
                let freq = 220.0 + seed as f32 * 110.0;
                let v = ((t * freq * std::f32::consts::TAU).sin() * 14_000.0) as i16;
                pcm[i * 2] = v;
                pcm[i * 2 + 1] = v;
            }
            pcm
        }

        let mut sequencer = ZeroJitterSequencer::new();
        // Playhead at 100, packet base 104: heal N-1..N-4 (103..100).
        let base_seq = 104u16;
        let next_seq = 100u16;
        let mut n1 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut n2 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut e3 = [0u8; ADPCM_FEC_BYTES];
        let mut e2 = [0u8; ADPCM_FEC_BYTES];
        let mut e1 = [0u8; ADPCM_FEC_BYTES];
        let mut e0 = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&tone(3), &mut e3);
        encode_fec_subframe(&tone(2), &mut e2);
        encode_fec_subframe(&tone(1), &mut e1);
        encode_fec_subframe(&tone(0), &mut e0);
        // fec_n1 = [N-1, N-3] = [103, 101]
        n1[..ADPCM_FEC_BYTES].copy_from_slice(&e3);
        n1[ADPCM_FEC_BYTES..].copy_from_slice(&e1);
        // fec_n2 = [N-2, N-4] = [102, 100]
        n2[..ADPCM_FEC_BYTES].copy_from_slice(&e2);
        n2[ADPCM_FEC_BYTES..].copy_from_slice(&e0);

        heal_packet_fec(base_seq, next_seq, &n1, &n2, &sequencer);

        for seq in next_seq..base_seq {
            assert!(!sequencer.is_slot_missing(seq), "slot {seq} was not healed");
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(sequencer.pop_next(seq, &mut out), STATUS_HEALED_BY_FEC);
            let peak = out.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
            assert!(peak > 0.01, "healed slot {seq} must not be silent");
        }
    }

    #[test]
    fn test_decode_primary_bundle_defers_opus_payload_to_ring() {
        fn tone() -> [i16; SUBFRAME_STEREO_SAMPLES] {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = i as f32 / SAMPLE_RATE as f32;
                pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
                pcm[i * 2 + 1] = pcm[i * 2];
            }
            pcm
        }

        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let len = encoder
            .encode_subframe(&tone(), 128, &mut payload)
            .expect("encode Opus subframe");
        let mut bundle = [0u8; MAX_OPUS_SUBFRAME_BYTES + 2];
        bundle[0..2].copy_from_slice(&(len as u16).to_be_bytes());
        bundle[2..2 + len].copy_from_slice(&payload[..len]);

        let mut buffered: Vec<(u16, Vec<u8>)> = Vec::new();
        let mut pcm_calls = 0usize;
        let decoded = decode_primary_bundle(
            &bundle[..2 + len],
            1,
            55,
            None,
            |_, _| {},
            |_, _| pcm_calls += 1,
            |seq, raw| {
                buffered.push((seq, raw.to_vec()));
                true
            },
        );
        assert_eq!(decoded, 0, "deferred Opus frame must not decode on arrival");
        assert_eq!(pcm_calls, 0);
        assert_eq!(buffered.len(), 1);
        assert_eq!(buffered[0].0, 55);
        assert_eq!(&buffered[0].1[..], &payload[..len]);
    }

    #[test]
    fn test_opus_red_slots_are_inserted_and_counted_as_fec_healed() {
        use audioshare_protocol::opus_codec::{pack_opus_red_blob, MAX_OPUS_RED_BYTES};

        // The insertion test only checks slot bookkeeping, so the payload bytes
        // need not be decodable Opus frames here.
        let sf1: &[u8] = &[TAG_OPUS_RLD, 0x11, 0x22, 0x33];
        let sf2: &[u8] = &[TAG_OPUS_RLD, 0x44, 0x55];
        let mut blob = [0u8; MAX_OPUS_RED_BYTES];
        let blob_len = pack_opus_red_blob(100, &[sf1, sf2], &mut blob)
            .expect("two small subframes must fit in a RED blob");
        assert_eq!(blob[0], TAG_OPUS_RED);

        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
        let next_seq = 100u16;

        heal_opus_red_slots(&blob[..blob_len], next_seq, &sequencer, &mut opus_ring);

        for (i, expected) in [sf1, sf2].into_iter().enumerate() {
            let seq = 100u16 + i as u16;
            let slot = &opus_ring[(seq as usize) & (RING_SLOTS - 1)];
            assert_eq!(slot.seq, Some(seq), "RED slot {seq} must be filled");
            assert!(slot.from_red, "RED slot {seq} must be flagged from_red");
            assert_eq!(&slot.data[..slot.len as usize], expected);
            // At pop time a RED slot maps to FEC-healed, never primary.
            assert_eq!(opus_pop_status(slot.from_red), STATUS_HEALED_BY_FEC);
        }
        assert_eq!(opus_pop_status(false), STATUS_PRIMARY_LOSSLESS);

        // A non-RED FEC field is ignored, and a slot already holding a healed
        // frame is never overwritten or double-counted.
        heal_opus_red_slots(&[0x7E, 0x00], next_seq, &sequencer, &mut opus_ring);
        assert_eq!(opus_ring[100 & (RING_SLOTS - 1)].seq, Some(100));
        heal_opus_red_slots(&blob[..blob_len], next_seq, &sequencer, &mut opus_ring);
        assert_eq!(opus_ring[100 & (RING_SLOTS - 1)].seq, Some(100));

        // A sequence behind the playhead is rejected: that slot has already
        // been played and must not be reinserted by a stale RED blob.
        let mut old_blob = [0u8; MAX_OPUS_RED_BYTES];
        let old_len = pack_opus_red_blob(99, &[sf2], &mut old_blob).unwrap();
        heal_opus_red_slots(&old_blob[..old_len], next_seq, &sequencer, &mut opus_ring);
        assert_ne!(opus_ring[99 & (RING_SLOTS - 1)].seq, Some(99));
    }

    #[test]
    fn test_vbcable_output_device_priority_matches_renamed_windows_endpoints() {
        use crate::vbcable_output_match_priority;

        assert_eq!(
            vbcable_output_match_priority("CABLE Input (VB-Audio Virtual Cable)"),
            Some(0)
        );
        // Windows 11 / VB-Cable commonly exposes the 2-ch playback side as
        // "Speakers (VB-Audio Virtual Cable)" alongside "CABLE In 16 Ch".
        // The 2-ch endpoint must match and beat the 16-ch endpoint.
        let renamed_2ch =
            vbcable_output_match_priority("Speakers (VB-Audio Virtual Cable)").unwrap();
        let cable_16ch =
            vbcable_output_match_priority("CABLE In 16 Ch (VB-Audio Virtual Cable)").unwrap();
        assert!(
            renamed_2ch < cable_16ch,
            "2-ch VB-Cable ({renamed_2ch}) must be preferred over 16-ch ({cable_16ch})"
        );
        // Physical speakers must never match as VB-Cable.
        assert_eq!(
            vbcable_output_match_priority("Speakers (2- High Definition Audio Device)"),
            None
        );
    }

    #[test]
    fn test_w1a_virtual_mic_native_5ms_and_10ms_continuation_slots() {
        use audioshare_protocol::opus_codec::{
            pack_opus_red_blob, OpusFrameSize, OpusStreamEncoder, MAX_OPUS_NATIVE_FRAME_BYTES,
            MAX_OPUS_RED_BYTES, OPUS_FRAME_10MS_STEREO_SAMPLES,
        };

        for frame_size in [OpusFrameSize::Ms5, OpusFrameSize::Ms10] {
            let span = frame_size.subframe_count();
            let samples = frame_size.stereo_samples();
            let mut encoder = OpusStreamEncoder::new(160).expect("opus encoder");

            // Generate 3 consecutive native 5 ms or 10 ms frames of 440 Hz tone.
            let mut frames_encoded = Vec::new();
            for pkt_idx in 0..3usize {
                let mut pcm = [0i16; OPUS_FRAME_10MS_STEREO_SAMPLES];
                for i in 0..frame_size.frames_per_channel() {
                    let t = ((pkt_idx * frame_size.frames_per_channel() + i) as f32)
                        / (SAMPLE_RATE as f32);
                    let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 14_000.0) as i16;
                    pcm[i * 2] = v;
                    pcm[i * 2 + 1] = v;
                }
                let mut enc = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
                let len = encoder
                    .encode_frame(&pcm[..samples], frame_size, 160, &mut enc)
                    .expect("encode native frame");
                assert_eq!(opus_tagged_subframe_span(&enc[..len]), span);
                frames_encoded.push(enc[..len].to_vec());
            }

            // Buffer packet 0 (primary) and recover packet 1 via RED blob.
            let mut sequencer = ZeroJitterSequencer::new();
            let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
            let base_seq = 100u16;
            let mut next_seq = base_seq;

            // Simulate primary arrival of packet 0 (seq 100..100+span).
            let raw0 = &frames_encoded[0];
            let span0 = opus_tagged_subframe_span(raw0);
            let idx0 = (base_seq as usize) & (RING_SLOTS - 1);
            opus_ring[idx0].data[..raw0.len()].copy_from_slice(raw0);
            opus_ring[idx0].len = raw0.len() as u16;
            opus_ring[idx0].span = span0;
            opus_ring[idx0].seq = Some(base_seq);
            opus_ring[idx0].from_red = false;
            for k in 1..span0 {
                let cs = base_seq.wrapping_add(k as u16);
                let cidx = (cs as usize) & (RING_SLOTS - 1);
                opus_ring[cidx].seq = Some(cs);
                opus_ring[cidx].span = 0;
                opus_ring[cidx].continuation_ready = false;
                opus_ring[cidx].from_red = false;
            }

            // Recover packet 1 (seq 100+span..100+2*span) via u16 TAG_OPUS_RED blob.
            let seq1 = base_seq.wrapping_add(span as u16);
            let mut red_blob = [0u8; MAX_OPUS_RED_BYTES];
            let red_len =
                pack_opus_red_blob(seq1, &[&frames_encoded[1]], &mut red_blob).expect("pack RED");
            heal_opus_red_slots(&red_blob[..red_len], next_seq, &sequencer, &mut opus_ring);
            let latest_seq = seq1.wrapping_add((span - 1) as u16);

            // Pop all 2*span subframes through push_one_subframe: zero drops,
            // opus_decoder stays alive across all continuation slots, packet 0
            // reports STATUS_PRIMARY_LOSSLESS and packet 1 reports STATUS_HEALED_BY_FEC.
            let mut mic_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
            let mut voice_processor = PhoneMicVoiceProcessor::new();
            let mut bleed_ducker = SpeakerBleedDucker::new(audioshare_protocol::SAMPLE_RATE as f32);
            let mut limiter = TruePeakLimiter::new(0.0);
            let mut resampler = ClockDriftResampler::new();
            let mut resampled_out = [0.0f32; SUBFRAME_STEREO_SAMPLES * 2];
            let mic_fifo = BurstDecouplerRing::new();
            let mut opus_decoder: Option<OpusStreamDecoder> = None;
            let mut opus_stream_active = false;
            let peak = AtomicU64::new(0);
            let chirp = AtomicU64::new(0);

            for step in 0..(2 * span as usize) {
                let st = push_one_subframe(
                    &mut next_seq,
                    latest_seq,
                    PhoneRxRoutingMode::PlayOnPcSpeakers,
                    &mut sequencer,
                    &mut mic_gate,
                    MicPickupMode::Auto,
                    MIC_GATE_THRESHOLD_DEFAULT_DB,
                    MIC_INPUT_GAIN_DEFAULT_DB,
                    &mut voice_processor,
                    false,
                    false,
                    false,
                    &mut bleed_ducker,
                    false,
                    &mut limiter,
                    &mut resampler,
                    &mut resampled_out,
                    &mic_fifo,
                    &mut opus_decoder,
                    &mut opus_ring,
                    &mut opus_stream_active,
                    &peak,
                    &chirp,
                );
                let expected_status = if step < span as usize {
                    STATUS_PRIMARY_LOSSLESS
                } else {
                    STATUS_HEALED_BY_FEC
                };
                assert_eq!(
                    st, expected_status,
                    "span={span} step={step}: unexpected status"
                );
                assert!(
                    opus_stream_active && opus_decoder.is_some(),
                    "span={span} step={step}: continuation slot must not reset opus_decoder"
                );
            }
            assert_eq!(next_seq, base_seq.wrapping_add((2 * span) as u16));
        }
    }

    #[test]
    fn test_w1a_heal_packet_fec_decodes_stateless_lpc_red() {
        use audioshare_protocol::lpc_lossless::{encode_lpc_red_subframe, MAX_LPC_RED_BYTES};

        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = i as f32 / SAMPLE_RATE as f32;
            let v = ((t * 660.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        let mut red = [0u8; MAX_LPC_RED_BYTES];
        let red_len = encode_lpc_red_subframe(&pcm, None, 340, &mut red).expect("lpc-red");

        let mut sequencer = ZeroJitterSequencer::new();
        heal_packet_fec(50, 48, &red[..red_len], &red[..red_len], &sequencer);
        for seq in [48u16, 49u16] {
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert_eq!(sequencer.pop_next(seq, &mut out), STATUS_HEALED_BY_FEC);
            let peak = out.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
            assert!(peak > 0.1, "LPC-RED healed slot {seq} must be audible");
        }
    }

    #[test]
    fn test_w1a_heal_opus_red_rejects_delta_near_i16_max_without_overflow() {
        use audioshare_protocol::opus_codec::{
            pack_opus_red_blob, OpusFrameSize, OpusStreamEncoder, MAX_OPUS_NATIVE_FRAME_BYTES,
            MAX_OPUS_RED_BYTES, OPUS_FRAME_10MS_STEREO_SAMPLES,
        };

        let next_seq: u16 = 100;
        let sequencer = ZeroJitterSequencer::new();
        let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
        let mut encoder = OpusStreamEncoder::new(160).expect("opus encoder");
        let pcm = [0.1f32; OPUS_FRAME_10MS_STEREO_SAMPLES];

        for frame_size in [OpusFrameSize::Ms2_5, OpusFrameSize::Ms5, OpusFrameSize::Ms10] {
            let mut encoded = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
            let enc_len = encoder
                .encode_frame_f32(&pcm[..frame_size.stereo_samples()], frame_size, 160, &mut encoded)
                .expect("encode opus frame");
            let payload = &encoded[..enc_len];
            assert_eq!(opus_tagged_subframe_span(payload), frame_size.subframe_count());

            for delta in (i16::MAX - 3)..=i16::MAX {
                let red_seq = next_seq.wrapping_add(delta as u16);
                let mut red_blob = [0u8; MAX_OPUS_RED_BYTES];
                let red_len = pack_opus_red_blob(red_seq, &[payload], &mut red_blob)
                    .expect("pack opus RED");
                heal_opus_red_slots(&red_blob[..red_len], next_seq, &sequencer, &mut opus_ring);
            }
        }
        assert!(
            opus_ring.iter().all(|slot| slot.seq.is_none()),
            "out-of-window RED payloads near i16::MAX must never populate opus_ring"
        );
    }

    #[test]
    fn test_bug02_await_sink_ready_detaches_blocked_handle_on_timeout() {
        let (_tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let running = Arc::new(AtomicBool::new(true));
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let gate_t = Arc::clone(&gate);

        // Simulate a hung `open_sink()` that ignores `running` until externally released.
        let handle = std::thread::spawn(move || {
            let (lock, cv) = &*gate_t;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
        });

        let started = Instant::now();
        let res = await_sink_ready_or_abort(
            &rx,
            &running,
            handle,
            Duration::from_millis(40),
            "Locked WASAPI Device",
        );
        let elapsed = started.elapsed();

        // Release the simulated blocked worker so no thread lingers after the test.
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        let err = res.expect_err("timeout must return Err instead of blocking forever");
        assert!(err.contains("Timed out opening output device 'Locked WASAPI Device'"));
        assert!(!running.load(Ordering::Acquire));
        assert!(
            elapsed < Duration::from_millis(500),
            "timeout must return promptly without waiting on handle.join(); took {:?}",
            elapsed
        );
    }

    #[test]
    fn test_bug03_feedback_window_resets_across_idle_standby_and_fresh_init() {
        let t0 = Instant::now();
        let mut win = PcFeedbackWindow::new(t0);

        // Simulate 1.5 s disconnect window accumulating ~200 missing subframes.
        for _ in 0..200 {
            win.record_status(0);
        }
        // Entering 1.5 s idle standby resets stale counters and restarts the 500 ms window.
        let t_idle = t0 + Duration::from_millis(1_500);
        win.reset(t_idle);

        // Fresh Party Host connects 10 seconds later on a clean 0%-loss link.
        let t_reconnect = t_idle + Duration::from_secs(10);
        win.reset(t_reconnect);

        // Packet #1 must NOT immediately fire a 1000‰ feedback packet.
        assert_eq!(win.take_if_due(t_reconnect + Duration::from_millis(10)), None);

        // After 500 ms of clean primary frames, feedback reports 0‰ loss.
        for _ in 0..200 {
            win.record_status(STATUS_PRIMARY_LOSSLESS);
        }
        assert_eq!(
            win.take_if_due(t_reconnect + Duration::from_millis(500)),
            Some(0)
        );
    }

    #[test]
    fn test_bug04_group_sync_pad_subtracts_existing_fifo_on_prebuffer_reentry() {
        // Cold start: target = 64 sf (160 ms), buf = 8 sf, FIFO empty -> pad 56 sf.
        assert_eq!(group_sync_pad_subframes(64, 8, 0), 56);

        // Prebuffer re-entry after brief DTX/rebase when FIFO still holds 56 sf:
        // must NOT stack a second 56 sf of silence (total already 8 + 56 = 64).
        assert_eq!(group_sync_pad_subframes(64, 8, 56), 0);

        // Partial FIFO drain (30 sf remaining): pad only the 26 sf shortfall.
        assert_eq!(group_sync_pad_subframes(64, 8, 30), 26);

        // Overfilled FIFO (70 sf remaining): clamp safely to 0.
        assert_eq!(group_sync_pad_subframes(64, 8, 70), 0);
    }

    #[test]
    fn test_inv10_group_sync_pad_subframes_no_i16_overflow() {
        // Exact INV-10 counterexample: buf_depth + fifo_now_sf = 40_000 overflows i16.
        assert_eq!(group_sync_pad_subframes(64, 20_000, 20_000), 0);
        // Subtraction overflow boundary: -100 - 32767 = -32867 < i16::MIN.
        assert_eq!(group_sync_pad_subframes(-100, i16::MAX, 0), 0);
        // Extremes across the full i16 domain.
        assert_eq!(group_sync_pad_subframes(i16::MAX, i16::MIN, i16::MIN), 98_303);
        assert_eq!(group_sync_pad_subframes(i16::MIN, i16::MAX, i16::MAX), 0);
        assert_eq!(group_sync_pad_subframes(0, i16::MIN, i16::MIN), 65_536);
        assert_eq!(group_sync_pad_subframes(0, i16::MAX, i16::MAX), 0);
        // Normal operating values remain identical.
        assert_eq!(group_sync_pad_subframes(64, 8, 0), 56);
        assert_eq!(group_sync_pad_subframes(64, 8, 30), 26);
        assert_eq!(group_sync_pad_subframes(64, 8, 56), 0);
        assert_eq!(group_sync_pad_subframes(64, 8, 70), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_bug05_find_stale_phone_mic_modules_is_idempotent_and_scoped() {
        let pactl_modules = "536870910	module-null-sink	sink_name=AudioShare_Ultra sink_properties=device.description=AudioShare_Wireless_Speaker
536870911	module-null-sink	sink_name=AudioShare_Phone_Mic_Sink sink_properties=device.description=AudioShare_Phone_Sink
536870912	module-remap-source	master=AudioShare_Phone_Mic_Sink.monitor source_name=AudioShare_Phone_Mic source_properties=device.description=AudioShare_Phone_Microphone
536870913	module-null-sink	sink_name=Unrelated_Sink
";
        let (remaps, sinks) = find_stale_phone_mic_module_ids(pactl_modules);
        assert_eq!(remaps, vec!["536870912".to_string()]);
        assert_eq!(sinks, vec!["536870911".to_string()]);

        let short_sinks = "42	AudioShare_Phone_Mic_Sink	PipeWire	float32le 2ch 48000Hz	IDLE
";
        assert!(pactl_short_output_contains_name(
            short_sinks,
            "AudioShare_Phone_Mic_Sink"
        ));
        assert!(!pactl_short_output_contains_name(
            short_sinks,
            "AudioShare_Phone_Mic_Sink.2"
        ));
    }

    #[test]
    fn test_w1_rnnoise_and_ptt_disabled_is_bit_exact_zero_latency_passthrough() {
        let mut proc = PhoneMicVoiceProcessor::new();
        let mut stereo = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (i, s) in stereo.iter_mut().enumerate() {
            *s = ((i as f32 * 0.137).sin()) * 0.75;
        }
        let expected = stereo;
        proc.process_stereo_in_place(&mut stereo, false, false, false);
        for (a, b) in stereo.iter().zip(expected.iter()) {
            assert_eq!(a.to_bits(), b.to_bits(), "disabled stereo must be bit-identical");
        }

        let mut mono = [0.0f32; SUBFRAME_FRAMES];
        for (i, s) in mono.iter_mut().enumerate() {
            *s = ((i as f32 * 0.211).cos()) * 0.5;
        }
        let expected_mono = mono;
        proc.process_mono_in_place(&mut mono, false, false, false);
        for (a, b) in mono.iter().zip(expected_mono.iter()) {
            assert_eq!(a.to_bits(), b.to_bits(), "disabled mono must be bit-identical");
        }
        assert_eq!(proc.ptt_gain(), 1.0);
    }

    #[test]
    fn test_w1_rnnoise_attenuates_broadband_noise_and_preserves_voice_band_tone() {
        let mut proc = PhoneMicVoiceProcessor::new();
        // Deterministic LCG stationary broadband noise at ~-39 dBFS (typical mic room/fan floor).
        let mut rng = 0x1234_5678u32;
        let mut next_noise = || -> f32 {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let u = ((rng >> 8) as f32) * (1.0 / 16_777_216.0);
            (u * 2.0 - 1.0) * 0.02
        };

        let mut in_sq = 0.0f64;
        let mut out_sq = 0.0f64;
        let mut counted = 0usize;
        // 240 subframes = 600 ms (60 RNNoise frames of 10 ms) so RNNoise's GRU
        // noise-floor tracker converges past fricative-like transients; measure
        // the steady-state tail (last 200 ms).
        for sf in 0..240 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for ch in frame.as_chunks_mut::<2>().0 {
                let n = next_noise();
                ch[0] = n;
                ch[1] = n;
            }
            let raw = frame;
            proc.process_stereo_in_place(&mut frame, true, false, false);
            for &s in &frame {
                assert!(s.is_finite() && (-1.0..=1.0).contains(&s));
            }
            if sf >= 160 {
                for (&r, &o) in raw.iter().zip(frame.iter()) {
                    in_sq += f64::from(r) * f64::from(r);
                    out_sq += f64::from(o) * f64::from(o);
                    counted += 1;
                }
            }
        }
        let in_rms = (in_sq / counted as f64).sqrt();
        let out_rms = (out_sq / counted as f64).sqrt();
        assert!(
            out_rms < in_rms * 0.5,
            "RNNoise must meaningfully attenuate stationary broadband noise: in_rms={in_rms:.5}, out_rms={out_rms:.5}, vad={:.3}",
            proc.last_vad_prob()
        );

        // Toggle off -> on resets state cleanly, then feed a clean 1 kHz voice-band
        // tone and verify output remains finite, clamped, and clearly preserved.
        let mut dummy = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        proc.process_stereo_in_place(&mut dummy, false, false, false);

        let mut tone_out_sq = 0.0f64;
        let mut tone_count = 0usize;
        let mut sample_idx = 0usize;
        for sf in 0..80 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for ch in frame.as_chunks_mut::<2>().0 {
                let phase = 2.0 * core::f32::consts::PI * 1000.0 * (sample_idx as f32)
                    / SAMPLE_RATE as f32;
                let v = phase.sin() * 0.35;
                ch[0] = v;
                ch[1] = v;
                sample_idx += 1;
            }
            proc.process_stereo_in_place(&mut frame, true, false, false);
            for &s in &frame {
                assert!(s.is_finite() && (-1.0..=1.0).contains(&s));
            }
            if sf >= 20 {
                for &o in &frame {
                    tone_out_sq += f64::from(o) * f64::from(o);
                    tone_count += 1;
                }
            }
        }
        let tone_rms = (tone_out_sq / tone_count as f64).sqrt();
        assert!(
            tone_rms > 0.12,
            "1 kHz voice-band tone should be preserved after RNNoise: tone_rms={tone_rms:.5}, vad={:.3}",
            proc.last_vad_prob()
        );
    }

    #[test]
    fn test_w1_ptt_gate_ramps_smoothly_to_exact_silence_and_back_to_unity() {
        let mut proc = PhoneMicVoiceProcessor::new();

        // Constant DC 0.8 input makes envelope discontinuities directly measurable.
        // 4 subframes = 480 frames = 10 ms (> 5 ms / 240-frame ramp).
        let mut close_l = Vec::new();
        for _ in 0..4 {
            let mut frame = [0.8f32; SUBFRAME_STEREO_SAMPLES];
            proc.process_stereo_in_place(&mut frame, false, true, false);
            for ch in frame.as_chunks::<2>().0 {
                assert_eq!(ch[0].to_bits(), ch[1].to_bits());
                close_l.push(ch[0]);
            }
        }
        // Max single-sample step during half-cosine ramp on 0.8 amplitude:
        // 0.8 * (pi / 2) / 240 ~= 0.00524 -> bounded well below 0.01.
        for w in close_l.windows(2) {
            let delta = (w[1] - w[0]).abs();
            assert!(
                delta < 0.01,
                "PTT close ramp must be click-free, got step {delta:.6} ({} -> {})",
                w[0],
                w[1]
            );
        }
        // After 240 frames, output must be exact +0.0.
        for &s in &close_l[PTT_RAMP_FRAMES as usize..] {
            assert_eq!(s.to_bits(), 0.0f32.to_bits(), "closed PTT must emit exact 0.0");
        }
        assert_eq!(proc.ptt_gain(), 0.0);

        // Now press PTT (active = true) and verify smooth ramp back to exact unity.
        let mut open_l = Vec::new();
        for _ in 0..4 {
            let mut frame = [0.8f32; SUBFRAME_STEREO_SAMPLES];
            proc.process_stereo_in_place(&mut frame, false, true, true);
            for ch in frame.as_chunks::<2>().0 {
                assert_eq!(ch[0].to_bits(), ch[1].to_bits());
                open_l.push(ch[0]);
            }
        }
        // Boundary from last closed sample (0.0) into first open sample must also be smooth.
        assert!(open_l[0].abs() < 0.01);
        for w in open_l.windows(2) {
            let delta = (w[1] - w[0]).abs();
            assert!(
                delta < 0.01,
                "PTT open ramp must be click-free, got step {delta:.6} ({} -> {})",
                w[0],
                w[1]
            );
        }
        for &s in &open_l[PTT_RAMP_FRAMES as usize..] {
            assert_eq!(s.to_bits(), 0.8f32.to_bits(), "open PTT must return to unity gain");
        }
        assert_eq!(proc.ptt_gain(), 1.0);
    }

    #[test]
    fn test_w1_non_finite_samples_sanitized_without_poisoning_rnnoise_or_ptt() {
        let mut proc = PhoneMicVoiceProcessor::new();

        // Feed NaN, +Inf, -Inf while both RNNoise and PTT (closing then opening) are active.
        for sf in 0..12 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for (i, s) in frame.iter_mut().enumerate() {
                *s = match i % 4 {
                    0 => f32::NAN,
                    1 => f32::INFINITY,
                    2 => f32::NEG_INFINITY,
                    _ => 0.25,
                };
            }
            let ptt_active = sf >= 6;
            proc.process_stereo_in_place(&mut frame, true, true, ptt_active);
            for &s in &frame {
                assert!(
                    s.is_finite() && (-1.0..=1.0).contains(&s),
                    "non-finite output detected at sf={sf}: {s}"
                );
            }
        }

        // Subsequent clean frames must remain finite and valid (neither RNNoise
        // nor PTT state was poisoned).
        for sf in 0..12 {
            let mut frame = [0.2f32; SUBFRAME_STEREO_SAMPLES];
            proc.process_stereo_in_place(&mut frame, true, true, true);
            for &s in &frame {
                assert!(
                    s.is_finite() && (-1.0..=1.0).contains(&s),
                    "post-recovery output poisoned at sf={sf}: {s}"
                );
            }
        }
        assert_eq!(proc.ptt_gain(), 1.0);
    }

    #[test]
    fn test_p5_host_01_sink_failure_immediately_clears_pull_sink_active_during_backoff() {
        let mut sink_reopen = SinkReopenState::default();
        let t0 = Instant::now();
        // Simulate a prior reopen attempt so the 500 ms backoff window is active.
        sink_reopen.record_attempt(t0, true);
        let mut pull_sink_active = true;

        let during_backoff = t0 + Duration::from_millis(100);
        on_sink_failure(&mut sink_reopen, &mut pull_sink_active);

        assert!(
            !sink_reopen.due(during_backoff),
            "reopen must still be inside the 500 ms backoff window"
        );
        assert!(
            !pull_sink_active,
            "pull_sink_active must clear immediately on failure even while backoff suppresses reopen"
        );
        assert!(
            sink_reopen.due(t0 + Duration::from_millis(500)),
            "reopen must become due once the 500 ms backoff elapses"
        );
    }

    #[test]
    fn test_p5_host_02_resampler_reset_on_sink_reopen_clears_ratio_and_filter_history() {
        let mut resampler = ClockDriftResampler::new();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES * 2];

        // Push non-zero signal and drive the clock controller past 2 full 200-tick windows.
        let loud = [0.75f32; SUBFRAME_STEREO_SAMPLES];
        for _ in 0..400 {
            let _ = resampler.process(&loud, &mut out);
            resampler.update_clock_loop(24.0, 4.0);
        }
        assert!(
            (resampler.ratio - 1.0).abs() > 1e-5,
            "expected clock controller ratio to drift away from 1.0 before reopen, got {}",
            resampler.ratio
        );

        reset_resampler_on_sink_reopen(&mut resampler);
        assert!(
            (resampler.ratio - 1.0).abs() < 1e-12,
            "reopen reset must restore resampler ratio to 1.0, got {}",
            resampler.ratio
        );

        // Feeding silence immediately after reopen must emit zero pre-reopen filter energy.
        let silence = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let written = resampler.process(&silence, &mut out);
        assert!(written > 0);
        let max_energy = out[..written]
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert_eq!(
            max_energy, 0.0,
            "filter history must emit zero pre-reopen energy after reset, got {max_energy}"
        );
    }

    #[test]
    fn test_p5_host_04_reset_denoiser_clears_pre_reset_audio_tail() {
        let mut proc = PhoneMicVoiceProcessor::new();

        // Feed > 1 full RNNoise frame (480 stereo frames = 4 subframes of 120 frames)
        // of loud speech-like sine audio so internal RNNoise I/O ring buffers and
        // recurrent state hold non-zero energy.
        for sf in 0..8 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for f in 0..SUBFRAME_FRAMES {
                let t = (sf * SUBFRAME_FRAMES + f) as f32 / SAMPLE_RATE as f32;
                let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.8;
                frame[f * 2] = s;
                frame[f * 2 + 1] = s;
            }
            proc.process_stereo_in_place(&mut frame, true, false, false);
        }

        // Reset denoiser (as done on SilenceHeartbeat / stream-rebase).
        proc.reset_denoiser();

        // Next silent subframes processed with RNNoise enabled must emit zero
        // leaked pre-reset audio tail.
        for sf in 0..5 {
            let mut silence = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            proc.process_stereo_in_place(&mut silence, true, false, false);
            let peak = silence.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
            assert!(
                peak < 1e-5,
                "leaked pre-reset RNNoise tail at subframe {sf}: peak={peak}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_p5_host_05_linux_virtual_mic_setup_guard_cleans_up_on_drop_and_skips_when_disarmed() {
        use std::cell::RefCell;

        let cleaned = RefCell::new(Vec::new());
        {
            let _guard = LinuxVirtualMicSetupGuard::new(
                Some("alsa_input.usb-mic".into()),
                Some("42".into()),
                Some("41".into()),
                |prev, src_mod, sink_mod| {
                    cleaned.borrow_mut().push((prev, src_mod, sink_mod));
                },
            );
            // Drop without disarming (simulates early `?` on spawn or sink-ready error).
        }
        assert_eq!(
            cleaned.borrow().as_slice(),
            &[(
                Some("alsa_input.usb-mic".to_string()),
                Some("42".to_string()),
                Some("41".to_string()),
            )],
            "dropping armed guard must invoke cleanup with exact module IDs and previous source"
        );

        let disarmed_cleaned = RefCell::new(false);
        let (sink_id, src_id, prev_src) = {
            let guard = LinuxVirtualMicSetupGuard::new(
                Some("alsa_input.usb-mic".into()),
                Some("42".into()),
                Some("41".into()),
                |_, _, _| {
                    *disarmed_cleaned.borrow_mut() = true;
                },
            );
            guard.disarm()
        };
        assert!(
            !*disarmed_cleaned.borrow(),
            "disarmed guard must not run cleanup on drop"
        );
        assert_eq!(sink_id.as_deref(), Some("41"));
        assert_eq!(src_id.as_deref(), Some("42"));
        assert_eq!(prev_src.as_deref(), Some("alsa_input.usb-mic"));
    }

    #[test]
    fn replay_window_accepts_normal_and_ooo_and_rejects_duplicates_and_old() {
        let mut rw = ReplayWindow::default();
        assert!(rw.check_and_record(10));
        assert!(rw.check_and_record(11));
        assert!(rw.check_and_record(15));
        // Out-of-order within 64-packet window accepted once.
        assert!(rw.check_and_record(13));
        assert!(rw.check_and_record(12));
        // Exact duplicates rejected.
        assert!(!rw.check_and_record(15));
        assert!(!rw.check_and_record(13));
        assert!(!rw.check_and_record(10));

        // Boundary: max_seq = 100 -> delta = -63 (seq 37) accepted, delta = -64 (seq 36) rejected.
        assert!(rw.check_and_record(100));
        assert!(rw.check_and_record(37));
        assert!(!rw.check_and_record(37)); // duplicate at boundary
        assert!(!rw.check_and_record(36)); // too old (delta = -64)
    }

    #[test]
    fn replay_window_handles_u16_wrap_around() {
        let mut rw = ReplayWindow::default();
        assert!(rw.check_and_record(65530));
        assert!(rw.check_and_record(65535));
        assert!(rw.check_and_record(0));
        assert!(rw.check_and_record(5));
        // Out-of-order across wrap-around boundary accepted once.
        assert!(rw.check_and_record(65532));
        assert!(rw.check_and_record(3));
        // Replays across wrap-around rejected.
        assert!(!rw.check_and_record(65532));
        assert!(!rw.check_and_record(65530));
        assert!(!rw.check_and_record(5));
    }

    #[test]
    fn replay_window_silence_heartbeat_allows_repeat_only_in_dtx_and_rejects_older() {
        let mut rw = ReplayWindow::default();
        assert!(rw.check_and_record(100));
        // Strictly older heartbeat rejected whether active or in DTX silence.
        assert!(!rw.check_and_record_heartbeat(99, false));
        assert!(!rw.check_and_record_heartbeat(99, true));
        // Same seq heartbeat rejected while active audio, accepted as keepalive when already dtx_silent.
        assert!(!rw.check_and_record_heartbeat(100, false));
        assert!(rw.check_and_record_heartbeat(100, true));
        // Newer heartbeat advances high-water mark so previous seq becomes stale.
        assert!(rw.check_and_record_heartbeat(104, false));
        assert!(!rw.check_and_record_heartbeat(100, true));
        assert!(rw.check_and_record_heartbeat(104, true));
    }

    #[test]
    fn replay_window_resets_on_idle_standby_and_accepts_seq_zero() {
        let mut rw = ReplayWindow::default();
        assert!(rw.check_and_record(1000));
        // Before idle standby reset, seq=0 is far behind the high-water mark and rejected.
        assert!(!rw.check_and_record(0));
        reset_replay_window_on_idle_standby(&mut rw);
        // After idle standby reset, a restarted phone stream at seq=0 is accepted immediately.
        assert!(rw.check_and_record(0));
        assert!(rw.check_and_record(1));
        assert!(!rw.check_and_record(0));
    }

    #[test]
    fn test_rnnoise_post_gate_preserves_quiet_far_speech_vs_legacy_pre_gate() {
        // Simulate a quiet room followed by -52 dBFS (0.0025) 300 Hz speech.
        // New pipeline: HPF -> RNNoise -> post-RNNoise Auto gate + AGC.
        // Legacy pipeline: -45 dBFS gate BEFORE RNNoise.
        let mut new_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
        let mut new_vp = PhoneMicVoiceProcessor::new();
        let mut old_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
        let mut old_vp = PhoneMicVoiceProcessor::new();

        // Warm up quiet room floor for 1.2s (480 x 2.5ms subframes).
        let mut quiet = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for _ in 0..480 {
            quiet.fill(0.0);
            new_gate.process_highpass_only(&mut quiet);
            new_vp.process_stereo_in_place(&mut quiet, true, false, false);
            new_gate.process_gate_and_agc(
                &mut quiet,
                MicPickupMode::Auto,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                Some(new_vp.last_vad_prob()),
            );
        }

        let phase_inc = std::f32::consts::TAU * 300.0 / 48_000.0;
        let mut phase = 0.0f32;
        let mut new_energy = 0.0f64;
        let mut old_energy = 0.0f64;
        for step in 0..200 {
            let mut new_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut old_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for frame in 0..SUBFRAME_FRAMES {
                let v = 0.0025 * phase.sin();
                phase += phase_inc;
                new_buf[frame * 2] = v;
                new_buf[frame * 2 + 1] = v;
                old_buf[frame * 2] = v;
                old_buf[frame * 2 + 1] = v;
            }

            // New order: HPF -> RNNoise -> post-RNNoise adaptive gate + AGC
            new_gate.process_highpass_only(&mut new_buf);
            new_vp.process_stereo_in_place(&mut new_buf, true, false, false);
            new_gate.process_gate_and_agc(
                &mut new_buf,
                MicPickupMode::Auto,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                Some(new_vp.last_vad_prob()),
            );

            // Legacy order: fixed -45 dBFS gate BEFORE RNNoise
            old_gate.process_in_place(&mut old_buf);
            old_vp.process_stereo_in_place(&mut old_buf, true, false, false);

            if step >= 80 {
                new_energy += new_buf.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>();
                old_energy += old_buf.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>();
            }
        }
        assert!(
            new_energy > old_energy * 5.0 && new_energy > 1e-4,
            "post-RNNoise Auto gate should preserve quiet -52 dBFS speech far better than legacy -45 dBFS pre-gate (new={new_energy:.6}, old={old_energy:.6})"
        );
    }

    #[test]
    fn test_mic_pickup_mode_and_threshold_constants() {
        assert_eq!(MicPickupMode::from_u8(0), MicPickupMode::Auto);
        assert_eq!(MicPickupMode::from_u8(1), MicPickupMode::Close);
        assert_eq!(MicPickupMode::from_u8(2), MicPickupMode::Far);
        assert_eq!(MicPickupMode::from_u8(3), MicPickupMode::Raw);
        assert_eq!(MicPickupMode::from_u8(99), MicPickupMode::Auto);
        assert_eq!(MIC_GATE_THRESHOLD_MIN_DB, -65);
        assert_eq!(MIC_GATE_THRESHOLD_MAX_DB, -30);
        assert_eq!(MIC_GATE_THRESHOLD_DEFAULT_DB, -45);
        assert_eq!(MIC_INPUT_GAIN_MIN_DB, 0);
        assert_eq!(MIC_INPUT_GAIN_MAX_DB, 24);
        assert_eq!(MIC_INPUT_GAIN_DEFAULT_DB, 0);
    }

    #[test]
    fn test_pre_rnnoise_input_boost_parity_preservation_and_limiter() {
        // 1. 0 dB boost is bit-exact parity with the unboosted HPF -> RNNoise -> Gate chain.
        let run_chain = |gain_db: i8, amp: f32, frames_total: usize| -> (f64, f32, f32) {
            let mut gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
            let mut vp = PhoneMicVoiceProcessor::new();
            let mut limiter = TruePeakLimiter::new(6.0);
            let mut energy = 0.0f64;
            let mut peak = 0.0f32;
            let mut max_vad = 0.0f32;
            let mut phase = 0.0f32;
            let mut sample_idx = 0usize;
            while sample_idx < frames_total {
                let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for i in 0..SUBFRAME_FRAMES {
                    let t = (sample_idx + i) as f32 / 48_000.0;
                    // Multi-harmonic speech-like waveform with 5 Hz syllable modulation.
                    let env = 0.55 + 0.45 * (2.0 * std::f32::consts::PI * 5.0 * t).sin();
                    let s = amp
                        * env
                        * (0.55 * phase.sin()
                            + 0.25 * (phase * 2.0).sin()
                            + 0.12 * (phase * 3.0).sin()
                            + 0.08 * (phase * 5.0).sin());
                    phase += 2.0 * std::f32::consts::PI * 165.0 / 48_000.0;
                    frame[i * 2] = s;
                    frame[i * 2 + 1] = s;
                }
                gate.process_highpass_only(&mut frame);
                apply_mic_input_gain_in_place(&mut frame, gain_db);
                vp.process_stereo_in_place(&mut frame, true, false, false);
                let vad = vp.last_vad_prob();
                if vad > max_vad {
                    max_vad = vad;
                }
                gate.process_gate_and_agc(
                    &mut frame,
                    MicPickupMode::Auto,
                    MIC_GATE_THRESHOLD_DEFAULT_DB,
                    Some(vad),
                );
                limiter.process_in_place(&mut frame);
                if sample_idx >= 48_000 / 5 {
                    for &s in &frame {
                        energy += (s as f64) * (s as f64);
                        if s.abs() > peak {
                            peak = s.abs();
                        }
                    }
                }
                sample_idx += SUBFRAME_FRAMES;
            }
            (energy, peak, max_vad)
        };

        // -42 dBFS quiet speech (~0.008 linear peak/RMS scale)
        let quiet_amp = 10.0f32.powf(-42.0 / 20.0);
        let (e0, p0, _vad0) = run_chain(0, quiet_amp, 48_000);
        let (e_neg, p_neg, _vad_neg) = run_chain(-6, quiet_amp, 48_000);
        assert_eq!(e0.to_bits(), e_neg.to_bits());
        assert_eq!(p0.to_bits(), p_neg.to_bits());

        let (e18, _p18, vad18) = run_chain(18, quiet_amp, 48_000);
        assert!(
            e18 > e0 * 10.0,
            "pre-RNNoise +18 dB boost must substantially lift quiet -42 dBFS speech (e18={e18:.6}, e0={e0:.6}, vad18={vad18:.3})"
        );

        // 2. Sudden loud transient with +24 dB boost stays safely limited (<= 1.0).
        let (_e_hot, p_hot, _vad_hot) = run_chain(24, 0.85, 24_000);
        assert!(
            p_hot.is_finite() && p_hot <= 1.0,
            "TruePeakLimiter(6.0) must keep boosted loud transients unclipped (peak={p_hot:.4})"
        );
    }

    #[test]
    fn test_pre_rnnoise_soft_limit_prevents_brickwall_clipping() {
        // 1. Bit-exact identity for quiet/normal signals |s| <= 0.75 (including -0.0).
        let quiet = [-0.0f32, 0.0, 0.25, -0.5, 0.75, -0.75];
        let mut buf = quiet;
        soft_limit_pre_rnnoise_in_place(&mut buf);
        for (a, b) in buf.iter().zip(quiet.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }

        // 2. Hot boosted speech (amp = 0.25 at +24 dB) is smoothly soft-limited below 0.99
        //    with zero flat-top brickwall saturation at ±1.0.
        let mut smoother = MicInputGainSmoother::new();
        let mut peak_pre_rnnoise = 0.0f32;
        let mut brickwall_hits = 0usize;
        let mut phase = 0.0f32;
        for sf in 0..40usize {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let t = (sf * SUBFRAME_FRAMES + i) as f32 / 48_000.0;
                let env = 0.65 + 0.35 * (2.0 * core::f32::consts::PI * 5.0 * t).sin();
                let s = 0.25
                    * env
                    * (0.60 * phase.sin() + 0.25 * (phase * 2.0).sin() + 0.15 * (phase * 3.0).sin());
                phase += 2.0 * core::f32::consts::PI * 180.0 / 48_000.0;
                frame[i * 2] = s;
                frame[i * 2 + 1] = s;
            }
            smoother.apply_in_place(&mut frame, 24);
            soft_limit_pre_rnnoise_in_place(&mut frame);
            for &s in &frame {
                assert!(s.is_finite());
                if s.abs() > peak_pre_rnnoise {
                    peak_pre_rnnoise = s.abs();
                }
                if s.abs() >= 0.9999 {
                    brickwall_hits += 1;
                }
            }
        }
        assert!(
            peak_pre_rnnoise > 0.75 && peak_pre_rnnoise <= 0.99,
            "pre-RNNoise soft-limited peak must be in (0.75, 0.99], got {peak_pre_rnnoise:.5}"
        );
        assert_eq!(
            brickwall_hits, 0,
            "hot +24 dB boosted speech must not brickwall-clip at ±1.0"
        );

        // 3. End-to-end through push_one_subframe with RNNoise ON at +24 dB:
        //    output stays finite and strictly free of flat-top ±1.0 clipping.
        let mut seq = ZeroJitterSequencer::new();
        let mut mic_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
        let mut vp = PhoneMicVoiceProcessor::new();
        let mut ducker = SpeakerBleedDucker::new(audioshare_protocol::SAMPLE_RATE as f32);
        let mut limiter = TruePeakLimiter::new(6.0);
        let mut resampler = ClockDriftResampler::new();
        let mut resampled_out = [0.0f32; SUBFRAME_STEREO_SAMPLES * 2];
        let mic_fifo = BurstDecouplerRing::new();
        let mut opus_decoder = None;
        let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
        let mut opus_stream_active = false;
        let peak = AtomicU64::new(0);
        let chirp = AtomicU64::new(0);
        let mut next_seq = 0u16;
        let mut rng = 1u32;
        let mut e2e_brickwall_hits = 0usize;
        phase = 0.0;
        for sf in 0..40u16 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let s = 0.25 * phase.sin();
                phase += 2.0 * core::f32::consts::PI * 220.0 / 48_000.0;
                frame[i * 2] = s;
                frame[i * 2 + 1] = s;
            }
            seq.push_primary(sf, &frame);
            mic_fifo.clear_when_quiescent();
            push_one_subframe(
                &mut next_seq,
                sf,
                PhoneRxRoutingMode::VirtualMicForCalls,
                &mut seq,
                &mut mic_gate,
                MicPickupMode::Raw,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                24,
                &mut vp,
                true,
                false,
                false,
                &mut ducker,
                false,
                &mut limiter,
                &mut resampler,
                &mut resampled_out,
                &mic_fifo,
                &mut opus_decoder,
                &mut opus_ring,
                &mut opus_stream_active,
                &peak,
                &chirp,
            );
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            if mic_fifo.pop_exact_or_dither(&mut out, &mut rng) {
                for &s in &out {
                    assert!(s.is_finite());
                    if s.abs() >= 0.9999 {
                        e2e_brickwall_hits += 1;
                    }
                }
            }
        }
        assert_eq!(e2e_brickwall_hits, 0);
    }

    #[test]
    fn test_push_one_subframe_input_boost_step_no_click() {
        let make_sine = |start_frame: usize| -> [f32; SUBFRAME_STEREO_SAMPLES] {
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let phase =
                    2.0 * core::f32::consts::PI * 440.0 * ((start_frame + i) as f32) / 48_000.0;
                let s = 0.05 * phase.sin();
                out[i * 2] = s;
                out[i * 2 + 1] = s;
            }
            out
        };

        // Baseline unsmoothed jump at subframe boundary for comparison.
        let sf0_raw = make_sine(0);
        let mut sf1_raw = make_sine(SUBFRAME_FRAMES);
        apply_mic_input_gain_in_place(&mut sf1_raw, 18);
        let unsmoothed_delta = (sf1_raw[0] - sf0_raw[(SUBFRAME_FRAMES - 1) * 2]).abs();

        // Run through push_one_subframe (Raw mode, RNNoise off) stepping 0 dB -> +18 dB.
        let mut seq = ZeroJitterSequencer::new();
        let mut mic_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
        let mut vp = PhoneMicVoiceProcessor::new();
        let mut ducker = SpeakerBleedDucker::new(audioshare_protocol::SAMPLE_RATE as f32);
        let mut limiter = TruePeakLimiter::new(6.0);
        let mut resampler = ClockDriftResampler::new();
        let mut resampled_out = [0.0f32; SUBFRAME_STEREO_SAMPLES * 2];
        let mic_fifo = BurstDecouplerRing::new();
        let mut opus_decoder = None;
        let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
        let mut opus_stream_active = false;
        let peak = AtomicU64::new(0);
        let chirp = AtomicU64::new(0);
        let mut next_seq = 0u16;
        let mut rng = 1u32;

        let mut prev_tail = 0.0f32;
        let mut smoothed_boundary_delta = 0.0f32;
        for sf in 0..8u16 {
            let tone = make_sine(sf as usize * SUBFRAME_FRAMES);
            let boost_db = if sf < 4 { 0 } else { 18 };
            seq.push_primary(sf, &tone);
            mic_fifo.clear_when_quiescent();
            push_one_subframe(
                &mut next_seq,
                sf,
                PhoneRxRoutingMode::VirtualMicForCalls,
                &mut seq,
                &mut mic_gate,
                MicPickupMode::Raw,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                boost_db,
                &mut vp,
                false,
                false,
                false,
                &mut ducker,
                false,
                &mut limiter,
                &mut resampler,
                &mut resampled_out,
                &mic_fifo,
                &mut opus_decoder,
                &mut opus_ring,
                &mut opus_stream_active,
                &peak,
                &chirp,
            );
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(mic_fifo.pop_exact_or_dither(&mut out, &mut rng));
            if sf == 4 {
                smoothed_boundary_delta = (out[0] - prev_tail).abs();
            }
            prev_tail = out[(SUBFRAME_FRAMES - 1) * 2];
        }
        assert!(
            smoothed_boundary_delta < unsmoothed_delta * 0.25,
            "push_one_subframe 0->+18 dB step must ramp without click (smooth={smoothed_boundary_delta:.5}, raw={unsmoothed_delta:.5})"
        );
    }

    #[test]
    fn test_stream_epoch_instant_reconnect_accepts_seq_zero_and_rejects_same_epoch_replays() {
        let mut rw = ReplayWindow::default();
        let mut initialized = false;
        let mut last_epoch: u8 = 0;

        let mut accept_pkt = |epoch: u8, seq: u16| -> bool {
            if should_reset_for_stream_epoch(
                PhoneRxRoutingMode::VirtualMicForCalls,
                initialized,
                last_epoch,
                epoch,
            ) {
                reset_replay_window_on_idle_standby(&mut rw);
                last_epoch = epoch;
            }
            let ok = rw.check_and_record(seq);
            if ok {
                initialized = true;
                last_epoch = epoch;
            }
            ok
        };

        // Session A (epoch 42): accept seq 1000..=1002.
        assert!(accept_pkt(42, 1000));
        assert!(accept_pkt(42, 1001));
        assert!(accept_pkt(42, 1002));
        // Replay within the same epoch MUST be rejected.
        assert!(!accept_pkt(42, 1000));
        assert!(!accept_pkt(42, 0));

        // Rapid <100 ms stop->restart as Session B (epoch 99) starting at seq=0.
        // Zero dropped packets: seq=0, 1, 2 accepted immediately without waiting 1.5 s.
        assert!(accept_pkt(99, 0));
        assert!(accept_pkt(99, 1));
        assert!(accept_pkt(99, 2));
        // Replays inside Session B MUST still be rejected.
        assert!(!accept_pkt(99, 0));
        assert!(!accept_pkt(99, 1));
    }

    #[test]
    fn test_stream_epoch_legacy_zero_and_speaker_mode_behavior() {
        // Legacy sender (epoch == 0) never triggers an epoch reset.
        assert!(!should_reset_for_stream_epoch(
            PhoneRxRoutingMode::VirtualMicForCalls,
            true,
            0,
            0
        ));
        assert!(!should_reset_for_stream_epoch(
            PhoneRxRoutingMode::VirtualMicForCalls,
            true,
            42,
            0
        ));
        // Uninitialized receiver does not trigger a redundant reset.
        assert!(!should_reset_for_stream_epoch(
            PhoneRxRoutingMode::VirtualMicForCalls,
            false,
            0,
            42
        ));
        // PlayOnPcSpeakers uses stream_id for group-sync delay, never epoch resets.
        assert!(!should_reset_for_stream_epoch(
            PhoneRxRoutingMode::PlayOnPcSpeakers,
            true,
            42,
            99
        ));
        // Legacy fallback still accepts seq=0 after explicit 1.5 s idle standby reset.
        let mut rw = ReplayWindow::default();
        assert!(rw.check_and_record(500));
        assert!(!rw.check_and_record(0));
        reset_replay_window_on_idle_standby(&mut rw);
        assert!(rw.check_and_record(0));
    }

    #[test]
    fn test_w1_h6_1_vad_prob_does_not_drop_to_zero_between_rnnoise_frames() {
        // Stereo mode: feed 80 120-frame subframes of a 1 kHz voice-band tone.
        // Once VAD rises above 0.5, NONE of the subsequent subframes may drop to 0.0.
        let mut stereo_proc = PhoneMicVoiceProcessor::new();
        let mut seen_high_stereo = false;
        let mut sample_idx = 0usize;
        for sf in 0..80 {
            let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for ch in frame.as_chunks_mut::<2>().0 {
                let phase = 2.0 * core::f32::consts::PI * 1000.0 * (sample_idx as f32)
                    / SAMPLE_RATE as f32;
                let v = phase.sin() * 0.35;
                ch[0] = v;
                ch[1] = v;
                sample_idx += 1;
            }
            stereo_proc.process_stereo_in_place(&mut frame, true, false, false);
            let vad = stereo_proc.last_vad_prob();
            if vad > 0.5 {
                seen_high_stereo = true;
            }
            if seen_high_stereo {
                assert!(
                    vad > 0.0,
                    "stereo last_vad_prob dropped to 0.0 at subframe {sf} after rising above 0.5"
                );
            }
        }
        assert!(
            seen_high_stereo,
            "expected stereo RNNoise VAD to rise above 0.5 on 1 kHz tone"
        );

        // Mono mode: same invariant across all 4 subframes per 10 ms RNNoise block.
        let mut mono_proc = PhoneMicVoiceProcessor::new();
        let mut seen_high_mono = false;
        sample_idx = 0;
        for sf in 0..80 {
            let mut frame = [0.0f32; SUBFRAME_FRAMES];
            for s in frame.iter_mut() {
                let phase = 2.0 * core::f32::consts::PI * 1000.0 * (sample_idx as f32)
                    / SAMPLE_RATE as f32;
                *s = phase.sin() * 0.35;
                sample_idx += 1;
            }
            mono_proc.process_mono_in_place(&mut frame, true, false, false);
            let vad = mono_proc.last_vad_prob();
            if vad > 0.5 {
                seen_high_mono = true;
            }
            if seen_high_mono {
                assert!(
                    vad > 0.0,
                    "mono last_vad_prob dropped to 0.0 at subframe {sf} after rising above 0.5"
                );
            }
        }
        assert!(
            seen_high_mono,
            "expected mono RNNoise VAD to rise above 0.5 on 1 kHz tone"
        );
    }

    #[test]
    fn test_w1_h6_2_superseded_epoch_replay_dropped_without_reset() {
        let mut rw = ReplayWindow::default();
        let mut initialized = false;
        let mut last_epoch: u8 = 0;
        let mut superseded = SupersededEpochRing::new();
        let mut resets = 0usize;

        fn accept_pkt(
            epoch: u8,
            seq: u16,
            rw: &mut ReplayWindow,
            initialized: &mut bool,
            last_epoch: &mut u8,
            superseded: &mut SupersededEpochRing,
            resets: &mut usize,
        ) -> bool {
            match classify_stream_epoch(
                PhoneRxRoutingMode::VirtualMicForCalls,
                *initialized,
                *last_epoch,
                epoch,
                superseded,
            ) {
                StreamEpochAction::Continue => {}
                StreamEpochAction::DropSuperseded => return false,
                StreamEpochAction::ResetAndSwitch => {
                    superseded.record(*last_epoch);
                    reset_replay_window_on_idle_standby(rw);
                    *last_epoch = epoch;
                    *resets += 1;
                }
            }
            let ok = rw.check_and_record(seq);
            if ok {
                *initialized = true;
                *last_epoch = epoch;
            }
            ok
        }

        // (epoch=42, seq=100) initializes session A.
        assert!(accept_pkt(42, 100, &mut rw, &mut initialized, &mut last_epoch, &mut superseded, &mut resets));
        assert_eq!(resets, 0);
        assert_eq!(last_epoch, 42);

        // (epoch=99, seq=0) switches cleanly to session B (1 reset) and records 42 as superseded.
        assert!(accept_pkt(99, 0, &mut rw, &mut initialized, &mut last_epoch, &mut superseded, &mut resets));
        assert_eq!(resets, 1);
        assert_eq!(last_epoch, 99);
        assert!(superseded.contains(42));

        // Replay of (epoch=42, seq=100) MUST be dropped with 0 additional resets
        // and last_stream_epoch still 99.
        assert!(!accept_pkt(42, 100, &mut rw, &mut initialized, &mut last_epoch, &mut superseded, &mut resets));
        assert_eq!(resets, 1);
        assert_eq!(last_epoch, 99);

        // (epoch=99, seq=1) continues seamlessly with 0 additional resets.
        assert!(accept_pkt(99, 1, &mut rw, &mut initialized, &mut last_epoch, &mut superseded, &mut resets));
        assert_eq!(resets, 1);
        assert_eq!(last_epoch, 99);

        // Clearing (idle standby / key rotation) allows epoch 42 to be used again later.
        superseded.clear();
        reset_replay_window_on_idle_standby(&mut rw);
        initialized = false;
        last_epoch = 0;
        assert!(accept_pkt(42, 100, &mut rw, &mut initialized, &mut last_epoch, &mut superseded, &mut resets));
        assert_eq!(last_epoch, 42);
    }

    #[test]
    fn test_w1_h6_4_ptt_release_freezes_gain_without_rnnoise() {
        // In Far pickup mode with RNNoise disabled, warm up AGC/gate on a quiet
        // voice-band tone so the active gain differs substantially from 1.0
        // (either boosted >1.2x or attenuated <0.8x). Then release PTT and check
        // the very first fade-out subframe does NOT jump back to unity gain (1.0).
        let mut seq = ZeroJitterSequencer::new();
        let mut mic_gate = audioshare_protocol::sync_and_eq::MicRumbleAndNoiseGate::new();
        let mut vp = PhoneMicVoiceProcessor::new();
        let mut ducker = SpeakerBleedDucker::new(BLEED_DUCK_DEFAULT_DB);
        let mut limiter = TruePeakLimiter::new(0.0);
        let mut resampler = ClockDriftResampler::new();
        let mut resampled_out = [0.0f32; SUBFRAME_STEREO_SAMPLES + 16];
        let mic_fifo = BurstDecouplerRing::new();
        let mut opus_decoder = None;
        let mut opus_ring = vec![OpusPacketSlot::EMPTY; RING_SLOTS];
        let mut opus_stream_active = false;
        let peak = AtomicU64::new(0);
        let chirp = AtomicU64::new(0);
        let mut next_seq: u16 = 0;
        let mut rng: u32 = 1;

        let make_tone = |start_idx: usize, amp: f32| -> [f32; SUBFRAME_STEREO_SAMPLES] {
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let phase = 2.0 * core::f32::consts::PI * 500.0 * ((start_idx + i) as f32)
                    / SAMPLE_RATE as f32;
                let v = phase.sin() * amp;
                buf[i * 2] = v;
                buf[i * 2 + 1] = v;
            }
            buf
        };

        let amp = 0.02f32;
        let mut last_active_rms = 0.0f32;
        // Run 40 active subframes (100 ms) so Far-mode AGC boosts well above unity.
        for sf in 0..40u16 {
            let tone = make_tone(sf as usize * SUBFRAME_FRAMES, amp);
            seq.push_primary(sf, &tone);
            mic_fifo.clear_when_quiescent();
            push_one_subframe(
                &mut next_seq,
                sf,
                PhoneRxRoutingMode::VirtualMicForCalls,
                &mut seq,
                &mut mic_gate,
                MicPickupMode::Far,
                MIC_GATE_THRESHOLD_DEFAULT_DB,
                MIC_INPUT_GAIN_DEFAULT_DB,
                &mut vp,
                false, // rnnoise_enabled == false
                true,  // ptt_mode_enabled == true
                true,  // ptt_active == true
                &mut ducker,
                false,
                &mut limiter,
                &mut resampler,
                &mut resampled_out,
                &mic_fifo,
                &mut opus_decoder,
                &mut opus_ring,
                &mut opus_stream_active,
                &peak,
                &chirp,
            );
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(mic_fifo.pop_exact_or_dither(&mut out, &mut rng));
            last_active_rms = rms_of(&out);
        }

        let input_rms = amp * core::f32::consts::FRAC_1_SQRT_2;
        assert!(
            last_active_rms > input_rms * 1.3,
            "expected Far-mode AGC to boost active RMS above 1.3x input: last_active_rms={last_active_rms:.5}, input_rms={input_rms:.5}"
        );

        // Now release PTT (`ptt_active = false`). During the 240-frame half-cosine
        // fade-out, the first 120 frames average gain ~0.75 of the frozen gain, NOT
        // ~0.75 of unity (1.0).
        let sf = 40u16;
        let tone = make_tone(sf as usize * SUBFRAME_FRAMES, amp);
        seq.push_primary(sf, &tone);
        mic_fifo.clear_when_quiescent();
        push_one_subframe(
            &mut next_seq,
            sf,
            PhoneRxRoutingMode::VirtualMicForCalls,
            &mut seq,
            &mut mic_gate,
            MicPickupMode::Far,
            MIC_GATE_THRESHOLD_DEFAULT_DB,
            MIC_INPUT_GAIN_DEFAULT_DB,
            &mut vp,
            false, // rnnoise_enabled == false
            true,  // ptt_mode_enabled == true
            false, // ptt_active == false (released!)
            &mut ducker,
            false,
            &mut limiter,
            &mut resampler,
            &mut resampled_out,
            &mic_fifo,
            &mut opus_decoder,
            &mut opus_ring,
            &mut opus_stream_active,
            &peak,
            &chirp,
        );
        let mut fade_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(mic_fifo.pop_exact_or_dither(&mut fade_out, &mut rng));
        let fade_rms = rms_of(&fade_out);
        // Without apply_frozen_gain, fade_rms drops toward ~0.75 * input_rms.
        // With apply_frozen_gain, fade_rms stays ~0.75 * last_active_rms.
        assert!(
            fade_rms > input_rms * 1.1,
            "PTT release with RNNoise off must apply frozen gain instead of jumping to 1.0: fade_rms={fade_rms:.5}, last_active_rms={last_active_rms:.5}, input_rms={input_rms:.5}"
        );
    }

    fn rms_of(samples: &[f32]) -> f32 {
        let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
        (sum_sq / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn speaker_bleed_ducking_attenuates_bleed_during_silence() {
        let sr = 48_000.0;
        let mut ducker = SpeakerBleedDucker::new(sr);
        // -24 dBFS peak ~= 0.0631 RMS (square/constant amplitude for deterministic RMS).
        let bleed_amp = 10.0f32.powf(-24.0 / 20.0);
        let mut buf = [bleed_amp; 960]; // 10 ms stereo @ 48 kHz
        // Run 40 ms so the 5 ms exponential attack reaches steady-state floor.
        for _ in 0..4 {
            buf.fill(bleed_amp);
            ducker.process_stereo_in_place(&mut buf, true, 0.25, Some(0.05));
        }
        let out_rms = rms_of(&buf);
        let atten_db = 20.0 * (bleed_amp / out_rms).log10();
        assert!(
            (12.0..=16.0).contains(&atten_db),
            "expected ~15 dB attenuation (>= 12 dB), got {atten_db:.2} dB"
        );
    }

    #[test]
    fn speaker_bleed_ducking_releases_speech_under_10ms() {
        let sr = 48_000.0;
        let mut ducker = SpeakerBleedDucker::new(sr);
        // Pre-duck to steady-state -15 dB floor using -24 dBFS bleed.
        let bleed_amp = 10.0f32.powf(-24.0 / 20.0);
        let mut buf = [bleed_amp; 960];
        for _ in 0..5 {
            buf.fill(bleed_amp);
            ducker.process_stereo_in_place(&mut buf, true, 0.25, Some(0.0));
        }
        assert!(ducker.current_gain() < 0.20);

        // -14 dBFS near-end speech onset: must recover to >= -1 dB (0.8913) within < 10 ms.
        let speech_amp = 10.0f32.powf(-14.0 / 20.0);
        let mut frame = [speech_amp; 2];
        let mut frames_to_minus_1db = None;
        for f in 1..=480 {
            frame.fill(speech_amp);
            let g = ducker.process_stereo_in_place(&mut frame, true, 0.25, Some(0.9));
            if g >= 10.0f32.powf(-1.0 / 20.0) {
                frames_to_minus_1db = Some(f);
                break;
            }
        }
        let release_ms = frames_to_minus_1db.expect("must recover to >= -1 dB within 10 ms") as f32 / (sr * 0.001);
        assert!(
            release_ms < 10.0,
            "expected release < 10 ms, got {release_ms:.2} ms"
        );
    }

    #[test]
    fn speaker_bleed_ducking_disabled_is_bit_exact_passthrough() {
        let mut ducker = SpeakerBleedDucker::new(48_000.0);
        let orig = [0.05f32, -0.05, 0.1234567, -0.7654321, 0.0, 0.0001];
        let mut buf = orig;
        let g = ducker.process_stereo_in_place(&mut buf, false, 0.8, Some(0.0));
        assert_eq!(g.to_bits(), 1.0f32.to_bits());
        for (a, b) in buf.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
    }

    #[test]
    fn speaker_bleed_ducking_nan_inf_negative_fail_safe_to_unity() {
        let mut ducker = SpeakerBleedDucker::new(48_000.0);
        let mut buf = [0.05f32; 480];
        // Pre-duck first so non-finite/negative PC RMS must release toward 1.0.
        ducker.process_stereo_in_place(&mut buf, true, 0.3, Some(0.0));
        assert!(ducker.current_gain() < 0.9);

        for bad_rms in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5] {
            assert!(!SpeakerBleedDucker::should_duck(bad_rms, Some(0.0), 0.01));
            let mut tmp = [0.05f32; 960];
            for _ in 0..4 {
                tmp.fill(0.05);
                let g = ducker.process_stereo_in_place(&mut tmp, true, bad_rms, Some(f32::NAN));
                assert!(g.is_finite() && g >= ducker.min_gain() && g <= 1.0);
            }
            assert!(ducker.current_gain() > 0.99);
        }

        // Lock-free publisher sanitizes non-finite/negative/over-unity inputs.
        set_pc_loopback_rms(f32::NAN);
        assert_eq!(pc_loopback_rms(), 0.0);
        set_pc_loopback_rms(-1.0);
        assert_eq!(pc_loopback_rms(), 0.0);
        set_pc_loopback_rms(f32::INFINITY);
        assert_eq!(pc_loopback_rms(), 0.0);
        set_pc_loopback_rms(2.5);
        assert_eq!(pc_loopback_rms(), 1.0);
        set_pc_loopback_rms(0.0);
    }

    #[test]
    fn soft_limit_pre_rnnoise_sanitizes_non_finite_samples() {
        let mut buf = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5, 2.0, -2.0];
        soft_limit_pre_rnnoise_in_place(&mut buf);
        assert_eq!(buf[0], 0.0);
        assert_eq!(buf[1], 0.0);
        assert_eq!(buf[2], 0.0);
        assert_eq!(buf[3], 0.5);
        assert!(buf[4] > 0.75 && buf[4] < 0.985);
        assert!(buf[5] < -0.75 && buf[5] > -0.985);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_superseded_epoch_ring_never_resets() {
        let e1: u8 = kani::any();
        let e2: u8 = kani::any();
        let incoming: u8 = kani::any();
        let last_epoch: u8 = kani::any();
        kani::assume(e1 != 0 && e1 != last_epoch);
        kani::assume(e2 != 0 && e2 != last_epoch);

        let mut ring = SupersededEpochRing::new();
        ring.record(e1);
        ring.record(e2);
        ring.record(0);
        kani::assert(!ring.contains(0), "epoch 0 must never be marked superseded");
        kani::assert(ring.contains(e1), "recorded e1 must remain in ring");
        kani::assert(ring.contains(e2), "recorded e2 must remain in ring");

        let mut current_epoch = last_epoch;
        let action = classify_stream_epoch(
            PhoneRxRoutingMode::VirtualMicForCalls,
            true,
            current_epoch,
            incoming,
            &ring,
        );
        if ring.contains(incoming) && incoming != current_epoch {
            kani::assert(
                action == StreamEpochAction::DropSuperseded,
                "superseded epoch must be dropped without resetting",
            );
        }
        if action == StreamEpochAction::ResetAndSwitch {
            kani::assert(
                !ring.contains(incoming),
                "reset must never be triggered by a superseded epoch",
            );
            current_epoch = incoming;
        }
        if ring.contains(incoming) && incoming != last_epoch {
            kani::assert(
                current_epoch == last_epoch,
                "last_stream_epoch must never be overwritten by a superseded epoch",
            );
        }
    }

    #[kani::proof]
    fn verify_should_reset_for_stream_epoch_contract() {
        let mode_is_mic: bool = kani::any();
        let mode = if mode_is_mic {
            PhoneRxRoutingMode::VirtualMicForCalls
        } else {
            PhoneRxRoutingMode::PlayOnPcSpeakers
        };
        let initialized: bool = kani::any();
        let last_epoch: u8 = kani::any();
        let incoming_epoch: u8 = kani::any();

        let reset = should_reset_for_stream_epoch(mode, initialized, last_epoch, incoming_epoch);

        if !mode_is_mic || !initialized || incoming_epoch == 0 || incoming_epoch == last_epoch {
            assert!(!reset);
        } else {
            assert!(reset);
        }

        // Verify that after an epoch reset, any fresh starting sequence is accepted
        // and an immediate replay of the same sequence in the same epoch is rejected.
        if reset {
            let mut rw = ReplayWindow::default();
            let old_seq: u16 = kani::any();
            let new_seq: u16 = kani::any();
            assert!(rw.check_and_record(old_seq));
            reset_replay_window_on_idle_standby(&mut rw);
            assert!(rw.check_and_record(new_seq));
            assert!(!should_reset_for_stream_epoch(
                mode,
                true,
                incoming_epoch,
                incoming_epoch
            ));
            assert!(!rw.check_and_record(new_seq));
        }
    }

    #[kani::proof]
    fn verify_speaker_bleed_ducker_bounds() {
        let duck_db: f32 = kani::any();
        let prev_gain: f32 = kani::any();
        let pc_rms: f32 = kani::any();
        let near_rms: f32 = kani::any();
        let has_vad: bool = kani::any();
        let vad_val: f32 = kani::any();
        let vad_prob = if has_vad { Some(vad_val) } else { None };

        let mut ducker = SpeakerBleedDucker {
            min_gain: 10.0f32.powf(
                -(if duck_db.is_finite() {
                    duck_db.clamp(BLEED_DUCK_MIN_DB, BLEED_DUCK_MAX_DB)
                } else {
                    BLEED_DUCK_DEFAULT_DB
                }) / 20.0,
            ),
            attack_coeff: 0.99,
            release_coeff: 0.99,
            current_gain: prev_gain,
        };
        let min_gain = ducker.min_gain();
        kani::assert(
            min_gain.is_finite() && min_gain >= 0.01 && min_gain <= 1.0,
            "min_gain must be finite in [0.01, 1.0]",
        );

        let target = if SpeakerBleedDucker::should_duck(pc_rms, vad_prob, near_rms) {
            min_gain
        } else {
            1.0
        };
        let next = ducker.step_gain(target);
        kani::assert(
            next.is_finite() && next >= min_gain && next <= 1.0,
            "step_gain must stay strictly finite in [min_gain, 1.0]",
        );
    }
}



#[cfg(kani)]
mod kani_soft_limiter_proofs {
    use super::*;

    #[kani::proof]
    fn kani_soft_limit_pre_rnnoise_nonfinite_and_knee_identity() {
        let bits: u32 = kani::any();
        let s = f32::from_bits(bits);
        kani::assume(!s.is_finite() || s.abs() <= PRE_RNNOISE_SOFT_KNEE);
        let mut buf = [s];
        soft_limit_pre_rnnoise_in_place(&mut buf);
        if !s.is_finite() {
            assert!(buf[0].to_bits() == 0.0f32.to_bits());
        } else {
            assert!(buf[0].to_bits() == s.to_bits());
            assert!(buf[0].is_finite() && buf[0] >= -1.0 && buf[0] <= 1.0);
        }
    }
}
