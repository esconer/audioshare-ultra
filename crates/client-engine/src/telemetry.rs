use super::*;

/// Authenticated/decrypted Host -> Client Now-Playing text metadata received
/// over `ASULMET1` (never touched by the real-time audio callback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientNowPlaying {
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
}


#[derive(Debug, Clone, Copy)]
pub struct ClientConfig {
    pub server_addr: SocketAddr,
    pub target_buffer_subframes: f32,
    pub preamp_gain_db: f32,
    /// Android only: open the shared mixer path so OEM post-processing
    /// (Dolby Atmos, Dirac, system equalizers) can process the stream.
    /// `false` asks AAudio for the raw low-latency path and explicitly
    /// disables spatialization. Ignored by the desktop CPAL sink.
    pub dolby_effects: bool,
}

/// Optional DSP, gaming-lock, and codec-backend settings seeded atomically into
/// [`ClientTelemetry`] before the RX thread starts, avoiding a startup race
/// where initial feedback packets advertise default state.
#[derive(Debug, Clone, Copy)]
pub struct ClientStartupOptions {
    pub eq_bass_db_tenths: i32,
    pub eq_presence_db_tenths: i32,
    pub eq_treble_db_tenths: i32,
    pub channel_role: u8,
    pub enable_binaural_crossfeed: bool,
    pub enable_night_mode: bool,
    pub gaming_mode_hard_lock: bool,
    /// Compressed-codec backend command sent at startup (`21` = Opus RLD).
    pub default_codec_backend_command: u8,
    /// High-level streaming preset (`Balanced`, `Gaming`, `Audiophile`).
    pub latency_preset: StreamPreset,
    /// Optional initial quality profile command (`1..=5`, `0` = no change)
    /// applied on connect and restored on socket-rebind reconnect.
    pub initial_quality_cmd: u8,
    /// Optional initial compressed bitrate command (`30..=34`, `0` = no change)
    /// applied on connect and restored on socket-rebind reconnect.
    pub initial_bitrate_cmd: u8,
}

impl Default for ClientStartupOptions {
    fn default() -> Self {
        Self {
            eq_bass_db_tenths: 0,
            eq_presence_db_tenths: 0,
            eq_treble_db_tenths: 0,
            channel_role: 0,
            enable_binaural_crossfeed: false,
            enable_night_mode: false,
            gaming_mode_hard_lock: false,
            default_codec_backend_command: 21,
            latency_preset: StreamPreset::Balanced,
            initial_quality_cmd: 0,
            initial_bitrate_cmd: 0,
        }
    }
}

/// Returns `true` when any outbound control command slot is non-zero.
#[inline]
pub(super) fn has_pending_outbound_commands(telemetry: &ClientTelemetry) -> bool {
    telemetry.pending_media_command.load(Ordering::Relaxed) != 0
        || telemetry
            .pending_codec_backend_command
            .load(Ordering::Relaxed)
            != 0
        || telemetry.pending_bitrate_command.load(Ordering::Relaxed) != 0
        || telemetry
            .pending_gaming_lock_command
            .load(Ordering::Relaxed)
            != 0
}

/// Returns `true` when the RX loop should sleep in `wait_udp_readable`.
/// Skips sleeping while refill can make progress OR while outbound commands
/// remain queued (each loop pass drains 1 of the 4 atomic slots via
/// `take_pending_command`, so multi-command bursts flush in <0.1 ms with zero
/// busy-spin).
#[inline]
pub(super) fn should_poll_udp_socket(refill_poll: bool, has_pending_commands: bool) -> bool {
    !refill_poll && !has_pending_commands
}

#[inline]
pub(super) fn take_pending_command(
    media: &AtomicU8,
    bitrate: &AtomicU8,
    codec: &AtomicU8,
    gaming: &AtomicU8,
) -> u8 {
    let media_cmd = media.swap(0, Ordering::Relaxed);
    if media_cmd != 0 {
        return media_cmd;
    }
    let bitrate_cmd = bitrate.swap(0, Ordering::Relaxed);
    if bitrate_cmd != 0 {
        return bitrate_cmd;
    }
    let codec_cmd = codec.swap(0, Ordering::Relaxed);
    if codec_cmd != 0 {
        return codec_cmd;
    }
    gaming.swap(0, Ordering::Relaxed)
}

#[inline]
pub(super) fn preset_default_quality_cmd(preset: StreamPreset) -> u8 {
    (preset.default_quality_profile() as u8) + 1
}

/// Tracks the live quality, bitrate, preset, and gaming-lock feedback state on
/// the client RX thread so mid-session overrides are neither clobbered by the
/// 2 s preset refresh nor overwritten with stale connect-time startup options on
/// a UDP socket rebind.
#[derive(Clone, Copy)]
pub(super) struct RxFeedbackCommandState {
    pub(super) active_quality_cmd: u8,
    pub(super) active_bitrate_cmd: u8,
    pub(super) manual_quality_override: bool,
    initial_quality_pending: bool,
    last_gaming_lock_state: Option<bool>,
    last_preset_state: Option<StreamPreset>,
    synced_from_host: bool,
}

impl RxFeedbackCommandState {
    pub(super) fn new(startup: &ClientStartupOptions) -> Self {
        let preset_default = preset_default_quality_cmd(startup.latency_preset);
        let manual_quality_override =
            startup.initial_quality_cmd != 0 && startup.initial_quality_cmd != preset_default;
        Self {
            active_quality_cmd: startup.initial_quality_cmd,
            active_bitrate_cmd: startup.initial_bitrate_cmd,
            manual_quality_override,
            initial_quality_pending: startup.initial_quality_cmd != 0,
            last_gaming_lock_state: None,
            last_preset_state: None,
            synced_from_host: false,
        }
    }

    pub(super) fn poll_heartbeat_command(
        &mut self,
        gaming_lock_now: bool,
        preset_now: StreamPreset,
        elapsed_since_last: Duration,
    ) -> Option<u8> {
        // On initial connect in default (Balanced, gaming_lock=false), seed
        // local state without emitting `40` so the first handshake packet uses
        // `requested_mode = 0` and never demotes a PC host that is in Gaming.
        if self.last_gaming_lock_state.is_none()
            && self.last_preset_state.is_none()
            && !gaming_lock_now
            && preset_now == StreamPreset::Balanced
        {
            self.last_gaming_lock_state = Some(false);
            self.last_preset_state = Some(StreamPreset::Balanced);
            return None;
        }
        let preset_changed = self.last_preset_state != Some(preset_now);
        if self.last_preset_state.is_some_and(|p| p != preset_now) {
            self.manual_quality_override = false;
            self.active_quality_cmd = 0;
            self.initial_quality_pending = false;
            self.synced_from_host = false;
        }
        if self.last_gaming_lock_state == Some(gaming_lock_now)
            && !preset_changed
            && elapsed_since_last < Duration::from_secs(2)
        {
            return None;
        }
        // Only emit a StreamPreset command (42..=44) when the client's preset
        // actually changed; periodic 2 s heartbeats only refresh gaming-lock
        // status (40/41) so they never overwrite a PC host-side Stream Feel change.
        let cmd = if preset_changed
            && !self.manual_quality_override
            && gaming_lock_now == preset_now.enables_gaming_lock()
            && (preset_now != StreamPreset::Balanced
                || self.last_preset_state.is_some_and(|p| p != preset_now))
        {
            preset_now.to_requested_mode()
        } else if gaming_lock_now {
            41
        } else {
            40
        };
        self.last_gaming_lock_state = Some(gaming_lock_now);
        self.last_preset_state = Some(preset_now);
        Some(cmd)
    }

    pub(super) fn on_command_taken(&mut self, cmd: u8) {
        if (1..=5).contains(&cmd) {
            self.active_quality_cmd = cmd;
            self.synced_from_host = false;
            if self.initial_quality_pending {
                self.initial_quality_pending = false;
            } else {
                self.manual_quality_override = true;
            }
        } else if (30..=34).contains(&cmd) {
            self.active_bitrate_cmd = cmd;
        } else if let Some(preset) = StreamPreset::from_requested_mode(cmd) {
            self.manual_quality_override = false;
            self.active_quality_cmd = 0;
            self.initial_quality_pending = false;
            self.synced_from_host = false;
            self.last_preset_state = Some(preset);
            self.last_gaming_lock_state = Some(preset.enables_gaming_lock());
        }
    }

    /// Synchronize local feedback tracking when the host broadcasts an
    /// authoritative `ASULHST3` state update so the client does not echo the
    /// host's own change back.
    pub(super) fn sync_from_host(&mut self, preset: StreamPreset, gaming_lock: bool) {
        self.manual_quality_override = false;
        self.active_quality_cmd = 0;
        self.initial_quality_pending = false;
        self.synced_from_host = true;
        self.last_preset_state = Some(preset);
        self.last_gaming_lock_state = Some(gaming_lock);
    }

    pub(super) fn on_socket_rebound(&mut self, telemetry: &ClientTelemetry, preset_now: StreamPreset) {
        // If current preset/profile came from the host (`ASULHST3`), keep it
        // suppressed across socket rebinds so reconnecting does not emit a
        // synthetic `44` (Audiophile) that downgrades a 24-bit Lossless host.
        if !self.synced_from_host {
            self.last_gaming_lock_state = None;
            self.last_preset_state = None;
        }
        if self.active_quality_cmd != 0
            && (self.manual_quality_override || preset_now == StreamPreset::Balanced)
            && telemetry.pending_media_command.load(Ordering::Relaxed) == 0
        {
            telemetry
                .pending_media_command
                .store(self.active_quality_cmd, Ordering::Relaxed);
        }
        if self.active_bitrate_cmd != 0
            && telemetry.pending_bitrate_command.load(Ordering::Relaxed) == 0
        {
            telemetry
                .pending_bitrate_command
                .store(self.active_bitrate_cmd, Ordering::Relaxed);
        }
    }
}

/// Install a polled heartbeat/preset command into `pending_gaming_lock_command`
/// only if the slot is still empty (`0`), using a CAS so a concurrent UI
/// `set_stream_preset` (`42..=44`) is never clobbered.
#[inline]
pub(super) fn try_install_heartbeat_command(
    pending_gaming_lock_command: &AtomicU8,
    cmd: u8,
) -> bool {
    pending_gaming_lock_command
        .compare_exchange(0, cmd, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Poll `cmd_state` and atomically install the resulting command if
/// `pending_gaming_lock_command` is still `0`. On CAS failure (concurrent UI
/// command), rolls back `cmd_state` and returns `false`.
#[inline]
pub(super) fn try_queue_heartbeat_command(
    cmd_state: &mut RxFeedbackCommandState,
    pending_gaming_lock_command: &AtomicU8,
    gaming_lock_now: bool,
    preset_now: StreamPreset,
    elapsed_since_last: Duration,
) -> bool {
    if pending_gaming_lock_command.load(Ordering::Acquire) != 0 {
        return false;
    }
    let prev_state = *cmd_state;
    let Some(cmd) = cmd_state.poll_heartbeat_command(gaming_lock_now, preset_now, elapsed_since_last)
    else {
        return false;
    };
    if try_install_heartbeat_command(pending_gaming_lock_command, cmd) {
        true
    } else {
        *cmd_state = prev_state;
        false
    }
}

/// Monotonic sequence guard for authenticated `ASULHST3` host state packets.
/// Accepts any initial sequence when `last_seq == 0` (fresh join, blackout,
/// socket rebind, or host-restart resync) and strictly newer wrapping
/// sequences thereafter so delayed or replayed `seq == 1` packets never revert
/// active host state.
#[inline]
pub(super) fn should_accept_host_state_seq(last_seq: u32, incoming_seq: u32) -> bool {
    incoming_seq != 0 && (last_seq == 0 || (incoming_seq.wrapping_sub(last_seq) as i32) > 0)
}

/// Clear stale outbound preset/profile commands superseded by an authoritative
/// `ASULHST3` host state broadcast, leaving non-profile media commands (such as
/// transport `10..=12` or codec backend `20`/`21`) untouched.
#[inline]
pub(super) fn clear_superseded_host_sync_commands(telemetry: &ClientTelemetry) {
    telemetry
        .pending_gaming_lock_command
        .store(0, Ordering::Release);
    let mut cmd = telemetry.pending_media_command.load(Ordering::Acquire);
    while (1..=5).contains(&cmd) || (40..=44).contains(&cmd) {
        match telemetry.pending_media_command.compare_exchange_weak(
            cmd,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(observed) => cmd = observed,
        }
    }
}


/// Default capacity of [`PacketTraceRing`] (~20-30 s of 10-15 ms packets).
pub const PACKET_TRACE_CAPACITY: usize = 2048;

/// One packet-arrival observation recorded on the RX hot path for offline
/// replay via `sim_probe --trace-in`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PacketTraceEntry {
    pub seq: u16,
    pub send_ms: f64,
    pub arrival_ms: f64,
    pub lost: bool,
    pub subframes: u8,
    pub codec_mode: CodecMode,
}

impl Default for PacketTraceEntry {
    fn default() -> Self {
        Self {
            seq: 0,
            send_ms: 0.0,
            arrival_ms: 0.0,
            lost: false,
            subframes: 0,
            codec_mode: CodecMode::StudioLosslessLpc,
        }
    }
}

#[inline]
fn trace_codec_mode_str(mode: CodecMode) -> &'static str {
    match mode {
        CodecMode::StudioLosslessLpc => "lossless_16",
        CodecMode::RawPcm16 => "raw_pcm16",
        CodecMode::CompressedLowDelay | CodecMode::OpusRld => "opus_160k",
        CodecMode::SilenceHeartbeat => "silence_heartbeat",
    }
}

/// Bounded fixed-capacity ring buffer recording packet arrival timings with
/// zero heap allocations on the real-time packet hot path.
pub struct PacketTraceRing {
    pub(crate) entries: Vec<PacketTraceEntry>,
    write_idx: usize,
    len: usize,
}

impl Default for PacketTraceRing {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketTraceRing {
    /// Allocate a fixed-capacity ring of [`PACKET_TRACE_CAPACITY`] slots.
    pub fn new() -> Self {
        Self::with_capacity(PACKET_TRACE_CAPACITY)
    }

    /// Allocate a fixed-capacity ring with `capacity` slots (clamped to >= 1).
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: vec![PacketTraceEntry::default(); cap],
            write_idx: 0,
            len: 0,
        }
    }

    /// Push a single packet arrival entry into the ring without allocating.
    #[inline]
    pub fn push(&mut self, entry: PacketTraceEntry) {
        let cap = self.entries.len();
        self.entries[self.write_idx] = entry;
        let next = self.write_idx + 1;
        self.write_idx = if next == cap { 0 } else { next };
        if self.len < cap {
            self.len += 1;
        }
    }

    /// Push a batch of entries using at most two contiguous `copy_from_slice`
    /// copies to minimize lock hold time during batched trace flushes.
    #[inline]
    pub fn push_slice(&mut self, entries: &[PacketTraceEntry]) {
        let n = entries.len();
        if n == 0 {
            return;
        }
        let cap = self.entries.len();
        if n >= cap {
            self.entries.copy_from_slice(&entries[n - cap..]);
            self.write_idx = 0;
            self.len = cap;
            return;
        }
        let first = (cap - self.write_idx).min(n);
        self.entries[self.write_idx..self.write_idx + first].copy_from_slice(&entries[..first]);
        if first < n {
            let second = n - first;
            self.entries[..second].copy_from_slice(&entries[first..]);
            self.write_idx = second;
        } else {
            let next = self.write_idx + first;
            self.write_idx = if next == cap { 0 } else { next };
        }
        self.len = (self.len + n).min(cap);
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
        self.entries.len()
    }

    /// Iterate recorded entries in chronological (oldest-to-newest) order.
    pub fn iter(&self) -> impl Iterator<Item = &PacketTraceEntry> {
        let cap = self.entries.len();
        let (first, second) = if self.len < cap {
            (&self.entries[..self.len], &self.entries[0..0])
        } else {
            (&self.entries[self.write_idx..], &self.entries[..self.write_idx])
        };
        first.iter().chain(second.iter())
    }

    /// Export all recorded entries in the exact CSV format expected by
    /// `sim_probe --trace-in`.
    pub fn export_csv(&self) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(64 + self.len * 48);
        out.push_str("seq,send_ms,arrival_ms,lost,subframes,codec_mode\n");
        for e in self.iter() {
            let _ = writeln!(
                out,
                "{},{:.3},{:.3},{},{},{}",
                e.seq,
                e.send_ms,
                e.arrival_ms,
                u8::from(e.lost),
                e.subframes,
                trace_codec_mode_str(e.codec_mode),
            );
        }
        out
    }
}

/// Number of trace entries buffered locally on the RX thread before taking a
/// single non-blocking `try_lock` on [`PacketTraceRing`], cutting mutex RMWs
/// by 32× (from 400 Hz down to 12.5 Hz) while keeping tracing enabled by default.
pub(crate) const PACKET_TRACE_BATCH_SIZE: usize = 32;

/// Zero-allocation RX-thread batch buffer for [`PacketTraceRing`].
pub(crate) struct PacketTraceBatch {
    entries: [PacketTraceEntry; PACKET_TRACE_BATCH_SIZE],
    len: usize,
}

impl Default for PacketTraceBatch {
    fn default() -> Self {
        Self {
            entries: [PacketTraceEntry::default(); PACKET_TRACE_BATCH_SIZE],
            len: 0,
        }
    }
}

impl PacketTraceBatch {
    #[inline]
    pub(crate) fn push(&mut self, entry: PacketTraceEntry, ring: &Mutex<PacketTraceRing>) {
        if self.len == PACKET_TRACE_BATCH_SIZE {
            self.flush(ring);
        }
        self.entries[self.len] = entry;
        self.len += 1;
        if self.len == PACKET_TRACE_BATCH_SIZE {
            self.flush(ring);
        }
    }

    #[inline]
    pub(crate) fn flush(&mut self, ring: &Mutex<PacketTraceRing>) {
        if self.len == 0 {
            return;
        }
        if let Ok(mut guard) = ring.try_lock() {
            guard.push_slice(&self.entries[..self.len]);
            self.len = 0;
        } else if self.len == PACKET_TRACE_BATCH_SIZE {
            // Ring is momentarily contended (e.g. CSV export). Drop the full
            // batch rather than blocking the RT thread or overflowing `entries`.
            self.len = 0;
        }
    }
}

/// Number of 2.5 ms subframes buffered locally on the RX thread before taking
/// a single non-blocking `try_lock` on [`AudioSnapshotRing`], cutting mutex
/// RMWs 16× (from 400 Hz down to 25 Hz = 40 ms batches) with zero RT-path
/// heap allocations.
pub(crate) const AUDIO_SNAPSHOT_BATCH_SIZE: usize = 16;

/// Zero-RT-allocation RX-thread batch buffer for [`AudioSnapshotRing`].
/// Backed by a single pre-allocated boxed slice so the RX loop stack frame
/// stays small on Android threads.
pub(crate) struct AudioSnapshotBatch {
    subframes: Box<[[f32; SUBFRAME_STEREO_SAMPLES]]>,
    len: usize,
}

impl AudioSnapshotBatch {
    pub(crate) fn new() -> Self {
        Self {
            subframes: vec![[0.0f32; SUBFRAME_STEREO_SAMPLES]; AUDIO_SNAPSHOT_BATCH_SIZE]
                .into_boxed_slice(),
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, subframe: &[f32; SUBFRAME_STEREO_SAMPLES], ring: &Mutex<AudioSnapshotRing>) {
        if self.len == AUDIO_SNAPSHOT_BATCH_SIZE {
            self.flush(ring);
        }
        self.subframes[self.len] = *subframe;
        self.len += 1;
        if self.len == AUDIO_SNAPSHOT_BATCH_SIZE {
            self.flush(ring);
        }
    }

    #[inline]
    pub(crate) fn flush(&mut self, ring: &Mutex<AudioSnapshotRing>) {
        if self.len == 0 {
            return;
        }
        if let Ok(mut guard) = ring.try_lock() {
            for sf in &self.subframes[..self.len] {
                guard.push_subframe(sf);
            }
            self.len = 0;
        } else if self.len == AUDIO_SNAPSHOT_BATCH_SIZE {
            // Ring is momentarily contended (e.g. `export_snapshot_wav()` is
            // copying the 30 s WAV buffer). Drop the full batch rather than
            // blocking the RT thread or overflowing `self.subframes`.
            self.len = 0;
        }
    }
}

/// Monotonic live RX packet-trace tracker that synthesizes `lost: true` gap
/// rows without moving the highest-seen sequence backward on out-of-order
/// arrivals and without stepping gaps by the new packet's subframe count.
#[derive(Default)]
pub(crate) struct LivePacketTraceTracker {
    highest_seq: Option<u16>,
    highest_subframes: u8,
    highest_unwrapped: i64,
}

impl LivePacketTraceTracker {
    #[inline]
    pub(crate) fn reset_sequence_epoch(&mut self) {
        self.highest_seq = None;
        self.highest_subframes = 0;
    }

    #[inline]
    fn record_packet_with<F: FnMut(PacketTraceEntry)>(
        &mut self,
        base_seq: u16,
        subframes: u8,
        codec_mode: CodecMode,
        arrival_ms: f64,
        mut emit: F,
    ) {
        let step_sf = subframes.max(1);
        let Some(high_seq) = self.highest_seq else {
            let arrival_unwrapped = (arrival_ms.max(0.0) / 2.5).round() as i64;
            self.highest_unwrapped = self.highest_unwrapped.max(arrival_unwrapped);
            self.highest_seq = Some(base_seq);
            self.highest_subframes = if codec_mode == CodecMode::SilenceHeartbeat {
                0
            } else {
                step_sf
            };
            emit(PacketTraceEntry {
                seq: base_seq,
                send_ms: (self.highest_unwrapped.max(0) as f64) * 2.5,
                arrival_ms,
                lost: false,
                subframes,
                codec_mode,
            });
            return;
        };

        let delta = base_seq.wrapping_sub(high_seq) as i16 as i64;
        let pkt_unwrapped = self.highest_unwrapped.saturating_add(delta).max(0);
        let prev_unwrapped = self.highest_unwrapped;
        let prev_step = self.highest_subframes as i64;

        if codec_mode != CodecMode::SilenceHeartbeat && delta > prev_step && delta <= 64 {
            let mut off = prev_step;
            while off < delta {
                let chunk_sf = ((delta - off).min(step_sf as i64)).max(1) as u8;
                let lost_seq = high_seq.wrapping_add(off as u16);
                emit(PacketTraceEntry {
                    seq: lost_seq,
                    send_ms: ((prev_unwrapped + off).max(0) as f64) * 2.5,
                    arrival_ms,
                    lost: true,
                    subframes: chunk_sf,
                    codec_mode,
                });
                off += chunk_sf as i64;
            }
        }
        emit(PacketTraceEntry {
            seq: base_seq,
            send_ms: (pkt_unwrapped as f64) * 2.5,
            arrival_ms,
            lost: false,
            subframes,
            codec_mode,
        });

        if delta > 0 {
            self.highest_seq = Some(base_seq);
            self.highest_subframes = if codec_mode == CodecMode::SilenceHeartbeat {
                0
            } else {
                step_sf
            };
            self.highest_unwrapped = pkt_unwrapped;
        }
    }

    #[cfg(test)]
    pub(crate) fn record_packet(
        &mut self,
        mut ring: Option<&mut PacketTraceRing>,
        base_seq: u16,
        subframes: u8,
        codec_mode: CodecMode,
        arrival_ms: f64,
    ) {
        self.record_packet_with(base_seq, subframes, codec_mode, arrival_ms, |entry| {
            if let Some(ring) = ring.as_deref_mut() {
                ring.push(entry);
            }
        });
    }

    #[inline]
    pub(crate) fn record_packet_batched(
        &mut self,
        batch: &mut PacketTraceBatch,
        ring: &Mutex<PacketTraceRing>,
        base_seq: u16,
        subframes: u8,
        codec_mode: CodecMode,
        arrival_ms: f64,
    ) {
        self.record_packet_with(base_seq, subframes, codec_mode, arrival_ms, |entry| {
            batch.push(entry, ring);
        });
    }
}

/// Pure decision helper for soft AAudio output reopens (Bluetooth route flips
/// and one-shot Exclusive MMAP reclaim after `AUDIOFOCUS_GAIN`).
///
/// - When `want_dolby` is true, AAudio already runs on the shared normal mixer,
///   so a BT route-only flip does not need a redundant reopen (any real HAL
///   disconnect still sets `disconnected = true` via `aaudio_error_callback`).
/// - Exclusive reclaim fires only on raw non-BT streams currently downgraded
pub struct ClientTelemetry {
    pub packets_received: AtomicU64,
    pub primary_frames_played: AtomicU64,
    pub fec_healed_frames: AtomicU64,
    pub plc_extrapolated_frames: AtomicU64,
    pub auth_failures: AtomicU64,
    pub clock_drift_ppm: AtomicI32,
    /// Linux/Android kernel TID of the real-time RX/DSP thread for ADPF hints.
    pub rt_thread_tid: AtomicI32,
    pub preamp_gain_db_tenths: AtomicI32,
    pub eq_bass_db_tenths: AtomicI32,
    pub eq_presence_db_tenths: AtomicI32,
    pub eq_treble_db_tenths: AtomicI32,
    pub channel_role: AtomicU8,
    pub enable_binaural_crossfeed: AtomicBool,
    pub enable_night_mode: AtomicBool,
    pub gaming_mode_hard_lock: AtomicBool,
    /// Active [`StreamPreset`] (`0` = Balanced, `1` = Gaming, `2` = Audiophile).
    pub latency_preset: AtomicU8,
    /// Packed latest host-authoritative state received via `ASULHST3`:
    /// `(rev << 16) | (gaming_lock << 12) | (quality_profile << 4) | stream_preset`.
    /// `0` until the first `ASULHST3` packet arrives in the current session.
    pub host_synced_state_packed: AtomicU64,
    /// Monotonic counter bumped by [`Self::request_socket_rebind`] (e.g. from
    /// Android's `NetworkCallback`) to trigger an immediate (<50 ms) UDP socket
    /// rebind instead of waiting for the 3 s silence blackout timer.
    pub force_rebind_seq: AtomicU32,
    /// Monotonic counter bumped on screen wake / Doze exit; the RX loop
    /// only rebinds the UDP socket if inbound traffic is actually stale.
    pub wake_rebind_seq: AtomicU32,
    /// Android: `true` keeps the shared mixer + OEM post-processing path
    /// (Dolby/Atmos/system EQ); `false` selects the raw low-latency path.
    pub enable_dolby_effects: AtomicBool,
    /// Android: one-shot request from `AUDIOFOCUS_GAIN` to try reclaiming
    /// Exclusive MMAP if the current raw AAudio stream was previously kicked
    /// down to the shared mixer.
    pub reclaim_exclusive_mmap: AtomicBool,
    pub downstream_bt_delay_ms: AtomicU16,
    /// Hardware/DAC latency measured with `AAudioStream_getTimestamp` on
    /// Android. Kept separate from the A2DP codec estimate reported by Kotlin;
    /// consumers use the larger of the two.
    pub downstream_hw_delay_ms: AtomicU16,
    pub pending_media_command: AtomicU8,
    /// Compressed-codec backend selection (20 = pure-Rust VBR, 21 = Opus RLD).
    /// Kept separate from [`Self::pending_media_command`] so restoring the
    /// quality profile and the backend back-to-back cannot overwrite either.
    pub pending_codec_backend_command: AtomicU8,
    /// Compressed bitrate selection (30 = 96, 31 = 160, 32 = 256, 33 = 320
    /// kbps). A third slot keeps a startup restore of quality + bitrate +
    /// backend from collapsing into a single command.
    pub pending_bitrate_command: AtomicU8,
    /// Host framing request for 5 ms gaming lock (40 = off, 41 = on). Kept
    /// separate from the user-action slots so the periodic refresh cannot
    /// overwrite a pending quality/bitrate/codec command.
    pub pending_gaming_lock_command: AtomicU8,
    pub host_volume: AtomicU8,
    pub max_group_delay_ms: AtomicU16,
    pub seconds_since_last_packet: AtomicU16,
    pub server_dtx_silent: AtomicBool,
    /// RFC 3550 inter-arrival jitter estimate in microseconds.
    pub network_jitter_us: AtomicU32,
    /// Adaptive network cushion before group-sync alignment, in microseconds.
    pub adaptive_buffer_us: AtomicU32,
    /// Final clamped FIFO target (including effective group sync), in
    /// microseconds.
    pub target_buffer_us: AtomicU32,
    /// Live combined sequencer + output FIFO depth, in microseconds.
    pub buffered_audio_us: AtomicU32,
    /// Effective group-sync addition after the FIFO clamp, in microseconds.
    pub group_sync_extra_us: AtomicU32,
    /// Sender bundling interval (`subframe_count * 2.5 ms`), in microseconds.
    pub packet_interval_us: AtomicU32,
    /// Wire codec mode of the most recent audio packet.
    pub codec_mode: AtomicU8,
    /// True once the prebuffer has filled enough to start playback.
    pub prebuffer_ready: AtomicBool,
    /// Post-volume output peak level (0..=100%) for the live VU meter.
    pub client_vu_peak_pct: AtomicU8,
    /// Packed stereo L/R VU peak (`(left_pct << 8) | right_pct`, 0..=100 each)
    /// produced by [`vu_peak_lr_packed`].
    pub client_vu_peak_lr_packed: AtomicU16,
    /// Subframe fragments whose playhead slot had already passed when they
    /// arrived (negative sequence delta). Counted separately from generic
    /// out-of-window duplicates so diagnostics can see true late loss.
    pub late_subframes_dropped: AtomicU64,
    /// Genuine stream resyncs (host restart / long stall / 80-PLC burst).
    /// DTX wake-ups re-anchor the playhead but are deliberately excluded.
    pub stream_resyncs: AtomicU64,
    /// Number of post-stall AP-backlog trims that fast-forwarded `next_play_seq`.
    pub backlog_trims: AtomicU64,
    /// Subset of [`Self::plc_extrapolated_frames`] caused by live-edge FIFO dips.
    pub plc_live_frames: AtomicU64,
    /// Subset of [`Self::plc_extrapolated_frames`] caused by missing-sequence
    /// network gaps behind `latest_rx_seq`.
    pub plc_gap_frames: AtomicU64,
    /// High-water mark of consecutive STATUS_EMPTY (PLC) refill ticks.
    pub max_consecutive_plc: AtomicU16,
    /// AAudio underrun (XRun) count reported by the HAL since stream start.
    pub aaudio_xrun_count: AtomicU32,
    /// Count of legacy wire v2 (`0xA4`) packets detected via [`is_legacy_v2_packet`].
    pub legacy_v2_packets: AtomicU64,
    /// Set to `true` when legacy wire v2 (`0xA4`) packets arrive from the host;
    /// cleared automatically once a valid wire v3 (`0xA5`) packet is received.
    pub protocol_mismatch: AtomicBool,
    /// One-shot atomic trigger for the 1 kHz role-identification ping chime.
    pub ping_chime_trigger: AtomicBool,
    /// Monotonic atomic trigger counter for the per-role room calibration channel check cadence.
    pub channel_check_trigger: AtomicU32,
    /// Whether the Wi-Fi background-scan shield hold timer is currently active.
    pub scan_shield_active: AtomicBool,
    /// Current scan-shield ceiling in microseconds (`scan_shield_subframes * 2500`).
    pub scan_shield_us: AtomicU32,
    /// Measured p95 active audio-refill quantum work duration in microseconds
    /// (`0` when idle or in DTX silence), exported to Android ADPF hint sessions.
    pub work_duration_p95_us: AtomicU64,
    /// Fast atomic gate for the RX `packet_trace` ring recorder. Enabled by
    /// default (with 32-entry RX-thread batching to cut mutex RMWs by 32×) so
    /// out-of-the-box CSV export always works; callers may opt out with `false`.
    pub packet_trace_enabled: AtomicBool,
    /// Authenticated/decrypted Host -> Client Now-Playing metadata (`ASULMET1`).
    pub(crate) now_playing: Mutex<Option<ClientNowPlaying>>,
}

impl ClientTelemetry {
    /// Construct a fresh telemetry block with `packet_trace_enabled = true`.
    pub fn new() -> Self {
        Self {
            packets_received: AtomicU64::new(0),
            primary_frames_played: AtomicU64::new(0),
            fec_healed_frames: AtomicU64::new(0),
            plc_extrapolated_frames: AtomicU64::new(0),
            auth_failures: AtomicU64::new(0),
            clock_drift_ppm: AtomicI32::new(0),
            rt_thread_tid: AtomicI32::new(0),
            preamp_gain_db_tenths: AtomicI32::new(0),
            eq_bass_db_tenths: AtomicI32::new(0),
            eq_presence_db_tenths: AtomicI32::new(0),
            eq_treble_db_tenths: AtomicI32::new(0),
            channel_role: AtomicU8::new(0),
            enable_binaural_crossfeed: AtomicBool::new(false),
            enable_night_mode: AtomicBool::new(false),
            gaming_mode_hard_lock: AtomicBool::new(false),
            latency_preset: AtomicU8::new(0),
            host_synced_state_packed: AtomicU64::new(0),
            force_rebind_seq: AtomicU32::new(0),
            wake_rebind_seq: AtomicU32::new(0),
            enable_dolby_effects: AtomicBool::new(false),
            reclaim_exclusive_mmap: AtomicBool::new(false),
            downstream_bt_delay_ms: AtomicU16::new(0),
            downstream_hw_delay_ms: AtomicU16::new(0),
            pending_media_command: AtomicU8::new(0),
            pending_codec_backend_command: AtomicU8::new(0),
            pending_bitrate_command: AtomicU8::new(0),
            pending_gaming_lock_command: AtomicU8::new(0),
            host_volume: AtomicU8::new(0),
            max_group_delay_ms: AtomicU16::new(0),
            seconds_since_last_packet: AtomicU16::new(0),
            server_dtx_silent: AtomicBool::new(false),
            network_jitter_us: AtomicU32::new(0),
            adaptive_buffer_us: AtomicU32::new(0),
            target_buffer_us: AtomicU32::new(0),
            buffered_audio_us: AtomicU32::new(0),
            group_sync_extra_us: AtomicU32::new(0),
            packet_interval_us: AtomicU32::new(0),
            codec_mode: AtomicU8::new(0),
            prebuffer_ready: AtomicBool::new(false),
            client_vu_peak_pct: AtomicU8::new(0),
            client_vu_peak_lr_packed: AtomicU16::new(0),
            late_subframes_dropped: AtomicU64::new(0),
            stream_resyncs: AtomicU64::new(0),
            backlog_trims: AtomicU64::new(0),
            plc_live_frames: AtomicU64::new(0),
            plc_gap_frames: AtomicU64::new(0),
            max_consecutive_plc: AtomicU16::new(0),
            aaudio_xrun_count: AtomicU32::new(0),
            legacy_v2_packets: AtomicU64::new(0),
            protocol_mismatch: AtomicBool::new(false),
            ping_chime_trigger: AtomicBool::new(false),
            channel_check_trigger: AtomicU32::new(0),
            scan_shield_active: AtomicBool::new(false),
            scan_shield_us: AtomicU32::new(0),
            work_duration_p95_us: AtomicU64::new(0),
            packet_trace_enabled: AtomicBool::new(true),
            now_playing: Mutex::new(None),
        }
    }

    /// Return the latest authenticated/decrypted Now-Playing track metadata.
    pub fn now_playing(&self) -> Option<ClientNowPlaying> {
        self.now_playing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Update or clear the authenticated/decrypted Now-Playing track metadata.
    pub fn set_now_playing(&self, np: Option<ClientNowPlaying>) {
        let cleaned = np.filter(|m| !m.title.is_empty() || !m.artist.is_empty());
        *self.now_playing.lock().unwrap_or_else(|e| e.into_inner()) = cleaned;
    }

    /// Returns whether live packet-arrival tracing is currently enabled.
    #[inline]
    pub fn packet_trace_enabled(&self) -> bool {
        self.packet_trace_enabled.load(Ordering::Relaxed)
    }
}

impl Default for ClientTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

/// Zero-allocation, RT-safe rolling p95 tracker for audio quantum work duration
/// in microseconds. Keeps a 64-sample ring on the real-time thread and computes
/// exact nearest-rank p95 in O(N) without locking or heap allocation.
pub struct QuantumWorkTracker {
    samples: [u32; 64],
    len: usize,
    cursor: usize,
    since_publish: usize,
    last_p95_us: u64,
}

impl Default for QuantumWorkTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl QuantumWorkTracker {
    const PUBLISH_STRIDE: usize = 8;

    #[inline]
    pub const fn new() -> Self {
        Self {
            samples: [0u32; 64],
            len: 0,
            cursor: 0,
            since_publish: 0,
            last_p95_us: 0,
        }
    }

    /// Record one measured active quantum work duration in microseconds and
    /// return `Some(p95_us)` when a refreshed p95 value should be published.
    #[inline]
    pub fn record(&mut self, duration_us: u32) -> Option<u64> {
        self.samples[self.cursor] = duration_us;
        self.cursor = (self.cursor + 1) & 63;
        if self.len < 64 {
            self.len += 1;
        }
        self.since_publish += 1;
        if self.len == 1 || self.since_publish >= Self::PUBLISH_STRIDE {
            self.since_publish = 0;
            let p95 = self.p95_us();
            self.last_p95_us = p95;
            Some(p95)
        } else {
            None
        }
    }

    /// Exact nearest-rank 95th percentile in microseconds over buffered samples
    /// (`0` when empty).
    #[inline]
    pub fn p95_us(&self) -> u64 {
        let n = self.len;
        if n == 0 {
            return 0;
        }
        let mut scratch = [0u32; 64];
        scratch[..n].copy_from_slice(&self.samples[..n]);
        let p95_idx = ((n * 95).saturating_add(99) / 100)
            .saturating_sub(1)
            .min(n - 1);
        let (_, nth, _) = scratch[..n].select_nth_unstable(p95_idx);
        u64::from(*nth)
    }

    /// Clear buffered samples when entering idle or DTX standby.
    #[inline]
    pub fn reset(&mut self) {
        self.len = 0;
        self.cursor = 0;
        self.since_publish = 0;
        self.last_p95_us = 0;
    }
}

impl ClientTelemetry {
    /// Apply a high-level [`StreamPreset`]: updates `latency_preset`, syncs
    /// `gaming_mode_hard_lock` (`preset.enables_gaming_lock()`), and queues the
    /// Pack an incoming `ASULHST3` state update into a single atomic `u64` for
    /// lock-free JNI / desktop UI consumption:
    /// `(rev << 16) | (gaming_lock << 12) | (quality_profile << 4) | stream_preset`.
    #[inline]
    pub fn pack_host_synced_state(
        stream_preset: u8,
        quality_profile: u8,
        gaming_lock: bool,
        rev: u16,
    ) -> u64 {
        (u64::from(rev) << 16)
            | (u64::from(gaming_lock) << 12)
            | (u64::from(quality_profile & 0x0F) << 4)
            | u64::from(stream_preset & 0x0F)
    }

    /// wire `preset.to_requested_mode()` feedback command to the host.
    pub fn set_stream_preset(&self, preset: StreamPreset) {
        self.latency_preset.store(preset.as_u8(), Ordering::Relaxed);
        self.gaming_mode_hard_lock
            .store(preset.enables_gaming_lock(), Ordering::Relaxed);
        self.pending_gaming_lock_command
            .store(preset.to_requested_mode(), Ordering::Release);
    }

    /// Trigger an immediate (<50 ms) UDP socket rebind on the client RX loop
    /// (e.g. after a Wi-Fi roam or wake event reported by Android's
    /// `NetworkCallback`).
    pub fn request_socket_rebind(&self) {
        self.force_rebind_seq.fetch_add(1, Ordering::Release);
    }

    /// Signal a screen-wake / Doze-exit freshness check. Unlike
    /// [`Self::request_socket_rebind`], the RX loop keeps the existing UDP
    /// socket when packets are actively arriving and only rebinds if traffic
    /// has stalled (`>= 500 ms` without DTX silence or zero packets received).
    pub fn request_wake_socket_rebind(&self) {
        self.wake_rebind_seq.fetch_add(1, Ordering::Release);
    }

    /// Measured p95 active audio-refill quantum work duration in microseconds
    /// (`0` when idle or in DTX silence).
    #[inline]
    pub fn work_duration_p95_us(&self) -> u64 {
        self.work_duration_p95_us.load(Ordering::Relaxed)
    }

    /// Build a point-in-time breakdown for the live debug views.
    ///
    /// `output_buffer_ms` is the platform's configured output stage: 5 ms on
    /// desktop CPAL, 0 on Android where the AAudio DAC queue is measured.
    pub fn latency_snapshot(&self, output_buffer_ms: f32) -> ClientLatencySnapshot {
        ClientLatencySnapshot {
            packet_interval_ms: self.packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0,
            network_jitter_ms: self.network_jitter_us.load(Ordering::Relaxed) as f32 / 1000.0,
            adaptive_buffer_ms: self.adaptive_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0,
            target_buffer_ms: self.target_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0,
            buffered_audio_ms: self.buffered_audio_us.load(Ordering::Relaxed) as f32 / 1000.0,
            group_sync_extra_ms: self.group_sync_extra_us.load(Ordering::Relaxed) as f32 / 1000.0,
            hardware_delay_ms: self.downstream_hw_delay_ms.load(Ordering::Relaxed),
            bluetooth_delay_ms: self.downstream_bt_delay_ms.load(Ordering::Relaxed),
            output_buffer_ms,
            codec_lookahead_ms: if self.codec_mode.load(Ordering::Relaxed)
                == CodecMode::OpusRld as u8
            {
                OPUS_LOOKAHEAD_MS
            } else {
                0.0
            },
            prebuffer_ready: self.prebuffer_ready.load(Ordering::Relaxed),
            codec_mode: self.codec_mode.load(Ordering::Relaxed),
        }
    }

    /// Pasteable, multi-line point-in-time breakdown for diagnostics reports.
    ///
    /// Field names mirror [`ClientLatencySnapshot`] and the telemetry atomics
    /// so a report can be diffed directly against the live debug views.
    /// `output_buffer_ms` is the same platform output-stage value passed to
    /// [`Self::latency_snapshot`] (5 ms desktop CPAL, 0 on Android).
    pub fn diagnostics_summary(&self, output_buffer_ms: f32) -> String {
        let snap = self.latency_snapshot(output_buffer_ms);
        let max_plc = self.max_consecutive_plc.load(Ordering::Relaxed);
        format!(
            "Client Latency: packet_interval_ms={:.2} network_jitter_ms={:.2} \
             adaptive_buffer_ms={:.2} target_buffer_ms={:.2} buffered_audio_ms={:.2} \
             group_sync_extra_ms={:.2} hardware_delay_ms={} bluetooth_delay_ms={} \
             output_buffer_ms={:.2} codec_lookahead_ms={:.2} prebuffer_ready={} \
             codec_mode={} ({}) estimated_one_way_ms={:.1}\n\
             Client Stream: late_subframes_dropped={} stream_resyncs={} trims={} \
             max_consecutive_plc={} subframes ({:.1}ms) aaudio_xrun_count={} \
             scan_shield_active={} scan_shield_ms={:.1}\n\
             Client Recovery: fec_healed_frames={} plc_extrapolated_frames={} \
             plc_live={} plc_gap={} clock_drift_ppm={} auth_failures={}",
            snap.packet_interval_ms,
            snap.network_jitter_ms,
            snap.adaptive_buffer_ms,
            snap.target_buffer_ms,
            snap.buffered_audio_ms,
            snap.group_sync_extra_ms,
            snap.hardware_delay_ms,
            snap.bluetooth_delay_ms,
            snap.output_buffer_ms,
            snap.codec_lookahead_ms,
            snap.prebuffer_ready,
            snap.codec_mode,
            snap.codec_name(),
            snap.estimated_one_way_ms(),
            self.late_subframes_dropped.load(Ordering::Relaxed),
            self.stream_resyncs.load(Ordering::Relaxed),
            self.backlog_trims.load(Ordering::Relaxed),
            max_plc,
            max_plc as f32 * 2.5,
            self.aaudio_xrun_count.load(Ordering::Relaxed),
            self.scan_shield_active.load(Ordering::Relaxed),
            self.scan_shield_us.load(Ordering::Relaxed) as f32 / 1000.0,
            self.fec_healed_frames.load(Ordering::Relaxed),
            self.plc_extrapolated_frames.load(Ordering::Relaxed),
            self.plc_live_frames.load(Ordering::Relaxed),
            self.plc_gap_frames.load(Ordering::Relaxed),
            self.clock_drift_ppm.load(Ordering::Relaxed),
            self.auth_failures.load(Ordering::Relaxed),
        )
    }
}
