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
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{CipherSuite, SessionKey};
    use crate::wire::{CodecMode, WireHeader, HEADER_AAD_LEN};
    use std::hint::black_box;
    use std::time::Instant;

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
}
