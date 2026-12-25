//! Adaptive 2–4 subframe bundling module for Wire v3 UDP datagrams.
//!
//! Packs `1..=4` consecutive 2.5 ms audio subframes into a single encrypted
//! datagram payload with zero heap allocations on both encode and decode:
//!
//! ```text
//! [MAGIC: u8 = 0xB3] [count: u8 (1..=4)] [len_0: u16 LE] ... [len_{n-1}: u16 LE] [payload_0] ... [payload_{n-1}]
//! ```
//!
//! Total serialized bundle size is strictly bounded by [`MAX_BUNDLE_PAYLOAD`],
//! which equals `MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN` (1,342 bytes)
//! so an encrypted Wire v3 packet carrying a bundle never exceeds Path MTU.

use crate::wire::{HEADER_LEN, MAC_TAG_LEN};
use crate::MAX_SAFE_UDP_PAYLOAD;

/// Bundle framing magic byte (distinct from `WIRE_MAGIC = 0xA5` and `WIRE_MAGIC_V2 = 0xA4`).
pub const BUNDLE_MAGIC: u8 = 0xB3;

/// Maximum number of subframes permitted in a single bundle (`Quad` mode = 10.0 ms).
pub const MAX_BUNDLE_SUBFRAMES: usize = 4;

/// Fixed bundle header size: `[magic: u8, count: u8]`.
pub const BUNDLE_HEADER_LEN: usize = 2;

/// Size in bytes of each little-endian `u16` subframe length entry.
pub const BUNDLE_LEN_FIELD_BYTES: usize = 2;

/// Strict upper bound on serialized bundle bytes so the final Wire v3 packet
/// (`HEADER_LEN + bundle + MAC_TAG_LEN`) never exceeds [`MAX_SAFE_UDP_PAYLOAD`].
///
/// Equals `1380 - 18 - 20 = 1342` bytes (note: `MAC_TAG_LEN = NONCE_SALT_LEN + AEAD_TAG_LEN`,
/// so this is strictly tighter than `MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - AEAD_TAG_LEN`).
pub const MAX_BUNDLE_PAYLOAD: usize = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN;

/// Adaptive subframe bundling mode controlling latency vs. battery / airtime efficiency.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BundleMode {
    /// 1 subframe per packet (2.5 ms) — Gaming / Ultra-Low-Latency.
    #[default]
    Single = 1,
    /// 2 subframes per packet (5.0 ms) — Balanced Battery.
    Dual = 2,
    /// 4 subframes per packet (10.0 ms) — Max Battery / Wi-Fi Airtime Saver.
    Quad = 4,
}

impl BundleMode {
    /// Parse a wire subframe count into a [`BundleMode`].
    #[inline]
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Single),
            2 => Some(Self::Dual),
            4 => Some(Self::Quad),
            _ => None,
        }
    }

    /// Number of 2.5 ms subframes packed per datagram.
    #[inline]
    pub const fn subframe_count(self) -> usize {
        self as usize
    }

    /// Total audio duration covered by one packet in microseconds.
    #[inline]
    pub const fn duration_us(self) -> u32 {
        (self as u32) * 2_500
    }

    /// Framing overhead in bytes added by the bundle header and length table.
    #[inline]
    pub const fn framing_overhead(self) -> usize {
        BUNDLE_HEADER_LEN + (self as usize) * BUNDLE_LEN_FIELD_BYTES
    }

    /// Human-readable mode label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Single => "Single (2.5 ms)",
            Self::Dual => "Dual (5.0 ms)",
            Self::Quad => "Quad (10.0 ms)",
        }
    }

    /// Clamp an arbitrary `u8` depth to a supported [`BundleMode`] (`1 | 2 | 4`).
    /// `0 | 1 => Single`, `2 | 3 => Dual`, `4.. => Quad`.
    #[inline]
    pub const fn clamp_u8(val: u8) -> Self {
        match val {
            0 | 1 => Self::Single,
            2 | 3 => Self::Dual,
            _ => Self::Quad,
        }
    }

    /// Numeric subframe count (`1`, `2`, or `4`).
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Convenience alias matching the host runtime `bundle_depth` control naming.
pub type BundleDepth = BundleMode;

/// Error returned by [`encoded_len`], [`pack_bundle`], or [`unpack_bundle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleError {
    /// `frames` was empty (count == 0).
    EmptyBundle,
    /// `frames.len() > MAX_BUNDLE_SUBFRAMES`.
    TooManySubframes,
    /// First byte did not match [`BUNDLE_MAGIC`].
    InvalidMagic,
    /// Decoded `count` byte was not in `1..=MAX_BUNDLE_SUBFRAMES`.
    InvalidCount,
    /// Buffer ended before the header or `u16` length table was complete.
    TruncatedHeader,
    /// Buffer ended before all declared subframe payloads were present.
    TruncatedPayload,
    /// Buffer contained extra trailing bytes after the last declared subframe.
    TrailingBytes,
    /// A subframe length exceeded `u16::MAX` or total length overflowed `usize`.
    LengthOverflow,
    /// Serialized bundle size would exceed [`MAX_BUNDLE_PAYLOAD`].
    ExceedsMtu,
    /// Caller-supplied output slice was smaller than the encoded bundle length.
    OutputBufferTooSmall,
}

/// Zero-copy view over an unpacked subframe bundle referencing the input buffer directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnpackedBundle<'a> {
    count: u8,
    frames: [&'a [u8]; MAX_BUNDLE_SUBFRAMES],
}

impl<'a> UnpackedBundle<'a> {
    /// Number of valid subframes in this bundle (`1..=MAX_BUNDLE_SUBFRAMES`).
    #[inline]
    pub const fn count(&self) -> usize {
        self.count as usize
    }

    /// Alias for [`Self::count`].
    #[inline]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// Always `false` for successfully unpacked bundles.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Corresponding [`BundleMode`] if `count` is 1, 2, or 4.
    #[inline]
    pub const fn mode(&self) -> Option<BundleMode> {
        BundleMode::from_u8(self.count)
    }

    /// Slice of valid subframe slices in exact wire order.
    #[inline]
    pub fn as_slice(&self) -> &[&'a [u8]] {
        &self.frames[..self.count as usize]
    }

    /// Get subframe slice by zero-based index.
    #[inline]
    pub fn get(&self, idx: usize) -> Option<&'a [u8]> {
        if idx < self.count as usize {
            Some(self.frames[idx])
        } else {
            None
        }
    }

    /// Iterate over subframes in exact wire order.
    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, &'a [u8]> {
        self.as_slice().iter()
    }
}

/// Compute the exact wire length of `frames` when packed, enforcing count,
/// per-frame `u16` limits, overflow checks, and [`MAX_BUNDLE_PAYLOAD`].
#[inline]
pub fn encoded_len(frames: &[&[u8]]) -> Result<usize, BundleError> {
    let count = frames.len();
    if count == 0 {
        return Err(BundleError::EmptyBundle);
    }
    if count > MAX_BUNDLE_SUBFRAMES {
        return Err(BundleError::TooManySubframes);
    }

    let mut total = BUNDLE_HEADER_LEN + count * BUNDLE_LEN_FIELD_BYTES;
    for &frame in frames {
        if frame.len() > u16::MAX as usize {
            return Err(BundleError::LengthOverflow);
        }
        total = total
            .checked_add(frame.len())
            .ok_or(BundleError::LengthOverflow)?;
    }

    if total > MAX_BUNDLE_PAYLOAD {
        return Err(BundleError::ExceedsMtu);
    }

    Ok(total)
}

/// Pack `1..=4` subframe payloads into `out` with zero heap allocation.
///
/// Returns the exact number of bytes written (`<= MAX_BUNDLE_PAYLOAD` and `<= out.len()`).
pub fn pack_bundle(frames: &[&[u8]], out: &mut [u8]) -> Result<usize, BundleError> {
    let total = encoded_len(frames)?;
    if total > out.len() {
        return Err(BundleError::OutputBufferTooSmall);
    }

    let count = frames.len();
    out[0] = BUNDLE_MAGIC;
    out[1] = count as u8;

    let mut len_off = BUNDLE_HEADER_LEN;
    let mut payload_off = BUNDLE_HEADER_LEN + count * BUNDLE_LEN_FIELD_BYTES;

    for &frame in frames {
        let len_bytes = (frame.len() as u16).to_le_bytes();
        out[len_off] = len_bytes[0];
        out[len_off + 1] = len_bytes[1];
        len_off += BUNDLE_LEN_FIELD_BYTES;

        let end = payload_off + frame.len();
        out[payload_off..end].copy_from_slice(frame);
        payload_off = end;
    }

    debug_assert_eq!(payload_off, total);
    Ok(total)
}

/// Unpack a bundle in-place from `buf` with zero heap allocations and zero copies.
///
/// Rejects truncated headers/payloads, trailing garbage, wrong magic,
/// `count == 0`, `count > 4`, and length-sum overflows.
pub fn unpack_bundle<'a>(buf: &'a [u8]) -> Result<UnpackedBundle<'a>, BundleError> {
    if buf.len() < BUNDLE_HEADER_LEN {
        return Err(BundleError::TruncatedHeader);
    }
    if buf[0] != BUNDLE_MAGIC {
        return Err(BundleError::InvalidMagic);
    }

    let count = buf[1] as usize;
    if count == 0 || count > MAX_BUNDLE_SUBFRAMES {
        return Err(BundleError::InvalidCount);
    }

    let payload_start = BUNDLE_HEADER_LEN + count * BUNDLE_LEN_FIELD_BYTES;
    if buf.len() < payload_start {
        return Err(BundleError::TruncatedHeader);
    }

    let mut frames: [&'a [u8]; MAX_BUNDLE_SUBFRAMES] = [&[]; MAX_BUNDLE_SUBFRAMES];
    let mut len_off = BUNDLE_HEADER_LEN;
    let mut cursor = payload_start;

    for slot in frames.iter_mut().take(count) {
        let frame_len = u16::from_le_bytes([buf[len_off], buf[len_off + 1]]) as usize;
        len_off += BUNDLE_LEN_FIELD_BYTES;

        let next = cursor
            .checked_add(frame_len)
            .ok_or(BundleError::LengthOverflow)?;
        if next > buf.len() {
            return Err(BundleError::TruncatedPayload);
        }

        *slot = &buf[cursor..next];
        cursor = next;
    }

    if cursor != buf.len() {
        return Err(BundleError::TrailingBytes);
    }

    Ok(UnpackedBundle {
        count: count as u8,
        frames,
    })
}

/// Metadata describing a bundle serialized out of [`SubframeBundleAccumulator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushedBundle {
    /// Sequence number of the first subframe contained in this bundle.
    pub base_seq: u16,
    /// Number of consecutive subframes serialized (`1..=MAX_BUNDLE_SUBFRAMES`).
    pub count: u8,
    /// Codec mode tag shared by every subframe in this bundle.
    pub mode_tag: u8,
    /// Exact number of bytes written to the caller's output slice.
    pub bytes_len: usize,
}

/// Zero-allocation, stack-buffered accumulator for adaptive 2–4 subframe bundling.
///
/// Flushes automatically when:
/// - the configured [`BundleMode`] target count is reached,
/// - a codec `mode_tag` or `seq` discontinuity is observed,
/// - appending the next subframe would exceed [`MAX_BUNDLE_PAYLOAD`], or
/// - [`Self::flush_if_timed_out`] detects that the oldest buffered subframe has
///   waited at least `max_wait_us` microseconds.
pub struct SubframeBundleAccumulator {
    target_mode: BundleMode,
    count: usize,
    base_seq: u16,
    last_seq: u16,
    mode_tag: u8,
    first_push_us: u32,
    used_bytes: usize,
    offsets: [usize; MAX_BUNDLE_SUBFRAMES],
    lengths: [usize; MAX_BUNDLE_SUBFRAMES],
    storage: [u8; MAX_BUNDLE_PAYLOAD],
}

impl Default for SubframeBundleAccumulator {
    fn default() -> Self {
        Self::new(BundleMode::Single)
    }
}

impl SubframeBundleAccumulator {
    /// Construct an empty accumulator with the given target bundling mode.
    #[inline]
    pub const fn new(target_mode: BundleMode) -> Self {
        Self {
            target_mode,
            count: 0,
            base_seq: 0,
            last_seq: 0,
            mode_tag: 0,
            first_push_us: 0,
            used_bytes: 0,
            offsets: [0; MAX_BUNDLE_SUBFRAMES],
            lengths: [0; MAX_BUNDLE_SUBFRAMES],
            storage: [0u8; MAX_BUNDLE_PAYLOAD],
        }
    }

    /// Update the target bundling mode for subsequent flushes.
    #[inline]
    pub fn set_target_mode(&mut self, target_mode: BundleMode) {
        self.target_mode = target_mode;
    }

    /// Current target bundling mode.
    #[inline]
    pub const fn target_mode(&self) -> BundleMode {
        self.target_mode
    }

    /// Number of subframes currently buffered (`0..=MAX_BUNDLE_SUBFRAMES`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// `true` when no subframes are currently buffered.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Sequence number of the first buffered subframe (valid when `!is_empty()`).
    #[inline]
    pub const fn base_seq(&self) -> u16 {
        self.base_seq
    }

    /// Codec mode tag of the buffered subframes (valid when `!is_empty()`).
    #[inline]
    pub const fn mode_tag(&self) -> u8 {
        self.mode_tag
    }

    /// Discard any buffered subframes without serializing them.
    #[inline]
    pub fn reset(&mut self) {
        self.count = 0;
        self.used_bytes = 0;
    }

    #[inline]
    fn would_exceed_mtu(&self, incoming_len: usize) -> bool {
        let next_count = self.count + 1;
        let overhead = BUNDLE_HEADER_LEN + next_count * BUNDLE_LEN_FIELD_BYTES;
        match self.used_bytes.checked_add(incoming_len) {
            Some(payload_bytes) => match overhead.checked_add(payload_bytes) {
                Some(total) => total > MAX_BUNDLE_PAYLOAD,
                None => true,
            },
            None => true,
        }
    }

    #[inline]
    fn stage_subframe(&mut self, seq: u16, mode_tag: u8, payload: &[u8], now_us: u32) {
        debug_assert!(self.count < MAX_BUNDLE_SUBFRAMES);
        debug_assert!(self.used_bytes + payload.len() <= self.storage.len());
        if self.count == 0 {
            self.base_seq = seq;
            self.mode_tag = mode_tag;
            self.first_push_us = now_us;
        }
        let start = self.used_bytes;
        let end = start + payload.len();
        self.storage[start..end].copy_from_slice(payload);
        self.offsets[self.count] = start;
        self.lengths[self.count] = payload.len();
        self.used_bytes = end;
        self.last_seq = seq;
        self.count += 1;
    }

    /// Serialize and clear all currently buffered subframes into `out`.
    pub fn flush(&mut self, out: &mut [u8]) -> Result<Option<FlushedBundle>, BundleError> {
        if self.count == 0 {
            return Ok(None);
        }
        let count = self.count;
        let mut refs: [&[u8]; MAX_BUNDLE_SUBFRAMES] = [&[]; MAX_BUNDLE_SUBFRAMES];
        for (i, slot) in refs.iter_mut().enumerate().take(count) {
            let start = self.offsets[i];
            let end = start + self.lengths[i];
            *slot = &self.storage[start..end];
        }
        let bytes_len = pack_bundle(&refs[..count], out)?;
        let meta = FlushedBundle {
            base_seq: self.base_seq,
            count: count as u8,
            mode_tag: self.mode_tag,
            bytes_len,
        };
        self.count = 0;
        self.used_bytes = 0;
        Ok(Some(meta))
    }

    /// Flush buffered subframes if the oldest subframe has waited at least
    /// `max_wait_us` microseconds (wraparound-safe `u32` timestamp delta).
    pub fn flush_if_timed_out(
        &mut self,
        now_us: u32,
        max_wait_us: u32,
        out: &mut [u8],
    ) -> Result<Option<FlushedBundle>, BundleError> {
        if self.count == 0 {
            return Ok(None);
        }
        if now_us.wrapping_sub(self.first_push_us) >= max_wait_us {
            self.flush(out)
        } else {
            Ok(None)
        }
    }

    /// Push one subframe into the accumulator.
    ///
    /// - If a buffered partial bundle exists and the new subframe introduces a
    ///   `mode_tag` mismatch, a `seq` gap, or would exceed [`MAX_BUNDLE_PAYLOAD`],
    ///   the existing bundle is flushed into `out` and the new subframe starts a
    ///   fresh bundle (returned as `Ok(Some(flushed))`).
    /// - If the new subframe fills the accumulator to `target_mode` (or
    ///   [`MAX_BUNDLE_SUBFRAMES`]), the completed bundle is flushed into `out`
    ///   and returned as `Ok(Some(flushed))`.
    /// - Otherwise returns `Ok(None)`.
    pub fn push(
        &mut self,
        seq: u16,
        mode_tag: u8,
        payload: &[u8],
        now_us: u32,
        out: &mut [u8],
    ) -> Result<Option<FlushedBundle>, BundleError> {
        let max_single_payload = MAX_BUNDLE_PAYLOAD - BundleMode::Single.framing_overhead();
        if payload.len() > max_single_payload {
            return Err(BundleError::ExceedsMtu);
        }

        let target_limit = self.target_mode.subframe_count().min(MAX_BUNDLE_SUBFRAMES);

        if self.count > 0 {
            let mode_changed = mode_tag != self.mode_tag;
            let seq_discontinuous = seq != self.last_seq.wrapping_add(1);
            let full_capacity = self.count >= target_limit;
            let would_overflow = self.would_exceed_mtu(payload.len());

            if mode_changed || seq_discontinuous || full_capacity || would_overflow {
                let flushed = self.flush(out)?;
                self.stage_subframe(seq, mode_tag, payload, now_us);
                return Ok(flushed);
            }
        }

        self.stage_subframe(seq, mode_tag, payload, now_us);
        if self.count >= target_limit {
            self.flush(out)
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{CipherSuite, SessionKey};
    use crate::wire::{CodecMode, WireHeader, HEADER_AAD_LEN};
    use std::hint::black_box;
    use std::time::Instant;

    #[test]
    fn lowering_target_mode_to_single_never_emits_oversized_bundle() {
        let mut acc = SubframeBundleAccumulator::new(BundleMode::Dual);
        let mut out = [0u8; MAX_BUNDLE_PAYLOAD];
        // Stage seq=1 under Dual mode.
        assert_eq!(acc.push(1, 0x05, &[0x11; 20], 1000, &mut out).unwrap(), None);
        assert_eq!(acc.len(), 1);
        // Lower target mode to Single before next push.
        acc.set_target_mode(BundleMode::Single);
        // Next push must flush seq=1 alone (count=1) and stage seq=2.
        let f1 = acc.push(2, 0x05, &[0x22; 20], 3500, &mut out).unwrap().unwrap();
        assert_eq!(f1.base_seq, 1);
        assert_eq!(f1.count, 1);
        assert_eq!(acc.len(), 1);
        // Following contiguous push must flush seq=2 alone (count=1), never a 2-subframe bundle.
        let f2 = acc.push(3, 0x05, &[0x33; 20], 6000, &mut out).unwrap().unwrap();
        assert_eq!(f2.base_seq, 2);
        assert_eq!(f2.count, 1);
        let f3 = acc.flush(&mut out).unwrap().unwrap();
        assert_eq!(f3.base_seq, 3);
        assert_eq!(f3.count, 1);
    }

    #[test]
    fn mtu_constant_fits_wire_v3_encrypted() {
        assert_eq!(MAX_BUNDLE_PAYLOAD, crate::wire::MAX_ENCRYPTED_PAYLOAD_LEN);
        assert_eq!(MAX_BUNDLE_PAYLOAD, 1342);
        const {
            assert!(
                MAX_BUNDLE_PAYLOAD
                    <= MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - crate::crypto::AEAD_TAG_LEN
            );
        }
    }

    #[test]
    fn roundtrip_single_dual_triple_quad() {
        let f0: &[u8] = b"opus-frame-0";
        let f1: &[u8] = b"opus-frame-1-longer";
        let f2: &[u8] = &[];
        let f3: &[u8] = &[0xDE, 0xAD, 0xBE, 0xEF, 0x42];

        let cases: &[&[&[u8]]] = &[&[f0], &[f0, f1], &[f0, f1, f2], &[f0, f1, f2, f3]];
        let mut out = [0u8; MAX_BUNDLE_PAYLOAD];

        for &frames in cases {
            let n = pack_bundle(frames, &mut out).expect("pack must succeed");
            assert_eq!(n, encoded_len(frames).unwrap());
            let unpacked = unpack_bundle(&out[..n]).expect("unpack must succeed");
            assert_eq!(unpacked.count(), frames.len());
            assert_eq!(unpacked.as_slice(), frames);
        }
    }

    #[test]
    fn mode_metadata() {
        assert_eq!(BundleMode::Single.subframe_count(), 1);
        assert_eq!(BundleMode::Single.duration_us(), 2_500);
        assert_eq!(BundleMode::Single.framing_overhead(), 4);
        assert_eq!(BundleMode::Dual.subframe_count(), 2);
        assert_eq!(BundleMode::Dual.duration_us(), 5_000);
        assert_eq!(BundleMode::Dual.framing_overhead(), 6);
        assert_eq!(BundleMode::Quad.subframe_count(), 4);
        assert_eq!(BundleMode::Quad.duration_us(), 10_000);
        assert_eq!(BundleMode::Quad.framing_overhead(), 10);
        assert_eq!(BundleMode::from_u8(3), None);
        assert_eq!(BundleMode::from_u8(4), Some(BundleMode::Quad));
    }

    #[test]
    fn rejects_invalid_pack_inputs() {
        let mut out = [0u8; MAX_BUNDLE_PAYLOAD];
        assert_eq!(pack_bundle(&[], &mut out), Err(BundleError::EmptyBundle));
        assert_eq!(
            pack_bundle(&[b"a", b"b", b"c", b"d", b"e"], &mut out),
            Err(BundleError::TooManySubframes)
        );

        let exact_payload = vec![0x5Au8; MAX_BUNDLE_PAYLOAD - BundleMode::Single.framing_overhead()];
        assert_eq!(
            pack_bundle(&[exact_payload.as_slice()], &mut out),
            Ok(MAX_BUNDLE_PAYLOAD)
        );

        let too_large = vec![0x5Au8; MAX_BUNDLE_PAYLOAD - BundleMode::Single.framing_overhead() + 1];
        assert_eq!(
            pack_bundle(&[too_large.as_slice()], &mut out),
            Err(BundleError::ExceedsMtu)
        );

        let mut small = [0u8; 5];
        assert_eq!(
            pack_bundle(&[b"abcd"], &mut small),
            Err(BundleError::OutputBufferTooSmall)
        );
    }

    #[test]
    fn rejects_corrupt_unpack_inputs() {
        assert_eq!(unpack_bundle(&[]), Err(BundleError::TruncatedHeader));
        assert_eq!(unpack_bundle(&[BUNDLE_MAGIC]), Err(BundleError::TruncatedHeader));
        assert_eq!(unpack_bundle(&[0xA5, 1, 0, 0]), Err(BundleError::InvalidMagic));
        assert_eq!(unpack_bundle(&[BUNDLE_MAGIC, 0]), Err(BundleError::InvalidCount));
        assert_eq!(unpack_bundle(&[BUNDLE_MAGIC, 5]), Err(BundleError::InvalidCount));
        assert_eq!(unpack_bundle(&[BUNDLE_MAGIC, 2, 1, 0]), Err(BundleError::TruncatedHeader));
        assert_eq!(
            unpack_bundle(&[BUNDLE_MAGIC, 1, 4, 0, 1, 2, 3]),
            Err(BundleError::TruncatedPayload)
        );
        assert_eq!(
            unpack_bundle(&[BUNDLE_MAGIC, 1, 2, 0, 1, 2, 99]),
            Err(BundleError::TrailingBytes)
        );
        assert_eq!(
            unpack_bundle(&[BUNDLE_MAGIC, 1, 0xFF, 0xFF]),
            Err(BundleError::TruncatedPayload)
        );
    }

    #[test]
    fn accumulator_clamp_and_full_flushes() {
        assert_eq!(BundleMode::clamp_u8(0), BundleMode::Single);
        assert_eq!(BundleMode::clamp_u8(1), BundleMode::Single);
        assert_eq!(BundleMode::clamp_u8(2), BundleMode::Dual);
        assert_eq!(BundleMode::clamp_u8(3), BundleMode::Dual);
        assert_eq!(BundleMode::clamp_u8(4), BundleMode::Quad);
        assert_eq!(BundleMode::clamp_u8(99), BundleMode::Quad);

        let mut out = [0u8; MAX_BUNDLE_PAYLOAD];

        // Dual (2 subframes)
        let mut acc = SubframeBundleAccumulator::new(BundleMode::Dual);
        assert!(acc.is_empty());
        assert_eq!(acc.push(10, 4, b"f10", 0, &mut out).unwrap(), None);
        assert_eq!(acc.len(), 1);
        let flushed = acc.push(11, 4, b"f11", 2_500, &mut out).unwrap().unwrap();
        assert_eq!(flushed.base_seq, 10);
        assert_eq!(flushed.count, 2);
        assert_eq!(flushed.mode_tag, 4);
        assert!(acc.is_empty());
        let unpacked = unpack_bundle(&out[..flushed.bytes_len]).unwrap();
        assert_eq!(unpacked.as_slice(), &[b"f10".as_slice(), b"f11".as_slice()]);

        // Quad (4 subframes)
        acc.set_target_mode(BundleMode::Quad);
        for i in 0..3u16 {
            assert_eq!(
                acc.push(20 + i, 0, &[i as u8; 8], (i as u32) * 2_500, &mut out)
                    .unwrap(),
                None
            );
        }
        let flushed = acc.push(23, 0, &[3u8; 8], 7_500, &mut out).unwrap().unwrap();
        assert_eq!(flushed.base_seq, 20);
        assert_eq!(flushed.count, 4);
        assert_eq!(flushed.mode_tag, 0);
        let unpacked = unpack_bundle(&out[..flushed.bytes_len]).unwrap();
        assert_eq!(unpacked.count(), 4);
        for i in 0..4usize {
            assert_eq!(unpacked.as_slice()[i], &[i as u8; 8]);
        }
    }

    #[test]
    fn accumulator_flushes_on_mode_seq_discontinuity_and_timeout() {
        let mut out = [0u8; MAX_BUNDLE_PAYLOAD];
        let mut acc = SubframeBundleAccumulator::new(BundleMode::Quad);

        // Mode discontinuity flushes existing partial bundle
        assert_eq!(acc.push(100, 0, b"a", 1_000, &mut out).unwrap(), None);
        let flushed = acc.push(101, 4, b"b", 3_500, &mut out).unwrap().unwrap();
        assert_eq!(flushed.base_seq, 100);
        assert_eq!(flushed.count, 1);
        assert_eq!(flushed.mode_tag, 0);
        assert_eq!(acc.len(), 1);
        assert_eq!(acc.base_seq(), 101);
        assert_eq!(acc.mode_tag(), 4);

        // Sequence discontinuity flushes existing partial bundle
        let flushed = acc.push(105, 4, b"c", 6_000, &mut out).unwrap().unwrap();
        assert_eq!(flushed.base_seq, 101);
        assert_eq!(flushed.count, 1);
        assert_eq!(acc.len(), 1);
        assert_eq!(acc.base_seq(), 105);

        // Timeout flushes remaining buffered frame
        assert_eq!(acc.flush_if_timed_out(8_000, 5_000, &mut out).unwrap(), None);
        let flushed = acc
            .flush_if_timed_out(11_000, 5_000, &mut out)
            .unwrap()
            .unwrap();
        assert_eq!(flushed.base_seq, 105);
        assert_eq!(flushed.count, 1);
        assert!(acc.is_empty());

        // Sequence wraparound u16::MAX -> 0 stays contiguous
        acc.set_target_mode(BundleMode::Dual);
        assert_eq!(acc.push(u16::MAX, 4, b"w0", 0, &mut out).unwrap(), None);
        let flushed = acc.push(0, 4, b"w1", 2_500, &mut out).unwrap().unwrap();
        assert_eq!(flushed.base_seq, u16::MAX);
        assert_eq!(flushed.count, 2);
    }

    #[test]
    #[ignore] // Run explicitly with `--release -- --ignored --nocapture` for clean timings.
    fn bench_bundle_vs_single_packets() {
        const ITERS: usize = 200_000;
        const SUBFRAME_LEN: usize = 64; // ~204.8 kbps Opus at 2.5 ms quantum

        let f0 = [0x11u8; SUBFRAME_LEN];
        let f1 = [0x22u8; SUBFRAME_LEN];
        let f2 = [0x33u8; SUBFRAME_LEN];
        let f3 = [0x44u8; SUBFRAME_LEN];
        let frames: [&[u8]; 4] = [&f0, &f1, &f2, &f3];

        let mut bundle_buf = [0u8; MAX_BUNDLE_PAYLOAD];
        let bundle_len = pack_bundle(&frames, &mut bundle_buf).unwrap();

        // 1. Pure pack_bundle + unpack_bundle latency (Quad)
        let t0 = Instant::now();
        let mut sink = 0usize;
        for _ in 0..ITERS {
            let n = pack_bundle(black_box(&frames), black_box(&mut bundle_buf)).unwrap();
            let unpacked = unpack_bundle(black_box(&bundle_buf[..n])).unwrap();
            sink = sink.wrapping_add(unpacked.as_slice()[3][0] as usize);
        }
        let pack_unpack_ns = t0.elapsed().as_nanos() as f64 / ITERS as f64;
        black_box(sink);

        // 2. AEAD + framing cost: 4x single packets vs 1x 4-subframe bundle
        for suite in [CipherSuite::ChaCha20Poly1305, CipherSuite::Aes128Gcm] {
            let key = SessionKey::from_pin_with_suite("482910", suite);
            let hdr_single = WireHeader {
                mode: CodecMode::OpusRld,
                subframe_count: 1,
                encrypted: true,
                sequence: 1,
                tx_timestamp_us: 100_000,
                primary_len: SUBFRAME_LEN as u16,
                fec_n1_len: 0,
                fec_n2_len: 0,
                host_volume: 100,
                stream_id: 1,
                header_crc16: 0,
            };
            let hdr_quad = WireHeader {
                subframe_count: 4,
                primary_len: bundle_len as u16,
                ..hdr_single
            };
            let hdr16_single = [0xA5u8; HEADER_AAD_LEN];
            let hdr16_quad = [0xB3u8; HEADER_AAD_LEN];

            // 4x single packets (TX encrypt + RX decrypt)
            let mut single_payloads = [f0, f1, f2, f3];
            let t_single = Instant::now();
            let mut ok_count = 0usize;
            for i in 0..ITERS {
                for (j, payload) in single_payloads.iter_mut().enumerate() {
                    let mut h = hdr_single;
                    h.sequence = (i as u16).wrapping_mul(4).wrapping_add(j as u16);
                    let (salt, tag) = key.encrypt_audio_in_place(&hdr16_single, &h, payload);
                    if key.decrypt_audio_in_place(&hdr16_single, &h, &salt, payload, &tag) {
                        ok_count += 1;
                    }
                }
            }
            let single_4x_ns = t_single.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(ok_count);

            // 1x Quad bundle (pack + TX encrypt + RX decrypt + unpack)
            let mut quad_buf = [0u8; MAX_BUNDLE_PAYLOAD];
            let t_quad = Instant::now();
            let mut ok_quad = 0usize;
            for i in 0..ITERS {
                let mut h = hdr_quad;
                h.sequence = i as u16;
                let n = pack_bundle(&frames, &mut quad_buf).unwrap();
                let (salt, tag) = key.encrypt_audio_in_place(&hdr16_quad, &h, &mut quad_buf[..n]);
                if key.decrypt_audio_in_place(&hdr16_quad, &h, &salt, &mut quad_buf[..n], &tag) {
                    if let Ok(u) = unpack_bundle(&quad_buf[..n]) {
                        ok_quad += u.count();
                    }
                }
            }
            let quad_1x_ns = t_quad.elapsed().as_nanos() as f64 / ITERS as f64;
            black_box(ok_quad);

            let wire_4x_single = 4 * (HEADER_LEN + MAC_TAG_LEN + SUBFRAME_LEN);
            let wire_1x_quad = HEADER_LEN + MAC_TAG_LEN + bundle_len;
            let overhead_4x_single = 4 * (HEADER_LEN + MAC_TAG_LEN);
            let overhead_1x_quad = HEADER_LEN + MAC_TAG_LEN + BundleMode::Quad.framing_overhead();

            println!(
                "suite={suite:?} pack+unpack_quad={pack_unpack_ns:.1}ns | 4x_single={single_4x_ns:.1}ns ({wire_4x_single}B, oh={overhead_4x_single}B) | 1x_quad={quad_1x_ns:.1}ns ({wire_1x_quad}B, oh={overhead_1x_quad}B) | speedup={:.2}x | bytes_saved={}B",
                single_4x_ns / quad_1x_ns,
                wire_4x_single as isize - wire_1x_quad as isize
            );
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// For all valid frame counts `1..=4` and arbitrary bounded payloads,
    /// `pack_bundle` followed by `unpack_bundle` succeeds and returns identical
    /// slices in exact order.
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_bundle_roundtrip() {
        let count: usize = kani::any();
        kani::assume(count >= 1 && count <= MAX_BUNDLE_SUBFRAMES);

        let d0: [u8; 4] = kani::any();
        let d1: [u8; 4] = kani::any();
        let d2: [u8; 4] = kani::any();
        let d3: [u8; 4] = kani::any();

        let l0: usize = kani::any();
        let l1: usize = kani::any();
        let l2: usize = kani::any();
        let l3: usize = kani::any();
        kani::assume(l0 <= 4 && l1 <= 4 && l2 <= 4 && l3 <= 4);

        let all_frames: [&[u8]; MAX_BUNDLE_SUBFRAMES] =
            [&d0[..l0], &d1[..l1], &d2[..l2], &d3[..l3]];
        let input = &all_frames[..count];

        let mut out = [0u8; 64];
        let written = pack_bundle(input, &mut out).expect("valid bounded bundle must pack");
        assert!(written <= MAX_BUNDLE_PAYLOAD);
        assert!(written <= out.len());

        let unpacked = unpack_bundle(&out[..written]).expect("packed bundle must unpack");
        assert_eq!(unpacked.count(), count);

        for i in 0..count {
            assert_eq!(unpacked.as_slice()[i], input[i]);
        }
    }

    /// For arbitrary byte slices up to 64 bytes, `unpack_bundle` never panics,
    /// never overflows, and every returned slice is strictly in-bounds with
    /// exact total length accounting.
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_bundle_unpack_no_panic_arbitrary() {
        let buf: [u8; 64] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());

        let input = &buf[..len];
        if let Ok(unpacked) = unpack_bundle(input) {
            let count = unpacked.count();
            assert!(count >= 1 && count <= MAX_BUNDLE_SUBFRAMES);

            let base_ptr = input.as_ptr() as usize;
            let end_ptr = base_ptr + input.len();
            let mut sum_lens = 0usize;

            for i in 0..MAX_BUNDLE_SUBFRAMES {
                if i < count {
                    let s = unpacked.frames[i];
                    let s_start = s.as_ptr() as usize;
                    let s_end = s_start + s.len();
                    assert!(s_start >= base_ptr && s_end <= end_ptr);
                    sum_lens += s.len();
                } else {
                    assert!(unpacked.frames[i].is_empty());
                }
            }

            let expected_total = BUNDLE_HEADER_LEN + count * BUNDLE_LEN_FIELD_BYTES + sum_lens;
            assert_eq!(expected_total, len);
        }
    }

    /// `pack_bundle` never writes beyond `MAX_BUNDLE_PAYLOAD` or `out.len()`,
    /// regardless of frame count or payload sizes near the MTU boundary.
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_bundle_mtu_bound() {
        let count: usize = kani::any();
        kani::assume(count <= MAX_BUNDLE_SUBFRAMES + 1);

        let backing = [0u8; MAX_BUNDLE_PAYLOAD];
        let l0: usize = kani::any();
        let l1: usize = kani::any();
        let l2: usize = kani::any();
        let l3: usize = kani::any();
        let l4: usize = kani::any();
        kani::assume(
            l0 <= MAX_BUNDLE_PAYLOAD
                && l1 <= MAX_BUNDLE_PAYLOAD
                && l2 <= MAX_BUNDLE_PAYLOAD
                && l3 <= MAX_BUNDLE_PAYLOAD
                && l4 <= MAX_BUNDLE_PAYLOAD
        );

        let all_frames: [&[u8]; 5] = [
            &backing[..l0],
            &backing[..l1],
            &backing[..l2],
            &backing[..l3],
            &backing[..l4],
        ];
        let input = &all_frames[..count];

        let mut out = [0u8; MAX_BUNDLE_PAYLOAD + 8];
        let out_len: usize = kani::any();
        kani::assume(out_len <= out.len());

        if let Ok(written) = pack_bundle(input, &mut out[..out_len]) {
            assert!(written <= MAX_BUNDLE_PAYLOAD);
            assert!(written <= out_len);
        }
    }

    /// Verify `SubframeBundleAccumulator` enforces buffer bounds, never panics,
    /// preserves sequence continuity, and flushes cleanly on mode/seq discontinuities.
    #[kani::proof]
    #[kani::unwind(3)]
    fn proof_bundle_accumulator_bounds_and_seq_continuity() {
        let mode_raw: u8 = kani::any();
        let clamped = BundleMode::clamp_u8(mode_raw);
        assert!(matches!(clamped, BundleMode::Single | BundleMode::Dual | BundleMode::Quad));
        assert!(clamped.as_u8() == 1 || clamped.as_u8() == 2 || clamped.as_u8() == 4);

        let mut acc = SubframeBundleAccumulator::new(BundleMode::Dual);
        let mut out = [0u8; 64];

        let base_seq: u16 = kani::any();
        let mode_a: u8 = kani::any();
        let mode_b: u8 = kani::any();
        let p0: [u8; 2] = [0x11, 0x22];
        let p1: [u8; 3] = [0x33, 0x44, 0x55];

        let gap: u16 = kani::any();
        kani::assume(gap >= 1 && gap <= 4);
        let seq1 = base_seq.wrapping_add(gap);

        let r0 = acc.push(base_seq, mode_a, &p0, 0, &mut out);
        assert!(matches!(r0, Ok(None)));
        assert_eq!(acc.len(), 1);
        assert_eq!(acc.base_seq(), base_seq);
        assert_eq!(acc.mode_tag(), mode_a);

        let r1 = acc.push(seq1, mode_b, &p1, 2_500, &mut out);
        assert!(r1.is_ok());
        if let Some(f) = r1.unwrap() {
            assert!(f.count >= 1 && f.count <= MAX_BUNDLE_SUBFRAMES as u8);
            assert!(f.bytes_len <= out.len());
            assert_eq!(out[0], BUNDLE_MAGIC);
            if mode_a != mode_b || gap != 1 {
                assert_eq!(f.base_seq, base_seq);
                assert_eq!(f.count, 1);
                assert_eq!(acc.len(), 1);
                assert_eq!(acc.base_seq(), seq1);
            } else {
                assert_eq!(f.base_seq, base_seq);
                assert_eq!(f.count, 2);
                assert!(acc.is_empty());
            }
        }
        assert!(acc.len() <= MAX_BUNDLE_SUBFRAMES);
    }
}
