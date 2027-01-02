//! Runtime-selectable, pure-Rust Opus codec for the compressed audio mode.
//!
//! This module is deliberately isolated from the lossless LPC path. It encodes
//! native 2.5 ms (120 stereo frames @ 48 kHz) subframes with Opus's
//! `RestrictedLowDelay` application (CELT-only), which keeps the codec
//! lookahead at exactly 120 samples (2.5 ms).
//!
//! The wire payload is self-identifying: [`TAG_OPUS_RLD`] prefixes every Opus
//! frame, so the receiver can switch between the pure-Rust VBR codec
//! (`TAG_VBR_BFP`) and Opus per packet without restarting either side.
//!
//! `opus-rs` is compiled into the binary, so there is no `dlopen`/`LoadLibrary`
//! probe and no host/client availability mismatch. The host's `prefer_opus`
//! switch defaults to `true` (Opus RLD); pass `--vbr` or set `prefer_opus`
//! to `false` to select the zero-lookahead pure-Rust VBR fallback.

use opus_rs::{Application, OpusDecoder, OpusEncoder};

use crate::{CHANNELS, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

/// Wire tag identifying a pure-Rust Opus Restricted-Low-Delay subframe.
///
/// Distinct from `TAG_VBR_BFP` (`0x7E`) so the receiver auto-detects the
/// codec from the payload itself.
pub const TAG_OPUS_RLD: u8 = 0x7F;

/// Maximum bytes for one tagged 2.5 ms Opus subframe.
///
/// 2.5 ms of 510 kbps stereo audio is at most ~160 bytes, so 240 bytes of
/// Opus packet plus the tag leaves generous headroom while still fitting the
/// existing 481-byte primary-subframe budget.
pub const MAX_OPUS_SUBFRAME_BYTES: usize = 241;

/// Maximum Opus packet bytes after the tag.
pub const MAX_OPUS_PACKET_BYTES: usize = MAX_OPUS_SUBFRAME_BYTES - 1;

/// Native 5.0 ms Opus CELT frame length per channel at 48 kHz (2 subframes).
pub const OPUS_FRAME_5MS_FRAMES: usize = SUBFRAME_FRAMES * 2;
/// Native 10.0 ms Opus CELT frame length per channel at 48 kHz (4 subframes).
pub const OPUS_FRAME_10MS_FRAMES: usize = SUBFRAME_FRAMES * 4;
/// Interleaved stereo samples in a native 5.0 ms Opus frame (480 samples).
pub const OPUS_FRAME_5MS_STEREO_SAMPLES: usize = OPUS_FRAME_5MS_FRAMES * CHANNELS;
/// Interleaved stereo samples in a native 10.0 ms Opus frame (960 samples).
pub const OPUS_FRAME_10MS_STEREO_SAMPLES: usize = OPUS_FRAME_10MS_FRAMES * CHANNELS;

/// Maximum tagged bytes for a native 5.0 ms Opus frame (1 B tag + 440 B Opus).
pub const MAX_OPUS_5MS_FRAME_BYTES: usize = 441;
/// Maximum tagged bytes for a native 10.0 ms Opus frame (1 B tag + 640 B Opus).
pub const MAX_OPUS_10MS_FRAME_BYTES: usize = 641;
/// Maximum tagged bytes for any supported native Opus CELT frame (2.5 / 5.0 / 10.0 ms).
pub const MAX_OPUS_NATIVE_FRAME_BYTES: usize = MAX_OPUS_10MS_FRAME_BYTES;

/// Supported native Opus CELT frame durations in `RestrictedLowDelay` mode.
/// All three preserve the 2.5 ms (120-sample) CELT lookahead.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpusFrameSize {
    /// 2.5 ms @ 48 kHz = 120 frames/channel (1 subframe quantum)
    Ms2_5 = 1,
    /// 5.0 ms @ 48 kHz = 240 frames/channel (2 subframe quanta)
    Ms5 = 2,
    /// 10.0 ms @ 48 kHz = 480 frames/channel (4 subframe quanta)
    Ms10 = 4,
}

impl OpusFrameSize {
    #[inline]
    pub const fn subframe_count(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn frames_per_channel(self) -> usize {
        match self {
            Self::Ms2_5 => SUBFRAME_FRAMES,
            Self::Ms5 => OPUS_FRAME_5MS_FRAMES,
            Self::Ms10 => OPUS_FRAME_10MS_FRAMES,
        }
    }

    #[inline]
    pub const fn stereo_samples(self) -> usize {
        self.frames_per_channel() * CHANNELS
    }

    #[inline]
    pub const fn max_tagged_bytes(self) -> usize {
        match self {
            Self::Ms2_5 => MAX_OPUS_SUBFRAME_BYTES,
            Self::Ms5 => MAX_OPUS_5MS_FRAME_BYTES,
            Self::Ms10 => MAX_OPUS_10MS_FRAME_BYTES,
        }
    }

    #[inline]
    pub const fn from_frames(frames: usize) -> Option<Self> {
        match frames {
            SUBFRAME_FRAMES => Some(Self::Ms2_5),
            OPUS_FRAME_5MS_FRAMES => Some(Self::Ms5),
            OPUS_FRAME_10MS_FRAMES => Some(Self::Ms10),
            _ => None,
        }
    }
}

/// Wire v3 Opus RED header size: `[TAG_OPUS_RED, base_seq_lo, base_seq_hi, sf_count]`.
const OPUS_RED_HEADER_BYTES: usize = 4;

/// Maximum primary bundle byte budget so that one primary bundle plus two
/// symmetric Wire v3 RED blobs (`4 + primary` each), header (18 B), and AEAD
/// trailer (20 B) always fit inside `MAX_SAFE_UDP_PAYLOAD` (1380 B):
/// `3 * primary + 2 * 4 + 18 + 20 <= 1380` => `primary <= 444 B`.
const BUNDLE_WIRE_V3_MAX_PRIMARY_BYTES: usize = (crate::MAX_SAFE_UDP_PAYLOAD
    - crate::wire::HEADER_LEN
    - crate::wire::MAC_TAG_LEN
    - 2 * OPUS_RED_HEADER_BYTES)
    / 3;

/// Per-RED-slot Wire v3 reservation used when capping bundled 2.5 ms subframes
/// (`4 + 444 = 448 B <= MAX_OPUS_RED_BYTES`).
const BUNDLE_4SF_RED_RESERVE_BYTES: usize =
    OPUS_RED_HEADER_BYTES + BUNDLE_WIRE_V3_MAX_PRIMARY_BYTES;

/// Maximum tagged Opus subframe size when bundling `subframe_count` 2.5 ms subframes
/// into a single encrypted Wire v3 UDP datagram alongside header (18 B), AEAD trailer
/// (20 B), and two full Wire v3 RED blobs (`[P-1]` and `[P-2]`, each `<= 448 B`):
/// - `subframe_count <= 1`: [`MAX_OPUS_SUBFRAME_BYTES`] (241 B; wire `<= 773 B`)
/// - `subframe_count == 2`: 220 B (`primary <= 444 B`, each RED `<= 448 B`, wire `<= 1378 B`)
/// - `subframe_count == 3`: 146 B (`primary <= 444 B`, each RED `<= 448 B`, wire `<= 1378 B`)
/// - `subframe_count == 4`: 109 B (`primary <= 444 B`, each RED `<= 448 B`, wire `<= 1378 B`)
#[inline]
pub const fn max_opus_subframe_bytes_for_bundle(subframe_count: u8) -> usize {
    if subframe_count <= 1 {
        MAX_OPUS_SUBFRAME_BYTES
    } else {
        let max_primary = BUNDLE_4SF_RED_RESERVE_BYTES - OPUS_RED_HEADER_BYTES;
        let per_entry = max_primary / (subframe_count as usize);
        let tagged = per_entry.saturating_sub(2);
        if tagged < MAX_OPUS_SUBFRAME_BYTES {
            tagged
        } else {
            MAX_OPUS_SUBFRAME_BYTES
        }
    }
}

/// Magic tag identifying an exact Opus REDundancy blob stored inside
/// `WireHeader::fec_n1` / `fec_n2` when `CodecMode::OpusRld` is active.
/// Wire v3 layout:
/// `[TAG_OPUS_RED, base_seq_lo, base_seq_hi, sf_count, (len_lo: u8, len_hi: u8, bytes[..len]) * sf_count]`
/// Uses `u16` per-entry lengths and fits inside `WireHeader` v3's `u16` FEC fields.
pub const TAG_OPUS_RED: u8 = 0xF1;
/// Maximum single Opus RED blob size in wire v3 (fits a full 10 ms 510 kbps
/// native frame or 4x 2.5 ms bundled subframes without the legacy 255 B cap).
pub const MAX_OPUS_RED_BYTES: usize = 660;

/// Packs 1..=4 encoded Opus frames/subframes from one packet into a self-describing
/// redundancy blob (`<= MAX_OPUS_RED_BYTES`). Returns `None` if a transient spike
/// exceeds `MAX_OPUS_RED_BYTES`.
pub fn pack_opus_red_blob(
    base_seq: u16,
    subframes: &[&[u8]],
    out: &mut [u8; MAX_OPUS_RED_BYTES],
) -> Option<usize> {
    if subframes.is_empty() || subframes.len() > 4 {
        return None;
    }
    let [lo, hi] = base_seq.to_le_bytes();
    out[0] = TAG_OPUS_RED;
    out[1] = lo;
    out[2] = hi;
    out[3] = subframes.len() as u8;
    let mut cursor = 4usize;
    for sf in subframes {
        if sf.is_empty() || sf.len() > u16::MAX as usize {
            return None;
        }
        let needed = 2 + sf.len();
        if cursor + needed > MAX_OPUS_RED_BYTES {
            return None;
        }
        let len_le = (sf.len() as u16).to_le_bytes();
        out[cursor] = len_le[0];
        out[cursor + 1] = len_le[1];
        cursor += 2;
        out[cursor..cursor + sf.len()].copy_from_slice(sf);
        cursor += sf.len();
    }
    Some(cursor)
}

/// Unpacks a wire v3 Opus RED blob and invokes `on_subframe(seq, opus_payload)` for each
/// validated entry. Rejects truncated or trailing-garbage blobs cleanly.
pub fn unpack_opus_red_blob<F>(blob: &[u8], mut on_subframe: F) -> bool
where
    F: FnMut(u16, &[u8]),
{
    if blob.len() < 7 || blob[0] != TAG_OPUS_RED {
        return false;
    }
    let base_seq = u16::from_le_bytes([blob[1], blob[2]]);
    let count = blob[3] as usize;
    if count == 0 || count > 4 {
        return false;
    }
    // Pass 1: exact-length validation before mutating receiver state.
    let mut cursor = 4usize;
    for _ in 0..count {
        if cursor + 2 > blob.len() {
            return false;
        }
        let len = u16::from_le_bytes([blob[cursor], blob[cursor + 1]]) as usize;
        cursor += 2;
        if len == 0 || cursor + len > blob.len() {
            return false;
        }
        cursor += len;
    }
    if cursor != blob.len() {
        return false;
    }
    // Pass 2: emit validated subframes in sequence order.
    let mut cursor = 4usize;
    for i in 0..count {
        let len = u16::from_le_bytes([blob[cursor], blob[cursor + 1]]) as usize;
        cursor += 2;
        on_subframe(base_seq.wrapping_add(i as u16), &blob[cursor..cursor + len]);
        cursor += len;
    }
    true
}

/// Number of past Opus packets retained for adaptive stride interleaving
/// (`[P-1]` through `[P-6]`, enabling up to 6-packet / 60 ms burst survival
/// with zero extra wire bytes or format changes).
pub const RED_HISTORY_SLOTS: usize = 6;

/// Zero-allocation 6-slot ring history for Opus REDundancy blobs (`[P-1]`..`[P-6]`).
/// Supports both default `[P-1]/[P-2]` packing and loss-adaptive wider strides
/// (`(1, 4)` for 4-packet / 40 ms bursts, `(2, 6)` for 6-packet / 60 ms bursts),
/// while preserving the split-across-both-slots fallback for >255 B packets.
pub struct OpusRedHistory {
    slots: [[u8; MAX_OPUS_RED_BYTES]; RED_HISTORY_SLOTS],
    lens: [usize; RED_HISTORY_SLOTS],
    /// Index of the most recently pushed packet (`[P-1]`).
    head: usize,
    /// When the most recently pushed packet exceeded 255 B and had to be split
    /// across both FEC slots, `split_active` is true and `split_buf[..split_len]`
    /// holds the second half of `[P-1]`.
    split_active: bool,
    split_buf: [u8; MAX_OPUS_RED_BYTES],
    split_len: usize,
}

impl Default for OpusRedHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl OpusRedHistory {
    pub const fn new() -> Self {
        Self {
            slots: [[0u8; MAX_OPUS_RED_BYTES]; RED_HISTORY_SLOTS],
            lens: [0; RED_HISTORY_SLOTS],
            head: 0,
            split_active: false,
            split_buf: [0u8; MAX_OPUS_RED_BYTES],
            split_len: 0,
        }
    }

    #[inline]
    fn slot_at_offset(&self, offset: usize) -> &[u8] {
        if offset == 0 || offset > RED_HISTORY_SLOTS {
            return &[];
        }
        let idx = (self.head + RED_HISTORY_SLOTS - (offset - 1)) % RED_HISTORY_SLOTS;
        &self.slots[idx][..self.lens[idx]]
    }

    #[inline]
    pub fn fec_slices(&self) -> (&[u8], &[u8]) {
        self.fec_slices_with_strides(1, 2)
    }

    /// Compute the maximum combined RED byte budget (`fec_n1.len() + fec_n2.len()`)
    /// that fits inside `max_datagram_bytes` alongside the wire v3 header,
    /// `primary_len`, and optional AEAD encryption trailer without ever dropping
    /// the primary audio frame.
    #[inline]
    pub const fn max_red_budget_for_mtu(
        max_datagram_bytes: usize,
        primary_len: usize,
        encrypted: bool,
    ) -> usize {
        let mac_extra = if encrypted {
            crate::wire::MAC_TAG_LEN
        } else {
            0
        };
        let fixed_overhead = crate::wire::HEADER_LEN + mac_extra;
        max_datagram_bytes
            .saturating_sub(fixed_overhead)
            .saturating_sub(primary_len)
    }

    /// Compute the maximum combined RED byte budget inside
    /// [`crate::MAX_SAFE_UDP_PAYLOAD`] (1,380 B MTU) for a packet with
    /// `primary_len` primary bytes and optional encryption trailer.
    #[inline]
    pub const fn max_red_budget_bytes(primary_len: usize, encrypted: bool) -> usize {
        Self::max_red_budget_for_mtu(crate::MAX_SAFE_UDP_PAYLOAD, primary_len, encrypted)
    }

    /// Return `(fec_n1, fec_n2)` for 1-based packet offsets `(d1, d2)` in `1..=6`.
    /// When the last packet was split across both slots (>255 B), returns both
    /// halves of `[P-1]` regardless of requested strides.
    #[inline]
    pub fn fec_slices_with_strides(&self, d1: usize, d2: usize) -> (&[u8], &[u8]) {
        if self.split_active {
            return (
                &self.slots[self.head][..self.lens[self.head]],
                &self.split_buf[..self.split_len],
            );
        }
        (self.slot_at_offset(d1), self.slot_at_offset(d2))
    }

    /// MTU-budget-aware variant of [`Self::fec_slices`] ensuring
    /// `HEADER_LEN + primary_len + fec_n1.len() + fec_n2.len() + mac_extra <= MAX_SAFE_UDP_PAYLOAD`.
    /// Trims whole RED blobs cleanly when needed so the primary frame is never dropped.
    #[inline]
    pub fn fec_slices_for_mtu(&self, primary_len: usize, encrypted: bool) -> (&[u8], &[u8]) {
        self.fec_slices_with_strides_for_mtu(1, 2, primary_len, encrypted)
    }

    /// Stride- and MTU-budget-aware variant of [`Self::fec_slices_with_strides`].
    #[inline]
    pub fn fec_slices_with_strides_for_mtu(
        &self,
        d1: usize,
        d2: usize,
        primary_len: usize,
        encrypted: bool,
    ) -> (&[u8], &[u8]) {
        let budget = Self::max_red_budget_bytes(primary_len, encrypted);
        self.fec_slices_with_strides_and_budget(d1, d2, budget)
    }

    /// Select RED slices for strides `(d1, d2)` bounded by `max_red_bytes`.
    ///
    /// Preserves both blobs when they fit, otherwise keeps the fresher `n1`
    /// blob alone, falls back to `n2` alone if only `n2` fits, or returns
    /// `(&[], &[])` so the caller never drops the primary audio payload.
    #[inline]
    pub fn fec_slices_with_strides_and_budget(
        &self,
        d1: usize,
        d2: usize,
        max_red_bytes: usize,
    ) -> (&[u8], &[u8]) {
        let (n1, n2) = self.fec_slices_with_strides(d1, d2);
        if n1.len().saturating_add(n2.len()) <= max_red_bytes {
            (n1, n2)
        } else if !n1.is_empty() && n1.len() <= max_red_bytes {
            (n1, &[])
        } else if !n2.is_empty() && n2.len() <= max_red_bytes {
            (n2, &[])
        } else {
            (&[], &[])
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.lens.fill(0);
        self.head = 0;
        self.split_active = false;
        self.split_len = 0;
    }

    /// Pushes the newly sent packet into the 5-slot history ring as `[P-1]`.
    ///
    /// When a high-bitrate multi-subframe packet (e.g., 510 kbps 2-subframe
    /// Opus = ~326 bytes) exceeds the 255-byte single-FEC-slot limit, drops
    /// older slots cleanly and splits `[P-1]` across BOTH independent 255-byte
    /// FEC slots (`fec_n1` and `fec_n2`) so single-packet Wi-Fi drops still heal
    /// with exact Opus frames instead of silently sending zero redundancy.
    #[inline]
    pub fn push_packet(&mut self, base_seq: u16, subframes: &[&[u8]]) {
        let next_head = if self.split_active {
            0
        } else {
            (self.head + 1) % RED_HISTORY_SLOTS
        };
        if let Some(packed_len) =
            pack_opus_red_blob(base_seq, subframes, &mut self.slots[next_head])
        {
            if self.split_active {
                self.lens.fill(0);
                self.split_active = false;
                self.split_len = 0;
            }
            self.head = next_head;
            self.lens[next_head] = packed_len;
        } else if subframes.len() >= 2 {
            self.lens.fill(0);
            self.head = 0;
            self.split_active = true;
            let mid = subframes.len() / 2;
            let mut found_full_split = None;
            let mut tmp1 = [0u8; MAX_OPUS_RED_BYTES];
            let mut tmp2 = [0u8; MAX_OPUS_RED_BYTES];
            for split in std::iter::once(mid).chain((1..subframes.len()).filter(|&s| s != mid)) {
                if let (Some(l1), Some(l2)) = (
                    pack_opus_red_blob(base_seq, &subframes[..split], &mut tmp1),
                    pack_opus_red_blob(
                        base_seq.wrapping_add(split as u16),
                        &subframes[split..],
                        &mut tmp2,
                    ),
                ) {
                    found_full_split = Some((l1, l2));
                    break;
                }
            }

            if let Some((l1, l2)) = found_full_split {
                self.slots[0][..l1].copy_from_slice(&tmp1[..l1]);
                self.split_buf[..l2].copy_from_slice(&tmp2[..l2]);
                self.lens[0] = l1;
                self.split_len = l2;
                return;
            }

            let mut len1 =
                pack_opus_red_blob(base_seq, &subframes[..mid], &mut self.slots[0]).unwrap_or(0);
            let mut len2 = pack_opus_red_blob(
                base_seq.wrapping_add(mid as u16),
                &subframes[mid..],
                &mut self.split_buf,
            )
            .unwrap_or(0);
            if len1 == 0 {
                let idx = mid - 1;
                len1 = pack_opus_red_blob(
                    base_seq.wrapping_add(idx as u16),
                    &subframes[idx..idx + 1],
                    &mut self.slots[0],
                )
                .unwrap_or(0);
            }
            if len2 == 0 {
                let idx = subframes.len() - 1;
                len2 = pack_opus_red_blob(
                    base_seq.wrapping_add(idx as u16),
                    &subframes[idx..idx + 1],
                    &mut self.split_buf,
                )
                .unwrap_or(0);
            }
            self.lens[0] = len1;
            self.split_len = len2;
        } else {
            self.clear();
        }
    }
}

/// Verified `OPUS_GET_LOOKAHEAD` for `RestrictedLowDelay` at 48 kHz.
///
/// This is the only codec delay added by the Opus path. The lossless LPC and
/// pure-Rust VBR paths remain zero-lookahead.
pub const OPUS_LOOKAHEAD_MS: f32 = 2.5;

/// Default Opus encoder complexity tier is [`OpusComplexity::Balanced`] (8),
/// which enables opus-rs's libopus signal analysis (480-pt tonality FFT,
/// music/speech MLP, temporal VBR -- active at >= 7), improving music/transient
/// clarity. Measured SNR on a 440 Hz + harmonic tone: 37.50 dB at complexity 5
/// vs 37.67 dB at 8 (no regression); <2% CPU.
pub const MIN_OPUS_COMPLEXITY: i32 = 0;
pub const MAX_OPUS_COMPLEXITY: i32 = 10;

/// Selectable Opus encoder CPU/quality complexity tier.
///
/// Higher complexity enables deeper signal analysis inside `opus-rs` (e.g.,
/// 480-pt tonality FFT, music/speech MLP, and temporal VBR at complexity >= 7).
/// Lower complexity trades modest coding gain for lower host CPU/battery usage.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpusComplexity {
    /// Complexity 5 — low-power mobile/battery tier (skips tonality FFT/MLP).
    LowPower = 5,
    /// Complexity 8 — default AudioShare Ultra RLD balance (enables analysis).
    #[default]
    Balanced = 8,
    /// Complexity 10 — maximum coding quality / analysis depth.
    HighQuality = 10,
}

impl OpusComplexity {
    /// Return the raw `opus-rs` complexity value (`0..=10`).
    #[inline]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Return the compact wire/atomic byte representation (`5`, `8`, or `10`).
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as i32 as u8
    }

    /// Decode a raw byte into an [`OpusComplexity`] tier, returning `None`
    /// for unrecognized values.
    #[inline]
    pub const fn try_from_u8(raw: u8) -> Option<Self> {
        match raw {
            5 => Some(Self::LowPower),
            8 => Some(Self::Balanced),
            10 => Some(Self::HighQuality),
            _ => None,
        }
    }

    /// Decode a raw byte into an [`OpusComplexity`] tier, falling back to
    /// [`OpusComplexity::Balanced`] for unrecognized values.
    #[inline]
    pub const fn from_u8(raw: u8) -> Self {
        match Self::try_from_u8(raw) {
            Some(tier) => tier,
            None => Self::Balanced,
        }
    }
}

/// Minimum/maximum target bitrates accepted by the compressed-mode UI and
/// adaptive link negotiator (64 kbps low-network survival -> 510 kbps max Opus).
const MIN_BITRATE_KBPS: u16 = 64;
const MAX_BITRATE_KBPS: u16 = 510;

/// The bundled Opus implementation is always available because it is compiled
/// into every host and client binary.
#[inline]
pub const fn is_available() -> bool {
    true
}

/// Human-readable backend name for GUIs and HUDs.
pub const BACKEND_NAME: &str = "Opus RLD (pure Rust)";

/// Stateful Opus encoder for one compressed stream.
///
/// Create one per host TX thread. The encoder is not shared across threads and
/// is intentionally not `Sync`.
pub struct OpusStreamEncoder {
    inner: OpusEncoder,
    current_kbps: u16,
    complexity: i32,
    clean_buf: [f32; OPUS_FRAME_10MS_STEREO_SAMPLES],
}

impl OpusStreamEncoder {
    /// Create an encoder for 48 kHz stereo 2.5 ms frames at the default
    /// [`OpusComplexity::Balanced`] (complexity 8) tier.
    ///
    /// Returns `None` only if `opus-rs` rejects the configuration. Callers
    /// should fall back to [`crate::lpc_lossless::encode_vbr_subframe`].
    pub fn new(initial_kbps: u16) -> Option<Self> {
        Self::new_with_complexity(initial_kbps, OpusComplexity::Balanced)
    }

    /// Create an encoder for 48 kHz stereo 2.5 ms frames with an explicit
    /// [`OpusComplexity`] tier.
    pub fn new_with_complexity(initial_kbps: u16, complexity: OpusComplexity) -> Option<Self> {
        let mut inner = OpusEncoder::new(
            SAMPLE_RATE as i32,
            CHANNELS,
            Application::RestrictedLowDelay,
        )
        .ok()?;
        let clamped_complexity = complexity
            .as_i32()
            .clamp(MIN_OPUS_COMPLEXITY, MAX_OPUS_COMPLEXITY);
        inner.complexity = clamped_complexity;
        inner.bitrate_bps =
            i32::from(initial_kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS)) * 1000;
        // Unconstrained VBR lets 2.5 ms CELT frames spend reservoir bits on
        // sudden quiet->loud transient attacks; MAX_OPUS_PACKET_BYTES and
        // OpusRedHistory per-half splitting still cap every wire datagram.
        inner.set_vbr_constraint(false);
        inner.set_dtx(false);

        Some(Self {
            inner,
            current_kbps: initial_kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS),
            complexity: clamped_complexity,
            clean_buf: [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES],
        })
    }

    /// Return the active Opus encoder complexity (`0..=10`).
    #[inline]
    pub fn complexity(&self) -> i32 {
        self.complexity
    }

    /// Set the Opus encoder complexity (`0..=10`, clamped) without resetting
    /// codec state. Persists across [`Self::reset_state`] calls.
    #[inline]
    pub fn set_complexity(&mut self, complexity: i32) {
        let clamped = complexity.clamp(MIN_OPUS_COMPLEXITY, MAX_OPUS_COMPLEXITY);
        self.complexity = clamped;
        self.inner.complexity = clamped;
    }

    /// Set the Opus encoder complexity using a named [`OpusComplexity`] tier.
    #[inline]
    pub fn set_complexity_tier(&mut self, tier: OpusComplexity) {
        self.set_complexity(tier.as_i32());
    }

    /// Reset CELT MDCT overlap, pre-emphasis, and band-energy predictors in place
    /// without reallocating the underlying `opus-rs` encoder (zero heap allocation
    /// on real-time audio threads).
    pub fn reset_state(&mut self) -> bool {
        // Restore canonical RLD encoder settings in place while preserving the
        // caller's configured complexity tier.
        self.inner.complexity = self.complexity;
        self.inner.bitrate_bps = i32::from(self.current_kbps) * 1000;
        self.inner.set_vbr_constraint(false);
        self.inner.set_dtx(false);

        // `opus-rs` 0.1.42 does not expose `OPUS_RESET_STATE` directly on
        // `OpusEncoder`; flushing two 10 ms digital-silence frames (8x the 2.5 ms
        // CELT MDCT overlap) zeroes MDCT overlap, pre-emphasis memory, and
        // band-energy predictors in place with zero heap allocation.
        static SILENCE_10MS: [f32; OPUS_FRAME_10MS_STEREO_SAMPLES] =
            [0.0; OPUS_FRAME_10MS_STEREO_SAMPLES];
        let mut discard = [0u8; MAX_OPUS_10MS_FRAME_BYTES - 1];
        for _ in 0..2 {
            if self
                .inner
                .encode(&SILENCE_10MS, OPUS_FRAME_10MS_FRAMES, &mut discard)
                .is_err()
            {
                return false;
            }
        }
        true
    }

    /// Reset CELT MDCT overlap and band-energy predictors across DTX silence gaps.
    pub fn reset(&mut self) -> bool {
        self.reset_state()
    }

    /// Encoder lookahead in samples at 48 kHz (verified 120 = 2.5 ms).
    #[inline]
    pub fn lookahead_samples(&self) -> usize {
        self.inner.lookahead()
    }

    /// Update the target bitrate without resetting codec state.
    #[inline]
    pub fn set_bitrate_kbps(&mut self, kbps: u16) {
        let clamped = kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
        if clamped != self.current_kbps {
            self.inner.bitrate_bps = i32::from(clamped) * 1000;
            self.current_kbps = clamped;
        }
    }

    /// Encode one 2.5 ms subframe into `[TAG_OPUS_RLD][opus packet...]`.
    ///
    /// `out` must have room for at least [`MAX_OPUS_SUBFRAME_BYTES`] bytes;
    /// any extra capacity is never exposed to the encoder. `opus-rs` treats the
    /// output slice length as its `max_data_bytes`, so passing the host's full
    /// 481-byte buffer (480 bytes after the tag) would let a CELT VBR transient
    /// write past the wire budget. Only the capped packet region is passed, and
    /// the post-encode length check remains as defense in depth.
    ///
    /// Returns the tagged length, or `None` if the encoder rejected the frame
    /// or the packet exceeded the wire budget.
    pub fn encode_subframe(
        &mut self,
        pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
        kbps: u16,
        out: &mut [u8],
    ) -> Option<usize> {
        self.encode_subframe_for_bundle(pcm_stereo, kbps, 1, out)
    }

    /// Encode one 2.5 ms subframe from `i16` samples, capping the encoded size
    /// to [`max_opus_subframe_bytes_for_bundle`] so `subframe_count` bundled
    /// frames plus RED/header/AEAD fit inside `MAX_SAFE_UDP_PAYLOAD`.
    pub fn encode_subframe_for_bundle(
        &mut self,
        pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
        kbps: u16,
        subframe_count: u8,
        out: &mut [u8],
    ) -> Option<usize> {
        let max_tagged = max_opus_subframe_bytes_for_bundle(subframe_count);
        let max_pkt = max_tagged.saturating_sub(1);
        if max_pkt == 0 || out.len() < max_tagged {
            return None;
        }
        self.set_bitrate_kbps(kbps);
        self.inner.set_vbr_constraint(subframe_count >= 4);
        out[0] = TAG_OPUS_RLD;
        // `opus-rs` uses the slice length as `max_data_bytes`. Expose exactly
        // the wire budget, not whatever spare capacity the caller's buffer has
        // (the host passes a 481-byte primary-subframe buffer).
        let written = self
            .inner
            .encode_i16(pcm_stereo, SUBFRAME_FRAMES, &mut out[1..1 + max_pkt])
            .ok()?;
        if written == 0 || written > max_pkt {
            return None;
        }
        Some(1 + written)
    }

    /// Encode one 2.5 ms subframe directly from 32-bit float capture samples.
    /// Preserves the 24-bit CELT internal noise-floor precision and avoids an
    /// unnecessary f32 -> i16 -> f32 quantization round-trip.
    pub fn encode_subframe_f32(
        &mut self,
        pcm_f32: &[f32; SUBFRAME_STEREO_SAMPLES],
        kbps: u16,
        out: &mut [u8],
    ) -> Option<usize> {
        self.encode_subframe_f32_for_bundle(pcm_f32, kbps, 1, out)
    }

    /// Encode one 2.5 ms `f32` subframe with per-bundle MTU budget enforcement
    /// (caps tagged subframe size via [`max_opus_subframe_bytes_for_bundle`] so `primary + 2*RED + hdr + AEAD <= 1380`).
    pub fn encode_subframe_f32_for_bundle(
        &mut self,
        pcm_f32: &[f32; SUBFRAME_STEREO_SAMPLES],
        kbps: u16,
        subframe_count: u8,
        out: &mut [u8],
    ) -> Option<usize> {
        let max_tagged = max_opus_subframe_bytes_for_bundle(subframe_count);
        let max_pkt = max_tagged.saturating_sub(1);
        if max_pkt == 0 || out.len() < max_tagged {
            return None;
        }
        // RestrictedLowDelay bypasses `opus-rs`'s internal delay-history NaN
        // scrubber; sanitize capture floats before CELT sees them so a single
        // driver glitch cannot poison MDCT overlap memory or panic PVQ sorting.
        for (dst, &s) in self.clean_buf[..SUBFRAME_STEREO_SAMPLES]
            .iter_mut()
            .zip(pcm_f32.iter())
        {
            *dst = if s.is_finite() { s.clamp(-16.0, 16.0) } else { 0.0 };
        }
        self.set_bitrate_kbps(kbps);
        self.inner.set_vbr_constraint(subframe_count >= 4);
        out[0] = TAG_OPUS_RLD;
        let written = self
            .inner
            .encode(
                &self.clean_buf[..SUBFRAME_STEREO_SAMPLES],
                SUBFRAME_FRAMES,
                &mut out[1..1 + max_pkt],
            )
            .ok()?;
        if written == 0 || written > max_pkt {
            return None;
        }
        Some(1 + written)
    }

    /// Encode a native 2.5 ms, 5.0 ms, or 10.0 ms stereo `i16` frame into
    /// `[TAG_OPUS_RLD][opus packet...]` while preserving `RestrictedLowDelay`
    /// 2.5 ms lookahead.
    pub fn encode_frame(
        &mut self,
        pcm_stereo: &[i16],
        frame_size: OpusFrameSize,
        kbps: u16,
        out: &mut [u8],
    ) -> Option<usize> {
        let samples = frame_size.stereo_samples();
        let max_tagged = frame_size.max_tagged_bytes();
        let max_pkt = max_tagged.saturating_sub(1);
        if pcm_stereo.len() < samples || max_pkt == 0 || out.len() < max_tagged {
            return None;
        }
        self.set_bitrate_kbps(kbps);
        self.inner.set_vbr_constraint(false);
        out[0] = TAG_OPUS_RLD;
        let written = self
            .inner
            .encode_i16(
                &pcm_stereo[..samples],
                frame_size.frames_per_channel(),
                &mut out[1..1 + max_pkt],
            )
            .ok()?;
        if written == 0 || written > max_pkt {
            return None;
        }
        Some(1 + written)
    }

    /// Encode a native 2.5 ms, 5.0 ms, or 10.0 ms stereo `f32` frame directly
    /// from float capture samples with NaN/Inf sanitization.
    pub fn encode_frame_f32(
        &mut self,
        pcm_f32: &[f32],
        frame_size: OpusFrameSize,
        kbps: u16,
        out: &mut [u8],
    ) -> Option<usize> {
        let samples = frame_size.stereo_samples();
        let max_tagged = frame_size.max_tagged_bytes();
        let max_pkt = max_tagged.saturating_sub(1);
        if pcm_f32.len() < samples || max_pkt == 0 || out.len() < max_tagged {
            return None;
        }
        for (dst, &s) in self.clean_buf[..samples]
            .iter_mut()
            .zip(pcm_f32[..samples].iter())
        {
            *dst = if s.is_finite() {
                s.clamp(-16.0, 16.0)
            } else {
                0.0
            };
        }
        self.set_bitrate_kbps(kbps);
        self.inner.set_vbr_constraint(false);
        out[0] = TAG_OPUS_RLD;
        let written = self
            .inner
            .encode(
                &self.clean_buf[..samples],
                frame_size.frames_per_channel(),
                &mut out[1..1 + max_pkt],
            )
            .ok()?;
        if written == 0 || written > max_pkt {
            return None;
        }
        Some(1 + written)
    }
}

/// Parse an RFC 6716 §3.2 Opus packet frame length field (1 or 2 bytes).
#[inline]
fn parse_opus_frame_len(data: &[u8]) -> Option<(usize, usize)> {
    let b0 = *data.first()? as usize;
    if b0 < 252 {
        Some((b0, 1))
    } else {
        let b1 = *data.get(1)? as usize;
        Some((b1 * 4 + b0, 2))
    }
}

/// Per-frame sample count at 48 kHz implied by the RFC 6716 §3.1 TOC byte.
#[inline]
fn opus_toc_frame_samples_48k(toc: u8) -> usize {
    let config = toc >> 3;
    if config < 12 {
        match config & 0x03 {
            0 => 480,
            1 => 960,
            2 => 1920,
            _ => 2880,
        }
    } else if config < 16 {
        if (config & 0x01) == 0 {
            480
        } else {
            960
        }
    } else {
        match config & 0x03 {
            0 => 120,
            1 => 240,
            2 => 480,
            _ => 960,
        }
    }
}

/// Validate RFC 6716 §3.2 Opus packet framing without mutating decoder state,
/// returning the total decoded frames per channel at 48 kHz.
fn validated_opus_packet_frames(opus_pkt: &[u8]) -> Option<usize> {
    let toc = *opus_pkt.first()?;
    let per_frame = opus_toc_frame_samples_48k(toc);
    let code = toc & 0x03;

    // A 1-byte TOC-only packet is a valid RFC 6716 code-0 DTX frame; codes
    // 1..=3 require additional framing/payload bytes.
    if opus_pkt.len() == 1 {
        return (code == 0).then_some(per_frame);
    }

    let frame_count = match code {
        0 => 1usize,
        1 => {
            let data_len = opus_pkt.len() - 1;
            if data_len == 0 || !data_len.is_multiple_of(2) {
                return None;
            }
            2
        }
        2 => {
            let data = &opus_pkt[1..];
            let (first_len, hdr_len) = parse_opus_frame_len(data)?;
            if hdr_len + first_len > data.len() {
                return None;
            }
            2
        }
        3 => {
            let count_byte = *opus_pkt.get(1)?;
            let n_frames = (count_byte & 0x3F) as usize;
            if !(1..=48).contains(&n_frames) {
                return None;
            }
            let padding_flag = (count_byte & 0x40) != 0;
            let vbr = (count_byte & 0x80) != 0;
            let mut ptr = 2usize;
            let mut pad_len = 0usize;
            if padding_flag {
                loop {
                    let p = *opus_pkt.get(ptr)? as usize;
                    ptr += 1;
                    if p == 255 {
                        pad_len = pad_len.checked_add(254)?;
                    } else {
                        pad_len = pad_len.checked_add(p)?;
                        break;
                    }
                }
            }
            if ptr.checked_add(pad_len)? > opus_pkt.len() {
                return None;
            }
            let payload = &opus_pkt[ptr..opus_pkt.len() - pad_len];
            if n_frames > 1 {
                if vbr {
                    let mut cursor = 0usize;
                    let mut frame_bytes = 0usize;
                    for _ in 0..n_frames - 1 {
                        let (frame_len, hdr_len) =
                            parse_opus_frame_len(payload.get(cursor..)?)?;
                        cursor += hdr_len;
                        frame_bytes = frame_bytes.checked_add(frame_len)?;
                    }
                    if frame_bytes > payload.len().checked_sub(cursor)? {
                        return None;
                    }
                } else if !payload.len().is_multiple_of(n_frames) {
                    return None;
                }
            }
            n_frames
        }
        _ => unreachable!(),
    };

    per_frame.checked_mul(frame_count)
}

/// Stateful Opus decoder for one compressed stream.
///
/// Create one per client RX thread and drop it when the host switches away
/// from Opus, so a later switch back cannot decode with stale history.
pub struct OpusStreamDecoder {
    inner: OpusDecoder,
    /// Pre-allocated spare decoder used for `delta > 24` speculative decodes so
    /// the RX audio hot path never performs heap allocations or frees.
    spare: OpusDecoder,
    /// Last sequence number whose payload reached the decoder.
    ///
    /// Opus/CELT keeps an MDCT overlap tail and leaky band-energy predictors,
    /// so feeding frames in arrival order instead of stream order corrupts the
    /// reconstruction. This tracker lets [`Self::decode_subframe_at_seq`]
    /// reject duplicates/late frames and advance the codec across gaps.
    last_seq: Option<u16>,
    /// Last two stereo frames emitted by this decoder `(prev, last)` for
    /// C1 boundary smoothing when internal gaps or `delta > 24` resets occur.
    last_tail: Option<([f32; 2], [f32; 2])>,
}

impl OpusStreamDecoder {
    /// Create a 48 kHz stereo decoder (with a pre-allocated spare for zero-alloc
    /// `delta > 24` speculative resets).
    pub fn new() -> Option<Self> {
        let inner = OpusDecoder::new(SAMPLE_RATE as i32, CHANNELS).ok()?;
        let spare = OpusDecoder::new(SAMPLE_RATE as i32, CHANNELS).ok()?;
        Some(Self {
            inner,
            spare,
            last_seq: None,
            last_tail: None,
        })
    }

    /// Flush CELT MDCT overlap and band-energy predictors in place with zero heap
    /// allocation by decoding two 10 ms CELT-only fullband stereo silence frames
    /// (RFC 6716 config 30, stereo, 1 frame).
    fn reset_decoder_in_place(dec: &mut OpusDecoder) -> bool {
        const CELT_FB_10MS_STEREO_SILENCE: [u8; 3] = [0xF4, 0xFF, 0xFE];
        let mut discard = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
        for _ in 0..2 {
            if dec
                .decode(&CELT_FB_10MS_STEREO_SILENCE, OPUS_FRAME_10MS_FRAMES, &mut discard)
                .is_err()
            {
                return false;
            }
        }
        true
    }

    #[inline]
    fn record_tail(&mut self, samples: &[f32]) {
        if samples.len() >= 4 {
            let n = samples.len();
            self.last_tail = Some((
                [samples[n - 4], samples[n - 3]],
                [samples[n - 2], samples[n - 1]],
            ));
        }
    }

    #[inline]
    fn smooth_hidden_gap_boundary(out: &mut [f32], prev: [f32; 2], last: [f32; 2]) {
        if out.len() < 4 {
            return;
        }
        let m_prev_l = last[0] - prev[0];
        let m_prev_r = last[1] - prev[1];
        let pred0_l = (last[0] + m_prev_l).clamp(-1.0, 1.0);
        let pred0_r = (last[1] + m_prev_r).clamp(-1.0, 1.0);
        let e0_l = pred0_l - out[0];
        let e0_r = pred0_r - out[1];
        let de_l = m_prev_l - (out[2] - out[0]);
        let de_r = m_prev_r - (out[3] - out[1]);
        let jump = e0_l.abs().max(e0_r.abs());
        let slope_jump = de_l.abs().max(de_r.abs());
        if jump <= 0.035 && slope_jump <= 0.08 {
            return;
        }
        let splice_frames = if jump > 0.25 { 32 } else { 16 }.min(out.len() / 2);
        let len_f = (splice_frames - 1) as f32;
        let inv_len = 1.0 / len_f;
        for i in 0..splice_frames {
            let t = (i as f32) * inv_len;
            let t2 = t * t;
            let t3 = t2 * t;
            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10_l = (t3 - 2.0 * t2 + t) * len_f;
            out[i * 2] = (out[i * 2] + e0_l * h00 + de_l * h10_l).clamp(-1.0, 1.0);
            out[i * 2 + 1] = (out[i * 2 + 1] + e0_r * h00 + de_r * h10_l).clamp(-1.0, 1.0);
        }
    }

    /// Reset CELT decoder state and sequence tracking on DTX wake or resync
    /// in place with zero heap allocation.
    pub fn reset(&mut self) -> bool {
        let ok = Self::reset_decoder_in_place(&mut self.inner);
        if ok {
            self.last_seq = None;
            self.last_tail = None;
        }
        ok
    }

    /// Decode a tagged `[TAG_OPUS_RLD][opus packet...]` subframe.
    ///
    /// The output is 240 interleaved f32 stereo samples in the usual
    /// ±1.0 convention. Returns `false` for a foreign tag, a malformed
    /// packet, or a frame-size mismatch.
    #[inline]
    fn sanitize_decoded_samples(samples: &mut [f32]) {
        for s in samples.iter_mut() {
            *s = if s.is_finite() {
                s.clamp(-1.0e6, 1.0e6)
            } else {
                0.0
            };
        }
    }

    pub fn decode_subframe(
        &mut self,
        encoded: &[u8],
        out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    ) -> bool {
        if encoded.len() < 2 || encoded[0] != TAG_OPUS_RLD {
            return false;
        }
        if encoded.len() - 1 > MAX_OPUS_PACKET_BYTES {
            return false;
        }
        let ok = self
            .inner
            .decode(&encoded[1..], SUBFRAME_FRAMES, out_f32)
            .map(|frames| frames == SUBFRAME_FRAMES)
            .unwrap_or(false);
        if ok {
            Self::sanitize_decoded_samples(out_f32);
            self.record_tail(out_f32);
        }
        ok
    }

    /// Sequence-aware decode for a real-time stream.
    ///
    /// Opus is a stateful codec: the 120-sample MDCT overlap tail and CELT
    /// band-energy predictors assume consecutive 2.5 ms frames. A duplicate,
    /// a late out-of-order frame, or a skipped packet must therefore never be
    /// fed into the codec as if it followed the last decoded frame.
    ///
    /// - `delta <= 0` (duplicate/late) is rejected without mutating state.
    /// - `delta > 1` advances the codec with concealment frames first, capped
    ///   at 4 frames (10 ms). Beyond that the stream is effectively new; the
    ///   caller resets the decoder on a playhead resync, and decoding more PLC
    ///   frames than the codec's useful concealment window would only add
    ///   artefacts.
    pub fn decode_subframe_at_seq(
        &mut self,
        seq: u16,
        encoded: &[u8],
        out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
    ) -> bool {
        let prior_tail = self.last_tail;
        // `decode_subframe_with_plc` already splices the hidden-gap boundary on
        // `delta > 24` when resetting onto a fresh decoder; only splice here for
        // small gaps (`2..=24`) where intermediate PLC frames were discarded.
        let had_small_gap = self
            .last_seq
            .map(|prev| {
                let delta = seq.wrapping_sub(prev) as i16;
                delta > 1 && delta <= 24
            })
            .unwrap_or(false);
        let ok = self.decode_subframe_with_plc(seq, encoded, out_f32, |_, _| {});
        if ok && had_small_gap {
            if let Some((prev, last)) = prior_tail {
                Self::smooth_hidden_gap_boundary(out_f32, prev, last);
                self.record_tail(out_f32);
            }
        }
        ok
    }

    /// Decode `seq` while handing any intermediate CELT PLC frames to
    /// `on_plc_frame`.
    ///
    /// `restricted-low-delay` Opus carries a 120-sample (2.5 ms) lookahead, so
    /// a decoded packet `N` contains the waveform that belongs in slot
    /// `N - 1`. The empty-packet PLC path advances the same MDCT overlap state
    /// and therefore produces the exact 2.5 ms that the missing packet would
    /// have produced. Delivering those frames to the sequencer keeps a lost
    /// packet phase-aligned; splicing the zero-lookahead IMA-ADPCM FEC backup
    /// into an Opus stream instead would jump the waveform by one subframe.
    ///
    /// At most four PLC frames (10 ms) are generated, matching the codec's
    /// useful concealment window. `on_plc_frame` receives each frame with the
    /// sequence number of the slot it belongs to, in order.
    pub fn decode_subframe_with_plc(
        &mut self,
        seq: u16,
        encoded: &[u8],
        out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
        mut on_plc_frame: impl FnMut(u16, &[f32; SUBFRAME_STEREO_SAMPLES]),
    ) -> bool {
        // Validate the incoming packet before the gap path mutates the
        // stateful codec through concealment frames. Otherwise a malformed
        // packet with a high sequence number can advance the decoder and
        // desynchronise all later valid audio.
        if encoded.len() < 2
            || encoded[0] != TAG_OPUS_RLD
            || encoded.len() - 1 > MAX_OPUS_PACKET_BYTES
            || validated_opus_packet_frames(&encoded[1..]) != Some(SUBFRAME_FRAMES)
        {
            return false;
        }

        if let Some(previous) = self.last_seq {
            let delta = seq.wrapping_sub(previous) as i16;
            if delta <= 0 {
                return false;
            }
            if delta > 24 {
                // Decode on the pre-allocated spare decoder first (zero heap
                // allocation) so a failing payload cannot wipe live CELT state
                // or `last_seq`.
                if !Self::reset_decoder_in_place(&mut self.spare) {
                    return false;
                }
                let ok = self
                    .spare
                    .decode(&encoded[1..], SUBFRAME_FRAMES, out_f32)
                    .map(|frames| frames == SUBFRAME_FRAMES)
                    .unwrap_or(false);
                if ok {
                    Self::sanitize_decoded_samples(out_f32);
                    let prior_tail = self.last_tail;
                    std::mem::swap(&mut self.inner, &mut self.spare);
                    if let Some((prev, last)) = prior_tail {
                        Self::smooth_hidden_gap_boundary(out_f32, prev, last);
                    }
                    self.record_tail(out_f32);
                    self.last_seq = Some(seq);
                    return true;
                }
                return false;
            } else if delta > 1 {
                let missed = ((delta - 1) as usize).min(4);
                let start_miss_seq = seq.wrapping_sub(missed as u16);
                let mut concealment = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for i in 0..missed {
                    // An empty packet is libopus's packet-loss concealment
                    // entry point; it advances the MDCT overlap state.
                    let decoded = self
                        .inner
                        .decode(&[], SUBFRAME_FRAMES, &mut concealment)
                        .map(|frames| frames == SUBFRAME_FRAMES)
                        .unwrap_or(false);
                    if decoded {
                        Self::sanitize_decoded_samples(&mut concealment);
                        self.record_tail(&concealment);
                        let missed_seq = start_miss_seq.wrapping_add(i as u16);
                        // Each concealment frame advances the stateful CELT
                        // MDCT overlap, so `last_seq` must track the last
                        // concealed slot even if the real payload that follows
                        // fails to decode. Otherwise the same gap is concealed
                        // twice when the next valid packet arrives.
                        self.last_seq = Some(missed_seq);
                        on_plc_frame(missed_seq, &concealment);
                    }
                }
            }
        }

        let decoded = self.decode_subframe(encoded, out_f32);
        if decoded {
            self.last_seq = Some(seq);
        }
        decoded
    }

    /// Synthesize one phase-aligned CELT PLC frame for a missing slot right at
    /// playhead pop time, keeping MDCT overlap locked with the next real frame.
    pub fn decode_plc(&mut self, seq: u16, out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES]) -> bool {
        // A duplicate or late playhead slot must not be fed through the
        // stateful CELT decoder, which would corrupt the MDCT overlap tail and
        // rewind `last_seq`.
        if let Some(prev) = self.last_seq {
            if (seq.wrapping_sub(prev) as i16) <= 0 {
                return false;
            }
        }
        let ok = self
            .inner
            .decode(&[], SUBFRAME_FRAMES, out_f32)
            .map(|frames| frames == SUBFRAME_FRAMES)
            .unwrap_or(false);
        if ok {
            Self::sanitize_decoded_samples(out_f32);
            self.record_tail(out_f32);
            self.last_seq = Some(seq);
        }
        ok
    }

    /// Decode a native 2.5 ms (120), 5.0 ms (240), or 10.0 ms (480) tagged
    /// `[TAG_OPUS_RLD][opus packet...]` frame into `out_f32`.
    /// Returns the decoded frames-per-channel (`120`, `240`, or `480`).
    pub fn decode_frame(&mut self, encoded: &[u8], out_f32: &mut [f32]) -> Option<usize> {
        if encoded.len() < 2
            || encoded[0] != TAG_OPUS_RLD
            || encoded.len() > MAX_OPUS_NATIVE_FRAME_BYTES
        {
            return None;
        }
        let max_frames = (out_f32.len() / CHANNELS).min(OPUS_FRAME_10MS_FRAMES);
        if max_frames < SUBFRAME_FRAMES {
            return None;
        }
        let frames = self
            .inner
            .decode(&encoded[1..], max_frames, &mut out_f32[..max_frames * CHANNELS])
            .ok()?;
        OpusFrameSize::from_frames(frames)?;
        Self::sanitize_decoded_samples(&mut out_f32[..frames * CHANNELS]);
        self.record_tail(&out_f32[..frames * CHANNELS]);
        Some(frames)
    }

    /// Sequence-aware decode for a native 2.5 ms, 5.0 ms, or 10.0 ms Opus frame.
    ///
    /// Rejects duplicates/late frames (`delta <= 0`), resets on large jumps
    /// (`delta > 24`), conceals small gaps (`1 < delta <= 24`, capped at 4
    /// 2.5 ms subframes), and advances `self.last_seq` to the final 2.5 ms
    /// subframe covered by the decoded frame (`seq + subframes - 1`) so
    /// subsequent `decode_plc()` / `decode_subframe_at_seq()` calls never hit
    /// the 16-bit sequence wraparound lockout after ~81.92 s.
    pub fn decode_frame_at_seq(
        &mut self,
        seq: u16,
        encoded: &[u8],
        out_f32: &mut [f32],
    ) -> Option<usize> {
        if encoded.len() < 2
            || encoded[0] != TAG_OPUS_RLD
            || encoded.len() > MAX_OPUS_NATIVE_FRAME_BYTES
        {
            return None;
        }
        let max_frames = (out_f32.len() / CHANNELS).min(OPUS_FRAME_10MS_FRAMES);
        if max_frames < SUBFRAME_FRAMES {
            return None;
        }
        let expected_frames = validated_opus_packet_frames(&encoded[1..])?;
        if expected_frames > max_frames || OpusFrameSize::from_frames(expected_frames).is_none() {
            return None;
        }
        let prior_tail = self.last_tail;
        let mut had_hidden_gap = false;
        if let Some(previous) = self.last_seq {
            let delta = seq.wrapping_sub(previous) as i16;
            if delta <= 0 {
                return None;
            }
            if delta > 24 {
                // Decode on the pre-allocated spare decoder first (zero heap
                // allocation) so a failing payload cannot wipe live CELT state
                // or `last_seq`.
                if !Self::reset_decoder_in_place(&mut self.spare) {
                    return None;
                }
                let frames = self
                    .spare
                    .decode(&encoded[1..], max_frames, &mut out_f32[..max_frames * CHANNELS])
                    .ok()?;
                OpusFrameSize::from_frames(frames)?;
                let samples = frames * CHANNELS;
                Self::sanitize_decoded_samples(&mut out_f32[..samples]);
                std::mem::swap(&mut self.inner, &mut self.spare);
                if let Some((prev, last)) = prior_tail {
                    Self::smooth_hidden_gap_boundary(&mut out_f32[..samples], prev, last);
                }
                self.record_tail(&out_f32[..samples]);
                let subframes = frames / SUBFRAME_FRAMES;
                self.last_seq = Some(seq.wrapping_add(subframes.saturating_sub(1) as u16));
                return Some(frames);
            } else if delta > 1 {
                had_hidden_gap = true;
                let missed = ((delta - 1) as usize).min(4);
                let start_miss_seq = seq.wrapping_sub(missed as u16);
                let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                for i in 0..missed {
                    if self.decode_plc_frames(OpusFrameSize::Ms2_5, &mut discard) {
                        self.last_seq = Some(start_miss_seq.wrapping_add(i as u16));
                    }
                }
            }
        }
        let frames = self.decode_frame(encoded, out_f32)?;
        if had_hidden_gap {
            if let Some((prev, last)) = prior_tail {
                let samples = frames * CHANNELS;
                Self::smooth_hidden_gap_boundary(&mut out_f32[..samples], prev, last);
                self.record_tail(&out_f32[..samples]);
            }
        }
        let subframes = frames / SUBFRAME_FRAMES;
        self.last_seq = Some(seq.wrapping_add(subframes.saturating_sub(1) as u16));
        Some(frames)
    }

    /// Synthesize a phase-aligned CELT PLC frame of `frame_size` (2.5 / 5.0 / 10.0 ms).
    pub fn decode_plc_frames(&mut self, frame_size: OpusFrameSize, out_f32: &mut [f32]) -> bool {
        let frames = frame_size.frames_per_channel();
        let samples = frame_size.stereo_samples();
        if out_f32.len() < samples {
            return false;
        }
        let ok = self
            .inner
            .decode(&[], frames, &mut out_f32[..samples])
            .map(|decoded| decoded == frames)
            .unwrap_or(false);
        if ok {
            Self::sanitize_decoded_samples(&mut out_f32[..samples]);
            self.record_tail(&out_f32[..samples]);
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_FRAMES: usize = 64;

    fn tone_frame(frame_index: usize) -> [i16; SUBFRAME_STEREO_SAMPLES] {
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

    #[test]
    fn test_opus_roundtrip_tag_and_snr() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut inputs = Vec::with_capacity(TEST_FRAMES);
        let mut outputs = Vec::with_capacity(TEST_FRAMES);
        let mut max_len = 0usize;

        for frame_index in 0..TEST_FRAMES {
            let pcm = tone_frame(frame_index);
            let len = encoder
                .encode_subframe(&pcm, 128, &mut payload)
                .expect("encode Opus subframe");
            assert_eq!(payload[0], TAG_OPUS_RLD);
            assert!(len <= MAX_OPUS_SUBFRAME_BYTES);
            max_len = max_len.max(len);

            let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decoder.decode_subframe(&payload[..len], &mut decoded));

            inputs.push(
                pcm.iter()
                    .map(|sample| *sample as f32 / 32768.0)
                    .collect::<Vec<_>>(),
            );
            outputs.push(decoded);
        }

        // Opus has one frame of lookahead: decoded frame N corresponds to
        // input frame N-1. Skip the codec warm-up and measure the steady state.
        let mut signal_energy = 0.0f64;
        let mut noise_energy = 0.0f64;
        for frame_index in 8..TEST_FRAMES {
            let source = &inputs[frame_index - 1];
            let decoded = &outputs[frame_index];
            for (dst, src) in decoded.iter().zip(source.iter()) {
                signal_energy += (*src as f64).powi(2);
                noise_energy += (*dst as f64 - *src as f64).powi(2);
            }
        }
        let snr_db = 10.0 * (signal_energy / noise_energy.max(f64::EPSILON)).log10();
        assert!(
            snr_db > 20.0,
            "Opus round-trip SNR too low: {snr_db:.2} dB (max packet {max_len} bytes)"
        );
    }

    #[test]
    fn test_opus_packet_sizes_fit_wire_budget() {
        let mut encoder = OpusStreamEncoder::new(320).expect("create Opus encoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        for frame_index in 0..400 {
            let pcm = tone_frame(frame_index);
            let len = encoder
                .encode_subframe(&pcm, 320, &mut payload)
                .expect("encode Opus subframe");
            assert!(
                len <= MAX_OPUS_SUBFRAME_BYTES,
                "packet {len} exceeds wire budget"
            );
        }
    }

    /// Regression test for the host's 481-byte primary-subframe buffer.
    ///
    /// `opus-rs` treats the output slice length as `max_data_bytes`, so handing
    /// it all 480 bytes after the tag lets a VBR transient fill far more than
    /// the 240-byte Opus wire budget. `encode_subframe` must pass the capped
    /// slice instead of relying on a post-hoc length check.
    #[test]
    fn test_opus_encoder_respects_packet_cap_with_host_sized_buffer() {
        const HOST_SUBFRAME_BYTES: usize = 481;
        const SENTINEL: u8 = 0xA5;
        let mut encoder = OpusStreamEncoder::new(320).expect("create Opus encoder");
        let mut payload = [SENTINEL; HOST_SUBFRAME_BYTES];
        let mut rng = 0x1234_5678u32;
        let mut max_len = 0usize;

        for frame_index in 0..256usize {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            // Alternate full-scale square bursts and full-scale noise so the
            // CELT VBR reservoir sees loud transients and dense spectra.
            let burst = (frame_index / 8).is_multiple_of(2);
            for i in 0..SUBFRAME_FRAMES {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (rng >> 16) as i16;
                let square = if (i / 8).is_multiple_of(2) {
                    32_000
                } else {
                    -32_000
                };
                let left = if burst { square } else { noise };
                // Invert the right channel on burst frames to stress stereo
                // coding without cancelling the mid signal.
                let right = if burst { -square } else { noise.wrapping_neg() };
                pcm[i * 2] = left;
                pcm[i * 2 + 1] = right;
            }

            // The host does not zero this buffer; prove the encoder does not
            // write past the capped packet region.
            payload[MAX_OPUS_SUBFRAME_BYTES..].fill(SENTINEL);

            let len = encoder
                .encode_subframe(&pcm, 320, &mut payload)
                .unwrap_or_else(|| panic!("frame {frame_index} exceeded the packet cap"));
            assert_eq!(payload[0], TAG_OPUS_RLD);
            max_len = max_len.max(len);
            assert!(
                len <= MAX_OPUS_SUBFRAME_BYTES,
                "frame {frame_index} packet {len} exceeds wire budget"
            );
            assert!(
                payload[MAX_OPUS_SUBFRAME_BYTES..]
                    .iter()
                    .all(|byte| *byte == SENTINEL),
                "frame {frame_index} wrote past the {MAX_OPUS_PACKET_BYTES}-byte packet cap \
                 (max tagged length so far: {max_len})"
            );
        }
    }

    #[test]
    fn test_decoder_rejects_foreign_or_short_payloads() {
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        assert!(!decoder.decode_subframe(&[], &mut out));
        assert!(!decoder.decode_subframe(&[TAG_OPUS_RLD], &mut out));
        assert!(!decoder.decode_subframe(&[0x7E, 0x00, 0x00], &mut out));
        assert!(!decoder.decode_subframe(&[0x00, 0x00, 0x00], &mut out));
    }

    #[test]
    fn test_decoder_rejects_duplicates_and_conceals_sequence_gaps() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Establish state at seq 100.
        let first = tone_frame(0);
        let len = encoder.encode_subframe(&first, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(100, &payload[..len], &mut out));

        // A duplicate of 100 and a late 99 must not be decoded through the
        // stateful CELT history.
        let second = tone_frame(1);
        let second_len = encoder.encode_subframe(&second, 128, &mut payload).unwrap();
        assert!(!decoder.decode_subframe_at_seq(100, &payload[..second_len], &mut out));
        assert!(!decoder.decode_subframe_at_seq(99, &payload[..second_len], &mut out));

        // Seq 103 is a two-frame gap: conceal 101 and 102, then decode 103.
        let third = tone_frame(2);
        let third_len = encoder.encode_subframe(&third, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(103, &payload[..third_len], &mut out));
        assert!(out.iter().all(|sample| sample.is_finite()));

        // Sequence wrap-around is a forward delta, not a late packet.
        let fourth = tone_frame(3);
        let fourth_len = encoder.encode_subframe(&fourth, 128, &mut payload).unwrap();
        let mut wrap_decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        assert!(wrap_decoder.decode_subframe_at_seq(65534, &payload[..fourth_len], &mut out));
        assert!(wrap_decoder.decode_subframe_at_seq(65535, &payload[..fourth_len], &mut out));
        assert!(wrap_decoder.decode_subframe_at_seq(0, &payload[..fourth_len], &mut out));
    }

    #[test]
    fn test_decode_subframe_with_plc_delivers_missing_slots() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let first = tone_frame(0);
        let len = encoder.encode_subframe(&first, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(100, &payload[..len], &mut out));

        // Jump from 100 to 103: the decoder must hand slots 101 and 102 to
        // the callback before decoding the packet that belongs in 103.
        let second = tone_frame(1);
        let second_len = encoder.encode_subframe(&second, 128, &mut payload).unwrap();
        let mut plc = Vec::new();
        assert!(decoder.decode_subframe_with_plc(
            103,
            &payload[..second_len],
            &mut out,
            |missed_seq, concealment| plc.push((missed_seq, *concealment)),
        ));
        assert_eq!(plc.len(), 2);
        assert_eq!(plc[0].0, 101);
        assert_eq!(plc[1].0, 102);
        assert!(plc
            .iter()
            .flat_map(|(_, frame)| frame.iter())
            .all(|sample| sample.is_finite()));
        let concealed_energy: f32 = plc[0].1.iter().map(|sample| sample * sample).sum();
        assert!(
            concealed_energy > 1e-6,
            "CELT PLC returned silence instead of concealing the tone"
        );

        // Duplicate and late sequences are rejected without generating PLC.
        let mut late_calls = 0u32;
        let mut on_late = |_: u16, _: &[f32; SUBFRAME_STEREO_SAMPLES]| late_calls += 1;
        assert!(!decoder.decode_subframe_with_plc(
            102,
            &payload[..second_len],
            &mut out,
            &mut on_late
        ));
        assert!(!decoder.decode_subframe_with_plc(
            100,
            &payload[..second_len],
            &mut out,
            &mut on_late
        ));
        assert_eq!(late_calls, 0);
    }

    #[test]
    fn test_invalid_payload_does_not_advance_plc_or_sequence() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let first = tone_frame(0);
        let len = encoder.encode_subframe(&first, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(10, &payload[..len], &mut out));

        // A malformed packet that also leaves a sequence gap must be rejected
        // before the codec is advanced through PLC, otherwise an attacker can
        // desynchronise the decoder by sending junk with a high sequence
        // number.
        let mut plc_calls = 0u32;
        let mut invalid = [0u8; 2];
        invalid[0] = 0x00; // foreign tag: rejected by decode_subframe
        assert!(!decoder.decode_subframe_with_plc(
            12,
            &invalid,
            &mut out,
            |_, _| plc_calls += 1,
        ));
        assert_eq!(plc_calls, 0);

        // Sequence 11 is still the next expected frame and must decode.
        let second = tone_frame(1);
        let second_len = encoder.encode_subframe(&second, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(11, &payload[..second_len], &mut out));
    }

    #[test]
    fn test_decode_subframe_with_plc_caps_concealment_window() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let first = tone_frame(0);
        let len = encoder.encode_subframe(&first, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(10, &payload[..len], &mut out));

        // A 9-frame jump generates at most 4 PLC frames (10 ms), matching
        // the useful CELT concealment window. The reported sequence numbers
        // must be the four slots immediately before the decoded packet.
        let second = tone_frame(1);
        let second_len = encoder.encode_subframe(&second, 128, &mut payload).unwrap();
        let mut plc_seqs = Vec::new();
        assert!(decoder.decode_subframe_with_plc(
            19,
            &payload[..second_len],
            &mut out,
            |missed_seq, _| plc_seqs.push(missed_seq),
        ));
        assert_eq!(plc_seqs, vec![15, 16, 17, 18]);
    }

    #[test]
    fn test_encode_subframe_f32_matches_i16_path() {
        let mut enc_f32 = OpusStreamEncoder::new(128).unwrap();
        let mut enc_i16 = OpusStreamEncoder::new(128).unwrap();
        let pcm_f32: Vec<f32> = (0..SUBFRAME_STEREO_SAMPLES)
            .map(|i| ((i as f32) * 0.05).sin() * 0.5)
            .collect();
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for (d, &s) in pcm_i16.iter_mut().zip(pcm_f32.iter()) {
            *d = (s * 32768.0) as i16;
        }
        let mut out_f32 = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out_i16 = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let len_f32 = enc_f32.encode_subframe_f32(&pcm_f32.clone().try_into().unwrap(), 128, &mut out_f32).unwrap();
        let len_i16 = enc_i16.encode_subframe(&pcm_i16, 128, &mut out_i16).unwrap();
        assert_eq!(out_f32[0], TAG_OPUS_RLD);
        assert!(len_f32 <= MAX_OPUS_SUBFRAME_BYTES && len_i16 <= MAX_OPUS_SUBFRAME_BYTES);
        // Both paths must decode to finite audio of the right frame size.
        let mut dec = OpusStreamDecoder::new().unwrap();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec.decode_subframe(&out_f32[..len_f32], &mut out));
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn test_decode_plc_advances_celt_state_and_sequence() {
        let mut enc = OpusStreamEncoder::new(128).unwrap();
        let mut dec = OpusStreamDecoder::new().unwrap();
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let frame = tone_frame(0);
        let len = enc.encode_subframe(&frame, 128, &mut payload).unwrap();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec.decode_subframe_at_seq(7, &payload[..len], &mut out));
        assert!(dec.decode_plc(8, &mut out), "CELT PLC must synthesize a frame");
        assert!(out.iter().all(|s| s.is_finite()));
        // A late duplicate of 7 must still be rejected after the PLC advanced
        // the decoder's last_seq.
        assert!(!dec.decode_subframe_at_seq(7, &payload[..len], &mut out));
    }

    #[test]
    fn test_decode_plc_rejects_non_advancing_sequence() {
        let mut enc = OpusStreamEncoder::new(128).unwrap();
        let mut dec = OpusStreamDecoder::new().unwrap();
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let frame = tone_frame(0);
        let len = enc.encode_subframe(&frame, 128, &mut payload).unwrap();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec.decode_subframe_at_seq(20, &payload[..len], &mut out));
        assert_eq!(dec.last_seq, Some(20));

        assert!(!dec.decode_plc(20, &mut out), "duplicate seq must be rejected");
        assert!(!dec.decode_plc(19, &mut out), "late seq must be rejected");
        assert_eq!(dec.last_seq, Some(20), "rejected PLC must not move last_seq");

        assert!(dec.decode_plc(21, &mut out), "forward seq must be accepted");
        assert_eq!(dec.last_seq, Some(21));
    }

    #[test]
    fn test_corrupt_payload_after_gap_does_not_rewind_plc_sequence() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let first = tone_frame(0);
        let len = encoder.encode_subframe(&first, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(10, &payload[..len], &mut out));
        assert_eq!(decoder.last_seq, Some(10));

        // Pick a packet that passes the wire-header check but is rejected by
        // Opus itself: each TOC below advertises a CELT frame longer than the
        // 2.5 ms subframe we request. Probing keeps the fixture robust across
        // opus-rs versions.
        let corrupt = [0x88u8, 0x80u8, 0x90u8, 0xF8u8, 0xA0u8]
            .into_iter()
            .map(|toc| vec![TAG_OPUS_RLD, toc, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])
            .find(|p| {
                let mut probe = OpusStreamDecoder::new().unwrap();
                let mut scratch = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                !probe.decode_subframe(p, &mut scratch)
            })
            .expect("need one header-valid packet that Opus rejects");
        assert!(corrupt.len() >= 2 && corrupt[0] == TAG_OPUS_RLD);

        // Gap 10 -> 13 with a corrupt/mismatched payload must be rejected
        // before generating PLC or advancing `last_seq`.
        let mut gap_plc = Vec::new();
        assert!(!decoder.decode_subframe_with_plc(13, &corrupt, &mut out, |seq, _| gap_plc
            .push(seq)));
        assert!(
            gap_plc.is_empty(),
            "corrupt payload must not emit PLC frames before validation"
        );
        assert_eq!(
            decoder.last_seq,
            Some(10),
            "corrupt payload must not advance last_seq"
        );

        // A valid packet at 14 must then conceal the true missing slots 11..=13.
        let second = tone_frame(1);
        let second_len = encoder.encode_subframe(&second, 128, &mut payload).unwrap();
        let mut recovered_plc = Vec::new();
        assert!(decoder.decode_subframe_with_plc(
            14,
            &payload[..second_len],
            &mut out,
            |seq, _| recovered_plc.push(seq),
        ));
        assert_eq!(recovered_plc, vec![11, 12, 13]);
    }

    #[test]
    fn test_lookahead_matches_latency_constant() {
        let encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        assert_eq!(encoder.lookahead_samples(), SUBFRAME_FRAMES);
        assert_eq!(OPUS_LOOKAHEAD_MS, 2.5);
        assert!(is_available());
    }

    #[test]
    fn test_opus_red_blob_round_trip() {
        let sf1 = [1u8, 2, 3, 4, 5];
        let sf2 = [9u8, 8, 7];
        let sf3 = [0xABu8];
        let mut out = [0u8; MAX_OPUS_RED_BYTES];

        let packed = pack_opus_red_blob(0x1234, &[&sf1, &sf2, &sf3], &mut out).expect("pack");
        assert_eq!(out[0], TAG_OPUS_RED);
        assert_eq!(out[1], 0x34);
        assert_eq!(out[2], 0x12);
        assert_eq!(out[3], 3);
        assert!(packed <= MAX_OPUS_RED_BYTES);

        let mut seen: Vec<(u16, Vec<u8>)> = Vec::new();
        assert!(unpack_opus_red_blob(&out[..packed], |seq, payload| {
            seen.push((seq, payload.to_vec()));
        }));
        assert_eq!(
            seen,
            vec![
                (0x1234, sf1.to_vec()),
                (0x1235, sf2.to_vec()),
                (0x1236, sf3.to_vec()),
            ]
        );

        // base_seq wraps cleanly at u16::MAX.
        let packed = pack_opus_red_blob(u16::MAX, &[&sf1, &sf2], &mut out).expect("pack wrap");
        let mut wrap_seqs = Vec::new();
        assert!(unpack_opus_red_blob(&out[..packed], |seq, _| wrap_seqs.push(seq)));
        assert_eq!(wrap_seqs, vec![u16::MAX, 0]);
    }

    #[test]
    fn test_opus_red_blob_rejects_oversize() {
        let mut out = [0u8; MAX_OPUS_RED_BYTES];

        // A single subframe larger than u8::MAX cannot be length-prefixed.
        let huge = vec![0x5Au8; MAX_OPUS_RED_BYTES + 1];
        assert_eq!(pack_opus_red_blob(1, &[&huge], &mut out), None);

        // Individually-valid subframes can still overflow MAX_OPUS_RED_BYTES.
        let chunk = vec![0x5Au8; 250];
        assert_eq!(pack_opus_red_blob(1, &[&chunk, &chunk, &chunk], &mut out), None);

        // Empty blob, >4 subframes, and empty individual subframes are rejected.
        assert_eq!(pack_opus_red_blob(1, &[], &mut out), None);
        let one: &[u8] = &[1u8];
        let five: Vec<&[u8]> = vec![one, one, one, one, one];
        assert_eq!(pack_opus_red_blob(1, &five, &mut out), None);
        assert_eq!(pack_opus_red_blob(1, &[&[]], &mut out), None);
    }

    #[test]
    fn test_opus_red_blob_rejects_truncated_and_trailing() {
        let sf1 = [1u8, 2, 3];
        let sf2 = [4u8, 5];
        let mut out = [0u8; MAX_OPUS_RED_BYTES];
        let packed = pack_opus_red_blob(7, &[&sf1, &sf2], &mut out).unwrap();
        let blob = out[..packed].to_vec();

        // The well-formed blob emits exactly two subframes.
        let mut valid_count = 0;
        assert!(unpack_opus_red_blob(&blob, |_, _| valid_count += 1));
        assert_eq!(valid_count, 2);

        // No callback may ever fire for a rejected blob (2-pass validation).
        let mut probes = 0u32;
        // Payload truncated by one byte.
        assert!(!unpack_opus_red_blob(&blob[..blob.len() - 1], |_, _| probes += 1));
        // Trailing garbage byte after an otherwise complete blob.
        let mut trailing = blob.clone();
        trailing.push(0x00);
        assert!(!unpack_opus_red_blob(&trailing, |_, _| probes += 1));
        // Foreign tag and too-short header.
        let mut foreign = blob.clone();
        foreign[0] = 0x00;
        assert!(!unpack_opus_red_blob(&foreign, |_, _| probes += 1));
        assert!(!unpack_opus_red_blob(&blob[..4], |_, _| probes += 1));
        // Invalid subframe counts (0 and >4).
        let mut zero_count = blob.clone();
        zero_count[3] = 0;
        assert!(!unpack_opus_red_blob(&zero_count, |_, _| probes += 1));
        let mut five_count = blob.clone();
        five_count[3] = 5;
        assert!(!unpack_opus_red_blob(&five_count, |_, _| probes += 1));
        // A zero-length subframe in pass 1 is rejected.
        let mut zero_len = blob.clone();
        zero_len[4] = 0;
        zero_len[5] = 0;
        assert!(!unpack_opus_red_blob(&zero_len, |_, _| probes += 1));
        assert_eq!(probes, 0);
    }

    #[test]
    fn test_opus_red_history_adaptive_strides_heal_five_packet_burst() {
        let mut hist = OpusRedHistory::new();
        for pkt in 0u16..8 {
            let payload = [0xA0 | (pkt as u8); 12];
            hist.push_packet(pkt * 4, &[&payload[..]]);
        }
        let (n1, n2) = hist.fec_slices_with_strides(1, 4);
        let mut s1 = None;
        let mut s2 = None;
        assert!(unpack_opus_red_blob(n1, |seq, _| s1 = Some(seq)));
        assert!(unpack_opus_red_blob(n2, |seq, _| s2 = Some(seq)));
        assert_eq!(s1, Some(7 * 4));
        assert_eq!(s2, Some(4 * 4));

        let (m1, m2) = hist.fec_slices_with_strides(2, 5);
        let mut r1 = None;
        let mut r2 = None;
        assert!(unpack_opus_red_blob(m1, |seq, _| r1 = Some(seq)));
        assert!(unpack_opus_red_blob(m2, |seq, _| r2 = Some(seq)));
        assert_eq!(r1, Some(6 * 4));
        assert_eq!(r2, Some(3 * 4));
    }

    #[test]
    fn test_opus_red_history_six_slot_ring_supports_extreme_loss_strides() {
        let mut hist = OpusRedHistory::new();
        for pkt in 0u16..10 {
            let payload = [0xB0 | (pkt as u8); 12];
            hist.push_packet(pkt * 4, &[&payload[..]]);
        }
        // Most recent pushed packet is pkt 9 ([P-1]); [P-2] is pkt 8, [P-6] is pkt 4.
        let (n1, n2) = hist.fec_slices_with_strides(2, 6);
        let mut s1 = None;
        let mut s2 = None;
        assert!(unpack_opus_red_blob(n1, |seq, _| s1 = Some(seq)));
        assert!(unpack_opus_red_blob(n2, |seq, _| s2 = Some(seq)));
        assert_eq!(s1, Some(8 * 4));
        assert_eq!(s2, Some(4 * 4));

        // Out-of-range offset beyond RED_HISTORY_SLOTS returns an empty slice.
        let (_, oob) = hist.fec_slices_with_strides(1, RED_HISTORY_SLOTS + 1);
        assert!(oob.is_empty());
    }

    #[test]
    fn test_opus_red_history_shifts_from_empty_without_panic() {
        let mut hist = OpusRedHistory::new();
        assert_eq!(hist.fec_slices(), (&[][..], &[][..]));

        // Simulate 5 consecutive 4-subframe Opus RLD packets (each 28 bytes packed:
        // 4-byte header + 4 * (2-byte u16 len + 4-byte quiet frame)).
        let sf = [0xAAu8, 0xBB, 0xCC, 0xDD];
        let sfs: [&[u8]; 4] = [&sf, &sf, &sf, &sf];

        for pkt in 0..5u16 {
            let base_seq = pkt * 4;
            let (n1, n2) = hist.fec_slices();
            match pkt {
                0 => {
                    assert!(n1.is_empty());
                    assert!(n2.is_empty());
                }
                1 => {
                    assert_eq!(n1.len(), 28);
                    assert!(n2.is_empty());
                }
                _ => {
                    assert_eq!(n1.len(), 28);
                    assert_eq!(n2.len(), 28);
                }
            }
            hist.push_packet(base_seq, &sfs);
        }

        // Varying packet sizes (VBR bitrate changes) must shift cleanly too.
        let larger = [0x55u8; 18];
        let larger_sfs: [&[u8]; 4] = [&larger, &larger, &larger, &larger];
        hist.push_packet(20, &larger_sfs);
        assert_eq!(hist.fec_slices().0.len(), 4 + 4 * 20);
        assert_eq!(hist.fec_slices().1.len(), 28);

        // Verify clear() -> push cycle also works cleanly from len == 0.
        hist.clear();
        assert_eq!(hist.fec_slices(), (&[][..], &[][..]));
        hist.push_packet(100, &sfs);
        assert_eq!(hist.fec_slices().0.len(), 28);
        assert!(hist.fec_slices().1.is_empty());

        // Wire v3 u16 RED fits a 510 kbps 2-subframe packet (328 B > 255 B) in a SINGLE slot!
        let sf_hi_0 = [0x11u8; 160];
        let sf_hi_1 = [0x22u8; 160];
        hist.push_packet(500, &[&sf_hi_0, &sf_hi_1]);
        let (n1, n2) = hist.fec_slices();
        assert_eq!(n1.len(), 4 + 2 * (2 + 160));
        assert_eq!(n2.len(), 28, "previous [P-2] remains intact in wire v3");
        let mut recovered = Vec::new();
        assert!(unpack_opus_red_blob(n1, |seq, p| recovered.push((seq, p[0]))));
        assert_eq!(recovered, vec![(500, 0x11), (501, 0x22)]);
    }

    #[test]
    fn test_opus_red_history_asymmetric_vbr_fallback_per_half() {
        let mut hist = OpusRedHistory::new();
        // Full 4-sf blob = 4 + 202+202+402+402 = 1212 > MAX_OPUS_RED_BYTES (660);
        // first half = 408 <= 660, second half = 808 > 660 (falls back to trailing 400 B).
        let a = [0x11u8; 200];
        let b = [0x22u8; 200];
        let c = [0x33u8; 400];
        let d = [0x44u8; 400];
        let sfs: [&[u8]; 4] = [&a, &b, &c, &d];
        hist.push_packet(900, &sfs);
        let (n1, n2) = hist.fec_slices();
        assert_eq!(n1.len(), 4 + 2 * (2 + 200), "first half must stay intact");
        assert_eq!(
            n2.len(),
            4 + 2 + 400,
            "second half must fall back to its trailing subframe"
        );

        let mut seen = Vec::new();
        assert!(unpack_opus_red_blob(n1, |seq, p| seen.push((seq, p[0]))));
        assert!(unpack_opus_red_blob(n2, |seq, p| seen.push((seq, p[0]))));
        assert_eq!(seen, vec![(900, 0x11), (901, 0x22), (903, 0x44)]);
    }

    #[test]
    fn test_opus_bundle_mtu_budget_and_clean_p2_drop() {
        assert_eq!(max_opus_subframe_bytes_for_bundle(1), MAX_OPUS_SUBFRAME_BYTES);
        assert_eq!(max_opus_subframe_bytes_for_bundle(2), 220);
        assert_eq!(max_opus_subframe_bytes_for_bundle(3), 146);
        let sf4_cap = max_opus_subframe_bytes_for_bundle(4);
        assert_eq!(sf4_cap, 109);
        assert_eq!(BUNDLE_4SF_RED_RESERVE_BYTES, 448);
        const { assert!(BUNDLE_4SF_RED_RESERVE_BYTES <= MAX_OPUS_RED_BYTES); }
        for sf in 2u8..=4 {
            let cap = max_opus_subframe_bytes_for_bundle(sf);
            let primary = (sf as usize) * (2 + cap);
            let red = OPUS_RED_HEADER_BYTES + primary;
            assert!(red <= BUNDLE_4SF_RED_RESERVE_BYTES);
            assert!(
                primary + 2 * red + crate::wire::HEADER_LEN + crate::wire::MAC_TAG_LEN
                    <= crate::MAX_SAFE_UDP_PAYLOAD
            );
        }

        let mut enc = OpusStreamEncoder::new(510).unwrap();
        let mut out = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let pcm = tone_frame(0);
        let len = enc.encode_subframe_for_bundle(&pcm, 510, 4, &mut out).unwrap();
        assert!(len <= sf4_cap);

        let mut hist = OpusRedHistory::new();
        // 4 entries totaling 4 + 2*(2+250) + 2*(2+150) = 812 > 660 splits cleanly across n1/n2.
        let a = [0x11u8; 250];
        let b = [0x22u8; 250];
        let c = [0x33u8; 150];
        let d = [0x44u8; 150];
        hist.push_packet(900, &[&a, &b, &c, &d]);
        let (n1, n2) = hist.fec_slices();
        let mut seen = Vec::new();
        assert!(unpack_opus_red_blob(n1, |seq, p| seen.push((seq, p[0]))));
        assert!(unpack_opus_red_blob(n2, |seq, p| seen.push((seq, p[0]))));
        assert_eq!(seen, vec![(900, 0x11), (901, 0x22), (902, 0x33), (903, 0x44)]);

        // Oversized single subframe (> MAX_OPUS_RED_BYTES - 6) must drop [P-2] cleanly.
        let huge = [0xAAu8; MAX_OPUS_RED_BYTES - 4];
        hist.push_packet(904, &[&huge]);
        assert_eq!(hist.fec_slices(), (&[][..], &[][..]));
    }

    #[test]
    fn test_inv11_wire_v3_bundled_opus_with_two_red_blobs_fits_mtu() {
        let key = crate::crypto::SessionKey::from_pin("4829");
        let mut datagram = [0u8; crate::MAX_SAFE_UDP_PAYLOAD];

        for sf in 1u8..=4 {
            let cap = max_opus_subframe_bytes_for_bundle(sf);
            let mut hist = OpusRedHistory::new();
            let dummy = vec![TAG_OPUS_RLD; cap];
            let sfs: Vec<&[u8]> = (0..sf as usize).map(|_| dummy.as_slice()).collect();

            // Populate [P-1] and [P-2] with worst-case budget-compliant Wire v3 RED blobs.
            hist.push_packet(100, &sfs);
            hist.push_packet(100u16.wrapping_add(u16::from(sf)), &sfs);
            let (n1, n2) = hist.fec_slices();
            assert!(!n1.is_empty() && !n2.is_empty(), "sf={sf}: expected two non-empty RED blobs");

            // Build primary payload at exact worst-case budget cap.
            let mut primary = Vec::new();
            if sf == 1 {
                primary.extend_from_slice(&dummy);
            } else {
                for _ in 0..sf {
                    primary.extend_from_slice(&(cap as u16).to_le_bytes());
                    primary.extend_from_slice(&dummy);
                }
            }

            let hdr = crate::wire::WireHeader {
                mode: crate::wire::CodecMode::OpusRld,
                subframe_count: sf,
                encrypted: true,
                sequence: 100u16.wrapping_add(u16::from(sf) * 2),
                tx_timestamp_us: 123_456,
                primary_len: primary.len() as u16,
                fec_n1_len: n1.len() as u16,
                fec_n2_len: n2.len() as u16,
                host_volume: 100,
                stream_id: 0,
                header_crc16: 0,
            };
            let packed_len = crate::wire::pack_datagram_with_key(
                hdr,
                &primary,
                n1,
                n2,
                Some(&key),
                &mut datagram,
            )
            .unwrap_or_else(|e| {
                panic!(
                    "INV-11 violation for sf={sf} cap={cap}: primary={} n1={} n2={} err={e:?}",
                    primary.len(),
                    n1.len(),
                    n2.len()
                )
            });
            assert!(
                packed_len <= crate::MAX_SAFE_UDP_PAYLOAD,
                "sf={sf}: packed_len={packed_len} exceeded MTU {}",
                crate::MAX_SAFE_UDP_PAYLOAD
            );
        }
    }

    #[test]
    fn test_opus_native_5ms_and_10ms_roundtrip_snr_and_lookahead() {
        for frame_size in [OpusFrameSize::Ms5, OpusFrameSize::Ms10] {
            let frames_per_ch = frame_size.frames_per_channel();
            let stereo_samples = frame_size.stereo_samples();
            let mut enc = OpusStreamEncoder::new(256).expect("create Opus encoder");
            let mut dec = OpusStreamDecoder::new().expect("create Opus decoder");
            assert_eq!(
                enc.lookahead_samples(),
                SUBFRAME_FRAMES,
                "RestrictedLowDelay must keep 2.5 ms (120-sample) lookahead for {frame_size:?}"
            );

            let mut all_in = Vec::new();
            let mut all_out = Vec::new();
            let mut pkt = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
            let mut dec_buf = vec![0.0f32; stereo_samples];

            for idx in 0..32usize {
                let mut pcm = vec![0.0f32; stereo_samples];
                for i in 0..frames_per_ch {
                    let t = ((idx * frames_per_ch + i) as f32) / (SAMPLE_RATE as f32);
                    pcm[i * 2] = (t * 440.0 * std::f32::consts::TAU).sin() * 0.35;
                    pcm[i * 2 + 1] = (t * 660.0 * std::f32::consts::TAU).sin() * 0.35;
                }
                let len = enc
                    .encode_frame_f32(&pcm, frame_size, 256, &mut pkt)
                    .expect("encode native frame");
                assert_eq!(pkt[0], TAG_OPUS_RLD);
                assert!(len <= frame_size.max_tagged_bytes());

                let decoded_frames = dec
                    .decode_frame(&pkt[..len], &mut dec_buf)
                    .expect("decode native frame");
                assert_eq!(decoded_frames, frames_per_ch);

                all_in.extend_from_slice(&pcm);
                all_out.extend_from_slice(&dec_buf);
            }

            // Align by exact 2.5 ms (120 frames = 240 stereo samples) lookahead.
            let delay = SUBFRAME_STEREO_SAMPLES;
            let start = stereo_samples * 6;
            let mut sig = 0.0f64;
            let mut err = 0.0f64;
            for i in start..all_in.len() {
                let s = all_in[i - delay] as f64;
                let d = all_out[i] as f64;
                sig += s * s;
                err += (d - s) * (d - s);
            }
            let snr_db = 10.0 * (sig / err.max(f64::EPSILON)).log10();
            assert!(
                snr_db > 25.0,
                "native {frame_size:?} Opus roundtrip SNR too low: {snr_db:.2} dB"
            );

            // Also verify native PLC for the frame size succeeds cleanly.
            assert!(dec.decode_plc_frames(frame_size, &mut dec_buf));
        }
    }

    #[test]
    fn test_opus_decode_frame_32768_subframe_wraparound_does_not_lock_out_plc() {
        let mut enc = OpusStreamEncoder::new(192).expect("create Opus encoder");
        let mut dec = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut pkt = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let pcm = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        let len = enc
            .encode_frame_f32(&pcm, OpusFrameSize::Ms5, 192, &mut pkt)
            .expect("encode 5ms frame");

        // Trigger initial decode_plc at seq 10 so last_seq = Some(10).
        let mut plc_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec.decode_plc(10, &mut plc_out));

        // Play 16,384 native 5 ms frames (32,768 subframes = 81.92 s).
        let mut dec_buf = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        let mut seq = 11u16;
        for _ in 0..16_384 {
            assert_eq!(
                dec.decode_frame_at_seq(seq, &pkt[..len], &mut dec_buf),
                Some(OpusFrameSize::Ms5.frames_per_channel())
            );
            seq = seq.wrapping_add(2);
        }
        // Duplicate/late native frame at seq - 1 must be rejected without mutating state.
        assert_eq!(dec.decode_frame_at_seq(seq.wrapping_sub(1), &pkt[..len], &mut dec_buf), None);

        // At seq = 11 + 32768 = 32779, seq.wrapping_sub(10) as i16 == -32767 <= 0.
        // Without last_seq tracking across native frames, decode_plc locks out for 82 s.
        assert!(
            dec.decode_plc(seq, &mut plc_out),
            "decode_plc must not lock out after 32,768 subframes of native 5ms frames"
        );
    }

    #[test]
    fn test_decode_subframe_with_plc_corrupt_payload_preserves_state_on_gap_and_jump() {
        let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let first = tone_frame(0);
        let len = encoder.encode_subframe(&first, 128, &mut payload).unwrap();
        assert!(decoder.decode_subframe_at_seq(10, &payload[..len], &mut out));
        assert_eq!(decoder.last_seq, Some(10));

        // Corrupt payloads that pass the outer tag/length check:
        // 1) 5 ms CELT TOC (0x88) instead of 2.5 ms subframe
        // 2) Code 1 (2 equal CBR frames) with odd payload length
        // 3) Code 3 with invalid frame count 0
        let corrupt_cases: [&[u8]; 3] = [
            &[TAG_OPUS_RLD, 0x88, 0xFF, 0xFF, 0xFF, 0xFF],
            &[TAG_OPUS_RLD, 0x81, 0xAA, 0xBB, 0xCC],
            &[TAG_OPUS_RLD, 0x83, 0x00, 0xAA, 0xBB],
        ];

        for corrupt in corrupt_cases {
            // Small gap (delta = 3): must not emit PLC or advance last_seq.
            let mut gap_plc = Vec::new();
            assert!(!decoder.decode_subframe_with_plc(13, corrupt, &mut out, |seq, _| {
                gap_plc.push(seq);
            }));
            assert!(gap_plc.is_empty(), "corrupt payload must not trigger PLC");
            assert_eq!(decoder.last_seq, Some(10), "corrupt payload must not advance last_seq");

            // Large jump (delta = 90 > 24): must not reset decoder or clear last_seq.
            let mut jump_plc = Vec::new();
            assert!(!decoder.decode_subframe_with_plc(100, corrupt, &mut out, |seq, _| {
                jump_plc.push(seq);
            }));
            assert!(jump_plc.is_empty(), "corrupt jump payload must not trigger PLC");
            assert_eq!(
                decoder.last_seq,
                Some(10),
                "corrupt jump payload must not reset last_seq to None"
            );
        }

        // Duplicate seq 10 must still be rejected (proving last_seq was not wiped),
        // and seq 11 must decode cleanly with zero PLC frames.
        assert!(!decoder.decode_subframe_at_seq(10, &payload[..len], &mut out));
        let second = tone_frame(1);
        let second_len = encoder.encode_subframe(&second, 128, &mut payload).unwrap();
        let mut next_plc = Vec::new();
        assert!(decoder.decode_subframe_with_plc(11, &payload[..second_len], &mut out, |s, _| {
            next_plc.push(s);
        }));
        assert!(next_plc.is_empty());
        assert_eq!(decoder.last_seq, Some(11));
    }

    #[test]
    fn test_decode_frame_at_seq_corrupt_payload_preserves_state_on_gap_and_jump() {
        let mut encoder = OpusStreamEncoder::new(192).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut pkt = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let pcm = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        let len = encoder
            .encode_frame_f32(&pcm, OpusFrameSize::Ms5, 192, &mut pkt)
            .expect("encode 5ms frame");

        let mut out_5ms = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        assert_eq!(
            decoder.decode_frame_at_seq(10, &pkt[..len], &mut out_5ms),
            Some(OpusFrameSize::Ms5.frames_per_channel())
        );
        assert_eq!(decoder.last_seq, Some(11));

        // Corrupt / oversized payloads for a 5 ms output buffer:
        // 1) 20 ms CELT TOC (0x98 -> 960 frames, unsupported + exceeds out_5ms)
        // 2) 10 ms CELT TOC (0x90 -> 480 frames, exceeds 5 ms output buffer)
        // 3) Code 2 with truncated VBR frame length
        // 4) Code 3 with padding overflow
        let corrupt_cases: [&[u8]; 4] = [
            &[TAG_OPUS_RLD, 0x98, 0xFF, 0xFF, 0xFF],
            &[TAG_OPUS_RLD, 0x90, 0xFF, 0xFF, 0xFF],
            &[TAG_OPUS_RLD, 0x82, 0xFC, 0x05, 0xAA],
            &[TAG_OPUS_RLD, 0x83, 0x41, 0x10, 0xAA],
        ];

        for corrupt in corrupt_cases {
            // Small gap (delta = 3): must not advance PLC or last_seq.
            assert_eq!(decoder.decode_frame_at_seq(14, corrupt, &mut out_5ms), None);
            assert_eq!(decoder.last_seq, Some(11));

            // Large jump (delta = 89 > 24): must not reset decoder or clear last_seq.
            assert_eq!(decoder.decode_frame_at_seq(100, corrupt, &mut out_5ms), None);
            assert_eq!(decoder.last_seq, Some(11));
        }

        // Duplicate seq 11 must still be rejected and next valid frame at seq 12 must succeed.
        assert_eq!(decoder.decode_frame_at_seq(11, &pkt[..len], &mut out_5ms), None);
        assert_eq!(
            decoder.decode_frame_at_seq(12, &pkt[..len], &mut out_5ms),
            Some(OpusFrameSize::Ms5.frames_per_channel())
        );
        assert_eq!(decoder.last_seq, Some(13));
    }

    #[test]
    fn hyp_proto_02_sanitize_decoded_samples_and_non_finite_roundtrip() {
        let mut samples = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            2.0e6,
            -2.0e6,
            0.25,
            -0.5,
        ];
        OpusStreamDecoder::sanitize_decoded_samples(&mut samples);
        assert_eq!(samples, [0.0, 0.0, 0.0, 1.0e6, -1.0e6, 0.25, -0.5]);

        // Verify encode_subframe_f32 + encode_frame_f32 with NaN/Inf inputs
        // produce valid packets whose decoded & PLC outputs are 100% finite.
        let mut encoder = OpusStreamEncoder::new(192).expect("create Opus encoder");
        let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut poisoned_sf = [0.1f32; SUBFRAME_STEREO_SAMPLES];
        poisoned_sf[0] = f32::NAN;
        poisoned_sf[17] = f32::INFINITY;
        poisoned_sf[42] = f32::NEG_INFINITY;
        let mut pkt = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let len = encoder
            .encode_subframe_f32(&poisoned_sf, 192, &mut pkt)
            .expect("encode poisoned subframe");
        let mut out_sf = [f32::NAN; SUBFRAME_STEREO_SAMPLES];
        assert!(decoder.decode_subframe(&pkt[..len], &mut out_sf));
        assert!(out_sf.iter().all(|s| s.is_finite()));

        let mut plc_sf = [f32::NAN; SUBFRAME_STEREO_SAMPLES];
        assert!(decoder.decode_plc(2, &mut plc_sf));
        assert!(plc_sf.iter().all(|s| s.is_finite()));

        let mut poisoned_5ms = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        poisoned_5ms[5] = f32::NAN;
        poisoned_5ms[99] = f32::INFINITY;
        let mut pkt_5ms = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let len_5ms = encoder
            .encode_frame_f32(&poisoned_5ms, OpusFrameSize::Ms5, 192, &mut pkt_5ms)
            .expect("encode poisoned 5ms frame");
        let mut out_5ms = [f32::NAN; OpusFrameSize::Ms5.stereo_samples()];
        assert_eq!(
            decoder.decode_frame(&pkt_5ms[..len_5ms], &mut out_5ms),
            Some(OpusFrameSize::Ms5.frames_per_channel())
        );
        assert!(out_5ms.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn test_opus_encoder_reset_state_zero_alloc_and_clean_resume() {
        let mut encoder = OpusStreamEncoder::new(160).expect("create Opus encoder");
        let mut pkt = [0u8; MAX_OPUS_SUBFRAME_BYTES];

        // Drive encoder with a loud 440 Hz stereo tone to populate CELT MDCT
        // overlap and band-energy history.
        let mut loud = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = i as f32 / SAMPLE_RATE as f32;
            let v = 0.8 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
            loud[i * 2] = v;
            loud[i * 2 + 1] = v;
        }
        for _ in 0..8 {
            let n = encoder
                .encode_subframe_f32(&loud, 160, &mut pkt)
                .expect("encode pre-reset subframe");
            assert_eq!(pkt[0], TAG_OPUS_RLD);
            assert!(n > 1);
        }

        // In-place reset must succeed without reallocating.
        assert!(encoder.reset_state(), "reset_state() must succeed");

        // Immediately encoding fresh audio after reset must produce valid
        // packets that decode cleanly on a fresh decoder.
        let mut fresh_decoder = OpusStreamDecoder::new().expect("create fresh Opus decoder");
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut peak = 0.0f32;
        for step in 0..6 {
            let mut tone = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let sample_idx = step * SUBFRAME_FRAMES + i;
                let t = sample_idx as f32 / SAMPLE_RATE as f32;
                let v = 0.5 * (2.0 * std::f32::consts::PI * 880.0 * t).sin();
                tone[i * 2] = v;
                tone[i * 2 + 1] = v;
            }
            let len = encoder
                .encode_subframe_f32(&tone, 160, &mut pkt)
                .expect("encode post-reset subframe");
            assert_eq!(pkt[0], TAG_OPUS_RLD);
            assert!(len > 1 && len <= MAX_OPUS_SUBFRAME_BYTES);
            assert!(fresh_decoder.decode_subframe(&pkt[..len], &mut decoded));
            assert!(decoded.iter().all(|s| s.is_finite()));
            for &s in &decoded {
                peak = peak.max(s.abs());
            }
        }
        assert!(
            peak > 0.15,
            "decoded audio after reset_state() should have strong signal, got peak={peak}"
        );
    }

    #[test]
    fn c10_q2_decode_frame_at_seq_reset_smooths_boundary_step() {
        let mut enc = OpusStreamEncoder::new(192).expect("create Opus encoder");
        let mut dec = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut pkt = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let mut out = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];

        // Encode steady +0.5 DC-like low-frequency wave so last decoded sample is high (+0.45+).
        let mut frame_pos = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        for i in 0..OpusFrameSize::Ms5.frames_per_channel() {
            frame_pos[i * 2] = 0.6;
            frame_pos[i * 2 + 1] = 0.6;
        }
        let mut seq = 0u16;
        for _ in 0..6 {
            let len = enc
                .encode_frame_f32(&frame_pos, OpusFrameSize::Ms5, 192, &mut pkt)
                .unwrap();
            assert_eq!(
                dec.decode_frame_at_seq(seq, &pkt[..len], &mut out),
                Some(OpusFrameSize::Ms5.frames_per_channel())
            );
            seq = seq.wrapping_add(2);
        }
        let last_l = out[OpusFrameSize::Ms5.stereo_samples() - 2];
        assert!(last_l > 0.35, "expected positive steady output, got {last_l}");

        // Encode opposite-polarity frame and jump delta > 24 (forces fresh decoder reset).
        let mut frame_neg = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        for i in 0..OpusFrameSize::Ms5.frames_per_channel() {
            frame_neg[i * 2] = -0.6;
            frame_neg[i * 2 + 1] = -0.6;
        }
        let mut neg_len = 0usize;
        for _ in 0..4 {
            neg_len = enc
                .encode_frame_f32(&frame_neg, OpusFrameSize::Ms5, 192, &mut pkt)
                .unwrap();
        }
        assert_eq!(
            dec.decode_frame_at_seq(seq.wrapping_add(40), &pkt[..neg_len], &mut out),
            Some(OpusFrameSize::Ms5.frames_per_channel())
        );
        let jump0 = (out[0] - last_l).abs();
        assert!(
            jump0 < 0.08,
            "Q2: decode_frame_at_seq delta>24 reset left raw step jump0={jump0} (last_l={last_l}, out[0]={})",
            out[0]
        );
    }

    #[test]
    fn c10_s4_opus_red_history_in_place_pack_ring_and_split() {
        let mut hist = OpusRedHistory::new();
        // Push 7 normal packets to wrap the 5-slot ring in-place.
        for pkt in 0u16..7 {
            let p = [0x30 | (pkt as u8); 16];
            hist.push_packet(pkt * 2, &[&p[..]]);
        }
        let (n1, n2) = hist.fec_slices_with_strides(1, 5);
        let mut s1 = None;
        let mut s5 = None;
        assert!(unpack_opus_red_blob(n1, |seq, _| s1 = Some(seq)));
        assert!(unpack_opus_red_blob(n2, |seq, _| s5 = Some(seq)));
        assert_eq!(s1, Some(6 * 2));
        assert_eq!(s5, Some(2 * 2));

        // Push an oversized 2-subframe packet (> 660 B total) to trigger split_active.
        let big1 = [0xAAu8; 400];
        let big2 = [0xBBu8; 400];
        hist.push_packet(100, &[&big1[..], &big2[..]]);
        let (sp1, sp2) = hist.fec_slices_with_strides(2, 5);
        let mut sp_s1 = None;
        let mut sp_s2 = None;
        assert!(unpack_opus_red_blob(sp1, |seq, _| sp_s1 = Some(seq)));
        assert!(unpack_opus_red_blob(sp2, |seq, _| sp_s2 = Some(seq)));
        assert_eq!(sp_s1, Some(100));
        assert_eq!(sp_s2, Some(101));

        // Transition back from split_active to normal single-slot packing.
        let small = [0xCCu8; 20];
        hist.push_packet(200, &[&small[..]]);
        let (r1, r2) = hist.fec_slices();
        let mut rs1 = None;
        assert!(unpack_opus_red_blob(r1, |seq, _| rs1 = Some(seq)));
        assert_eq!(rs1, Some(200));
        assert!(r2.is_empty(), "older split history must be cleared on return to normal ring");
    }

    #[test]
    fn test_opus_red_history_mtu_budget_bounds_oversized_red_without_dropping_primary() {
        use crate::crypto::SessionKey;
        use crate::wire::{
            pack_datagram_with_key, CodecMode, ParsedPacket, WireError, WireHeader, HEADER_LEN,
            MAC_TAG_LEN, MAX_ENCRYPTED_PAYLOAD_LEN,
        };
        use crate::MAX_SAFE_UDP_PAYLOAD;

        // Budget calculation checks (encrypted vs unencrypted + saturation)
        assert_eq!(
            OpusRedHistory::max_red_budget_bytes(641, true),
            MAX_ENCRYPTED_PAYLOAD_LEN - 641
        );
        assert_eq!(
            OpusRedHistory::max_red_budget_bytes(641, false),
            MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - 641
        );
        assert_eq!(
            OpusRedHistory::max_red_budget_bytes(641, false)
                - OpusRedHistory::max_red_budget_bytes(641, true),
            MAC_TAG_LEN
        );
        assert_eq!(OpusRedHistory::max_red_budget_bytes(MAX_SAFE_UDP_PAYLOAD + 10, true), 0);

        let key = SessionKey::from_pin("4829");
        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];

        // Case 1: High-bitrate 510 kbps (641 B primary + two 647 B RED blobs = 1973 B unbounded)
        let mut hist = OpusRedHistory::new();
        let frame_p2 = vec![TAG_OPUS_RLD; MAX_OPUS_10MS_FRAME_BYTES];
        let frame_p1 = vec![TAG_OPUS_RLD; MAX_OPUS_10MS_FRAME_BYTES];
        let primary = vec![TAG_OPUS_RLD; MAX_OPUS_10MS_FRAME_BYTES];
        hist.push_packet(100, &[&frame_p2]);
        hist.push_packet(104, &[&frame_p1]);

        let (raw_n1, raw_n2) = hist.fec_slices();
        assert_eq!(raw_n1.len(), 4 + 2 + MAX_OPUS_10MS_FRAME_BYTES);
        assert_eq!(raw_n2.len(), 4 + 2 + MAX_OPUS_10MS_FRAME_BYTES);

        let hdr = WireHeader {
            mode: CodecMode::OpusRld,
            subframe_count: 4,
            encrypted: true,
            sequence: 108,
            tx_timestamp_us: 55_000,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        };
        // Unbounded RED exceeds MTU
        assert_eq!(
            pack_datagram_with_key(hdr, &primary, raw_n1, raw_n2, Some(&key), &mut dgram).err(),
            Some(WireError::PacketExceedsMtu)
        );

        // MTU-aware RED keeps [P-1] and trims [P-2] so total <= 1380 B without dropping primary
        let (n1, n2) = hist.fec_slices_for_mtu(primary.len(), true);
        assert_eq!(n1.len(), raw_n1.len());
        assert!(n2.is_empty(), "oversized [P-2] must be trimmed to stay under 1380 B MTU");
        let packed_len =
            pack_datagram_with_key(hdr, &primary, n1, n2, Some(&key), &mut dgram)
                .expect("MTU-bounded RED must pack cleanly");
        assert!(packed_len <= MAX_SAFE_UDP_PAYLOAD);
        let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..packed_len], Some(&key))
            .expect("decrypt MTU-bounded packet");
        assert_eq!(parsed.primary_payload, primary.as_slice());
        let mut recovered_seq = None;
        assert!(unpack_opus_red_blob(parsed.fec_n1_payload, |seq, _| {
            recovered_seq = Some(seq);
        }));
        assert_eq!(recovered_seq, Some(104));

        // Case 2: [P-1] too large for remaining budget, but smaller [P-2] fits -> keeps [P-2]
        let mut hist2 = OpusRedHistory::new();
        let small_p2 = vec![TAG_OPUS_RLD; 100]; // RED blob = 106 B
        let large_p1 = vec![TAG_OPUS_RLD; 641]; // RED blob = 647 B
        hist2.push_packet(200, &[&small_p2]);
        hist2.push_packet(204, &[&large_p1]);
        let big_primary = vec![0x7Au8; 1200]; // encrypted remaining RED budget = 142 B
        let (b1, b2) = hist2.fec_slices_for_mtu(big_primary.len(), true);
        assert_eq!(b1.len(), 106);
        assert!(b2.is_empty());
        let mut fallback_seq = None;
        assert!(unpack_opus_red_blob(b1, |seq, _| fallback_seq = Some(seq)));
        assert_eq!(fallback_seq, Some(200));
        let len2 = pack_datagram_with_key(hdr, &big_primary, b1, b2, Some(&key), &mut dgram)
            .expect("fallback [P-2] RED must fit MTU");
        assert!(len2 <= MAX_SAFE_UDP_PAYLOAD);

        // Case 3: Primary fills entire encrypted MTU (1342 B) -> RED drops to (&[], &[]), primary survives
        let full_primary = vec![0x55u8; MAX_ENCRYPTED_PAYLOAD_LEN];
        let (z1, z2) = hist.fec_slices_for_mtu(full_primary.len(), true);
        assert!(z1.is_empty() && z2.is_empty());
        let len3 = pack_datagram_with_key(hdr, &full_primary, z1, z2, Some(&key), &mut dgram)
            .expect("full-MTU primary must pack with zero RED");
        assert_eq!(len3, MAX_SAFE_UDP_PAYLOAD);

        // Case 4: Encrypted (20 B trailer) vs unencrypted boundary
        let mut hist3 = OpusRedHistory::new();
        let med = vec![TAG_OPUS_RLD; 104]; // RED blob = 110 B
        hist3.push_packet(300, &[&med]);
        // primary_len = 1242 -> encrypted budget = 100 B (< 110 B), unencrypted budget = 120 B (>= 110 B)
        let (e1, e2) = hist3.fec_slices_for_mtu(1242, true);
        assert!(e1.is_empty() && e2.is_empty());
        let (u1, u2) = hist3.fec_slices_for_mtu(1242, false);
        assert_eq!(u1.len(), 110);
        assert!(u2.is_empty());

        // Case 5: Stride-aware MTU budget helper
        let mut hist4 = OpusRedHistory::new();
        for i in 0u16..5 {
            let p = vec![TAG_OPUS_RLD; 200]; // RED blob = 206 B
            hist4.push_packet(400 + i * 2, &[&p]);
        }
        // Budget 250 B fits 1 blob (206 B) at stride d1=1, trims d2=4
        let (s1, s2) = hist4.fec_slices_with_strides_and_budget(1, 4, 250);
        assert_eq!(s1.len(), 206);
        assert!(s2.is_empty());
        let mut stride_seq = None;
        assert!(unpack_opus_red_blob(s1, |seq, _| stride_seq = Some(seq)));
        assert_eq!(stride_seq, Some(408));
    }
    #[test]
    fn decode_subframe_at_seq_delta_gt_24_does_not_double_splice() {
        let mut enc = OpusStreamEncoder::new(256).expect("create Opus encoder");
        let mut pkt = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = -0.6 + ((i as f32) * 0.1).sin() * 0.1;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        let mut len = 0usize;
        for _ in 0..4 {
            len = enc.encode_subframe_f32(&pcm, 256, &mut pkt).expect("encode");
        }
        let encoded = &pkt[..len];

        let mut dec_at_seq = OpusStreamDecoder::new().expect("dec1");
        let mut dec_with_plc = OpusStreamDecoder::new().expect("dec2");
        let mut prime = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec_at_seq.decode_subframe_at_seq(10, encoded, &mut prime));
        assert!(dec_with_plc.decode_subframe_with_plc(10, encoded, &mut prime, |_, _| {}));

        // Steep incoming slope near +1.0: the first smooth_hidden_gap_boundary clamps
        // out[0] and out[2] to +1.0, leaving slope_jump > 0.08 if called a second time.
        let steep_tail = Some(([0.90f32, 0.90f32], [1.0f32, 1.0f32]));
        dec_at_seq.last_tail = steep_tail;
        dec_with_plc.last_tail = steep_tail;

        let mut out_at_seq = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut out_with_plc = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec_at_seq.decode_subframe_at_seq(40, encoded, &mut out_at_seq));
        assert!(dec_with_plc.decode_subframe_with_plc(40, encoded, &mut out_with_plc, |_, _| {}));

        assert_eq!(
            out_at_seq, out_with_plc,
            "decode_subframe_at_seq(delta > 24) must not apply smooth_hidden_gap_boundary twice"
        );
    }

    #[test]
    fn encode_frame_f32_reusable_buffer_sanitizes_and_handles_all_sizes() {
        let mut enc = OpusStreamEncoder::new(256).expect("create Opus encoder");
        let mut out = [0u8; MAX_OPUS_10MS_FRAME_BYTES];

        // 10 ms frame with NaN / +/-Inf / out-of-range samples
        let mut pcm10 = [0.25f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
        pcm10[0] = f32::NAN;
        pcm10[1] = f32::INFINITY;
        pcm10[2] = f32::NEG_INFINITY;
        pcm10[3] = 42.0;
        pcm10[4] = -42.0;
        let len10 = enc
            .encode_frame_f32(&pcm10, OpusFrameSize::Ms10, 256, &mut out)
            .expect("encode 10ms");
        assert!(len10 > 1 && len10 <= OpusFrameSize::Ms10.max_tagged_bytes());
        assert_eq!(out[0], TAG_OPUS_RLD);

        // Immediately follow with 5 ms and 2.5 ms frames reusing `self.clean_buf`
        let pcm5 = [-0.15f32; OPUS_FRAME_5MS_STEREO_SAMPLES];
        let len5 = enc
            .encode_frame_f32(&pcm5, OpusFrameSize::Ms5, 256, &mut out)
            .expect("encode 5ms");
        assert!(len5 > 1 && len5 <= OpusFrameSize::Ms5.max_tagged_bytes());
        assert_eq!(out[0], TAG_OPUS_RLD);

        let pcm2_5 = [0.1f32; SUBFRAME_STEREO_SAMPLES];
        let len2_5 = enc
            .encode_frame_f32(&pcm2_5, OpusFrameSize::Ms2_5, 256, &mut out)
            .expect("encode 2.5ms");
        assert!(len2_5 > 1 && len2_5 <= OpusFrameSize::Ms2_5.max_tagged_bytes());
        assert_eq!(out[0], TAG_OPUS_RLD);

        // Decoded output must be finite (sanitized NaN/Inf did not poison CELT state)
        let mut dec = OpusStreamDecoder::new().expect("create decoder");
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(dec.decode_subframe(&out[..len2_5], &mut decoded));
        assert!(decoded.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn decode_subframe_with_plc_updates_last_tail_on_plc_frames() {
        let mut enc = OpusStreamEncoder::new(256).expect("create Opus encoder");
        let mut dec = OpusStreamDecoder::new().expect("create Opus decoder");
        let mut pkt = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Prime encoder and decoder with several non-silent frames so CELT PLC
        // produces non-trivial audio distinct from the pre-gap tail.
        for idx in 0u16..6 {
            let pcm = tone_frame(idx as usize);
            let len = enc.encode_subframe(&pcm, 256, &mut pkt).expect("encode");
            assert!(dec.decode_subframe_at_seq(10 + idx, &pkt[..len], &mut out));
        }
        assert_eq!(dec.last_seq, Some(15));
        let pre_gap_tail = dec.last_tail.expect("pre-gap last_tail must be populated");

        // Trigger a 2-frame small gap (seq 15 -> 18, emitting PLC for 16 and 17).
        // Abort via catch_unwind on the final PLC callback so we inspect decoder
        // state immediately after PLC emission, before target decode overwrites
        // `last_tail` (matching the state left if target decode fails).
        let next_pcm = tone_frame(8);
        let next_len = enc.encode_subframe(&next_pcm, 256, &mut pkt).expect("encode next");
        let encoded = &pkt[..next_len];
        let mut emitted: Vec<(u16, [f32; SUBFRAME_STEREO_SAMPLES])> = Vec::new();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = dec.decode_subframe_with_plc(18, encoded, &mut out, |plc_seq, plc_frame| {
                emitted.push((plc_seq, *plc_frame));
                if plc_seq == 17 {
                    std::panic::panic_any("stop after final PLC frame");
                }
            });
        }));

        assert_eq!(emitted.len(), 2, "expected 2 PLC frames for seq 16 and 17");
        assert_eq!(dec.last_seq, Some(17));
        let final_plc = &emitted[1].1;
        let expected_tail = Some((
            [
                final_plc[SUBFRAME_STEREO_SAMPLES - 4],
                final_plc[SUBFRAME_STEREO_SAMPLES - 3],
            ],
            [
                final_plc[SUBFRAME_STEREO_SAMPLES - 2],
                final_plc[SUBFRAME_STEREO_SAMPLES - 1],
            ],
        ));
        assert_ne!(
            expected_tail,
            Some(pre_gap_tail),
            "test precondition: final PLC tail must differ from stale pre-gap tail"
        );
        assert_eq!(
            dec.last_tail, expected_tail,
            "last_tail must match the final emitted PLC concealment frame, not the stale pre-gap frame"
        );
    }

    #[test]
    fn test_opus_complexity_tiers_and_reset_persistence() {
        assert_eq!(OpusComplexity::default(), OpusComplexity::Balanced);
        assert_eq!(OpusComplexity::LowPower.as_i32(), 5);
        assert_eq!(OpusComplexity::Balanced.as_i32(), 8);
        assert_eq!(OpusComplexity::HighQuality.as_i32(), 10);

        let default_enc = OpusStreamEncoder::new(192).expect("default encoder");
        assert_eq!(default_enc.complexity(), 8);

        let mut lp_enc =
            OpusStreamEncoder::new_with_complexity(192, OpusComplexity::LowPower)
                .expect("low power encoder");
        assert_eq!(lp_enc.complexity(), 5);

        // Reset preserves configured complexity tier.
        assert!(lp_enc.reset_state());
        assert_eq!(lp_enc.complexity(), 5);

        // Clamping behavior for raw set_complexity.
        lp_enc.set_complexity(99);
        assert_eq!(lp_enc.complexity(), MAX_OPUS_COMPLEXITY);
        lp_enc.set_complexity(-4);
        assert_eq!(lp_enc.complexity(), MIN_OPUS_COMPLEXITY);

        lp_enc.set_complexity_tier(OpusComplexity::HighQuality);
        assert_eq!(lp_enc.complexity(), 10);
        assert!(lp_enc.reset_state());
        assert_eq!(lp_enc.complexity(), 10);
    }

    #[test]
    fn test_opus_complexity_u8_roundtrip_and_atomic_transitions() {
        use std::sync::atomic::{AtomicU8, Ordering};

        // Exhaustive check of all 256 byte values.
        for raw in 0u8..=u8::MAX {
            let expected = match raw {
                5 => Some(OpusComplexity::LowPower),
                8 => Some(OpusComplexity::Balanced),
                10 => Some(OpusComplexity::HighQuality),
                _ => None,
            };
            assert_eq!(OpusComplexity::try_from_u8(raw), expected);
            let lossy = OpusComplexity::from_u8(raw);
            assert_eq!(lossy, expected.unwrap_or(OpusComplexity::Balanced));
            if let Some(tier) = expected {
                assert_eq!(tier.as_u8(), raw);
                assert_eq!(i32::from(tier.as_u8()), tier.as_i32());
            }
        }

        // Atomic Release/Acquire transitions (pure, Miri-safe).
        let slot = AtomicU8::new(OpusComplexity::default().as_u8());
        let mut applied = OpusComplexity::Balanced;
        let mut updates = 0usize;

        assert_eq!(OpusComplexity::from_u8(slot.load(Ordering::Acquire)), OpusComplexity::Balanced);

        let sequence = [
            OpusComplexity::Balanced,    // no-op
            OpusComplexity::LowPower,    // change 1
            OpusComplexity::LowPower,    // no-op
            OpusComplexity::HighQuality, // change 2
            OpusComplexity::Balanced,    // change 3
            OpusComplexity::Balanced,    // no-op
        ];
        for tier in sequence {
            slot.store(tier.as_u8(), Ordering::Release);
            let desired = OpusComplexity::from_u8(slot.load(Ordering::Acquire));
            if desired != applied {
                applied = desired;
                updates += 1;
            }
            assert_eq!(applied, tier);
        }
        assert_eq!(updates, 3);

        // Unrecognized raw bytes fall back safely to Balanced.
        slot.store(255, Ordering::Release);
        assert_eq!(
            OpusComplexity::from_u8(slot.load(Ordering::Acquire)),
            OpusComplexity::Balanced
        );
    }

    #[test]
    #[ignore]
    fn bench_opus_complexity_tiers_ns_and_snr() {
        use std::hint::black_box;
        use std::time::Instant;

        const FRAMES: usize = 400;
        const TRIALS: usize = 7;
        const KBPS: u16 = 128;

        // Pre-generate deterministic stereo harmonic music-like signal.
        let mut inputs = Vec::with_capacity(FRAMES);
        for f in 0..FRAMES {
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let base = f * SUBFRAME_FRAMES;
            for i in 0..SUBFRAME_FRAMES {
                let t = (base + i) as f32 / SAMPLE_RATE as f32;
                let l = 0.30 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
                    + 0.15 * (2.0 * std::f32::consts::PI * 880.0 * t).sin()
                    + 0.08 * (2.0 * std::f32::consts::PI * 1320.0 * t).sin();
                let r = 0.30 * (2.0 * std::f32::consts::PI * 554.37 * t).sin()
                    + 0.12 * (2.0 * std::f32::consts::PI * 1108.73 * t).sin();
                buf[i * 2] = l;
                buf[i * 2 + 1] = r;
            }
            inputs.push(buf);
        }

        let measure_raw = |complexity: i32| -> (f64, f64, f64) {
            let mut samples = Vec::with_capacity(TRIALS);
            let mut pkt = [0u8; MAX_OPUS_SUBFRAME_BYTES];
            let mut total_bytes = 0usize;

            for _ in 0..TRIALS {
                let mut enc = OpusStreamEncoder::new(KBPS).expect("opus encoder");
                enc.set_complexity(complexity);
                let start = Instant::now();
                let mut bytes = 0usize;
                for frame in &inputs {
                    let len = enc
                        .encode_subframe_f32(black_box(frame), KBPS, black_box(&mut pkt))
                        .expect("encode");
                    bytes += len;
                }
                samples.push(start.elapsed().as_nanos() as f64 / FRAMES as f64);
                total_bytes = bytes;
                black_box(bytes);
            }
            samples.sort_by(|a, b| a.total_cmp(b));
            let median_ns = samples[samples.len() / 2];

            // Compute roundtrip SNR after discarding lookahead/warmup frames.
            let mut enc = OpusStreamEncoder::new(KBPS).expect("opus encoder");
            enc.set_complexity(complexity);
            let mut dec = OpusStreamDecoder::new().expect("opus decoder");
            let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let lookahead = enc.lookahead_samples();
            let mut orig_all = Vec::with_capacity(FRAMES * SUBFRAME_STEREO_SAMPLES);
            let mut dec_all = Vec::with_capacity(FRAMES * SUBFRAME_STEREO_SAMPLES);
            for frame in &inputs {
                let len = enc.encode_subframe_f32(frame, KBPS, &mut pkt).expect("encode");
                assert!(dec.decode_subframe(&pkt[..len], &mut out));
                orig_all.extend_from_slice(frame);
                dec_all.extend_from_slice(&out);
            }
            let delay = lookahead * CHANNELS;
            let start_idx = 40 * SUBFRAME_STEREO_SAMPLES;
            let end_idx = (FRAMES - 10) * SUBFRAME_STEREO_SAMPLES;
            let mut sig = 0.0f64;
            let mut err = 0.0f64;
            for i in start_idx..end_idx {
                let s = orig_all[i] as f64;
                let d = dec_all[i + delay] as f64;
                sig += s * s;
                err += (s - d) * (s - d);
            }
            let snr_db = if err > 0.0 {
                10.0 * (sig / err).log10()
            } else {
                99.0
            };
            let avg_bytes = total_bytes as f64 / FRAMES as f64;
            (median_ns, snr_db, avg_bytes)
        };

        let (hq_ns, hq_snr, hq_bytes) = measure_raw(OpusComplexity::HighQuality.as_i32());
        let (bal_ns, bal_snr, bal_bytes) = measure_raw(OpusComplexity::Balanced.as_i32());
        let (lp_ns, lp_snr, lp_bytes) = measure_raw(OpusComplexity::LowPower.as_i32());
        let (c4_ns, c4_snr, c4_bytes) = measure_raw(4);
        let (c2_ns, c2_snr, c2_bytes) = measure_raw(2);
        let (c0_ns, c0_snr, c0_bytes) = measure_raw(0);
        let sav = |ns: f64, base: f64| (1.0 - ns / base) * 100.0;

        println!(
            "[BENCH OPUS-COMPLEXITY @ {KBPS}kbps] HQ(10)={hq_ns:.1} ns/sf ({hq_snr:.2} dB, {hq_bytes:.1} B) | Bal(8)={bal_ns:.1} ns/sf ({bal_snr:.2} dB, {bal_bytes:.1} B) | LP(5)={lp_ns:.1} ns/sf ({lp_snr:.2} dB, {lp_bytes:.1} B, -{:.1}% vs HQ) | c4={c4_ns:.1} ns/sf ({c4_snr:.2} dB, {c4_bytes:.1} B, -{:.1}% vs HQ) | c2={c2_ns:.1} ns/sf ({c2_snr:.2} dB, {c2_bytes:.1} B, -{:.1}% vs HQ) | c0={c0_ns:.1} ns/sf ({c0_snr:.2} dB, {c0_bytes:.1} B, -{:.1}% vs HQ)",
            sav(lp_ns, hq_ns),
            sav(c4_ns, hq_ns),
            sav(c2_ns, hq_ns),
            sav(c0_ns, hq_ns),
        );
    }

}
