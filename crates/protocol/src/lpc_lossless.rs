use crate::{SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

#[cfg(target_arch = "x86_64")]
const CPU_FEAT_INIT: u8 = 0x80;
#[cfg(target_arch = "x86_64")]
const CPU_FEAT_AVX512_F_BW_VL: u8 = 0x01;
#[cfg(target_arch = "x86_64")]
const CPU_FEAT_AVX2: u8 = 0x02;
#[cfg(target_arch = "x86_64")]
const CPU_FEAT_AVX512_F_BW_VL_BMI2: u8 = 0x04;
#[cfg(target_arch = "x86_64")]
const CPU_FEAT_AVX2_BMI2: u8 = 0x08;

#[cfg(target_arch = "x86_64")]
static CPU_FEAT_CACHE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn init_cpu_feat_cache() -> u8 {
    let mut flags = CPU_FEAT_INIT;
    let has_avx512 = std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512bw")
        && std::arch::is_x86_feature_detected!("avx512vl");
    if has_avx512 {
        flags |= CPU_FEAT_AVX512_F_BW_VL;
        if std::arch::is_x86_feature_detected!("bmi2") {
            flags |= CPU_FEAT_AVX512_F_BW_VL_BMI2;
        }
    }
    if std::arch::is_x86_feature_detected!("avx2") {
        flags |= CPU_FEAT_AVX2;
        if std::arch::is_x86_feature_detected!("bmi2") {
            flags |= CPU_FEAT_AVX2_BMI2;
        }
    }
    CPU_FEAT_CACHE.store(flags, std::sync::atomic::Ordering::Relaxed);
    flags
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn cpu_feat_flags() -> u8 {
    let f = CPU_FEAT_CACHE.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 { f } else { init_cpu_feat_cache() }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn i16_subframe_to_f32_avx2(
    src: &[i16; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    unsafe {
        use core::arch::x86_64::*;
        let scale = _mm256_set1_ps(1.0 / 32768.0);
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        // SUBFRAME_STEREO_SAMPLES = 240 = 15 * 16
        let mut i = 0usize;
        while i + 16 <= SUBFRAME_STEREO_SAMPLES {
            let v0 = _mm_loadu_si128(sp.add(i) as *const __m128i);
            let v1 = _mm_loadu_si128(sp.add(i + 8) as *const __m128i);
            let f0 = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(v0)), scale);
            let f1 = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(v1)), scale);
            _mm256_storeu_ps(dp.add(i), f0);
            _mm256_storeu_ps(dp.add(i + 8), f1);
            i += 16;
        }
    }
}

#[inline(always)]
fn i16_subframe_to_f32_scalar(
    src: &[i16; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    const SCALE: f32 = 1.0 / 32768.0;
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = (s as f32) * SCALE;
    }
}

/// Converts a 240-sample stereo `i16` subframe into normalized `f32` (`s / 32768.0`)
/// with bit-exact IEEE-754 parity across AVX2 and scalar backends.
#[inline]
pub fn i16_subframe_to_f32(
    src: &[i16; SUBFRAME_STEREO_SAMPLES],
    dst: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) {
    #[cfg(target_arch = "x86_64")]
    if (cpu_feat_flags() & CPU_FEAT_AVX2) != 0 {
        // SAFETY: Fixed-size [i16; 240] / [f32; 240] arrays and gated by cached AVX2 detection.
        unsafe { i16_subframe_to_f32_avx2(src, dst) };
        return;
    }
    i16_subframe_to_f32_scalar(src, dst);
}


/// Maximum encoded size for a 2.5ms lossless subframe (1 byte tag + 480 bytes raw fallback)
pub const MAX_LOSSLESS_SUBFRAME_BYTES: usize = 481;

/// Maximum encoded size for a true 24-bit 2.5ms lossless subframe:
/// 1 byte tag + up to 481 bytes compressed/raw upper-16-bit payload +
/// 240 bytes of exact per-sample LSB extension = 722 bytes.
pub const MAX_LOSSLESS_PCM24_BYTES: usize = 722;

/// Exact byte size of a 2.5ms (120 stereo frames) IMA-ADPCM FEC backup frame:
/// 4 bytes state header (L_val, R_val) + 120 bytes (4-bit L + 4-bit R nibbles) = 124 bytes!
pub const ADPCM_FEC_BYTES: usize = 124;

const TAG_RAW_PCM16: u8 = 0x00;
const TAG_LPC_PACKED: u8 = 0x01;
/// Wire v3 adaptive 0/1/2-order LPC with nibble-packed bit-width table.
pub const TAG_LPC_ADAPTIVE: u8 = 0x02;
/// True 24-bit lossless: compressed upper 16 bits + exact 8-bit LSB plane.
const TAG_LPC_PCM24: u8 = 0x03;
/// Wire v3 stateless Hybrid Exact-LPC (`shift=0`) / 9-bit LPC-RED (`shift=7`).
pub const TAG_LPC_RED: u8 = 0xF2;
/// Maximum encoded size of an LPC-RED backup subframe (2-byte header + lossless payload).
pub const MAX_LPC_RED_BYTES: usize = 2 + MAX_LOSSLESS_SUBFRAME_BYTES;

/// Tag for a variable-bitrate compressed subframe (quality-profile byte follows).
///
/// Deliberately distinct from the lossless tags so a decoder can tell a VBR
/// payload apart from a legacy 124-byte IMA-ADPCM FEC frame without guessing.
pub const TAG_VBR_BFP: u8 = 0x7E;

/// Maximum encoded size of a VBR subframe (the 320 kbps profile is 98 bytes,
/// leaving headroom for future ladder rungs).
pub const MAX_VBR_SUBFRAME_BYTES: usize = 102;

/// User-selectable quality / stability profiles shared by host, clients and UIs.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityProfile {
    /// Dynamically shift between lossless and compressed based on link loss.
    SmartAuto = 0,
    /// 100% bit-perfect zero-lookahead LPC-delta lossless.
    StudioLossless = 1,
    /// Low-latency compressed VBR at the selected 96/160/256/320 kbps target.
    LowLatencyCompressed = 2,
    /// 10.0 ms (4 x 2.5 ms) framing for long-range 2.4 GHz links through walls.
    MaxStability24Ghz = 3,
    /// True 24-bit / 48 kHz studio-master lossless (upper 16-bit LPC + exact
    /// 8-bit LSB plane, zero codec lookahead).
    StudioLossless24Bit = 4,
}

impl QualityProfile {
    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::StudioLossless,
            2 => Self::LowLatencyCompressed,
            3 => Self::MaxStability24Ghz,
            4 => Self::StudioLossless24Bit,
            _ => Self::SmartAuto,
        }
    }
}

/// One rung of the compressed VBR ladder.
///
/// `widths` is the code width in bits for each equal part of a block.  Mixed
/// patterns let the codec land close to the advertised 160/256 kbps targets
/// while keeping the quantizer uniform across a sub-block: the `0x80` layout
/// flag splits a 120-sample block into the first 60 samples at `widths[0]`
/// and the last 60 at `widths[1]`.  Legacy payloads (no flag) alternate the
/// widths per sample instead.  `block_len == 0` selects the 1-bit CVSD
/// profile, which carries only a 4-byte exact sample-0 seed.
#[derive(Clone, Copy)]
struct VbrLadderEntry {
    widths: &'static [u8],
    block_len: usize,
}

/// Side-information bytes for the 1-bit CVSD profile: one exact `i16`
/// sample-0 seed per channel. Starting each subframe from the real waveform
/// instead of zero removes the 400 Hz boundary chop.
const VBR_CVSD_SEED_BYTES: usize = 4;

/// Side-information bytes per block and channel for the block-floating-point
/// profiles: an exact little-endian `i16` sample-0 seed plus one initial-step
/// index. The old 5-bit seed quantized sample 0 to a 2048-LSB bucket, which
/// injected a 400 Hz buzz at every block boundary.
const VBR_BLOCK_HEADER_BYTES: usize = 3;

/// Payload sizes (including the 2-byte tag/profile header) per 2.5 ms subframe:
/// 36 / 53 / 83 / 98 bytes, i.e. ~115 / 170 / 266 / 314 kbps of primary audio.
/// These are *nominal* targets: packet headers and the [N-1]/[N-2] FEC backups
/// add overhead on the wire, and the UI labels keep the familiar 96/160/256/320.
const VBR_LADDER: [VbrLadderEntry; 4] = [
    // 96 kbps: 1-bit CVSD, fully adaptive step, 4-byte exact seed.
    VbrLadderEntry {
        widths: &[1],
        block_len: 0,
    },
    // 160 kbps: 1-bit first half, 2-bit second half (1.5 bits/sample average).
    VbrLadderEntry {
        widths: &[1, 2],
        block_len: SUBFRAME_FRAMES,
    },
    // 256 kbps: 2-bit first half, 3-bit second half (2.5 bits/sample average).
    VbrLadderEntry {
        widths: &[2, 3],
        block_len: SUBFRAME_FRAMES,
    },
    // 320 kbps: 3-bit codes (~301 kbps primary payload).
    VbrLadderEntry {
        widths: &[3],
        block_len: SUBFRAME_FRAMES,
    },
];

#[inline(always)]
fn vbr_profile_index(bitrate_kbps: u16) -> usize {
    match bitrate_kbps {
        0..=127 => 0,
        128..=207 => 1,
        208..=287 => 2,
        _ => 3,
    }
}

/// Precomputed exact encoded byte lengths for the 4 VBR ladder profiles
/// (96 / 160 / 256 / 320 kbps): 2-byte header + side info + ceil(payload_bits / 8).
const VBR_ENCODED_LENS: [usize; 4] = [36, 53, 83, 98];

/// Exact encoded byte length produced for a given profile index.
#[inline(always)]
fn vbr_encoded_len_for_profile(idx: usize) -> usize {
    VBR_ENCODED_LENS[idx]
}

/// Exact encoded byte length produced for a given target bitrate setting.
/// Useful for diagnostics, tests and receivers that pre-size buffers.
pub fn vbr_encoded_len(bitrate_kbps: u16) -> usize {
    vbr_encoded_len_for_profile(vbr_profile_index(bitrate_kbps))
}

/// Code width for sample `k` of `block` under the selected wire layout.
///
/// The encoder and decoder must call this with identical arguments so the
/// width sequence cannot silently drift.
#[inline(always)]
fn vbr_width(spec: &VbrLadderEntry, block: usize, k: usize, block_layout: bool) -> u8 {
    let n = spec.widths.len();
    if n == 1 {
        return spec.widths[0];
    }
    if block_layout && spec.block_len > 0 {
        if n == 2 && spec.block_len == SUBFRAME_FRAMES {
            return if k < SUBFRAME_FRAMES / 2 {
                spec.widths[0]
            } else {
                spec.widths[1]
            };
        }
        let subblock = (k * n) / spec.block_len;
        spec.widths[subblock.min(n - 1)]
    } else {
        let i = block * spec.block_len + k;
        if n == 2 {
            spec.widths[i & 1]
        } else {
            spec.widths[i % n]
        }
    }
}

/// Fast LSB-first bit writer backed by a 64-bit register accumulator.
struct BitWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
    acc: u64,
    bits: u32,
}

impl<'a> BitWriter<'a> {
    #[inline(always)]
    fn new(buf: &'a mut [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    #[inline(always)]
    fn write(&mut self, value: u32, width: u8) {
        self.acc |= (value as u64) << self.bits;
        self.bits += width as u32;
        if self.bits >= 32 {
            let end = self.pos + 4;
            if end <= self.buf.len() {
                self.buf[self.pos..end].copy_from_slice(&(self.acc as u32).to_le_bytes());
                self.pos = end;
                self.acc >>= 32;
                self.bits -= 32;
            } else {
                while self.bits >= 8 && self.pos < self.buf.len() {
                    self.buf[self.pos] = self.acc as u8;
                    self.pos += 1;
                    self.acc >>= 8;
                    self.bits -= 8;
                }
            }
        }
    }

    #[inline(always)]
    fn finish(mut self) {
        while self.bits >= 8 && self.pos < self.buf.len() {
            self.buf[self.pos] = self.acc as u8;
            self.pos += 1;
            self.acc >>= 8;
            self.bits -= 8;
        }
        if self.bits > 0 && self.pos < self.buf.len() {
            self.buf[self.pos] = self.acc as u8;
        }
    }
}

/// Fast LSB-first bit reader backed by a 64-bit register accumulator.
struct BitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    acc: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    #[inline(always)]
    fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    #[inline(always)]
    fn read(&mut self, width: u8) -> Option<u32> {
        let w = width as u32;
        if self.bits < w {
            if self.pos + 4 <= self.buf.len() && self.bits <= 32 {
                let chunk = u32::from_le_bytes([
                    self.buf[self.pos],
                    self.buf[self.pos + 1],
                    self.buf[self.pos + 2],
                    self.buf[self.pos + 3],
                ]);
                self.acc |= (chunk as u64) << self.bits;
                self.pos += 4;
                self.bits += 32;
            } else {
                while self.bits < w {
                    if self.pos >= self.buf.len() {
                        return None;
                    }
                    self.acc |= (self.buf[self.pos] as u64) << self.bits;
                    self.pos += 1;
                    self.bits += 8;
                }
            }
        }
        let val = (self.acc as u32) & ((1u32 << w) - 1);
        self.acc >>= w;
        self.bits -= w;
        Some(val)
    }
}

/// 1-bit continuously variable slope delta (CVSD) state.
///
/// Both encoder and decoder update the step from the transmitted bit history
/// only, so the stream is exactly 1 bit per sample plus the per-subframe
/// sample-0 seed (96 kbps nominal at 48 kHz stereo).
struct CvsdState {
    step: i32,
    history: u8,
}

/// Branchless bit-exact CVSD step update.
/// Equivalent to checking `h == 0 || h == 7` on the 3-bit bit history.
#[inline(always)]
fn cvsd_step_update_branchless(step: i32, hist: &mut u8, bit: u8) -> i32 {
    let h = ((*hist << 1) | (bit & 1)) & 0x07;
    *hist = h;
    let grow = (h.wrapping_add(1) & 6) == 0;
    let up = (step + (step >> 2) + 1).min(16_384);
    let dn = (step - (step >> 3).max(1)).max(2);
    if grow { up } else { dn }
}

/// Bit-exact signed division by 64 (truncating toward zero) without branchy sign adjust.
#[inline(always)]
fn div_64_trunc_i32(x: i32) -> i32 {
    x.wrapping_add((x >> 31) & 63) >> 6
}

impl CvsdState {
    #[inline(always)]
    fn new() -> Self {
        Self {
            // Start at 64 for fast initial slope tracking while decaying to a
            // 2 LSB floor on silence.
            step: 64,
            history: 0b101,
        }
    }

    #[inline(always)]
    fn update_and_get_step(&mut self, bit: u8) -> i32 {
        self.step = cvsd_step_update_branchless(self.step, &mut self.history, bit);
        self.step
    }
}

/// Smallest permitted Jayant step. At 4 LSB the mid-riser quantizer toggles
/// by only +/-2 LSB, i.e. roughly -84 dBFS instead of the old -48 dBFS floor.
const VBR_MIN_STEP: i32 = 4;

/// Slope threshold above which a sample is considered active rather than
/// silent lead-in when locating a late transient onset. Shared by the VBR and
/// IMA-FEC encoders so both pick the same lead-in boundary.
const ONSET_SLOPE_THRESHOLD: i32 = 32;

/// A transient that starts this early has no meaningful silent lead-in; the
/// legacy codec already handles it because the initial step is seeded from the
/// first samples themselves.
const ONSET_MIN_LATE_SAMPLE: usize = 4;

/// Largest pre-onset peak that still counts as a silent lead-in. Above this
/// the ordinary first-window step estimate is representative and the deadzone
/// would only distort real audio.
const SILENT_LEAD_IN_PEAK_LSB: i32 = 512;

/// Adaptive Jayant step update shared identically by encoder and decoder.
#[inline(always)]
fn adapt_vbr_step(step: i32, code: u32, width: u8, prev_bit: &mut u8, min_step: i32) -> i32 {
    let floor = min_step.max(VBR_MIN_STEP);
    match width {
        1 => {
            let b = (code & 1) as u8;
            let next = if b == *prev_bit {
                (step * 5) >> 2
            } else {
                // A sign change means the step overshot the waveform; decay
                // faster than the old 7/8 so idle granular noise dies out.
                (step * 3) >> 2
            };
            *prev_bit = b;
            next.clamp(floor, 8192)
        }
        2 => {
            *prev_bit = (code >> 1) as u8;
            if code == 0 || code == 3 {
                ((step * 5) >> 2).clamp(floor, 8192)
            } else {
                // Codes 1/2 are the codes a zero residual oscillates between.
                // Decaying them is essential: keeping `step` unchanged here
                // made the old quantizer hiss forever at its initial 256 LSB.
                ((step * 13) >> 4).clamp(floor, 8192)
            }
        }
        _ => {
            *prev_bit = (code >> (width - 1)) as u8;
            let max_c = (1u32 << width) - 1;
            if code <= 1 || code >= max_c - 1 {
                ((step * 5) >> 2).clamp(floor, 8192)
            } else if code == 2 || code == max_c - 2 {
                step
            } else {
                ((step * 13) >> 4).clamp(floor, 8192)
            }
        }
    }
}

/// Initial Jayant step ladder. Index 0 (4 LSB) is used for silence/very quiet
/// blocks, while index 7 leaves headroom for full-scale transients.
const VBR_INIT_STEPS: [i32; 8] = [4, 16, 64, 160, 384, 896, 2048, 4096];

/// Pick the initial Jayant step index for a block from its measured slope.
///
/// The first sample itself is now transmitted exactly, so there is no
/// seed-error term to compensate for; the step only has to track the waveform
/// that follows.
#[inline(always)]
fn vbr_initial_step_index(max_slope: i32) -> u8 {
    let target = (max_slope >> 1).max(VBR_MIN_STEP);
    VBR_INIT_STEPS
        .iter()
        .position(|&step| step >= target)
        .unwrap_or(VBR_INIT_STEPS.len() - 1) as u8
}

/// Encode a 2.5 ms stereo subframe with the user-selected VBR profile.
///
/// Layout: `[TAG_VBR_BFP][profile][block headers...][packed q-bit codes...]`.
/// The codec has zero lookahead. 96 kbps uses 1-bit CVSD with an exact 4-byte
/// sample-0 seed; the higher rungs use per-block block-floating-point DPCM.
/// The mixed 160/256 kbps rungs split each block into a first half at the
/// lower code width and a second half at the higher width, keeping the
/// quantizer uniform across 60 samples instead of toggling it every sample.
/// Their profile byte carries bit 7 (`0x80`) to mark that layout; single-width
/// rungs (CVSD and 320 kbps) keep the plain index.  Returns the exact number
/// of bytes written.
pub fn encode_vbr_subframe(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    bitrate_kbps: u16,
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    encode_vbr_subframe_layout(pcm_stereo, bitrate_kbps, out, true)
}

/// Encoder core with an explicit width layout.
///
/// `block_layout == false` emits the legacy per-sample alternation without the
/// `0x80` flag.  Only tests use that path today; it exists to prove old
/// payloads still decode unchanged through the public decoder.
/// Write `2 * PAIRS` 60-bit words (`words[i] < (1 << 60)`) packed LSB-first into `dst` (`15 * PAIRS` bytes).
#[inline(always)]
fn vbr_write_60bit_pairs<const PAIRS: usize>(dst: &mut [u8], words: &[u64]) {
    for p in 0..PAIRS {
        let a = words[p * 2];
        let b = words[p * 2 + 1];
        let lo = a | (b << 60);
        let hi = b >> 4;
        let base = p * 15;
        dst[base..base + 8].copy_from_slice(&lo.to_le_bytes());
        let hi_bytes = hi.to_le_bytes();
        dst[base + 8..base + 15].copy_from_slice(&hi_bytes[..7]);
    }
}

/// Read `2 * PAIRS` 60-bit words packed LSB-first from `src` (`src.len() >= 15 * PAIRS`).
#[inline(always)]
fn vbr_read_60bit_pairs<const PAIRS: usize>(src: &[u8]) -> [u64; 12] {
    let mut words = [0u64; 12];
    const MASK60: u64 = (1u64 << 60) - 1;
    for p in 0..PAIRS {
        let base = p * 15;
        let lo = u64::from_le_bytes([
            src[base],
            src[base + 1],
            src[base + 2],
            src[base + 3],
            src[base + 4],
            src[base + 5],
            src[base + 6],
            src[base + 7],
        ]);
        let hi = u64::from_le_bytes([
            src[base + 7],
            src[base + 8],
            src[base + 9],
            src[base + 10],
            src[base + 11],
            src[base + 12],
            src[base + 13],
            src[base + 14],
        ]);
        words[p * 2] = lo & MASK60;
        words[p * 2 + 1] = hi >> 4;
    }
    words
}

/// Fast rail-guarded `i16` clamp (predicted not-taken on non-clipping audio).
#[inline(always)]
fn clamp_i16_fast(v: i32) -> i32 {
    if ((v + 32_768) as u32) <= 65_535 {
        v
    } else {
        v.clamp(-32_768, 32_767)
    }
}

/// Fast bit-exact 1-bit BFP VBR encode step (`min_step == VBR_MIN_STEP`).
#[allow(dead_code)]
#[inline(always)]
fn vbr_enc_step_w1(s: i32, prev1: &mut i32, step: &mut i32, prev_bit: &mut u8) -> u64 {
    let st = *step;
    let residual = s - *prev1;
    let pos = residual >= 0;
    let b = u8::from(pos);
    let dequant = if pos { st >> 1 } else { (-st) >> 1 };
    *prev1 = clamp_i16_fast(*prev1 + dequant);
    let next_step = if b == *prev_bit {
        ((st * 5) >> 2).min(8192)
    } else {
        ((st * 3) >> 2).max(VBR_MIN_STEP)
    };
    *prev_bit = b;
    *step = next_step;
    b as u64
}

/// Fast bit-exact 2-bit BFP VBR encode step (`min_step == VBR_MIN_STEP`, `prev_bit` not needed after W=2).
#[inline(always)]
fn vbr_enc_step_w2(s: i32, prev1: &mut i32, step: &mut i32) -> u64 {
    let st = *step;
    let residual = s - *prev1;
    let pos = residual >= 0;
    let big = ((residual + st) as u32) >= ((st << 1) as u32);
    let code = (u64::from(pos) << 1) | u64::from(pos == big);
    let dq_mag = if big { st * 3 } else { st };
    let dequant = if pos { dq_mag >> 1 } else { (-dq_mag) >> 1 };
    *prev1 = clamp_i16_fast(*prev1 + dequant);
    *step = if big {
        ((st * 5) >> 2).min(8192)
    } else {
        ((st * 13) >> 4).max(VBR_MIN_STEP)
    };
    code
}

/// Fast bit-exact 3-bit BFP VBR encode step (`min_step == VBR_MIN_STEP`).
/// Multiply-free dequant: `((2*mag + 1) * st) >> 1 == (st >> 1) + mag * st` (and `((-st) >> 1) - mag * st` for negative).
#[inline(always)]
fn vbr_enc_step_w3(s: i32, prev1: &mut i32, step: &mut i32) -> u64 {
    let st = *step;
    let s2 = st << 1;
    let s3 = s2 + st;
    let p1 = *prev1;
    let residual = s - p1;
    let pos = residual >= 0;
    let r_adj = if pos { residual } else { !residual };
    let g1 = r_adj >= st;
    let g2 = r_adj >= s2;
    let g3 = r_adj >= s3;
    let mag = u32::from(g1) + u32::from(g2) + u32::from(g3);
    let code = if pos { 4 + mag } else { 3 - mag } as u64;
    let step_add = if g2 {
        if g3 { s3 } else { s2 }
    } else if g1 {
        st
    } else {
        0
    };
    let base = if pos { p1 + (st >> 1) } else { p1 + ((-st) >> 1) };
    *prev1 = clamp_i16_fast(if pos { base + step_add } else { base - step_add });
    *step = if g2 {
        ((st * 5) >> 2).min(8192)
    } else if !g1 {
        ((st * 13) >> 4).max(VBR_MIN_STEP)
    } else {
        st
    };
    code
}

/// Dual-channel interleaved 96 kbps 1-bit CVSD encoder (2x ILP, direct 60-bit word packing).
#[inline(never)]
fn encode_vbr_cvsd_fast(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    out[0] = TAG_VBR_BFP;
    out[1] = 0;
    let seed_l = pcm_stereo[0];
    let seed_r = pcm_stereo[1];
    out[2..4].copy_from_slice(&seed_l.to_le_bytes());
    out[4..6].copy_from_slice(&seed_r.to_le_bytes());

    let mut prev1_l = seed_l as i32;
    let mut prev2_l = prev1_l;
    let mut prev1_r = seed_r as i32;
    let mut prev2_r = prev1_r;

    // Sample 0: bit0 = u8::from(seed >= prev1) = 1.
    // CvsdState::new() starts at step=64, history=0b101 -> after bit0=1: history=0b011, step=56.
    let mut step_l = 56i32;
    let mut hist_l = 0b011u8;
    let mut step_r = 56i32;
    let mut hist_r = 0b011u8;

    let mut acc_l0 = 1u64 << 63;
    let mut acc_r0 = 1u64 << 63;

    let p = pcm_stereo.as_ptr();
    for i in 1..60 {
        // SAFETY: `i < 60`, `pcm_stereo` has 240 elements.
        let (sl, sr) = unsafe { (*p.add(i * 2) as i32, *p.add(i * 2 + 1) as i32) };

        let dl = prev1_l - prev2_l;
        let pred_l = prev1_l + dl - div_64_trunc_i32(dl);
        let bl = u8::from(sl >= pred_l);
        step_l = cvsd_step_update_branchless(step_l, &mut hist_l, bl);
        let recon_l = clamp_i16_fast(pred_l + if bl != 0 { step_l } else { -step_l });
        prev2_l = prev1_l;
        prev1_l = recon_l;
        acc_l0 = (acc_l0 >> 1) | ((bl as u64) << 63);

        let dr = prev1_r - prev2_r;
        let pred_r = prev1_r + dr - div_64_trunc_i32(dr);
        let br = u8::from(sr >= pred_r);
        step_r = cvsd_step_update_branchless(step_r, &mut hist_r, br);
        let recon_r = clamp_i16_fast(pred_r + if br != 0 { step_r } else { -step_r });
        prev2_r = prev1_r;
        prev1_r = recon_r;
        acc_r0 = (acc_r0 >> 1) | ((br as u64) << 63);
    }

    let mut acc_l1 = 0u64;
    let mut acc_r1 = 0u64;
    for i in 60..SUBFRAME_FRAMES {
        // SAFETY: `i < 120`, `pcm_stereo` has 240 elements.
        let (sl, sr) = unsafe { (*p.add(i * 2) as i32, *p.add(i * 2 + 1) as i32) };

        let dl = prev1_l - prev2_l;
        let pred_l = prev1_l + dl - div_64_trunc_i32(dl);
        let bl = u8::from(sl >= pred_l);
        step_l = cvsd_step_update_branchless(step_l, &mut hist_l, bl);
        let recon_l = clamp_i16_fast(pred_l + if bl != 0 { step_l } else { -step_l });
        prev2_l = prev1_l;
        prev1_l = recon_l;
        acc_l1 = (acc_l1 >> 1) | ((bl as u64) << 63);

        let dr = prev1_r - prev2_r;
        let pred_r = prev1_r + dr - div_64_trunc_i32(dr);
        let br = u8::from(sr >= pred_r);
        step_r = cvsd_step_update_branchless(step_r, &mut hist_r, br);
        let recon_r = clamp_i16_fast(pred_r + if br != 0 { step_r } else { -step_r });
        prev2_r = prev1_r;
        prev1_r = recon_r;
        acc_r1 = (acc_r1 >> 1) | ((br as u64) << 63);
    }

    let words = [acc_l0 >> 4, acc_l1 >> 4, acc_r0 >> 4, acc_r1 >> 4];
    vbr_write_60bit_pairs::<2>(&mut out[6..36], &words);
    36
}

/// Dual-channel interleaved GPR BFP encoder for `onset_k_l == 0 && onset_k_r == 0`
/// and `block_layout == true` (`idx` in `1..=3`).
/// Kept outside AVX-512 `#[target_feature]` so LLVM emits clean scalar GPR code with 2x ILP.
#[inline(never)]
fn encode_vbr_bfp_loop_gpr(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    idx: usize,
    init_step_l: i32,
    init_step_r: i32,
    payload: &mut [u8],
) {
    let p = pcm_stereo.as_ptr();
    let mut prev_l = pcm_stereo[0] as i32;
    let mut prev_r = pcm_stereo[1] as i32;
    let mut step_l = init_step_l;
    let mut step_r = init_step_r;

    match idx {
        1 => {
            // 160 kbps: 60 x 1-bit + 60 x 2-bit -> 3 words L + 3 words R = 6 words (45 bytes)
            let mut prev_bit_l = 1u8;
            let mut prev_bit_r = 1u8;
            let mut acc_l0 = 1u64 << 63;
            let mut acc_r0 = 1u64 << 63;
            step_l = ((step_l * 5) >> 2).min(8192);
            step_r = ((step_r * 5) >> 2).min(8192);
            for k in 1..60 {
                // SAFETY: `k < 60`, `pcm_stereo` has 240 elements.
                let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                let cl = vbr_enc_step_w1(sl, &mut prev_l, &mut step_l, &mut prev_bit_l);
                let cr = vbr_enc_step_w1(sr, &mut prev_r, &mut step_r, &mut prev_bit_r);
                acc_l0 = (acc_l0 >> 1) | (cl << 63);
                acc_r0 = (acc_r0 >> 1) | (cr << 63);
            }
            let mut acc_l1 = 0u64;
            let mut acc_r1 = 0u64;
            for k in 60..90 {
                // SAFETY: `k < 90`, `pcm_stereo` has 240 elements.
                let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                let cl = vbr_enc_step_w2(sl, &mut prev_l, &mut step_l);
                let cr = vbr_enc_step_w2(sr, &mut prev_r, &mut step_r);
                acc_l1 = (acc_l1 >> 2) | (cl << 62);
                acc_r1 = (acc_r1 >> 2) | (cr << 62);
            }
            let mut acc_l2 = 0u64;
            let mut acc_r2 = 0u64;
            for k in 90..SUBFRAME_FRAMES {
                // SAFETY: `k < 120`, `pcm_stereo` has 240 elements.
                let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                let cl = vbr_enc_step_w2(sl, &mut prev_l, &mut step_l);
                let cr = vbr_enc_step_w2(sr, &mut prev_r, &mut step_r);
                acc_l2 = (acc_l2 >> 2) | (cl << 62);
                acc_r2 = (acc_r2 >> 2) | (cr << 62);
            }
            let words = [
                acc_l0 >> 4,
                acc_l1 >> 4,
                acc_l2 >> 4,
                acc_r0 >> 4,
                acc_r1 >> 4,
                acc_r2 >> 4,
            ];
            vbr_write_60bit_pairs::<3>(payload, &words);
        }
        2 => {
            // 256 kbps: 60 x 2-bit + 60 x 3-bit -> 5 words L + 5 words R = 10 words (75 bytes)
            let mut l_words = [0u64; 5];
            let mut r_words = [0u64; 5];
            let mut acc_l0 = 2u64 << 62;
            let mut acc_r0 = 2u64 << 62;
            step_l = ((step_l * 13) >> 4).max(VBR_MIN_STEP);
            step_r = ((step_r * 13) >> 4).max(VBR_MIN_STEP);
            for k in 1..30 {
                // SAFETY: `k < 30`, `pcm_stereo` has 240 elements.
                let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                let cl = vbr_enc_step_w2(sl, &mut prev_l, &mut step_l);
                let cr = vbr_enc_step_w2(sr, &mut prev_r, &mut step_r);
                acc_l0 = (acc_l0 >> 2) | (cl << 62);
                acc_r0 = (acc_r0 >> 2) | (cr << 62);
            }
            l_words[0] = acc_l0 >> 4;
            r_words[0] = acc_r0 >> 4;

            let mut acc_l1 = 0u64;
            let mut acc_r1 = 0u64;
            for k in 30..60 {
                // SAFETY: `k < 60`, `pcm_stereo` has 240 elements.
                let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                let cl = vbr_enc_step_w2(sl, &mut prev_l, &mut step_l);
                let cr = vbr_enc_step_w2(sr, &mut prev_r, &mut step_r);
                acc_l1 = (acc_l1 >> 2) | (cl << 62);
                acc_r1 = (acc_r1 >> 2) | (cr << 62);
            }
            l_words[1] = acc_l1 >> 4;
            r_words[1] = acc_r1 >> 4;

            for w_idx in 0..3 {
                let start = 60 + w_idx * 20;
                let mut acc_l = 0u64;
                let mut acc_r = 0u64;
                for k in start..start + 20 {
                    // SAFETY: `k < 120`, `pcm_stereo` has 240 elements.
                    let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                    let cl = vbr_enc_step_w3(sl, &mut prev_l, &mut step_l);
                    let cr = vbr_enc_step_w3(sr, &mut prev_r, &mut step_r);
                    acc_l = (acc_l >> 3) | (cl << 61);
                    acc_r = (acc_r >> 3) | (cr << 61);
                }
                l_words[2 + w_idx] = acc_l >> 4;
                r_words[2 + w_idx] = acc_r >> 4;
            }
            let words = [
                l_words[0], l_words[1], l_words[2], l_words[3], l_words[4], r_words[0],
                r_words[1], r_words[2], r_words[3], r_words[4],
            ];
            vbr_write_60bit_pairs::<5>(payload, &words);
        }
        _ => {
            // 320 kbps: 120 x 3-bit -> 6 words L + 6 words R = 12 words (90 bytes)
            let mut words = [0u64; 12];
            let mut acc_l0 = 4u64 << 61;
            let mut acc_r0 = 4u64 << 61;
            step_l = ((step_l * 13) >> 4).max(VBR_MIN_STEP);
            step_r = ((step_r * 13) >> 4).max(VBR_MIN_STEP);
            for k in 1..20 {
                // SAFETY: `k < 20`, `pcm_stereo` has 240 elements.
                let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                let cl = vbr_enc_step_w3(sl, &mut prev_l, &mut step_l);
                let cr = vbr_enc_step_w3(sr, &mut prev_r, &mut step_r);
                acc_l0 = (acc_l0 >> 3) | (cl << 61);
                acc_r0 = (acc_r0 >> 3) | (cr << 61);
            }
            words[0] = acc_l0 >> 4;
            words[6] = acc_r0 >> 4;

            for w_idx in 1..6 {
                let start = w_idx * 20;
                let mut acc_l = 0u64;
                let mut acc_r = 0u64;
                for k in start..start + 20 {
                    // SAFETY: `k < 120`, `pcm_stereo` has 240 elements.
                    let (sl, sr) = unsafe { (*p.add(k * 2) as i32, *p.add(k * 2 + 1) as i32) };
                    let cl = vbr_enc_step_w3(sl, &mut prev_l, &mut step_l);
                    let cr = vbr_enc_step_w3(sr, &mut prev_r, &mut step_r);
                    acc_l = (acc_l >> 3) | (cl << 61);
                    acc_r = (acc_r >> 3) | (cr << 61);
                }
                words[w_idx] = acc_l >> 4;
                words[6 + w_idx] = acc_r >> 4;
            }
            vbr_write_60bit_pairs::<6>(payload, &words);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
unsafe fn vbr_prescan_early_slopes_avx512(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
) -> Option<(i32, i32)> {
    use std::arch::x86_64::*;

    unsafe {
        let p = pcm_stereo.as_ptr();
        let prev0 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.cast()));
        let curr0 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(2).cast()));
        let diff0 = _mm512_abs_epi32(_mm512_sub_epi32(curr0, prev0));

        let quiet_mask = _mm256_cmpgt_epi32_mask(
            _mm256_abs_epi32(_mm512_castsi512_si256(prev0)),
            _mm256_set1_epi32(SILENT_LEAD_IN_PEAK_LSB),
        );
        let active_mask = _mm512_cmpgt_epi32_mask(diff0, _mm512_set1_epi32(ONSET_SLOPE_THRESHOLD));
        let l_can_transient = (quiet_mask & 0x55) == 0 && (active_mask & 0x15) == 0;
        let r_can_transient = (quiet_mask & 0xAA) == 0 && (active_mask & 0x2A) == 0;
        if l_can_transient || r_can_transient {
            return None;
        }

        let prev1 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(16).cast()));
        let curr1 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(18).cast()));
        let diff1 = _mm512_abs_epi32(_mm512_sub_epi32(curr1, prev1));

        let prev2 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(32).cast()));
        let curr2 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(34).cast()));
        let diff2 = _mm512_abs_epi32(_mm512_sub_epi32(curr2, prev2));

        let prev3 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(46).cast()));
        let curr3 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(48).cast()));
        let diff3 = _mm512_abs_epi32(_mm512_sub_epi32(curr3, prev3));

        let dmax = _mm512_max_epi32(
            _mm512_max_epi32(diff0, diff1),
            _mm512_max_epi32(diff2, diff3),
        );
        let v256 = _mm256_max_epi32(
            _mm512_castsi512_si256(dmax),
            _mm512_extracti64x4_epi64(dmax, 1),
        );
        let v128 = _mm_max_epi32(
            _mm256_castsi256_si128(v256),
            _mm256_extracti128_si256(v256, 1),
        );
        let v64 = _mm_max_epi32(v128, _mm_srli_si128(v128, 8));
        Some((_mm_cvtsi128_si32(v64), _mm_extract_epi32(v64, 1)))
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn vbr_prescan_early_slopes_avx2(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
) -> Option<(i32, i32)> {
    use std::arch::x86_64::*;

    unsafe {
        let p = pcm_stereo.as_ptr();
        let prev0 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.cast()));
        let curr0 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(2).cast()));
        let diff0 = _mm256_abs_epi32(_mm256_sub_epi32(curr0, prev0));

        let quiet_mask = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(
            _mm256_abs_epi32(prev0),
            _mm256_set1_epi32(SILENT_LEAD_IN_PEAK_LSB),
        ))) as u32;
        let active_mask = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(
            diff0,
            _mm256_set1_epi32(ONSET_SLOPE_THRESHOLD),
        ))) as u32;
        let l_can_transient = (quiet_mask & 0x55) == 0 && (active_mask & 0x15) == 0;
        let r_can_transient = (quiet_mask & 0xAA) == 0 && (active_mask & 0x2A) == 0;
        if l_can_transient || r_can_transient {
            return None;
        }

        let mut dmax = diff0;
        for &off in &[8usize, 16, 24, 32, 40, 48, 54] {
            let prev = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(off).cast()));
            let curr = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(off + 2).cast()));
            let diff = _mm256_abs_epi32(_mm256_sub_epi32(curr, prev));
            dmax = _mm256_max_epi32(dmax, diff);
        }
        let v128 = _mm_max_epi32(
            _mm256_castsi256_si128(dmax),
            _mm256_extracti128_si256(dmax, 1),
        );
        let v64 = _mm_max_epi32(v128, _mm_srli_si128(v128, 8));
        Some((_mm_cvtsi128_si32(v64), _mm_extract_epi32(v64, 1)))
    }
}

/// Zero-unsafe portable early-slope prescan matching `vbr_prescan_early_slopes_avx2`/`avx512`.
/// Returns `None` if either channel has a silent 4-sample lead-in with no early onset
/// (so the caller falls back to the full late-transient onset encoder), otherwise
/// returns `Some((early_slope_l, early_slope_r))` over the first 32 frames.
#[inline]
fn vbr_prescan_early_slopes_scalar(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
) -> Option<(i32, i32)> {
    let mut l_quiet = true;
    let mut r_quiet = true;
    for k in 0..4 {
        l_quiet &= pcm_stereo[k * 2].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16;
        r_quiet &= pcm_stereo[k * 2 + 1].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16;
    }
    let mut early_slope_l = 0i32;
    let mut early_slope_r = 0i32;
    let mut l_early_active = false;
    let mut r_early_active = false;
    for k in 1..4 {
        let dl = (pcm_stereo[k * 2] as i32 - pcm_stereo[(k - 1) * 2] as i32).abs();
        let dr = (pcm_stereo[k * 2 + 1] as i32 - pcm_stereo[(k - 1) * 2 + 1] as i32).abs();
        early_slope_l = early_slope_l.max(dl);
        early_slope_r = early_slope_r.max(dr);
        l_early_active |= dl > ONSET_SLOPE_THRESHOLD;
        r_early_active |= dr > ONSET_SLOPE_THRESHOLD;
    }
    if (l_quiet && !l_early_active) || (r_quiet && !r_early_active) {
        return None;
    }
    for k in 4..SUBFRAME_FRAMES.min(32) {
        let dl = (pcm_stereo[k * 2] as i32 - pcm_stereo[(k - 1) * 2] as i32).abs();
        let dr = (pcm_stereo[k * 2 + 1] as i32 - pcm_stereo[(k - 1) * 2 + 1] as i32).abs();
        early_slope_l = early_slope_l.max(dl);
        early_slope_r = early_slope_r.max(dr);
    }
    Some((early_slope_l, early_slope_r))
}

/// Fast path for `encode_vbr_subframe_layout(..., block_layout == true)`.
fn encode_vbr_subframe_fast(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    bitrate_kbps: u16,
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    let idx = vbr_profile_index(bitrate_kbps);
    if idx == 0 {
        return encode_vbr_cvsd_fast(pcm_stereo, out);
    }

    let early_slopes: Option<(i32, i32)> = {
        #[cfg(target_arch = "x86_64")]
        {
            let f = cpu_feat_flags();
            if (f & CPU_FEAT_AVX512_F_BW_VL) != 0 {
                // SAFETY: Fixed-size array; gated by 1-to-1 AVX-512F+BW+VL detection.
                unsafe { vbr_prescan_early_slopes_avx512(pcm_stereo) }
            } else if (f & CPU_FEAT_AVX2) != 0 {
                // SAFETY: Fixed-size array; gated by 1-to-1 AVX2 detection.
                unsafe { vbr_prescan_early_slopes_avx2(pcm_stereo) }
            } else {
                vbr_prescan_early_slopes_scalar(pcm_stereo)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            vbr_prescan_early_slopes_scalar(pcm_stereo)
        }
    };

    let Some((early_slope_l, early_slope_r)) = early_slopes else {
        return encode_vbr_subframe_layout_scalar(pcm_stereo, bitrate_kbps, out, true);
    };

    let encoded_len = VBR_ENCODED_LENS[idx];
    let spec = VBR_LADDER[idx];
    out[0] = TAG_VBR_BFP;
    out[1] = if spec.widths.len() > 1 {
        idx as u8 | 0x80
    } else {
        idx as u8
    };

    let step_idx_l = vbr_initial_step_index(early_slope_l) & 0x07;
    let step_idx_r = vbr_initial_step_index(early_slope_r) & 0x07;
    out[2..4].copy_from_slice(&pcm_stereo[0].to_le_bytes());
    out[4] = step_idx_l;
    out[5..7].copy_from_slice(&pcm_stereo[1].to_le_bytes());
    out[7] = step_idx_r;

    encode_vbr_bfp_loop_gpr(
        pcm_stereo,
        idx,
        VBR_INIT_STEPS[step_idx_l as usize],
        VBR_INIT_STEPS[step_idx_r as usize],
        &mut out[8..encoded_len],
    );
    encoded_len
}

fn encode_vbr_subframe_layout(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    bitrate_kbps: u16,
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
    block_layout: bool,
) -> usize {
    if block_layout {
        return encode_vbr_subframe_fast(pcm_stereo, bitrate_kbps, out);
    }
    encode_vbr_subframe_layout_scalar(pcm_stereo, bitrate_kbps, out, false)
}

fn encode_vbr_subframe_layout_scalar(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    bitrate_kbps: u16,
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
    block_layout: bool,
) -> usize {
    let idx = vbr_profile_index(bitrate_kbps);
    let spec = VBR_LADDER[idx];
    let encoded_len = vbr_encoded_len(bitrate_kbps);

    // Single-width rungs have nothing to make uniform, so they always carry
    // the plain profile index.  Mixed-width rungs set bit 7 to advertise the
    // block-uniform layout; old decoders then see an out-of-range profile
    // index (0x81/0x82) and reject the frame instead of mis-decoding it with
    // alternating widths.
    let block_layout = block_layout && spec.widths.len() > 1;

    out[0] = TAG_VBR_BFP;
    out[1] = if block_layout {
        idx as u8 | 0x80
    } else {
        idx as u8
    };

    if spec.block_len == 0 {
        // ---- 1-bit CVSD with exact per-channel i16 sample-0 seed ----
        //
        // Resetting the predictor to zero every 2.5 ms produced a 400 Hz
        // waveform chopper: a -6 dBFS waveform needed ~25 samples to slew
        // back from zero. The seed is only 4 bytes and makes sample 0 exact.
        let seed_l = pcm_stereo[0].to_le_bytes();
        let seed_r = pcm_stereo[1].to_le_bytes();
        out[2] = seed_l[0];
        out[3] = seed_l[1];
        out[4] = seed_r[0];
        out[5] = seed_r[1];
        let payload_start = 2 + VBR_CVSD_SEED_BYTES;
        let mut bw = BitWriter::new(&mut out[payload_start..encoded_len]);

        for ch in 0..2 {
            let seed = pcm_stereo[ch] as i32;
            let mut prev1 = seed;
            let mut prev2 = seed;
            let mut cvsd = CvsdState::new();

            // Sample 0 is carried by the header; still emit 1 bit to keep step history synced.
            let bit0 = u8::from(seed >= prev1);
            let _ = cvsd.update_and_get_step(bit0);
            bw.write(bit0 as u32, 1);

            for i in 1..SUBFRAME_FRAMES {
                let s = pcm_stereo[i * 2 + ch] as i32;
                let delta = prev1 - prev2;
                let pred = prev1 + delta - (delta / 64);
                let bit = u8::from(s >= pred);
                let step = cvsd.update_and_get_step(bit);
                let dequant = if bit == 1 { step } else { -step };
                let recon = (pred + dequant).clamp(-32_768, 32_767);

                bw.write(bit as u32, 1);
                prev2 = prev1;
                prev1 = recon;
            }
        }
        bw.finish();
        return encoded_len;
    }

    // ---- Block-floating-point DPCM with exact 16-bit sample-0 seeds ----
    let blocks_per_channel = SUBFRAME_FRAMES.checked_div(spec.block_len).unwrap_or(0);
    let exponent_start = 2usize;
    let payload_start = exponent_start + VBR_BLOCK_HEADER_BYTES * 2 * blocks_per_channel;

    // Store the exact first sample plus an initial Jayant step index for each
    // block. The old 5-bit seed could be off by up to 1024 LSB, which was
    // audible as a 400 Hz buzz at every block boundary.
    for ch in 0..2 {
        for block in 0..blocks_per_channel {
            let first_idx = (block * spec.block_len) * 2 + ch;
            let first_s = pcm_stereo[first_idx];
            // Keep the legacy first-0.33 ms estimate separate so ordinary
            // frames stay byte-identical to the pre-nb17 encoder. The full
            // block maximum is only used once a late transient opts in.
            let mut early_slope = 0i32;
            let mut full_slope = 0i32;
            let mut first_active_k: Option<usize> = None;
            let mut prev = first_s as i32;
            for k in 1..spec.block_len {
                let s = pcm_stereo[(block * spec.block_len + k) * 2 + ch] as i32;
                let diff = (s - prev).abs();
                if first_active_k.is_none() && diff > ONSET_SLOPE_THRESHOLD {
                    first_active_k = Some(k);
                }
                if k < spec.block_len.min(32) {
                    early_slope = early_slope.max(diff);
                }
                full_slope = full_slope.max(diff);
                prev = s;
            }
            let hdr_off =
                exponent_start + (ch * blocks_per_channel + block) * VBR_BLOCK_HEADER_BYTES;
            let seed = first_s.to_le_bytes();
            out[hdr_off] = seed[0];
            out[hdr_off + 1] = seed[1];
            let lead_in_is_silent = first_active_k.is_some_and(|onset_k| {
                let block_start = block * spec.block_len;
                // Judge the lead-in per channel: a loud pre-roll in the other
                // ear must not stop this channel from seeding its transient.
                (block_start..block_start + onset_k).all(|i| {
                    pcm_stereo[i * 2 + ch].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16
                })
            });
            // Slot 0 is the legacy layout and also means "no late onset".
            // Round down so the seeded step arrives at or just before the
            // attack instead of crushing the first samples of the transient.
            let transient_onset =
                first_active_k.filter(|&k| k >= ONSET_MIN_LATE_SAMPLE && lead_in_is_silent);
            let onset_slot = transient_onset.map_or(0u8, |k| (k / 4).min(30) as u8);
            let seed_slope = if transient_onset.is_some() {
                full_slope
            } else {
                early_slope
            };
            let step_idx = vbr_initial_step_index(seed_slope) & 0x07;
            out[hdr_off + 2] = step_idx | (onset_slot << 3);
        }
    }

    let (hdr_slice, payload_slice) = out[..encoded_len].split_at_mut(payload_start);
    let mut bw = BitWriter::new(payload_slice);

    // Closed-loop adaptive DPCM quantization using reconstructed predictor + Jayant step.
    for ch in 0..2 {
        for block in 0..blocks_per_channel {
            let hdr_off =
                exponent_start + (ch * blocks_per_channel + block) * VBR_BLOCK_HEADER_BYTES;
            let mut prev1 =
                i16::from_le_bytes([hdr_slice[hdr_off], hdr_slice[hdr_off + 1]]) as i32;
            let hdr_byte = hdr_slice[hdr_off + 2];
            let target_step = VBR_INIT_STEPS[(hdr_byte & 0x07) as usize];
            let onset_k = ((hdr_byte >> 3) as usize) * 4;
            let mut step = if onset_k == 0 {
                target_step
            } else {
                VBR_MIN_STEP
            };
            let mut min_step = VBR_MIN_STEP;
            let mut prev_bit = 1u8;

            for k in 0..spec.block_len {
                if onset_k > 0 && k == onset_k {
                    step = target_step;
                    min_step = (target_step >> 1).max(VBR_MIN_STEP);
                }
                let i = block * spec.block_len + k;
                let width = vbr_width(&spec, block, k, block_layout);
                let s = pcm_stereo[i * 2 + ch] as i32;
                let residual = s - prev1;

                // Division-free bit-exact equivalent of `(residual.div_euclid(step) + half).clamp(0, (1 << width) - 1)`
                // for positive `step >= VBR_MIN_STEP` and `width` in {1, 2, 3}.
                let code = match width {
                    1 => u32::from(residual >= 0),
                    2 => {
                        if residual >= 0 {
                            2 + u32::from(residual >= step)
                        } else {
                            u32::from(residual >= -step)
                        }
                    }
                    3 => {
                        let s2 = step << 1;
                        if residual >= 0 {
                            if residual >= s2 {
                                6 + u32::from(residual >= s2 + step)
                            } else {
                                4 + u32::from(residual >= step)
                            }
                        } else if residual >= -s2 {
                            2 + u32::from(residual >= -step)
                        } else {
                            u32::from(residual >= -(s2 + step))
                        }
                    }
                    _ => {
                        let half = 1i32 << (width - 1);
                        (residual.div_euclid(step) + half).clamp(0, (1i32 << width) - 1) as u32
                    }
                };
                let dequant = ((2 * code as i32 + 1 - (1i32 << width)) * step) >> 1;

                bw.write(code, width);
                if k == 0 {
                    prev1 = s;
                } else {
                    prev1 = (prev1 + dequant).clamp(-32_768, 32_767);
                }
                step = adapt_vbr_step(step, code, width, &mut prev_bit, min_step);
                if onset_k > 0 && k >= onset_k && min_step > VBR_MIN_STEP {
                    min_step = (min_step - (min_step >> 4).max(1)).max(VBR_MIN_STEP);
                }
            }
        }
    }
    bw.finish();

    encoded_len
}

/// Decode a VBR compressed subframe (96 / 160 / 256 / 320 kbps targets).
///
/// Accepts both wire layouts: legacy payloads with a plain profile byte
/// (per-sample alternating widths) and current payloads whose profile byte
/// has bit 7 set (block-uniform first-half/second-half widths).  Returns
/// `false` for a foreign tag, an unknown profile, a layout flag that is
/// impossible for the profile, or a payload whose length does not exactly
/// match the profile (which also prevents a legacy ADPCM FEC frame from being
/// mistaken for a VBR frame).
/// Fast bit-exact 1-bit BFP VBR decode delta + step update (`min_step == VBR_MIN_STEP`).
#[inline(always)]
fn vbr_dec_dq_w1(code: u32, step: &mut i32, prev_bit: &mut u8) -> i16 {
    let st = *step;
    let b = code as u8;
    let dq = if code != 0 { st >> 1 } else { (-st) >> 1 };
    *step = if b == *prev_bit {
        ((st * 5) >> 2).min(8192)
    } else {
        ((st * 3) >> 2).max(VBR_MIN_STEP)
    };
    *prev_bit = b;
    dq as i16
}

/// Fast bit-exact 2-bit BFP VBR decode delta + step update (`min_step == VBR_MIN_STEP`).
#[inline(always)]
fn vbr_dec_dq_w2(code: u32, step: &mut i32) -> i16 {
    let st = *step;
    let dq = (((code as i32) * 2 - 3) * st) >> 1;
    *step = if code == 0 || code == 3 {
        ((st * 5) >> 2).min(8192)
    } else {
        ((st * 13) >> 4).max(VBR_MIN_STEP)
    };
    dq as i16
}

/// Fast bit-exact 3-bit BFP VBR decode delta + step update (`min_step == VBR_MIN_STEP`).
#[inline(always)]
fn vbr_dec_dq_w3(code: u32, step: &mut i32) -> i16 {
    let st = *step;
    let dq = (((code as i32) * 2 - 7) * st) >> 1;
    *step = if code <= 1 || code >= 6 {
        ((st * 5) >> 2).min(8192)
    } else if code == 2 || code == 5 {
        st
    } else {
        ((st * 13) >> 4).max(VBR_MIN_STEP)
    };
    dq as i16
}

/// Isolated 1-bit CVSD dual-channel interleaved AVX2 decoder (kept cold/out-of-line so it
/// does not perturb instruction/uop-cache layout for the 320 kbps hot path).
///
/// # Safety
/// Caller must ensure `is_x86_feature_detected!("avx2")` is true and `encoded.len() >= 36`.
#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
#[target_feature(enable = "avx2")]
unsafe fn decode_vbr_cvsd_to_f32_avx2(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    use std::arch::x86_64::*;

    // ---- 1-bit CVSD dual-channel interleaved decode with AVX2 i32->f32 ----
    let seed_l = i16::from_le_bytes([encoded[2], encoded[3]]) as i32;
    let seed_r = i16::from_le_bytes([encoded[4], encoded[5]]) as i32;
    let words = vbr_read_60bit_pairs::<2>(&encoded[6..36]);
    let mut wl = words[0];
    let mut wr = words[2];

    let mut prev1_l = seed_l;
    let mut prev2_l = seed_l;
    let mut prev1_r = seed_r;
    let mut prev2_r = seed_r;
    let mut cvsd_l = CvsdState::new();
    let mut cvsd_r = CvsdState::new();

    let _ = cvsd_l.update_and_get_step((wl & 1) as u8);
    let _ = cvsd_r.update_and_get_step((wr & 1) as u8);
    wl >>= 1;
    wr >>= 1;

    unsafe {
        let vinv = _mm_set1_ps(1.0f32 / 32_768.0);
        let out_ptr = out_f32.as_mut_ptr();

        let b1_l = (wl & 1) as u8;
        let b1_r = (wr & 1) as u8;
        wl >>= 1;
        wr >>= 1;
        let st1_l = cvsd_l.update_and_get_step(b1_l);
        let dl1 = prev1_l - prev2_l;
        let r1_l = clamp_i16_fast(
            prev1_l + dl1 - div_64_trunc_i32(dl1) + if b1_l != 0 { st1_l } else { -st1_l },
        );
        prev2_l = prev1_l;
        prev1_l = r1_l;

        let st1_r = cvsd_r.update_and_get_step(b1_r);
        let dr1 = prev1_r - prev2_r;
        let r1_r = clamp_i16_fast(
            prev1_r + dr1 - div_64_trunc_i32(dr1) + if b1_r != 0 { st1_r } else { -st1_r },
        );
        prev2_r = prev1_r;
        prev1_r = r1_r;

        let v01 = _mm_setr_epi32(seed_l, seed_r, r1_l, r1_r);
        _mm_storeu_ps(out_ptr, _mm_mul_ps(_mm_cvtepi32_ps(v01), vinv));

        for half in 0..2 {
            let (start_i, end_i) = if half == 0 {
                (2usize, 60usize)
            } else {
                wl = words[1];
                wr = words[3];
                (60usize, SUBFRAME_FRAMES)
            };
            let mut i = start_i;
            while i < end_i {
                let b0_l = (wl & 1) as u8;
                let b0_r = (wr & 1) as u8;
                wl >>= 1;
                wr >>= 1;
                let st0_l = cvsd_l.update_and_get_step(b0_l);
                let dl0 = prev1_l - prev2_l;
                let r0_l = clamp_i16_fast(
                    prev1_l + dl0 - div_64_trunc_i32(dl0)
                        + if b0_l != 0 { st0_l } else { -st0_l },
                );
                prev2_l = prev1_l;
                prev1_l = r0_l;

                let st0_r = cvsd_r.update_and_get_step(b0_r);
                let dr0 = prev1_r - prev2_r;
                let r0_r = clamp_i16_fast(
                    prev1_r + dr0 - div_64_trunc_i32(dr0)
                        + if b0_r != 0 { st0_r } else { -st0_r },
                );
                prev2_r = prev1_r;
                prev1_r = r0_r;

                let b1_l = (wl & 1) as u8;
                let b1_r = (wr & 1) as u8;
                wl >>= 1;
                wr >>= 1;
                let st1_l = cvsd_l.update_and_get_step(b1_l);
                let dl1 = prev1_l - prev2_l;
                let r1_l = clamp_i16_fast(
                    prev1_l + dl1 - div_64_trunc_i32(dl1)
                        + if b1_l != 0 { st1_l } else { -st1_l },
                );
                prev2_l = prev1_l;
                prev1_l = r1_l;

                let st1_r = cvsd_r.update_and_get_step(b1_r);
                let dr1 = prev1_r - prev2_r;
                let r1_r = clamp_i16_fast(
                    prev1_r + dr1 - div_64_trunc_i32(dr1)
                        + if b1_r != 0 { st1_r } else { -st1_r },
                );
                prev2_r = prev1_r;
                prev1_r = r1_r;

                let vp = _mm_setr_epi32(r0_l, r0_r, r1_l, r1_r);
                _mm_storeu_ps(out_ptr.add(i * 2), _mm_mul_ps(_mm_cvtepi32_ps(vp), vinv));
                i += 2;
            }
        }
    }
    true
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decode_vbr_subframe_to_f32_avx2(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    use std::arch::x86_64::*;

    if encoded.len() < 2 || encoded[0] != TAG_VBR_BFP {
        return false;
    }
    let raw_profile = encoded[1];
    let block_layout = raw_profile & 0x80 != 0;
    let idx = (raw_profile & 0x7F) as usize;
    if idx >= VBR_LADDER.len() {
        return false;
    }
    let spec = VBR_LADDER[idx];
    if block_layout && spec.block_len == 0 {
        return false;
    }
    if encoded.len() != vbr_encoded_len_for_profile(idx) {
        return false;
    }

    if spec.block_len == 0 {
        return unsafe { decode_vbr_cvsd_to_f32_avx2(encoded, out_f32) };
    }

    if spec.widths.len() > 1 && !block_layout {
        return decode_vbr_subframe_to_f32_scalar(encoded, out_f32);
    }

    let hdr_l = encoded[4];
    let hdr_r = encoded[7];
    if (hdr_l >> 3) != 0 || (hdr_r >> 3) != 0 {
        return decode_vbr_subframe_to_f32_scalar(encoded, out_f32);
    }

    let seed_l = i16::from_le_bytes([encoded[2], encoded[3]]);
    let seed_r = i16::from_le_bytes([encoded[5], encoded[6]]);
    let mut step_l = VBR_INIT_STEPS[(hdr_l & 0x07) as usize];
    let mut step_r = VBR_INIT_STEPS[(hdr_r & 0x07) as usize];

    // SAFETY: In all BFP profiles `step <= 8192`, so `|dequant| <= (7 * 8192) >> 1 = 28672 <= i16::MAX`.
    // Therefore `_mm_adds_epi16` (`vpaddsw`) is unconditionally 100% bit-exact with `i32::clamp(-32768, 32767)`.
    unsafe {
        let vinv256 = _mm256_set1_ps(1.0f32 / 32_768.0);
        let out_ptr = out_f32.as_mut_ptr();
        let mut vpred16 = _mm_cvtsi32_si128(
            (seed_l as u16 as u32 | ((seed_r as u16 as u32) << 16)) as i32,
        );

        macro_rules! step_pair_16 {
            ($dl:expr, $dr:expr) => {{
                let vd = _mm_cvtsi32_si128(
                    (($dl as u16 as u32) | (($dr as u16 as u32) << 16)) as i32,
                );
                vpred16 = _mm_adds_epi16(vpred16, vd);
                vpred16
            }};
        }

        macro_rules! store_quad_f32 {
            ($frame:expr, $p0:expr, $p1:expr, $p2:expr, $p3:expr) => {{
                let p01 = _mm_unpacklo_epi32($p0, $p1);
                let p23 = _mm_unpacklo_epi32($p2, $p3);
                let quad = _mm_unpacklo_epi64(p01, p23);
                let vf = _mm256_mul_ps(
                    _mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(quad)),
                    vinv256,
                );
                _mm256_storeu_ps(out_ptr.add(($frame) * 2), vf);
            }};
        }

        match idx {
            1 => {
                let words = vbr_read_60bit_pairs::<3>(&encoded[8..53]);
                let mut wl = words[0];
                let mut wr = words[3];
                let mut prev_bit_l = 1u8;
                let mut prev_bit_r = 1u8;

                let vp0 = vpred16;
                let _ = vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l);
                let _ = vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r);
                wl >>= 1;
                wr >>= 1;
                let vp1 = step_pair_16!(
                    vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                    vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                );
                wl >>= 1;
                wr >>= 1;
                let vp2 = step_pair_16!(
                    vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                    vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                );
                wl >>= 1;
                wr >>= 1;
                let vp3 = step_pair_16!(
                    vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                    vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                );
                wl >>= 1;
                wr >>= 1;
                store_quad_f32!(0, vp0, vp1, vp2, vp3);

                let mut frame = 4usize;
                while frame < 60 {
                    let vp0 = step_pair_16!(
                        vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                        vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                    );
                    wl >>= 1;
                    wr >>= 1;
                    let vp1 = step_pair_16!(
                        vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                        vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                    );
                    wl >>= 1;
                    wr >>= 1;
                    let vp2 = step_pair_16!(
                        vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                        vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                    );
                    wl >>= 1;
                    wr >>= 1;
                    let vp3 = step_pair_16!(
                        vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l),
                        vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r)
                    );
                    wl >>= 1;
                    wr >>= 1;
                    store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                    frame += 4;
                }

                wl = words[1];
                wr = words[4];
                while frame < 88 {
                    let vp0 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp1 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp2 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp3 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                    frame += 4;
                }
                wl |= words[2] << 4;
                wr |= words[5] << 4;
                while frame < SUBFRAME_FRAMES {
                    let vp0 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp1 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp2 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp3 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                    frame += 4;
                }
            }
            2 => {
                let words = vbr_read_60bit_pairs::<5>(&encoded[8..83]);
                let mut wl = words[0];
                let mut wr = words[5];

                let vp0 = vpred16;
                let _ = vbr_dec_dq_w2((wl & 3) as u32, &mut step_l);
                let _ = vbr_dec_dq_w2((wr & 3) as u32, &mut step_r);
                wl >>= 2;
                wr >>= 2;
                let vp1 = step_pair_16!(
                    vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                    vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                );
                wl >>= 2;
                wr >>= 2;
                let vp2 = step_pair_16!(
                    vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                    vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                );
                wl >>= 2;
                wr >>= 2;
                let vp3 = step_pair_16!(
                    vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                    vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                );
                wl >>= 2;
                wr >>= 2;
                store_quad_f32!(0, vp0, vp1, vp2, vp3);

                let mut frame = 4usize;
                while frame < 28 {
                    let vp0 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp1 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp2 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp3 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                    frame += 4;
                }
                wl |= words[1] << 4;
                wr |= words[6] << 4;
                while frame < 60 {
                    let vp0 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp1 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp2 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    let vp3 = step_pair_16!(
                        vbr_dec_dq_w2((wl & 3) as u32, &mut step_l),
                        vbr_dec_dq_w2((wr & 3) as u32, &mut step_r)
                    );
                    wl >>= 2;
                    wr >>= 2;
                    store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                    frame += 4;
                }

                for w_idx in 0..3 {
                    wl = words[2 + w_idx];
                    wr = words[7 + w_idx];
                    for _ in 0..5 {
                        let vp0 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        let vp1 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        let vp2 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        let vp3 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                        frame += 4;
                    }
                }
            }
            _ => {
                let words = vbr_read_60bit_pairs::<6>(&encoded[8..98]);
                let mut wl = words[0];
                let mut wr = words[6];

                let vp0 = vpred16;
                let _ = vbr_dec_dq_w3((wl & 7) as u32, &mut step_l);
                let _ = vbr_dec_dq_w3((wr & 7) as u32, &mut step_r);
                wl >>= 3;
                wr >>= 3;
                let vp1 = step_pair_16!(
                    vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                    vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                );
                wl >>= 3;
                wr >>= 3;
                let vp2 = step_pair_16!(
                    vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                    vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                );
                wl >>= 3;
                wr >>= 3;
                let vp3 = step_pair_16!(
                    vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                    vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                );
                wl >>= 3;
                wr >>= 3;
                store_quad_f32!(0, vp0, vp1, vp2, vp3);

                let mut frame = 4usize;
                for _ in 0..4 {
                    let vp0 = step_pair_16!(
                        vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                        vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                    );
                    wl >>= 3;
                    wr >>= 3;
                    let vp1 = step_pair_16!(
                        vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                        vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                    );
                    wl >>= 3;
                    wr >>= 3;
                    let vp2 = step_pair_16!(
                        vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                        vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                    );
                    wl >>= 3;
                    wr >>= 3;
                    let vp3 = step_pair_16!(
                        vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                        vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                    );
                    wl >>= 3;
                    wr >>= 3;
                    store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                    frame += 4;
                }

                for w_idx in 1..6 {
                    wl = words[w_idx];
                    wr = words[6 + w_idx];
                    for _ in 0..5 {
                        let vp0 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        let vp1 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        let vp2 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        let vp3 = step_pair_16!(
                            vbr_dec_dq_w3((wl & 7) as u32, &mut step_l),
                            vbr_dec_dq_w3((wr & 7) as u32, &mut step_r)
                        );
                        wl >>= 3;
                        wr >>= 3;
                        store_quad_f32!(frame, vp0, vp1, vp2, vp3);
                        frame += 4;
                    }
                }
            }
        }
    }
    true
}

/// Zero-unsafe portable dual-channel GPR VBR decoder using 60-bit word unpacking
/// and `vbr_dec_dq_w1/w2/w3` with `i16::saturating_add` (100% bit-exact with scalar & AVX2).
fn decode_vbr_subframe_to_f32_gpr(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    const INV_SCALE: f32 = 1.0 / 32_768.0;
    if encoded.len() < 2 || encoded[0] != TAG_VBR_BFP {
        return false;
    }
    let raw_profile = encoded[1];
    let block_layout = raw_profile & 0x80 != 0;
    let idx = (raw_profile & 0x7F) as usize;
    if idx >= VBR_LADDER.len() {
        return false;
    }
    let spec = VBR_LADDER[idx];
    if block_layout && spec.block_len == 0 {
        return false;
    }
    if encoded.len() != vbr_encoded_len_for_profile(idx) {
        return false;
    }

    if spec.block_len == 0 {
        // 1-bit CVSD dual-channel interleaved decode
        let seed_l = i16::from_le_bytes([encoded[2], encoded[3]]) as i32;
        let seed_r = i16::from_le_bytes([encoded[4], encoded[5]]) as i32;
        let words = vbr_read_60bit_pairs::<2>(&encoded[6..36]);
        let mut wl = words[0];
        let mut wr = words[2];

        let mut prev1_l = seed_l;
        let mut prev2_l = seed_l;
        let mut prev1_r = seed_r;
        let mut prev2_r = seed_r;
        let mut cvsd_l = CvsdState::new();
        let mut cvsd_r = CvsdState::new();

        let _ = cvsd_l.update_and_get_step((wl & 1) as u8);
        let _ = cvsd_r.update_and_get_step((wr & 1) as u8);
        wl >>= 1;
        wr >>= 1;
        out_f32[0] = (seed_l as f32) * INV_SCALE;
        out_f32[1] = (seed_r as f32) * INV_SCALE;

        for i in 1..SUBFRAME_FRAMES {
            if i == 60 {
                wl = words[1];
                wr = words[3];
            }
            let bl = (wl & 1) as u8;
            let br = (wr & 1) as u8;
            wl >>= 1;
            wr >>= 1;

            let stl = cvsd_l.update_and_get_step(bl);
            let dl = prev1_l - prev2_l;
            let rl = clamp_i16_fast(prev1_l + dl - (dl / 64) + if bl != 0 { stl } else { -stl });
            prev2_l = prev1_l;
            prev1_l = rl;

            let str_ = cvsd_r.update_and_get_step(br);
            let dr = prev1_r - prev2_r;
            let rr = clamp_i16_fast(prev1_r + dr - (dr / 64) + if br != 0 { str_ } else { -str_ });
            prev2_r = prev1_r;
            prev1_r = rr;

            out_f32[i * 2] = (rl as f32) * INV_SCALE;
            out_f32[i * 2 + 1] = (rr as f32) * INV_SCALE;
        }
        return true;
    }

    if spec.widths.len() > 1 && !block_layout {
        return decode_vbr_subframe_to_f32_scalar(encoded, out_f32);
    }

    let hdr_l = encoded[4];
    let hdr_r = encoded[7];
    if (hdr_l >> 3) != 0 || (hdr_r >> 3) != 0 {
        return decode_vbr_subframe_to_f32_scalar(encoded, out_f32);
    }

    let mut pred_l = i16::from_le_bytes([encoded[2], encoded[3]]);
    let mut pred_r = i16::from_le_bytes([encoded[5], encoded[6]]);
    let mut step_l = VBR_INIT_STEPS[(hdr_l & 0x07) as usize];
    let mut step_r = VBR_INIT_STEPS[(hdr_r & 0x07) as usize];

    out_f32[0] = (pred_l as f32) * INV_SCALE;
    out_f32[1] = (pred_r as f32) * INV_SCALE;

    match idx {
        1 => {
            let words = vbr_read_60bit_pairs::<3>(&encoded[8..53]);
            let mut wl = words[0];
            let mut wr = words[3];
            let mut prev_bit_l = 1u8;
            let mut prev_bit_r = 1u8;
            let _ = vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l);
            let _ = vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r);
            wl >>= 1;
            wr >>= 1;
            for frame in 1..60 {
                let dl = vbr_dec_dq_w1((wl & 1) as u32, &mut step_l, &mut prev_bit_l);
                let dr = vbr_dec_dq_w1((wr & 1) as u32, &mut step_r, &mut prev_bit_r);
                wl >>= 1;
                wr >>= 1;
                pred_l = pred_l.saturating_add(dl);
                pred_r = pred_r.saturating_add(dr);
                out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
            }
            wl = words[1];
            wr = words[4];
            for frame in 60..90 {
                let dl = vbr_dec_dq_w2((wl & 3) as u32, &mut step_l);
                let dr = vbr_dec_dq_w2((wr & 3) as u32, &mut step_r);
                wl >>= 2;
                wr >>= 2;
                pred_l = pred_l.saturating_add(dl);
                pred_r = pred_r.saturating_add(dr);
                out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
            }
            wl = words[2];
            wr = words[5];
            for frame in 90..SUBFRAME_FRAMES {
                let dl = vbr_dec_dq_w2((wl & 3) as u32, &mut step_l);
                let dr = vbr_dec_dq_w2((wr & 3) as u32, &mut step_r);
                wl >>= 2;
                wr >>= 2;
                pred_l = pred_l.saturating_add(dl);
                pred_r = pred_r.saturating_add(dr);
                out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
            }
        }
        2 => {
            let words = vbr_read_60bit_pairs::<5>(&encoded[8..83]);
            let mut wl = words[0];
            let mut wr = words[5];
            let _ = vbr_dec_dq_w2((wl & 3) as u32, &mut step_l);
            let _ = vbr_dec_dq_w2((wr & 3) as u32, &mut step_r);
            wl >>= 2;
            wr >>= 2;
            for frame in 1..30 {
                let dl = vbr_dec_dq_w2((wl & 3) as u32, &mut step_l);
                let dr = vbr_dec_dq_w2((wr & 3) as u32, &mut step_r);
                wl >>= 2;
                wr >>= 2;
                pred_l = pred_l.saturating_add(dl);
                pred_r = pred_r.saturating_add(dr);
                out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
            }
            wl = words[1];
            wr = words[6];
            for frame in 30..60 {
                let dl = vbr_dec_dq_w2((wl & 3) as u32, &mut step_l);
                let dr = vbr_dec_dq_w2((wr & 3) as u32, &mut step_r);
                wl >>= 2;
                wr >>= 2;
                pred_l = pred_l.saturating_add(dl);
                pred_r = pred_r.saturating_add(dr);
                out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
            }
            for w_idx in 0..3 {
                wl = words[2 + w_idx];
                wr = words[7 + w_idx];
                let base = 60 + w_idx * 20;
                for j in 0..20 {
                    let dl = vbr_dec_dq_w3((wl & 7) as u32, &mut step_l);
                    let dr = vbr_dec_dq_w3((wr & 7) as u32, &mut step_r);
                    wl >>= 3;
                    wr >>= 3;
                    pred_l = pred_l.saturating_add(dl);
                    pred_r = pred_r.saturating_add(dr);
                    let frame = base + j;
                    out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                    out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
                }
            }
        }
        _ => {
            let words = vbr_read_60bit_pairs::<6>(&encoded[8..98]);
            let mut wl = words[0];
            let mut wr = words[6];
            let _ = vbr_dec_dq_w3((wl & 7) as u32, &mut step_l);
            let _ = vbr_dec_dq_w3((wr & 7) as u32, &mut step_r);
            wl >>= 3;
            wr >>= 3;
            for frame in 1..20 {
                let dl = vbr_dec_dq_w3((wl & 7) as u32, &mut step_l);
                let dr = vbr_dec_dq_w3((wr & 7) as u32, &mut step_r);
                wl >>= 3;
                wr >>= 3;
                pred_l = pred_l.saturating_add(dl);
                pred_r = pred_r.saturating_add(dr);
                out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
            }
            for w_idx in 1..6 {
                wl = words[w_idx];
                wr = words[6 + w_idx];
                let base = w_idx * 20;
                for j in 0..20 {
                    let dl = vbr_dec_dq_w3((wl & 7) as u32, &mut step_l);
                    let dr = vbr_dec_dq_w3((wr & 7) as u32, &mut step_r);
                    wl >>= 3;
                    wr >>= 3;
                    pred_l = pred_l.saturating_add(dl);
                    pred_r = pred_r.saturating_add(dr);
                    let frame = base + j;
                    out_f32[frame * 2] = (pred_l as f32) * INV_SCALE;
                    out_f32[frame * 2 + 1] = (pred_r as f32) * INV_SCALE;
                }
            }
        }
    }
    true
}

pub fn decode_vbr_subframe_to_f32(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if (cpu_feat_flags() & CPU_FEAT_AVX2) != 0 {
            // SAFETY: Validated length and profile inside callee; gated by 1-to-1 AVX2 detection.
            return unsafe { decode_vbr_subframe_to_f32_avx2(encoded, out_f32) };
        }
    }
    decode_vbr_subframe_to_f32_gpr(encoded, out_f32)
}

fn decode_vbr_subframe_to_f32_scalar(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if encoded.len() < 2 || encoded[0] != TAG_VBR_BFP {
        return false;
    }
    // Bit 7 is the block-layout flag.  Legacy payloads (flag clear) keep the
    // original per-sample alternation and must decode exactly as before.
    // Payloads from this encoder set the flag and use block-uniform widths.
    // Old decoders treat 0x81/0x82 as out-of-range profile indices, so mixed
    // versions fail cleanly instead of decoding with the wrong widths.
    let raw_profile = encoded[1];
    let block_layout = raw_profile & 0x80 != 0;
    let idx = (raw_profile & 0x7F) as usize;
    if idx >= VBR_LADDER.len() {
        return false;
    }
    let spec = VBR_LADDER[idx];
    if block_layout && spec.block_len == 0 {
        return false;
    }
    if encoded.len() != vbr_encoded_len_for_profile(idx) {
        return false;
    }

    if spec.block_len == 0 {
        // ---- 1-bit CVSD with exact per-channel i16 sample-0 seed ----
        if encoded.len() < 2 + VBR_CVSD_SEED_BYTES {
            return false;
        }
        let seed_l = i16::from_le_bytes([encoded[2], encoded[3]]) as i32;
        let seed_r = i16::from_le_bytes([encoded[4], encoded[5]]) as i32;
        let mut br = BitReader::new(&encoded[2 + VBR_CVSD_SEED_BYTES..]);

        for ch in 0..2 {
            let seed = if ch == 0 { seed_l } else { seed_r };
            let mut prev1 = seed;
            let mut prev2 = seed;
            let mut cvsd = CvsdState::new();

            let Some(bit0) = br.read(1) else {
                return false;
            };
            let _ = cvsd.update_and_get_step(bit0 as u8);
            out_f32[ch] = (seed as f32) * (1.0 / 32_768.0);

            for i in 1..SUBFRAME_FRAMES {
                let Some(bit) = br.read(1) else {
                    return false;
                };
                let step = cvsd.update_and_get_step(bit as u8);
                let dequant = if bit == 1 { step } else { -step };
                let delta = prev1 - prev2;
                let pred = prev1 + delta - (delta / 64);
                let recon = (pred + dequant).clamp(-32_768, 32_767);

                out_f32[i * 2 + ch] = (recon as f32) * (1.0 / 32_768.0);
                prev2 = prev1;
                prev1 = recon;
            }
        }
        return true;
    }

    let blocks_per_channel = SUBFRAME_FRAMES.checked_div(spec.block_len).unwrap_or(0);
    let exponent_start = 2usize;
    let payload_start = exponent_start + VBR_BLOCK_HEADER_BYTES * 2 * blocks_per_channel;
    let mut br = BitReader::new(&encoded[payload_start..]);

    for ch in 0..2 {
        for block in 0..blocks_per_channel {
            let hdr_off =
                exponent_start + (ch * blocks_per_channel + block) * VBR_BLOCK_HEADER_BYTES;
            let mut prev1 = i16::from_le_bytes([encoded[hdr_off], encoded[hdr_off + 1]]) as i32;
            let hdr_byte = encoded[hdr_off + 2];
            let target_step = VBR_INIT_STEPS[(hdr_byte & 0x07) as usize];
            let onset_k = ((hdr_byte >> 3) as usize) * 4;
            let mut step = if onset_k == 0 {
                target_step
            } else {
                VBR_MIN_STEP
            };
            // Slot 0 is the legacy layout. Keep the old floor so payloads
            // produced before the onset extension decode bit-exactly.
            let mut min_step = VBR_MIN_STEP;
            let mut prev_bit = 1u8;

            for k in 0..spec.block_len {
                if onset_k > 0 && k == onset_k {
                    step = target_step;
                    min_step = (target_step >> 1).max(VBR_MIN_STEP);
                }
                let i = block * spec.block_len + k;
                let width = vbr_width(&spec, block, k, block_layout);
                let Some(code) = br.read(width) else {
                    return false;
                };
                let dequant = ((2 * code as i32 + 1 - (1i32 << width)) * step) >> 1;

                if k == 0 {
                    // `prev1` already holds the exact seed from the block
                    // header. Consume the code only to keep the Jayant step
                    // history in sync with the encoder.
                    out_f32[i * 2 + ch] = (prev1 as f32) * (1.0 / 32_768.0);
                } else {
                    let recon = (prev1 + dequant).clamp(-32_768, 32_767);
                    out_f32[i * 2 + ch] = (recon as f32) * (1.0 / 32_768.0);
                    prev1 = recon;
                }
                step = adapt_vbr_step(step, code, width, &mut prev_bit, min_step);
                if onset_k > 0 && k >= onset_k && min_step > VBR_MIN_STEP {
                    // Decay transient step floor back to VBR_MIN_STEP (~16-sample
                    // time constant) so quiet tails after a sharp attack do not
                    // stay noisy for the remainder of the 2.5 ms subframe.
                    min_step = (min_step - (min_step >> 4).max(1)).max(VBR_MIN_STEP);
                }
            }
        }
    }

    true
}

/// Encode true 24-bit stereo audio (f32 -> signed 24-bit PCM) with 0.0 ms
/// lookahead and bit-exact reconstruction of the quantized 24-bit samples.
///
/// Layout: `[TAG_LPC_PCM24][upper-16-bit lossless subframe][240 x exact LSB]`.
/// The upper plane reuses the zero-lookahead LPC packer (including its raw
/// fallback for incompressible blocks); the lower byte plane is stored
/// verbatim, so the codec remains exactly reversible at 24-bit resolution.
///
/// When every LSB is zero — the common case for native 16-bit sources
/// shifted into the 24-bit domain — the inner tagged 16-bit frame is emitted
/// alone. The 24-bit decoder rejects its tag and the client's 16-bit
/// fallback reconstructs the identical samples, while the packet stays
/// small enough to avoid needless per-subframe MTU splitting.
/// Bulk-encode little-endian `i16` samples into `dst` (`dst.len() >= pcm.len() * 2`).
/// Uses a single `copy_from_slice` on little-endian targets and `chunks_exact_mut(2)` on big-endian.
#[inline]
fn encode_raw_pcm16_bytes(pcm: &[i16], dst: &mut [u8]) {
    let byte_len = pcm.len() * 2;
    debug_assert!(dst.len() >= byte_len);
    #[cfg(target_endian = "little")]
    {
        // SAFETY: `i16` has no padding bits, `u8` has alignment 1, and on little-endian
        // targets the in-memory layout of `&[i16]` is bit-identical to consecutive `to_le_bytes()`.
        let src_bytes = unsafe { core::slice::from_raw_parts(pcm.as_ptr() as *const u8, byte_len) };
        dst[..byte_len].copy_from_slice(src_bytes);
    }
    #[cfg(not(target_endian = "little"))]
    {
        for (chunk, &sample) in dst[..byte_len].as_chunks_mut::<2>().0.iter_mut().zip(pcm.iter()) {
            *chunk = sample.to_le_bytes();
        }
    }
}

/// Bulk-decode little-endian `i16` samples from `src` (`src.len() >= dst.len() * 2`).
/// Uses a single `copy_from_slice` on little-endian targets and `chunks_exact(2)` on big-endian.
#[inline]
fn decode_raw_pcm16_bytes(src: &[u8], dst: &mut [i16]) {
    let byte_len = dst.len() * 2;
    debug_assert!(src.len() >= byte_len);
    #[cfg(target_endian = "little")]
    {
        // SAFETY: `i16` accepts every bit pattern with no padding, `u8` has alignment 1,
        // and on little-endian targets copying raw bytes directly into `dst` is bit-identical
        // to `i16::from_le_bytes` for every element.
        let dst_bytes =
            unsafe { core::slice::from_raw_parts_mut(dst.as_mut_ptr() as *mut u8, byte_len) };
        dst_bytes.copy_from_slice(&src[..byte_len]);
    }
    #[cfg(not(target_endian = "little"))]
    {
        for (sample, chunk) in dst.iter_mut().zip(src[..byte_len].as_chunks::<2>().0) {
            *sample = i16::from_le_bytes(*chunk);
        }
    }
}

#[cold]
#[inline(never)]
fn write_raw_pcm16_fallback(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    out[0] = TAG_RAW_PCM16;
    encode_raw_pcm16_bytes(pcm_stereo, &mut out[1..MAX_LOSSLESS_SUBFRAME_BYTES]);
    MAX_LOSSLESS_SUBFRAME_BYTES
}

pub fn encode_lossless_pcm24_subframe(
    pcm_f32: &[f32; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_PCM24_BYTES],
) -> usize {
    let mut upper16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    let mut lower8 = [0u8; SUBFRAME_STEREO_SAMPLES];
    let mut lsb_or = 0u8;

    for ((&sample, hi), lo) in pcm_f32
        .iter()
        .zip(upper16.iter_mut())
        .zip(lower8.iter_mut())
    {
        // Full-scale +1.0 maps to 8388607 and -1.0 to -8388608, matching the
        // 24-bit two's-complement range. 24-bit integers are exactly
        // representable in f32, so the f32 -> i32 -> f32 round trip is stable.
        let s24 = (sample.clamp(-1.0, 1.0) * 8_388_608.0)
            .round()
            .clamp(-8_388_608.0, 8_388_607.0) as i32;
        *hi = (s24 >> 8) as i16;
        let lsb = (s24 & 0xFF) as u8;
        *lo = lsb;
        lsb_or |= lsb;
    }

    // Native 16-bit sources leave the entire LSB plane at zero. Carrying
    // 240 zero bytes would inflate every subframe and force the host to
    // split an otherwise tiny bundle across datagrams, so emit the inner
    // 16-bit frame directly into `out[..MAX_LOSSLESS_SUBFRAME_BYTES]` without
    // an intermediate stack copy.
    if lsb_or == 0 {
        let dst16: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
            (&mut out[..MAX_LOSSLESS_SUBFRAME_BYTES])
                .try_into()
                .expect("MAX_LOSSLESS_PCM24_BYTES >= MAX_LOSSLESS_SUBFRAME_BYTES");
        return encode_lossless_subframe(&upper16, dst16);
    }

    out[0] = TAG_LPC_PCM24;
    let dst16: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
        (&mut out[1..1 + MAX_LOSSLESS_SUBFRAME_BYTES])
            .try_into()
            .expect("MAX_LOSSLESS_PCM24_BYTES >= 1 + MAX_LOSSLESS_SUBFRAME_BYTES");
    let len16 = encode_lossless_subframe(&upper16, dst16);
    out[1 + len16..1 + len16 + SUBFRAME_STEREO_SAMPLES].copy_from_slice(&lower8);
    1 + len16 + SUBFRAME_STEREO_SAMPLES
}

/// Decode a true 24-bit lossless subframe directly into normalized f32 stereo
/// samples. Returns `false` for a foreign tag or a truncated/malformed payload.
pub fn decode_lossless_pcm24_to_f32(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if encoded.len() <= 1 + SUBFRAME_STEREO_SAMPLES || encoded[0] != TAG_LPC_PCM24 {
        return false;
    }
    let len16 = encoded.len() - 1 - SUBFRAME_STEREO_SAMPLES;
    let mut upper16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    if decode_lossless_subframe(&encoded[1..1 + len16], &mut upper16).is_err() {
        return false;
    }
    let Ok(lower8) = <&[u8; SUBFRAME_STEREO_SAMPLES]>::try_from(&encoded[1 + len16..]) else {
        return false;
    };
    const INV_SCALE_24: f32 = 1.0 / 8_388_608.0;
    for ((dst, &hi), &lo) in out_f32
        .iter_mut()
        .zip(upper16.iter())
        .zip(lower8.iter())
    {
        let s24 = ((hi as i32) << 8) | (lo as i32);
        *dst = (s24 as f32) * INV_SCALE_24;
    }
    true
}

#[inline(always)]
fn zigzag_encode(val: i32) -> u32 {
    ((val << 1) ^ (val >> 31)) as u32
}

#[inline(always)]
fn zigzag_decode(zz: u32) -> i32 {
    ((zz >> 1) as i32) ^ -((zz & 1) as i32)
}

#[inline(always)]
fn encode_channel_lpc_zz_scalar(
    samples: &[i32; SUBFRAME_FRAMES],
    order: u8,
    out_zz: &mut [u32; SUBFRAME_FRAMES],
) {
    match order {
        0 => {
            for i in 0..SUBFRAME_FRAMES {
                out_zz[i] = zigzag_encode(samples[i]);
            }
        }
        1 => {
            // Peel i = 0 so 1..SUBFRAME_FRAMES is completely branchless.
            out_zz[0] = zigzag_encode(samples[0]);
            let mut prev = samples[0];
            for i in 1..SUBFRAME_FRAMES {
                let cur = samples[i];
                out_zz[i] = zigzag_encode(cur - prev);
                prev = cur;
            }
        }
        _ => {
            // Peel i = 0, 1 so 2..SUBFRAME_FRAMES is completely branchless.
            let x0 = samples[0];
            let x1 = samples[1];
            out_zz[0] = zigzag_encode(x0);
            out_zz[1] = zigzag_encode(x1 - x0);
            let mut prev2 = x0;
            let mut prev1 = x1;
            for i in 2..SUBFRAME_FRAMES {
                let cur = samples[i];
                let pred = (prev1 << 1) - prev2;
                out_zz[i] = zigzag_encode(cur - pred);
                prev2 = prev1;
                prev1 = cur;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn hsum_epi32_avx2(v: core::arch::x86_64::__m256i) -> u32 {
    use core::arch::x86_64::*;
    let lo = _mm256_castsi256_si128(v);
    let hi = _mm256_extracti128_si256(v, 1);
    let sum4 = _mm_add_epi32(lo, hi);
    let sum2 = _mm_add_epi32(sum4, _mm_srli_si128(sum4, 8));
    let sum1 = _mm_add_epi32(sum2, _mm_srli_si128(sum2, 4));
    _mm_cvtsi128_si32(sum1) as u32
}

#[inline(always)]
fn mid_side_and_orders_scalar(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    mid_buf: &mut [i32; SUBFRAME_FRAMES],
    side_buf: &mut [i32; SUBFRAME_FRAMES],
) -> (u8, u8) {
    let s0 = (pcm_stereo[0] as i32) - (pcm_stereo[1] as i32);
    let m0 = (pcm_stereo[1] as i32) + (s0 >> 1);
    mid_buf[0] = m0;
    side_buf[0] = s0;

    let s1 = (pcm_stereo[2] as i32) - (pcm_stereo[3] as i32);
    let m1 = (pcm_stereo[3] as i32) + (s1 >> 1);
    mid_buf[1] = m1;
    side_buf[1] = s1;

    let mut m_d1_prev = m1 - m0;
    let mut s_d1_prev = s1 - s0;
    let mut m_prev = m1;
    let mut s_prev = s1;

    let mut m_e0: u32 = m0.unsigned_abs() + m1.unsigned_abs();
    let mut m_e1: u32 = m0.unsigned_abs() + m_d1_prev.unsigned_abs();
    let mut m_e2: u32 = m_e1;

    let mut s_e0: u32 = s0.unsigned_abs() + s1.unsigned_abs();
    let mut s_e1: u32 = s0.unsigned_abs() + s_d1_prev.unsigned_abs();
    let mut s_e2: u32 = s_e1;

    for i in 2..SUBFRAME_FRAMES {
        let l = pcm_stereo[i * 2] as i32;
        let r = pcm_stereo[i * 2 + 1] as i32;

        let side = l - r;
        let mid = r + (side >> 1);
        mid_buf[i] = mid;
        side_buf[i] = side;

        let m_d1 = mid - m_prev;
        let m_d2 = m_d1 - m_d1_prev;
        m_e0 += mid.unsigned_abs();
        m_e1 += m_d1.unsigned_abs();
        m_e2 += m_d2.unsigned_abs();
        m_prev = mid;
        m_d1_prev = m_d1;

        let s_d1 = side - s_prev;
        let s_d2 = s_d1 - s_d1_prev;
        s_e0 += side.unsigned_abs();
        s_e1 += s_d1.unsigned_abs();
        s_e2 += s_d2.unsigned_abs();
        s_prev = side;
        s_d1_prev = s_d1;
    }

    let m_order: u8 = if m_e2 <= m_e1 && m_e2 <= m_e0 {
        2
    } else if m_e1 <= m_e0 {
        1
    } else {
        0
    };
    let s_order: u8 = if s_e2 <= s_e1 && s_e2 <= s_e0 {
        2
    } else if s_e1 <= s_e0 {
        1
    } else {
        0
    };
    (m_order, s_order)
}

/// Pack 8 zigzag residuals of width `1..=16` bits into `out[cursor..cursor + bit_width]`
/// using pure 64-bit register ops (no `u128` variable shifts).
#[inline(always)]
fn pack_block8_u64(block: &[u32; 8], bit_width: u8, out: &mut [u8], cursor: usize) {
    let bw = bit_width as u32;
    let block_bytes = bit_width as usize;
    if bit_width <= 8 {
        let w = (block[0] as u64)
            | ((block[1] as u64) << bw)
            | ((block[2] as u64) << (bw * 2))
            | ((block[3] as u64) << (bw * 3))
            | ((block[4] as u64) << (bw * 4))
            | ((block[5] as u64) << (bw * 5))
            | ((block[6] as u64) << (bw * 6))
            | ((block[7] as u64) << (bw * 7));
        let bytes = w.to_le_bytes();
        if cursor + 8 <= out.len() {
            out[cursor..cursor + 8].copy_from_slice(&bytes);
        } else {
            out[cursor..cursor + block_bytes].copy_from_slice(&bytes[..block_bytes]);
        }
    } else {
        let lo4 = (block[0] as u64)
            | ((block[1] as u64) << bw)
            | ((block[2] as u64) << (bw * 2))
            | ((block[3] as u64) << (bw * 3));
        let hi4 = (block[4] as u64)
            | ((block[5] as u64) << bw)
            | ((block[6] as u64) << (bw * 2))
            | ((block[7] as u64) << (bw * 3));
        let s = bw * 4; // 36..=64
        let (w_lo, w_hi) = if s == 64 {
            (lo4, hi4)
        } else {
            (lo4 | (hi4 << s), hi4 >> (64 - s))
        };
        let lo_bytes = w_lo.to_le_bytes();
        let hi_bytes = w_hi.to_le_bytes();
        if cursor + 16 <= out.len() {
            out[cursor..cursor + 8].copy_from_slice(&lo_bytes);
            out[cursor + 8..cursor + 16].copy_from_slice(&hi_bytes);
        } else {
            out[cursor..cursor + 8].copy_from_slice(&lo_bytes);
            out[cursor + 8..cursor + block_bytes].copy_from_slice(&hi_bytes[..block_bytes - 8]);
        }
    }
}

/// Unpack 8 zigzag residuals of width `1..=16` bits from `encoded[cursor..cursor + bit_width]`
/// using pure 64-bit register ops (no `u128` variable shifts).
#[inline(always)]
fn unpack_block8_u64(encoded: &[u8], cursor: usize, bit_width: u8, block: &mut [u32; 8]) {
    let bw = bit_width as u32;
    let block_bytes = bit_width as usize;
    let mask = (1u64 << bw) - 1;
    let ptr = encoded.as_ptr();
    let len = encoded.len();
    if bit_width <= 8 {
        let w = if cursor + 8 <= len {
            // SAFETY: Bounds checked (`cursor + 8 <= encoded.len()`).
            u64::from_le(unsafe { (ptr.add(cursor) as *const u64).read_unaligned() })
        } else {
            let mut tmp = [0u8; 8];
            tmp[..block_bytes].copy_from_slice(&encoded[cursor..cursor + block_bytes]);
            u64::from_le_bytes(tmp)
        };
        let bw2 = bw << 1;
        let hi4 = w >> (bw << 2);
        block[0] = (w & mask) as u32;
        block[1] = ((w >> bw) & mask) as u32;
        block[2] = ((w >> bw2) & mask) as u32;
        block[3] = ((w >> (bw2 + bw)) & mask) as u32;
        block[4] = (hi4 & mask) as u32;
        block[5] = ((hi4 >> bw) & mask) as u32;
        block[6] = ((hi4 >> bw2) & mask) as u32;
        block[7] = ((hi4 >> (bw2 + bw)) & mask) as u32;
    } else {
        let (w_lo, w_hi) = if cursor + 16 <= len {
            // SAFETY: Bounds checked (`cursor + 16 <= encoded.len()`).
            unsafe {
                let lo = u64::from_le((ptr.add(cursor) as *const u64).read_unaligned());
                let hi = u64::from_le((ptr.add(cursor + 8) as *const u64).read_unaligned());
                (lo, hi)
            }
        } else {
            // SAFETY: Caller verified `cursor + block_bytes <= len` and `block_bytes >= 9`.
            let lo = u64::from_le(unsafe { (ptr.add(cursor) as *const u64).read_unaligned() });
            let mut tmp = [0u8; 8];
            tmp[..block_bytes - 8].copy_from_slice(&encoded[cursor + 8..cursor + block_bytes]);
            (lo, u64::from_le_bytes(tmp))
        };
        let bw2 = bw << 1;
        block[0] = (w_lo & mask) as u32;
        block[1] = ((w_lo >> bw) & mask) as u32;
        block[2] = ((w_lo >> bw2) & mask) as u32;
        block[3] = ((w_lo >> (bw2 + bw)) & mask) as u32;
        let s = bw << 2; // 36..=64
        let hi4 = if s == 64 {
            w_hi
        } else {
            (w_lo >> s) | (w_hi << (64 - s))
        };
        block[4] = (hi4 & mask) as u32;
        block[5] = ((hi4 >> bw) & mask) as u32;
        block[6] = ((hi4 >> bw2) & mask) as u32;
        block[7] = ((hi4 >> (bw2 + bw)) & mask) as u32;
    }
}

#[inline(always)]
fn decode_channel_lpc(
    zz: &[u32; SUBFRAME_FRAMES],
    order: u8,
    out: &mut [i32; SUBFRAME_FRAMES],
) {
    match order {
        0 => {
            for i in 0..SUBFRAME_FRAMES {
                out[i] = zigzag_decode(zz[i]);
            }
        }
        1 => {
            let x0 = zigzag_decode(zz[0]);
            out[0] = x0;
            let mut prev = x0;
            for i in 1..SUBFRAME_FRAMES {
                let cur = prev.wrapping_add(zigzag_decode(zz[i]));
                out[i] = cur;
                prev = cur;
            }
        }
        _ => {
            let x0 = zigzag_decode(zz[0]);
            let x1 = x0.wrapping_add(zigzag_decode(zz[1]));
            out[0] = x0;
            out[1] = x1;
            let mut prev2 = x0;
            let mut prev1 = x1;
            for i in 2..SUBFRAME_FRAMES {
                let pred = prev1.wrapping_shl(1).wrapping_sub(prev2);
                let cur = pred.wrapping_add(zigzag_decode(zz[i]));
                out[i] = cur;
                prev2 = prev1;
                prev1 = cur;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn encode_lossless_subframe_avx2(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    unsafe {
        use core::arch::x86_64::*;
        use std::mem::MaybeUninit;

        let mut mid_uninit = MaybeUninit::<[i32; SUBFRAME_FRAMES]>::uninit();
        let mut side_uninit = MaybeUninit::<[i32; SUBFRAME_FRAMES]>::uninit();
        let m_ptr = mid_uninit.as_mut_ptr() as *mut i32;
        let s_ptr = side_uninit.as_mut_ptr() as *mut i32;
        let p_ptr = pcm_stereo.as_ptr();

        // Pass 1 (fused): Deinterleave 8 stereo i16 frames -> Mid/Side i32 AND
        // accumulate exact L1 energies for orders 0, 1, 2 in registers using
        // permute2x128 + alignr (zero store-to-load forwarding stalls).
        let raw0 = _mm256_loadu_si256(p_ptr as *const __m256i);
        let l0 = _mm256_srai_epi32(_mm256_slli_epi32(raw0, 16), 16);
        let r0 = _mm256_srai_epi32(raw0, 16);
        let mut prev_s = _mm256_sub_epi32(l0, r0);
        let mut prev_m = _mm256_add_epi32(r0, _mm256_srai_epi32(prev_s, 1));
        _mm256_storeu_si256(m_ptr as *mut __m256i, prev_m);
        _mm256_storeu_si256(s_ptr as *mut __m256i, prev_s);

        let m0 = *m_ptr;
        let m1 = *m_ptr.add(1);
        let s0 = *s_ptr;
        let s1 = *s_ptr.add(1);
        let mut m_e0: u32 = m0.unsigned_abs() + m1.unsigned_abs();
        let mut m_e1: u32 = m0.unsigned_abs() + (m1 - m0).unsigned_abs();
        let mut m_e2: u32 = m_e1;
        let mut s_e0: u32 = s0.unsigned_abs() + s1.unsigned_abs();
        let mut s_e1: u32 = s0.unsigned_abs() + (s1 - s0).unsigned_abs();
        let mut s_e2: u32 = s_e1;
        for k in 2..8usize {
            let mc = *m_ptr.add(k);
            let mp1 = *m_ptr.add(k - 1);
            let mp2 = *m_ptr.add(k - 2);
            m_e0 += mc.unsigned_abs();
            m_e1 += (mc - mp1).unsigned_abs();
            m_e2 += (mc - ((mp1 << 1) - mp2)).unsigned_abs();

            let sc = *s_ptr.add(k);
            let sp1 = *s_ptr.add(k - 1);
            let sp2 = *s_ptr.add(k - 2);
            s_e0 += sc.unsigned_abs();
            s_e1 += (sc - sp1).unsigned_abs();
            s_e2 += (sc - ((sp1 << 1) - sp2)).unsigned_abs();
        }

        let mut vm0 = _mm256_setzero_si256();
        let mut vm1 = _mm256_setzero_si256();
        let mut vm2 = _mm256_setzero_si256();
        let mut vs0 = _mm256_setzero_si256();
        let mut vs1 = _mm256_setzero_si256();
        let mut vs2 = _mm256_setzero_si256();

        let mut i = 8usize;
        while i < SUBFRAME_FRAMES {
            let raw = _mm256_loadu_si256(p_ptr.add(i * 2) as *const __m256i);
            let l = _mm256_srai_epi32(_mm256_slli_epi32(raw, 16), 16);
            let r = _mm256_srai_epi32(raw, 16);
            let sc = _mm256_sub_epi32(l, r);
            let mc = _mm256_add_epi32(r, _mm256_srai_epi32(sc, 1));
            _mm256_storeu_si256(m_ptr.add(i) as *mut __m256i, mc);
            _mm256_storeu_si256(s_ptr.add(i) as *mut __m256i, sc);

            let m_bridge = _mm256_permute2x128_si256(prev_m, mc, 0x21);
            let mp1 = _mm256_alignr_epi8(mc, m_bridge, 12);
            let mp2 = _mm256_alignr_epi8(mc, m_bridge, 8);
            let md1 = _mm256_sub_epi32(mc, mp1);
            let md2 = _mm256_sub_epi32(mc, _mm256_sub_epi32(_mm256_slli_epi32(mp1, 1), mp2));
            vm0 = _mm256_add_epi32(vm0, _mm256_abs_epi32(mc));
            vm1 = _mm256_add_epi32(vm1, _mm256_abs_epi32(md1));
            vm2 = _mm256_add_epi32(vm2, _mm256_abs_epi32(md2));

            let s_bridge = _mm256_permute2x128_si256(prev_s, sc, 0x21);
            let sp1 = _mm256_alignr_epi8(sc, s_bridge, 12);
            let sp2 = _mm256_alignr_epi8(sc, s_bridge, 8);
            let sd1 = _mm256_sub_epi32(sc, sp1);
            let sd2 = _mm256_sub_epi32(sc, _mm256_sub_epi32(_mm256_slli_epi32(sp1, 1), sp2));
            vs0 = _mm256_add_epi32(vs0, _mm256_abs_epi32(sc));
            vs1 = _mm256_add_epi32(vs1, _mm256_abs_epi32(sd1));
            vs2 = _mm256_add_epi32(vs2, _mm256_abs_epi32(sd2));

            prev_m = mc;
            prev_s = sc;
            i += 8;
        }

        m_e0 += hsum_epi32_avx2(vm0);
        m_e1 += hsum_epi32_avx2(vm1);
        m_e2 += hsum_epi32_avx2(vm2);
        s_e0 += hsum_epi32_avx2(vs0);
        s_e1 += hsum_epi32_avx2(vs1);
        s_e2 += hsum_epi32_avx2(vs2);

        let m_order: u8 = if m_e2 <= m_e1 && m_e2 <= m_e0 {
            2
        } else if m_e1 <= m_e0 {
            1
        } else {
            0
        };
        let s_order: u8 = if s_e2 <= s_e1 && s_e2 <= s_e0 {
            2
        } else if s_e1 <= s_e0 {
            1
        } else {
            0
        };

        // Pass 2 (fused, zero store-to-load stalls): Compute 8-sample LPC+zigzag
        // in AVX2 registers, extract directly to 4 u64 GPRs for OR-reduction & packing.
        out[0] = TAG_LPC_ADAPTIVE;
        out[1] = m_order | (s_order << 2);
        let mut cursor = 17usize;
        let mut block_idx = 0usize;

        let mid_ref = mid_uninit.assume_init_ref();
        let side_ref = side_uninit.assume_init_ref();

        #[inline(always)]
        fn pack_q4(
            q0: u64,
            q1: u64,
            q2: u64,
            q3: u64,
            out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
            cursor: &mut usize,
            block_idx: &mut usize,
        ) -> bool {
            let q_or = (q0 | q1) | (q2 | q3);
            let or_v = (q_or as u32) | ((q_or >> 32) as u32);
            let raw_bw = (32 - or_v.leading_zeros()) as u8;
            let bit_width = if raw_bw == 15 { 16 } else { raw_bw };
            let block_bytes = bit_width as usize;

            if bit_width > 16 || *cursor + block_bytes >= 480 {
                return false;
            }

            let nib = if bit_width == 16 { 15 } else { bit_width };
            let w_off = 2 + (*block_idx >> 1);
            if (*block_idx & 1) == 0 {
                out[w_off] = nib;
            } else {
                out[w_off] |= nib << 4;
            }
            *block_idx += 1;

            if bit_width > 0 {
                let bw = bit_width as u32;
                let b0 = q0 & 0xFFFF_FFFF;
                let b1 = q0 >> 32;
                let b2 = q1 & 0xFFFF_FFFF;
                let b3 = q1 >> 32;
                let b4 = q2 & 0xFFFF_FFFF;
                let b5 = q2 >> 32;
                let b6 = q3 & 0xFFFF_FFFF;
                let b7 = q3 >> 32;
                let c = *cursor;
                if bit_width <= 8 {
                    let w = b0
                        | (b1 << bw)
                        | (b2 << (bw * 2))
                        | (b3 << (bw * 3))
                        | (b4 << (bw * 4))
                        | (b5 << (bw * 5))
                        | (b6 << (bw * 6))
                        | (b7 << (bw * 7));
                    let bytes = w.to_le_bytes();
                    if c + 8 <= out.len() {
                        out[c..c + 8].copy_from_slice(&bytes);
                    } else {
                        out[c..c + block_bytes].copy_from_slice(&bytes[..block_bytes]);
                    }
                } else {
                    let lo4 = b0 | (b1 << bw) | (b2 << (bw * 2)) | (b3 << (bw * 3));
                    let hi4 = b4 | (b5 << bw) | (b6 << (bw * 2)) | (b7 << (bw * 3));
                    let s = bw * 4;
                    let (w_lo, w_hi) = if s == 64 {
                        (lo4, hi4)
                    } else {
                        (lo4 | (hi4 << s), hi4 >> (64 - s))
                    };
                    let lo_bytes = w_lo.to_le_bytes();
                    let hi_bytes = w_hi.to_le_bytes();
                    if c + 16 <= out.len() {
                        out[c..c + 8].copy_from_slice(&lo_bytes);
                        out[c + 8..c + 16].copy_from_slice(&hi_bytes);
                    } else {
                        out[c..c + 8].copy_from_slice(&lo_bytes);
                        out[c + 8..c + block_bytes].copy_from_slice(&hi_bytes[..block_bytes - 8]);
                    }
                }
                *cursor = c + block_bytes;
            }
            true
        }

        for (ch_samples, order) in [(mid_ref, m_order), (side_ref, s_order)] {
            let sp = ch_samples.as_ptr();
            let mut b = 0usize;
            match order {
                0 => {
                    while b < SUBFRAME_FRAMES {
                        let cur = _mm256_loadu_si256(sp.add(b) as *const __m256i);
                        let zz = _mm256_xor_si256(_mm256_slli_epi32(cur, 1), _mm256_srai_epi32(cur, 31));
                        let lo = _mm256_castsi256_si128(zz);
                        let hi = _mm256_extracti128_si256(zz, 1);
                        let q0 = _mm_cvtsi128_si64(lo) as u64;
                        let q1 = _mm_extract_epi64(lo, 1) as u64;
                        let q2 = _mm_cvtsi128_si64(hi) as u64;
                        let q3 = _mm_extract_epi64(hi, 1) as u64;
                        if !pack_q4(q0, q1, q2, q3, out, &mut cursor, &mut block_idx) {
                            return write_raw_pcm16_fallback(pcm_stereo, out);
                        }
                        b += 8;
                    }
                }
                1 => {
                    let x0 = *sp;
                    let q0 = (zigzag_encode(x0) as u64)
                        | ((zigzag_encode(*sp.add(1) - x0) as u64) << 32);
                    let q1 = (zigzag_encode(*sp.add(2) - *sp.add(1)) as u64)
                        | ((zigzag_encode(*sp.add(3) - *sp.add(2)) as u64) << 32);
                    let q2 = (zigzag_encode(*sp.add(4) - *sp.add(3)) as u64)
                        | ((zigzag_encode(*sp.add(5) - *sp.add(4)) as u64) << 32);
                    let q3 = (zigzag_encode(*sp.add(6) - *sp.add(5)) as u64)
                        | ((zigzag_encode(*sp.add(7) - *sp.add(6)) as u64) << 32);
                    if !pack_q4(q0, q1, q2, q3, out, &mut cursor, &mut block_idx) {
                        return write_raw_pcm16_fallback(pcm_stereo, out);
                    }
                    b = 8;
                    while b < SUBFRAME_FRAMES {
                        let cur = _mm256_loadu_si256(sp.add(b) as *const __m256i);
                        let p1 = _mm256_loadu_si256(sp.add(b - 1) as *const __m256i);
                        let diff = _mm256_sub_epi32(cur, p1);
                        let zz = _mm256_xor_si256(_mm256_slli_epi32(diff, 1), _mm256_srai_epi32(diff, 31));
                        let lo = _mm256_castsi256_si128(zz);
                        let hi = _mm256_extracti128_si256(zz, 1);
                        let q0 = _mm_cvtsi128_si64(lo) as u64;
                        let q1 = _mm_extract_epi64(lo, 1) as u64;
                        let q2 = _mm_cvtsi128_si64(hi) as u64;
                        let q3 = _mm_extract_epi64(hi, 1) as u64;
                        if !pack_q4(q0, q1, q2, q3, out, &mut cursor, &mut block_idx) {
                            return write_raw_pcm16_fallback(pcm_stereo, out);
                        }
                        b += 8;
                    }
                }
                _ => {
                    let x0 = *sp;
                    let x1 = *sp.add(1);
                    let x2 = *sp.add(2);
                    let x3 = *sp.add(3);
                    let x4 = *sp.add(4);
                    let x5 = *sp.add(5);
                    let x6 = *sp.add(6);
                    let x7 = *sp.add(7);
                    let q0 = (zigzag_encode(x0) as u64) | ((zigzag_encode(x1 - x0) as u64) << 32);
                    let q1 = (zigzag_encode(x2 - ((x1 << 1) - x0)) as u64)
                        | ((zigzag_encode(x3 - ((x2 << 1) - x1)) as u64) << 32);
                    let q2 = (zigzag_encode(x4 - ((x3 << 1) - x2)) as u64)
                        | ((zigzag_encode(x5 - ((x4 << 1) - x3)) as u64) << 32);
                    let q3 = (zigzag_encode(x6 - ((x5 << 1) - x4)) as u64)
                        | ((zigzag_encode(x7 - ((x6 << 1) - x5)) as u64) << 32);
                    if !pack_q4(q0, q1, q2, q3, out, &mut cursor, &mut block_idx) {
                        return write_raw_pcm16_fallback(pcm_stereo, out);
                    }
                    b = 8;
                    while b < SUBFRAME_FRAMES {
                        let cur = _mm256_loadu_si256(sp.add(b) as *const __m256i);
                        let p1 = _mm256_loadu_si256(sp.add(b - 1) as *const __m256i);
                        let p2 = _mm256_loadu_si256(sp.add(b - 2) as *const __m256i);
                        let pred = _mm256_sub_epi32(_mm256_slli_epi32(p1, 1), p2);
                        let diff = _mm256_sub_epi32(cur, pred);
                        let zz = _mm256_xor_si256(_mm256_slli_epi32(diff, 1), _mm256_srai_epi32(diff, 31));
                        let lo = _mm256_castsi256_si128(zz);
                        let hi = _mm256_extracti128_si256(zz, 1);
                        let q0 = _mm_cvtsi128_si64(lo) as u64;
                        let q1 = _mm_extract_epi64(lo, 1) as u64;
                        let q2 = _mm_cvtsi128_si64(hi) as u64;
                        let q3 = _mm_extract_epi64(hi, 1) as u64;
                        if !pack_q4(q0, q1, q2, q3, out, &mut cursor, &mut block_idx) {
                            return write_raw_pcm16_fallback(pcm_stereo, out);
                        }
                        b += 8;
                    }
                }
            }
        }

        cursor
    }
}

/// Encode 2.5ms (240 interleaved stereo i16 samples) with 0.0ms lookahead and
/// 100% bit-exact lossless reconstruction using adaptive 0/1/2-order LPC and
/// nibble-packed block bit-widths (`TAG_LPC_ADAPTIVE`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
#[inline]
unsafe fn hsum4_epi32_avx512(
    a: core::arch::x86_64::__m512i,
    b: core::arch::x86_64::__m512i,
    c: core::arch::x86_64::__m512i,
    d: core::arch::x86_64::__m512i,
) -> (u32, u32, u32, u32) {
    use core::arch::x86_64::*;
    let ya = _mm256_add_epi32(_mm512_castsi512_si256(a), _mm512_extracti64x4_epi64(a, 1));
    let yb = _mm256_add_epi32(_mm512_castsi512_si256(b), _mm512_extracti64x4_epi64(b, 1));
    let yc = _mm256_add_epi32(_mm512_castsi512_si256(c), _mm512_extracti64x4_epi64(c, 1));
    let yd = _mm256_add_epi32(_mm512_castsi512_si256(d), _mm512_extracti64x4_epi64(d, 1));
    let xa = _mm_add_epi32(_mm256_castsi256_si128(ya), _mm256_extracti128_si256(ya, 1));
    let xb = _mm_add_epi32(_mm256_castsi256_si128(yb), _mm256_extracti128_si256(yb, 1));
    let xc = _mm_add_epi32(_mm256_castsi256_si128(yc), _mm256_extracti128_si256(yc, 1));
    let xd = _mm_add_epi32(_mm256_castsi256_si128(yd), _mm256_extracti128_si256(yd, 1));
    let t0 = _mm_unpacklo_epi32(xa, xb);
    let t1 = _mm_unpackhi_epi32(xa, xb);
    let t2 = _mm_unpacklo_epi32(xc, xd);
    let t3 = _mm_unpackhi_epi32(xc, xd);
    let s0 = _mm_add_epi32(t0, t1);
    let s1 = _mm_add_epi32(t2, t3);
    let res = _mm_add_epi32(_mm_unpacklo_epi64(s0, s1), _mm_unpackhi_epi64(s0, s1));
    let q0 = _mm_cvtsi128_si64(res) as u64;
    let q1 = _mm_extract_epi64(res, 1) as u64;
    (q0 as u32, (q0 >> 32) as u32, q1 as u32, (q1 >> 32) as u32)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
#[inline]
unsafe fn hsum2_epi32_avx512(
    a: core::arch::x86_64::__m512i,
    b: core::arch::x86_64::__m512i,
) -> (u32, u32) {
    use core::arch::x86_64::*;
    let ya = _mm256_add_epi32(_mm512_castsi512_si256(a), _mm512_extracti64x4_epi64(a, 1));
    let yb = _mm256_add_epi32(_mm512_castsi512_si256(b), _mm512_extracti64x4_epi64(b, 1));
    let xa = _mm_add_epi32(_mm256_castsi256_si128(ya), _mm256_extracti128_si256(ya, 1));
    let xb = _mm_add_epi32(_mm256_castsi256_si128(yb), _mm256_extracti128_si256(yb, 1));
    let t0 = _mm_unpacklo_epi32(xa, xb);
    let t1 = _mm_unpackhi_epi32(xa, xb);
    let s0 = _mm_add_epi32(t0, t1);
    let res = _mm_add_epi32(s0, _mm_srli_si128(s0, 8));
    let q0 = _mm_cvtsi128_si64(res) as u64;
    (q0 as u32, (q0 >> 32) as u32)
}

#[cfg(target_arch = "x86_64")]
const PEXT_PDEP_MASK_U8: [u64; 9] = [
    0x0000_0000_0000_0000,
    0x0101_0101_0101_0101,
    0x0303_0303_0303_0303,
    0x0707_0707_0707_0707,
    0x0F0F_0F0F_0F0F_0F0F,
    0x1F1F_1F1F_1F1F_1F1F,
    0x3F3F_3F3F_3F3F_3F3F,
    0x7F7F_7F7F_7F7F_7F7F,
    0xFFFF_FFFF_FFFF_FFFF,
];

#[cfg(target_arch = "x86_64")]
const PEXT_PDEP_MASK_U16: [u64; 17] = [
    0x0000_0000_0000_0000,
    0x0001_0001_0001_0001,
    0x0003_0003_0003_0003,
    0x0007_0007_0007_0007,
    0x000F_000F_000F_000F,
    0x001F_001F_001F_001F,
    0x003F_003F_003F_003F,
    0x007F_007F_007F_007F,
    0x00FF_00FF_00FF_00FF,
    0x01FF_01FF_01FF_01FF,
    0x03FF_03FF_03FF_03FF,
    0x07FF_07FF_07FF_07FF,
    0x0FFF_0FFF_0FFF_0FFF,
    0x1FFF_1FFF_1FFF_1FFF,
    0x3FFF_3FFF_3FFF_3FFF,
    0x7FFF_7FFF_7FFF_7FFF,
    0xFFFF_FFFF_FFFF_FFFF,
];

#[cfg(target_arch = "x86_64")]
#[target_feature(
    enable = "avx512f",
    enable = "avx512bw",
    enable = "avx512vl",
    enable = "bmi2"
)]
unsafe fn encode_lossless_subframe_avx512(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    unsafe {
        use core::arch::x86_64::*;

        let p_ptr = pcm_stereo.as_ptr();
        let zero512 = _mm512_setzero_si512();

        // Keep all 120 mid, side, and order-2 residual samples in uninitialized ZMM arrays
        // (avoids 2 KiB of redundant stack zero-initialization; all 8 slots are written in Pass 1).
        use std::mem::MaybeUninit;
        let mut m_uninit = MaybeUninit::<[__m512i; 8]>::uninit();
        let mut s_uninit = MaybeUninit::<[__m512i; 8]>::uninit();
        let mut md2_uninit = MaybeUninit::<[__m512i; 8]>::uninit();
        let mut sd2_uninit = MaybeUninit::<[__m512i; 8]>::uninit();
        let m_vecs = m_uninit.as_mut_ptr() as *mut __m512i;
        let s_vecs = s_uninit.as_mut_ptr() as *mut __m512i;
        let md2_vecs = md2_uninit.as_mut_ptr() as *mut __m512i;
        let sd2_vecs = sd2_uninit.as_mut_ptr() as *mut __m512i;

        // Pass 1 (fused AVX-512, 16 stereo frames/iter): Deinterleave i16 -> Mid/Side i32
        // AND accumulate exact L1 energies for orders 0, 1, 2 using `d2 = d1 - prev_d1`.
        let raw0 = _mm512_loadu_si512(p_ptr as *const __m512i);
        let l0 = _mm512_srai_epi32(_mm512_slli_epi32(raw0, 16), 16);
        let r0 = _mm512_srai_epi32(raw0, 16);
        let mut prev_s = _mm512_sub_epi32(l0, r0);
        let mut prev_m = _mm512_add_epi32(r0, _mm512_srai_epi32(prev_s, 1));
        m_vecs.write(prev_m);
        s_vecs.write(prev_s);

        // Lanes 0..2 scalar energy contributions (reading directly from XMM).
        let m01 = _mm_cvtsi128_si64(_mm512_castsi512_si128(prev_m)) as u64;
        let m0 = m01 as i32;
        let m1 = (m01 >> 32) as i32;
        let s01 = _mm_cvtsi128_si64(_mm512_castsi512_si128(prev_s)) as u64;
        let s0 = s01 as i32;
        let s1 = (s01 >> 32) as i32;

        let mut m_e0: u32 = m0.unsigned_abs() + m1.unsigned_abs();
        let mut m_e1: u32 = m0.unsigned_abs() + (m1 - m0).unsigned_abs();
        let mut m_e2: u32 = m_e1;
        let mut s_e0: u32 = s0.unsigned_abs() + s1.unsigned_abs();
        let mut s_e1: u32 = s0.unsigned_abs() + (s1 - s0).unsigned_abs();
        let mut s_e2: u32 = s_e1;

        let mask_from2: __mmask16 = 0xFFFC;
        let mp1_0 = _mm512_alignr_epi32(prev_m, zero512, 15);
        let mut prev_md1 = _mm512_sub_epi32(prev_m, mp1_0);
        let md2_0 = _mm512_sub_epi32(prev_md1, _mm512_alignr_epi32(prev_md1, zero512, 15));
        md2_vecs.write(_mm512_mask_add_epi32(md2_0, 0x0002, md2_0, mp1_0));
        let mut vm0 = _mm512_maskz_abs_epi32(mask_from2, prev_m);
        let mut vm1 = _mm512_maskz_abs_epi32(mask_from2, prev_md1);
        let mut vm2 = _mm512_maskz_abs_epi32(mask_from2, md2_0);

        let sp1_0 = _mm512_alignr_epi32(prev_s, zero512, 15);
        let mut prev_sd1 = _mm512_sub_epi32(prev_s, sp1_0);
        let sd2_0 = _mm512_sub_epi32(prev_sd1, _mm512_alignr_epi32(prev_sd1, zero512, 15));
        sd2_vecs.write(_mm512_mask_add_epi32(sd2_0, 0x0002, sd2_0, sp1_0));
        let mut vs0 = _mm512_maskz_abs_epi32(mask_from2, prev_s);
        let mut vs1 = _mm512_maskz_abs_epi32(mask_from2, prev_sd1);
        let mut vs2 = _mm512_maskz_abs_epi32(mask_from2, sd2_0);

        // 6 full 16-frame iterations: blk = 1..7 (frames 16..112)
        for blk in 1..7usize {
            let raw = _mm512_loadu_si512(p_ptr.add(blk * 32) as *const __m512i);
            let l = _mm512_srai_epi32(_mm512_slli_epi32(raw, 16), 16);
            let r = _mm512_srai_epi32(raw, 16);
            let sc = _mm512_sub_epi32(l, r);
            let mc = _mm512_add_epi32(r, _mm512_srai_epi32(sc, 1));
            m_vecs.add(blk).write(mc);
            s_vecs.add(blk).write(sc);

            let md1 = _mm512_sub_epi32(mc, _mm512_alignr_epi32(mc, prev_m, 15));
            let md2 = _mm512_sub_epi32(md1, _mm512_alignr_epi32(md1, prev_md1, 15));
            md2_vecs.add(blk).write(md2);
            vm0 = _mm512_add_epi32(vm0, _mm512_abs_epi32(mc));
            vm1 = _mm512_add_epi32(vm1, _mm512_abs_epi32(md1));
            vm2 = _mm512_add_epi32(vm2, _mm512_abs_epi32(md2));

            let sd1 = _mm512_sub_epi32(sc, _mm512_alignr_epi32(sc, prev_s, 15));
            let sd2 = _mm512_sub_epi32(sd1, _mm512_alignr_epi32(sd1, prev_sd1, 15));
            sd2_vecs.add(blk).write(sd2);
            vs0 = _mm512_add_epi32(vs0, _mm512_abs_epi32(sc));
            vs1 = _mm512_add_epi32(vs1, _mm512_abs_epi32(sd1));
            vs2 = _mm512_add_epi32(vs2, _mm512_abs_epi32(sd2));

            prev_m = mc;
            prev_s = sc;
            prev_md1 = md1;
            prev_sd1 = sd1;
        }
        // Final 8 stereo frames: blk = 7 (frames 112..120 in low 8 lanes of ZMM)
        {
            let raw8 = _mm256_loadu_si256(p_ptr.add(112 * 2) as *const __m256i);
            let l8 = _mm256_srai_epi32(_mm256_slli_epi32(raw8, 16), 16);
            let r8 = _mm256_srai_epi32(raw8, 16);
            let sc8 = _mm256_sub_epi32(l8, r8);
            let mc8 = _mm256_add_epi32(r8, _mm256_srai_epi32(sc8, 1));
            let mc = _mm512_castsi256_si512(mc8);
            let sc = _mm512_castsi256_si512(sc8);
            m_vecs.add(7).write(mc);
            s_vecs.add(7).write(sc);

            let mask_lo8: __mmask16 = 0x00FF;
            let md1 = _mm512_sub_epi32(mc, _mm512_alignr_epi32(mc, prev_m, 15));
            let md2 = _mm512_sub_epi32(md1, _mm512_alignr_epi32(md1, prev_md1, 15));
            md2_vecs.add(7).write(md2);
            vm0 = _mm512_mask_add_epi32(vm0, mask_lo8, vm0, _mm512_abs_epi32(mc));
            vm1 = _mm512_mask_add_epi32(vm1, mask_lo8, vm1, _mm512_abs_epi32(md1));
            vm2 = _mm512_mask_add_epi32(vm2, mask_lo8, vm2, _mm512_abs_epi32(md2));

            let sd1 = _mm512_sub_epi32(sc, _mm512_alignr_epi32(sc, prev_s, 15));
            let sd2 = _mm512_sub_epi32(sd1, _mm512_alignr_epi32(sd1, prev_sd1, 15));
            sd2_vecs.add(7).write(sd2);
            vs0 = _mm512_mask_add_epi32(vs0, mask_lo8, vs0, _mm512_abs_epi32(sc));
            vs1 = _mm512_mask_add_epi32(vs1, mask_lo8, vs1, _mm512_abs_epi32(sd1));
            vs2 = _mm512_mask_add_epi32(vs2, mask_lo8, vs2, _mm512_abs_epi32(sd2));
        }

        let (hm0, hm1, hm2, hs0) = hsum4_epi32_avx512(vm0, vm1, vm2, vs0);
        let (hs1, hs2) = hsum2_epi32_avx512(vs1, vs2);
        m_e0 += hm0;
        m_e1 += hm1;
        m_e2 += hm2;
        s_e0 += hs0;
        s_e1 += hs1;
        s_e2 += hs2;

        let m_order: u8 = if m_e2 <= m_e1 && m_e2 <= m_e0 {
            2
        } else if m_e1 <= m_e0 {
            1
        } else {
            0
        };
        let s_order: u8 = if s_e2 <= s_e1 && s_e2 <= s_e0 {
            2
        } else if s_e1 <= s_e0 {
            1
        } else {
            0
        };

        out[0] = TAG_LPC_ADAPTIVE;
        out[1] = m_order | (s_order << 2);
        let mut cursor = 17usize;
        let out_ptr = out.as_mut_ptr();
        // Accumulate each channel's 15 4-bit nibbles in a native u64 (60 bits, zero u128 shifts).
        let mut ch_nibs = [0u64; 2];

        // PEXT masks for packing 8 u8 lanes of width 0..=8 into a contiguous u64 (1 instruction!).
        const PEXT_MASK_U8: [u64; 9] = [
            0x0000_0000_0000_0000,
            0x0101_0101_0101_0101,
            0x0303_0303_0303_0303,
            0x0707_0707_0707_0707,
            0x0F0F_0F0F_0F0F_0F0F,
            0x1F1F_1F1F_1F1F_1F1F,
            0x3F3F_3F3F_3F3F_3F3F,
            0x7F7F_7F7F_7F7F_7F7F,
            0xFFFF_FFFF_FFFF_FFFF,
        ];
        // PEXT masks for packing 4 u16 lanes of width 9..=16 into a contiguous u64 (1 instruction!).
        const PEXT_MASK_U16: [u64; 17] = [
            0, 0, 0, 0, 0, 0, 0, 0, 0,
            0x01FF_01FF_01FF_01FF,
            0x03FF_03FF_03FF_03FF,
            0x07FF_07FF_07FF_07FF,
            0x0FFF_0FFF_0FFF_0FFF,
            0x1FFF_1FFF_1FFF_1FFF,
            0x3FFF_3FFF_3FFF_3FFF,
            0x7FFF_7FFF_7FFF_7FFF,
            0xFFFF_FFFF_FFFF_FFFF,
        ];

        #[target_feature(
            enable = "avx512f",
            enable = "avx512bw",
            enable = "avx512vl",
            enable = "bmi2"
        )]
        #[inline]
        unsafe fn pack_ymm8_with_or(
            zz: __m256i,
            or_v: u32,
            out_ptr: *mut u8,
            cursor: &mut usize,
            nibs: &mut u64,
            shift: u32,
        ) -> bool {
            unsafe {
                if or_v == 0 {
                    return true;
                }
                let raw_bw = (32 - or_v.leading_zeros()) as u8;
                let bit_width = if raw_bw == 15 { 16 } else { raw_bw };
                let block_bytes = bit_width as usize;

                let c = *cursor;
                if bit_width > 16 || c + block_bytes >= 480 {
                    return false;
                }

                let nib = (if bit_width == 16 { 15 } else { bit_width }) as u64;
                *nibs |= nib << shift;

                if bit_width <= 8 {
                    let packed8 = _mm256_cvtepi32_epi8(zz);
                    let raw = _mm_cvtsi128_si64(packed8) as u64;
                    let w = _pext_u64(raw, *PEXT_MASK_U8.get_unchecked(block_bytes));
                    if c + 8 <= MAX_LOSSLESS_SUBFRAME_BYTES {
                        (out_ptr.add(c) as *mut u64).write_unaligned(w.to_le());
                    } else {
                        let bytes = w.to_le_bytes();
                        core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr.add(c), block_bytes);
                    }
                    *cursor = c + block_bytes;
                    return true;
                }

                let packed16 = _mm256_cvtepi32_epi16(zz);
                if bit_width == 16 {
                    _mm_storeu_si128(out_ptr.add(c) as *mut __m128i, packed16);
                    *cursor = c + 16;
                    return true;
                }

                // bit_width in 9..=14 -> two BMI2 PEXT instructions pack 4+4 u16 lanes!
                let raw_lo = _mm_cvtsi128_si64(packed16) as u64;
                let raw_hi = _mm_extract_epi64(packed16, 1) as u64;
                let mask = *PEXT_MASK_U16.get_unchecked(block_bytes);
                let lo4 = _pext_u64(raw_lo, mask);
                let hi4 = _pext_u64(raw_hi, mask);
                let s = (bit_width as u32) << 2; // 36..=56
                let w_lo = lo4 | (hi4 << s);
                let w_hi = hi4 >> (64 - s);
                if c + 16 <= MAX_LOSSLESS_SUBFRAME_BYTES {
                    (out_ptr.add(c) as *mut u64).write_unaligned(w_lo.to_le());
                    (out_ptr.add(c + 8) as *mut u64).write_unaligned(w_hi.to_le());
                } else {
                    (out_ptr.add(c) as *mut u64).write_unaligned(w_lo.to_le());
                    let hi_bytes = w_hi.to_le_bytes();
                    core::ptr::copy_nonoverlapping(
                        hi_bytes.as_ptr(),
                        out_ptr.add(c + 8),
                        block_bytes - 8,
                    );
                }
                *cursor = c + block_bytes;
                true
            }
        }

        #[target_feature(
            enable = "avx512f",
            enable = "avx512bw",
            enable = "avx512vl",
            enable = "bmi2"
        )]
        #[inline]
        unsafe fn pack_ymm8_fast(
            zz: __m256i,
            out_ptr: *mut u8,
            cursor: &mut usize,
            nibs: &mut u64,
            shift: u32,
        ) -> bool {
            unsafe {
                let or4 = _mm_or_si128(_mm256_castsi256_si128(zz), _mm256_extracti128_si256(zz, 1));
                let or2 = _mm_or_si128(or4, _mm_srli_si128(or4, 8));
                let or_q = _mm_cvtsi128_si64(or2) as u64;
                let or_v = (or_q as u32) | ((or_q >> 32) as u32);
                pack_ymm8_with_or(zz, or_v, out_ptr, cursor, nibs, shift)
            }
        }

        #[target_feature(
            enable = "avx512f",
            enable = "avx512bw",
            enable = "avx512vl",
            enable = "bmi2"
        )]
        #[inline]
        unsafe fn pack_zmm16_wide(
            zz: __m512i,
            or_lo: u32,
            or_hi: u32,
            out_ptr: *mut u8,
            mut cursor: usize,
            mut nibs: u64,
            shift: u32,
        ) -> Option<(usize, u64)> {
            unsafe {
                if pack_ymm8_with_or(
                    _mm512_castsi512_si256(zz),
                    or_lo,
                    out_ptr,
                    &mut cursor,
                    &mut nibs,
                    shift,
                ) && pack_ymm8_with_or(
                    _mm512_extracti64x4_epi64(zz, 1),
                    or_hi,
                    out_ptr,
                    &mut cursor,
                    &mut nibs,
                    shift + 4,
                ) {
                    Some((cursor, nibs))
                } else {
                    None
                }
            }
        }

        // Macro guarantees 100% inlining of the hot `bw <= 8` dual-block ZMM path
        // (keeping `cursor` and `nibs` in GPRs with zero call/spill overhead),
        // while keeping the rare `> 8`-bit fallback out-of-line in `pack_zmm16_wide`.
        macro_rules! pack_zmm16_inline {
            ($zz:expr, $shift:expr, $nibs:expr) => {{
                let zz_v = $zz;
                let sh: u32 = $shift;
                let t1 = _mm512_or_si512(zz_v, _mm512_permutex_epi64(zz_v, 0x4E));
                let t2 = _mm512_or_si512(t1, _mm512_shuffle_epi32(t1, 0x4E));
                let q_lo = _mm_cvtsi128_si64(_mm512_castsi512_si128(t2)) as u64;
                let q_hi = _mm_cvtsi128_si64(_mm512_extracti32x4_epi32(t2, 2)) as u64;
                let or_lo = (q_lo as u32) | ((q_lo >> 32) as u32);
                let or_hi = (q_hi as u32) | ((q_hi >> 32) as u32);

                if ((or_lo | or_hi) & 0xFFFF_FF00) == 0 {
                    let c = cursor;
                    let packed16 = _mm512_cvtepi32_epi8(zz_v);
                    if (or_lo & or_hi & 0x80) != 0 {
                        if c + 16 >= 480 {
                            return write_raw_pcm16_fallback(pcm_stereo, out);
                        }
                        *$nibs |= 0x88u64 << sh;
                        _mm_storeu_si128(out_ptr.add(c) as *mut __m128i, packed16);
                        cursor = c + 16;
                    } else {
                        let bw_lo = (32 - or_lo.leading_zeros()) as usize;
                        let bw_hi = (32 - or_hi.leading_zeros()) as usize;
                        let total = bw_lo + bw_hi;
                        if c + total >= 480 {
                            return write_raw_pcm16_fallback(pcm_stereo, out);
                        }
                        *$nibs |= ((bw_lo as u64) | ((bw_hi as u64) << 4)) << sh;
                        if total != 0 {
                            let raw_lo = _mm_cvtsi128_si64(packed16) as u64;
                            let raw_hi = _mm_extract_epi64(packed16, 1) as u64;
                            let w_lo = _pext_u64(raw_lo, *PEXT_MASK_U8.get_unchecked(bw_lo));
                            let w_hi = _pext_u64(raw_hi, *PEXT_MASK_U8.get_unchecked(bw_hi));
                            if c + bw_lo + 8 <= MAX_LOSSLESS_SUBFRAME_BYTES {
                                (out_ptr.add(c) as *mut u64).write_unaligned(w_lo.to_le());
                                (out_ptr.add(c + bw_lo) as *mut u64).write_unaligned(w_hi.to_le());
                            } else {
                                let b0 = w_lo.to_le_bytes();
                                core::ptr::copy_nonoverlapping(b0.as_ptr(), out_ptr.add(c), bw_lo);
                                let b1 = w_hi.to_le_bytes();
                                core::ptr::copy_nonoverlapping(
                                    b1.as_ptr(),
                                    out_ptr.add(c + bw_lo),
                                    bw_hi,
                                );
                            }
                            cursor = c + total;
                        }
                    }
                } else if let Some((new_c, new_n)) =
                    pack_zmm16_wide(zz_v, or_lo, or_hi, out_ptr, cursor, *$nibs, sh)
                {
                    cursor = new_c;
                    *$nibs = new_n;
                } else {
                    return write_raw_pcm16_fallback(pcm_stereo, out);
                }
            }};
        }

        let fallback_raw = |out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES]| -> usize {
            write_raw_pcm16_fallback(pcm_stereo, out)
        };

        let m_vecs_ref = m_uninit.assume_init_ref();
        let s_vecs_ref = s_uninit.assume_init_ref();
        let md2_vecs_ref = md2_uninit.assume_init_ref();
        let sd2_vecs_ref = sd2_uninit.assume_init_ref();

        for (ch_idx, (vecs, d2_vecs, order, ch_e0, ch_e1, ch_s0)) in [
            (m_vecs_ref, md2_vecs_ref, m_order, m_e0, m_e1, m0),
            (s_vecs_ref, sd2_vecs_ref, s_order, s_e0, s_e1, s0),
        ]
        .into_iter()
        .enumerate()
        {
            if ch_e0 == 0 {
                continue;
            }
            let nibs = &mut ch_nibs[ch_idx];
            if order >= 1 && ch_e1 == ch_s0.unsigned_abs() {
                // All samples equal `ch_s0`: only sample 0 is non-zero; blocks 1..15 are all zero.
                let zz0 = ((ch_s0 << 1) ^ (ch_s0 >> 31)) as u32;
                let raw_bw = (32 - zz0.leading_zeros()) as u8;
                let bw = if raw_bw == 15 { 16 } else { raw_bw };
                let block_bytes = bw as usize;
                if bw > 16 || cursor + block_bytes >= 480 {
                    return fallback_raw(out);
                }
                let nib = (if bw == 16 { 15 } else { bw }) as u64;
                *nibs = nib;
                let bytes = (zz0 as u64).to_le_bytes();
                if cursor + 16 <= MAX_LOSSLESS_SUBFRAME_BYTES {
                    (out_ptr.add(cursor) as *mut u64).write_unaligned((zz0 as u64).to_le());
                    if block_bytes > 8 {
                        (out_ptr.add(cursor + 8) as *mut u64).write_unaligned(0);
                    }
                } else {
                    let mut tmp = [0u8; 16];
                    tmp[..8].copy_from_slice(&bytes);
                    core::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr.add(cursor), block_bytes);
                }
                cursor += block_bytes;
                continue;
            }
            match order {
                0 => {
                    for (blk, &cur) in vecs.iter().take(7).enumerate() {
                        let zz = _mm512_xor_si512(_mm512_slli_epi32(cur, 1), _mm512_srai_epi32(cur, 31));
                        pack_zmm16_inline!(zz, (blk as u32) * 8, nibs);
                    }
                    let cur8 = _mm512_castsi512_si256(vecs[7]);
                    let zz8 = _mm256_xor_si256(_mm256_slli_epi32(cur8, 1), _mm256_srai_epi32(cur8, 31));
                    if !pack_ymm8_fast(zz8, out_ptr, &mut cursor, nibs, 56) {
                        return fallback_raw(out);
                    }
                }
                1 => {
                    let mut prev = zero512;
                    for (blk, &cur) in vecs.iter().take(7).enumerate() {
                        let p1 = _mm512_alignr_epi32(cur, prev, 15);
                        let diff = _mm512_sub_epi32(cur, p1);
                        let zz = _mm512_xor_si512(_mm512_slli_epi32(diff, 1), _mm512_srai_epi32(diff, 31));
                        pack_zmm16_inline!(zz, (blk as u32) * 8, nibs);
                        prev = cur;
                    }
                    let cur = vecs[7];
                    let p1 = _mm512_alignr_epi32(cur, prev, 15);
                    let diff = _mm512_sub_epi32(cur, p1);
                    let zz8 = _mm256_xor_si256(
                        _mm256_slli_epi32(_mm512_castsi512_si256(diff), 1),
                        _mm256_srai_epi32(_mm512_castsi512_si256(diff), 31),
                    );
                    if !pack_ymm8_fast(zz8, out_ptr, &mut cursor, nibs, 56) {
                        return fallback_raw(out);
                    }
                }
                _ => {
                    // Order-2 residuals were already computed in Pass 1 (`d2_vecs`)!
                    for (blk, &diff) in d2_vecs.iter().take(7).enumerate() {
                        let zz = _mm512_xor_si512(_mm512_slli_epi32(diff, 1), _mm512_srai_epi32(diff, 31));
                        pack_zmm16_inline!(zz, (blk as u32) * 8, nibs);
                    }
                    let diff8 = _mm512_castsi512_si256(d2_vecs[7]);
                    let zz8 = _mm256_xor_si256(_mm256_slli_epi32(diff8, 1), _mm256_srai_epi32(diff8, 31));
                    if !pack_ymm8_fast(zz8, out_ptr, &mut cursor, nibs, 56) {
                        return fallback_raw(out);
                    }
                }
            }
        }

        // Write all 15 nibble-table bytes (out[2..17]) in two unaligned 8-byte stores.
        let m_nibs = ch_nibs[0];
        let s_nibs = ch_nibs[1];
        let nib_lo = m_nibs | (s_nibs << 60);
        let hi_word = (s_nibs << 4) | (m_nibs >> 56);
        (out_ptr.add(2) as *mut u64).write_unaligned(nib_lo.to_le());
        (out_ptr.add(9) as *mut u64).write_unaligned(hi_word.to_le());

        cursor
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
unsafe fn reconstruct_mid_side_avx512(
    mid: &[i32; SUBFRAME_FRAMES],
    side: &[i32; SUBFRAME_FRAMES],
    out_pcm: &mut [i16; SUBFRAME_STEREO_SAMPLES],
) -> u32 {
    unsafe {
        use core::arch::x86_64::*;
        let m_ptr = mid.as_ptr();
        let s_ptr = side.as_ptr();
        let o_ptr = out_pcm.as_mut_ptr();
        let mask_lo16 = _mm512_set1_epi32(0x0000_FFFF);
        let bias = _mm512_set1_epi32(32_768);
        let mut v_or = _mm512_setzero_si512();
        let mut i = 0usize;
        while i + 16 <= SUBFRAME_FRAMES {
            let m = _mm512_loadu_si512(m_ptr.add(i) as *const __m512i);
            let s = _mm512_loadu_si512(s_ptr.add(i) as *const __m512i);
            let r = _mm512_sub_epi32(m, _mm512_srai_epi32(s, 1));
            let l = _mm512_add_epi32(r, s);
            v_or = _mm512_or_si512(
                v_or,
                _mm512_or_si512(_mm512_add_epi32(l, bias), _mm512_add_epi32(r, bias)),
            );
            let packed = _mm512_or_si512(_mm512_and_si512(l, mask_lo16), _mm512_slli_epi32(r, 16));
            _mm512_storeu_si512(o_ptr.add(i * 2) as *mut __m512i, packed);
            i += 16;
        }
        // Final 8 frames (112..120)
        let m8 = _mm256_loadu_si256(m_ptr.add(112) as *const __m256i);
        let s8 = _mm256_loadu_si256(s_ptr.add(112) as *const __m256i);
        let r8 = _mm256_sub_epi32(m8, _mm256_srai_epi32(s8, 1));
        let l8 = _mm256_add_epi32(r8, s8);
        let bias256 = _mm256_set1_epi32(32_768);
        let or8 = _mm256_or_si256(_mm256_add_epi32(l8, bias256), _mm256_add_epi32(r8, bias256));
        v_or = _mm512_mask_or_epi32(v_or, 0x00FF, v_or, _mm512_castsi256_si512(or8));
        let mask_lo16_256 = _mm256_set1_epi32(0x0000_FFFF);
        let packed8 = _mm256_or_si256(_mm256_and_si256(l8, mask_lo16_256), _mm256_slli_epi32(r8, 16));
        _mm256_storeu_si256(o_ptr.add(112 * 2) as *mut __m256i, packed8);
        _mm512_reduce_or_epi32(v_or) as u32
    }
}

pub fn encode_lossless_subframe(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let f = cpu_feat_flags();
        if (f & CPU_FEAT_AVX512_F_BW_VL_BMI2) != 0 {
            // SAFETY: Fixed-size arrays and gated by 1-to-1 AVX-512F+BW+VL+BMI2 detection.
            return unsafe { encode_lossless_subframe_avx512(pcm_stereo, out) };
        }
        if (f & CPU_FEAT_AVX2) != 0 {
            // SAFETY: Fixed-size arrays and gated by 1-to-1 AVX2 detection.
            return unsafe { encode_lossless_subframe_avx2(pcm_stereo, out) };
        }
    }
    encode_lossless_subframe_scalar(pcm_stereo, out)
}

#[inline]
fn encode_lossless_subframe_scalar(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES],
) -> usize {
    let mut mid_buf = [0i32; SUBFRAME_FRAMES];
    let mut side_buf = [0i32; SUBFRAME_FRAMES];

    // 1. Reversible Mid-Side Decorrelation + L1 energy estimation for orders 0, 1, 2.
    let (m_order, s_order) = mid_side_and_orders_scalar(pcm_stereo, &mut mid_buf, &mut side_buf);

    let mut mid_zz = [0u32; SUBFRAME_FRAMES];
    let mut side_zz = [0u32; SUBFRAME_FRAMES];
    encode_channel_lpc_zz_scalar(&mid_buf, m_order, &mut mid_zz);
    encode_channel_lpc_zz_scalar(&side_buf, s_order, &mut side_zz);

    // 2. Pack into 30 x 8-sample micro-blocks with 15-byte nibble-packed widths.
    // Header layout: [TAG_LPC_ADAPTIVE, (s_order << 2) | m_order, widths[15]] (17 bytes).
    // Nibble values 0..=14 denote literal bit-widths; nibble 15 denotes 16-bit width.
    out[0] = TAG_LPC_ADAPTIVE;
    out[1] = m_order | (s_order << 2);
    let mut cursor = 17usize;
    let mut block_idx = 0usize;

    for channel_zz in [&mid_zz, &side_zz] {
        for block in channel_zz.as_chunks::<8>().0 {
            let or_v =
                block[0] | block[1] | block[2] | block[3] | block[4] | block[5] | block[6] | block[7];
            let raw_bw = (32 - or_v.leading_zeros()) as u8;
            let bit_width = if raw_bw == 15 { 16 } else { raw_bw };
            let block_bytes = bit_width as usize;

            if bit_width > 16 || cursor + block_bytes >= 480 {
                // Incompressible noise: fall back to uncompressed raw PCM16 (481 bytes total).
                return write_raw_pcm16_fallback(pcm_stereo, out);
            }

            let nib = if bit_width == 16 { 15 } else { bit_width };
            let w_off = 2 + (block_idx >> 1);
            if (block_idx & 1) == 0 {
                out[w_off] = nib;
            } else {
                out[w_off] |= nib << 4;
            }
            block_idx += 1;

            if bit_width > 0 {
                pack_block8_u64(block, bit_width, out, cursor);
                cursor += block_bytes;
            }
        }
    }

    cursor
}


#[cfg(target_arch = "x86_64")]
#[target_feature(
    enable = "avx512f",
    enable = "avx512bw",
    enable = "avx512vl",
    enable = "bmi2"
)]
unsafe fn decode_lossless_adaptive_avx512_bmi2(
    encoded: &[u8],
    m_ord: u8,
    s_ord: u8,
    out_pcm: &mut [i16; SUBFRAME_STEREO_SAMPLES],
) -> Result<(), &'static str> {
    unsafe {
        use core::arch::x86_64::*;
        use std::mem::MaybeUninit;

        let enc_ptr = encoded.as_ptr();
        let enc_len = encoded.len();
        let out_ptr = out_pcm.as_mut_ptr();

        // Pre-load all 30 4-bit block widths (bytes 2..17) via two unaligned u64 loads.
        // Caller verified `enc_len >= 17`, so bytes 2..10 and 9..17 are always in bounds.
        let nib_lo_w = u64::from_le((enc_ptr.add(2) as *const u64).read_unaligned());
        let nib_hi_w = u64::from_le((enc_ptr.add(9) as *const u64).read_unaligned());
        let m_nibs = nib_lo_w & 0x0FFF_FFFF_FFFF_FFFF;
        let s_nibs = (nib_hi_w >> 4) & 0x0FFF_FFFF_FFFF_FFFF;

        // Instant digital silence fast path: both channels all-zero blocks.
        if (m_nibs | s_nibs) == 0 {
            if enc_len != 17 {
                return Err("Trailing bytes after adaptive LPC subframe");
            }
            core::ptr::write_bytes(out_ptr, 0, SUBFRAME_STEREO_SAMPLES);
            return Ok(());
        }

        // Pre-validate exact total payload byte length ONCE up front via SSE2 SAD (~4 ns).
        let raw16 = _mm_set_epi64x((nib_hi_w >> 8) as i64, nib_lo_w as i64);
        let mask_0f = _mm_set1_epi8(0x0F);
        let lo_nibs = _mm_and_si128(raw16, mask_0f);
        let hi_nibs = _mm_and_si128(_mm_srli_epi16(raw16, 4), mask_0f);
        let f15 = _mm_set1_epi8(15);
        let lo_bw = _mm_sub_epi8(lo_nibs, _mm_cmpeq_epi8(lo_nibs, f15));
        let hi_bw = _mm_sub_epi8(hi_nibs, _mm_cmpeq_epi8(hi_nibs, f15));
        let sum_v = _mm_sad_epu8(_mm_add_epi8(lo_bw, hi_bw), _mm_setzero_si128());
        let total_payload = (_mm_cvtsi128_si32(sum_v) + _mm_extract_epi32(sum_v, 2)) as usize;
        if 17 + total_payload != enc_len {
            return Err(if 17 + total_payload > enc_len {
                "Truncated adaptive LPC block payload"
            } else {
                "Trailing bytes after adaptive LPC subframe"
            });
        }

        let zero512 = _mm512_setzero_si512();
        let ones512 = _mm512_set1_epi32(1);
        let zero256 = _mm256_setzero_si256();
        let ones256 = _mm256_set1_epi32(1);

        let idx_step3 = _mm512_set_epi32(11, 11, 11, 11, 0, 0, 0, 0, 3, 3, 3, 3, 0, 0, 0, 0);
        let idx_bcast7 = _mm512_set1_epi32(7);
        let idx_bcast15 = _mm512_set1_epi32(15);
        let idx_bcast3_256 = _mm256_set1_epi32(3);

        // Zero-call byte-tail reader (avoids memcpy@GLIBC calls that clobber ZMM registers).
        macro_rules! read_tail_u64 {
            ($ptr:expr, $len:expr) => {{
                let tp: *const u8 = $ptr;
                let tl: usize = $len;
                let mut acc = 0u64;
                let mut k = 0usize;
                while k < tl {
                    acc |= (*tp.add(k) as u64) << (k * 8);
                    k += 1;
                }
                acc
            }};
        }

        // Zero-call inline 8-sample unpack (keeps all ZMM constants live in registers!).
        macro_rules! unpack8_zz {
            ($p:ident, $p_end:ident, $nib:expr) => {{
                let nib: u8 = $nib;
                if nib == 0 {
                    zero256
                } else {
                    let bw = if nib == 15 { 16usize } else { nib as usize };
                    let rem = $p_end.offset_from($p) as usize;
                    let cur_p = $p;
                    $p = cur_p.add(bw);
                    if bw <= 8 {
                        let w = if rem >= 8 {
                            u64::from_le((cur_p as *const u64).read_unaligned())
                        } else {
                            read_tail_u64!(cur_p, bw)
                        };
                        let dep = _pdep_u64(w, *PEXT_PDEP_MASK_U8.get_unchecked(bw));
                        _mm256_cvtepu8_epi32(_mm_cvtsi64_si128(dep as i64))
                    } else if bw == 16 {
                        _mm256_cvtepu16_epi32(_mm_loadu_si128(cur_p as *const __m128i))
                    } else {
                        let (w_lo, w_hi) = if rem >= 16 {
                            (
                                u64::from_le((cur_p as *const u64).read_unaligned()),
                                u64::from_le((cur_p.add(8) as *const u64).read_unaligned()),
                            )
                        } else {
                            (
                                u64::from_le((cur_p as *const u64).read_unaligned()),
                                read_tail_u64!(cur_p.add(8), bw - 8),
                            )
                        };
                        let s = (bw as u32) << 2;
                        let hi4 = (w_lo >> s) | (w_hi << (64 - s));
                        let mask = *PEXT_PDEP_MASK_U16.get_unchecked(bw);
                        let dep_lo = _pdep_u64(w_lo, mask);
                        let dep_hi = _pdep_u64(hi4, mask);
                        _mm256_cvtepu16_epi32(_mm_set_epi64x(dep_hi as i64, dep_lo as i64))
                    }
                }
            }};
        }

        // Zero-call inline 16-sample unpack + un-zigzag (no ZMM spills!).
        macro_rules! unpack16_unzigzag {
            ($p:ident, $p_end:ident, $n0:expr, $n1:expr) => {{
                let n0: u8 = $n0;
                let n1: u8 = $n1;
                let zz: __m512i = if n0 <= 8 && n1 <= 8 {
                    let bw0 = n0 as usize;
                    let bw1 = n1 as usize;
                    let p1 = $p.add(bw0);
                    if ($p_end.offset_from(p1) as usize) >= 8 {
                        let w0 = u64::from_le(($p as *const u64).read_unaligned());
                        let w1 = u64::from_le((p1 as *const u64).read_unaligned());
                        $p = p1.add(bw1);
                        let d0 = _pdep_u64(w0, *PEXT_PDEP_MASK_U8.get_unchecked(bw0));
                        let d1 = _pdep_u64(w1, *PEXT_PDEP_MASK_U8.get_unchecked(bw1));
                        _mm512_cvtepu8_epi32(_mm_set_epi64x(d1 as i64, d0 as i64))
                    } else {
                        let lo = unpack8_zz!($p, $p_end, n0);
                        let hi = unpack8_zz!($p, $p_end, n1);
                        _mm512_inserti64x4(_mm512_castsi256_si512(lo), hi, 1)
                    }
                } else if (9..=14).contains(&n0) && (9..=14).contains(&n1) {
                    let bw0 = n0 as usize;
                    let bw1 = n1 as usize;
                    let p1 = $p.add(bw0);
                    if ($p_end.offset_from(p1) as usize) >= 16 {
                        let a_lo = u64::from_le(($p as *const u64).read_unaligned());
                        let a_hi = u64::from_le(($p.add(8) as *const u64).read_unaligned());
                        let b_lo = u64::from_le((p1 as *const u64).read_unaligned());
                        let b_hi = u64::from_le((p1.add(8) as *const u64).read_unaligned());
                        $p = p1.add(bw1);
                        let sa = (bw0 as u32) << 2;
                        let sb = (bw1 as u32) << 2;
                        let a_hi4 = (a_lo >> sa) | (a_hi << (64 - sa));
                        let b_hi4 = (b_lo >> sb) | (b_hi << (64 - sb));
                        let ma = *PEXT_PDEP_MASK_U16.get_unchecked(bw0);
                        let mb = *PEXT_PDEP_MASK_U16.get_unchecked(bw1);
                        let d0 = _pdep_u64(a_lo, ma);
                        let d1 = _pdep_u64(a_hi4, ma);
                        let d2 = _pdep_u64(b_lo, mb);
                        let d3 = _pdep_u64(b_hi4, mb);
                        _mm512_cvtepu16_epi32(_mm256_set_epi64x(
                            d3 as i64, d2 as i64, d1 as i64, d0 as i64,
                        ))
                    } else {
                        let lo = unpack8_zz!($p, $p_end, n0);
                        let hi = unpack8_zz!($p, $p_end, n1);
                        _mm512_inserti64x4(_mm512_castsi256_si512(lo), hi, 1)
                    }
                } else {
                    let lo = unpack8_zz!($p, $p_end, n0);
                    let hi = unpack8_zz!($p, $p_end, n1);
                    _mm512_inserti64x4(_mm512_castsi256_si512(lo), hi, 1)
                };
                _mm512_xor_si512(
                    _mm512_srli_epi32(zz, 1),
                    _mm512_sub_epi32(zero512, _mm512_and_si512(zz, ones512)),
                )
            }};
        }

        macro_rules! local_prefix_sum16 {
            ($v:expr) => {{
                let v_in = $v;
                let s1 = _mm512_add_epi32(v_in, _mm512_bslli_epi128(v_in, 4));
                let s2 = _mm512_add_epi32(s1, _mm512_bslli_epi128(s1, 8));
                let s3 = _mm512_mask_add_epi32(
                    s2,
                    0xF0F0,
                    s2,
                    _mm512_permutexvar_epi32(idx_step3, s2),
                );
                _mm512_mask_add_epi32(s3, 0xFF00, s3, _mm512_permutexvar_epi32(idx_bcast7, s3))
            }};
        }

        macro_rules! local_prefix_sum8 {
            ($v:expr) => {{
                let v_in = $v;
                let s1 = _mm256_add_epi32(v_in, _mm256_slli_si256(v_in, 4));
                let s2 = _mm256_add_epi32(s1, _mm256_slli_si256(s1, 8));
                _mm256_mask_add_epi32(
                    s2,
                    0xF0,
                    s2,
                    _mm256_permutexvar_epi32(idx_bcast3_256, s2),
                )
            }};
        }

        let mut mid_uninit = MaybeUninit::<[__m512i; 8]>::uninit();
        let mid_vecs = mid_uninit.as_mut_ptr() as *mut __m512i;
        let mut p = enc_ptr.add(17);
        let p_end = enc_ptr.add(enc_len);

        // ---- Channel 0: Decode Mid into `mid_vecs[0..8]` ----
        if m_nibs == 0 {
            for blk in 0..8usize {
                mid_vecs.add(blk).write(zero512);
            }
        } else {
            let mut nibs = m_nibs;
            match m_ord {
                0 => {
                    for blk in 0..7usize {
                        let n0 = (nibs & 0x0F) as u8;
                        let n1 = ((nibs >> 4) & 0x0F) as u8;
                        nibs >>= 8;
                        let v = if (n0 | n1) == 0 {
                            zero512
                        } else {
                            unpack16_unzigzag!(p, p_end, n0, n1)
                        };
                        mid_vecs.add(blk).write(v);
                    }
                    let zz8 = unpack8_zz!(p, p_end, (nibs & 0x0F) as u8);
                    let v8 = _mm256_xor_si256(
                        _mm256_srli_epi32(zz8, 1),
                        _mm256_sub_epi32(zero256, _mm256_and_si256(zz8, ones256)),
                    );
                    mid_vecs.add(7).write(_mm512_castsi256_si512(v8));
                }
                1 => {
                    let mut carry = zero512;
                    for blk in 0..7usize {
                        let n0 = (nibs & 0x0F) as u8;
                        let n1 = ((nibs >> 4) & 0x0F) as u8;
                        nibs >>= 8;
                        if (n0 | n1) == 0 {
                            mid_vecs.add(blk).write(carry);
                            continue;
                        }
                        let res = unpack16_unzigzag!(p, p_end, n0, n1);
                        let p1 = local_prefix_sum16!(res);
                        let p1_last = _mm512_permutexvar_epi32(idx_bcast15, p1);
                        let x = _mm512_add_epi32(p1, carry);
                        carry = _mm512_add_epi32(carry, p1_last);
                        mid_vecs.add(blk).write(x);
                    }
                    let zz8 = unpack8_zz!(p, p_end, (nibs & 0x0F) as u8);
                    let res8 = _mm256_xor_si256(
                        _mm256_srli_epi32(zz8, 1),
                        _mm256_sub_epi32(zero256, _mm256_and_si256(zz8, ones256)),
                    );
                    let p1_8 = local_prefix_sum8!(res8);
                    let x8 = _mm256_add_epi32(p1_8, _mm512_castsi512_si256(carry));
                    mid_vecs.add(7).write(_mm512_castsi256_si512(x8));
                }
                _ => {
                    let n0 = (nibs & 0x0F) as u8;
                    let n1 = ((nibs >> 4) & 0x0F) as u8;
                    nibs >>= 8;
                    let res0 = if (n0 | n1) == 0 {
                        zero512
                    } else {
                        unpack16_unzigzag!(p, p_end, n0, n1)
                    };
                    let x0_bcast = _mm512_permutexvar_epi32(zero512, res0);
                    let d1_in0 = _mm512_maskz_mov_epi32(0xFFFE, res0);
                    let p1_0 = local_prefix_sum16!(d1_in0);
                    let p2_0 = local_prefix_sum16!(p1_0);
                    let x_0 = _mm512_add_epi32(p2_0, x0_bcast);
                    mid_vecs.write(x_0);
                    let mut carry_d1 = _mm512_permutexvar_epi32(idx_bcast15, p1_0);
                    let mut carry_x = _mm512_permutexvar_epi32(idx_bcast15, x_0);

                    for blk in 1..7usize {
                        let na = (nibs & 0x0F) as u8;
                        let nb = ((nibs >> 4) & 0x0F) as u8;
                        nibs >>= 8;
                        let d1 = if (na | nb) == 0 {
                            carry_d1
                        } else {
                            let res = unpack16_unzigzag!(p, p_end, na, nb);
                            let p1 = local_prefix_sum16!(res);
                            let p1_last = _mm512_permutexvar_epi32(idx_bcast15, p1);
                            let d1_v = _mm512_add_epi32(p1, carry_d1);
                            carry_d1 = _mm512_add_epi32(carry_d1, p1_last);
                            d1_v
                        };
                        let x_local = local_prefix_sum16!(d1);
                        let x_local_last = _mm512_permutexvar_epi32(idx_bcast15, x_local);
                        let x = _mm512_add_epi32(x_local, carry_x);
                        carry_x = _mm512_add_epi32(carry_x, x_local_last);
                        mid_vecs.add(blk).write(x);
                    }
                    let zz8 = unpack8_zz!(p, p_end, (nibs & 0x0F) as u8);
                    let res8 = _mm256_xor_si256(
                        _mm256_srli_epi32(zz8, 1),
                        _mm256_sub_epi32(zero256, _mm256_and_si256(zz8, ones256)),
                    );
                    let d1_8 = _mm256_add_epi32(
                        local_prefix_sum8!(res8),
                        _mm512_castsi512_si256(carry_d1),
                    );
                    let x8 = _mm256_add_epi32(
                        local_prefix_sum8!(d1_8),
                        _mm512_castsi512_si256(carry_x),
                    );
                    mid_vecs.add(7).write(_mm512_castsi256_si512(x8));
                }
            }
        }

        // ---- Channel 1: Decode Side fused directly with Mid-Side inverse + i16 range check ----
        let mask_lo16_512 = _mm512_set1_epi32(0x0000_FFFF);
        let bias512 = _mm512_set1_epi32(32_768);
        let mask_lo16_256 = _mm256_set1_epi32(0x0000_FFFF);
        let bias256 = _mm256_set1_epi32(32_768);
        let mut v_or = zero512;

        macro_rules! emit_side_zmm {
            ($blk:expr, $s_vec:expr) => {{
                let m = mid_vecs.add($blk).read();
                let s = $s_vec;
                let r = _mm512_sub_epi32(m, _mm512_srai_epi32(s, 1));
                let l = _mm512_add_epi32(r, s);
                v_or = _mm512_or_si512(
                    v_or,
                    _mm512_or_si512(_mm512_add_epi32(l, bias512), _mm512_add_epi32(r, bias512)),
                );
                let packed = _mm512_or_si512(
                    _mm512_and_si512(l, mask_lo16_512),
                    _mm512_slli_epi32(r, 16),
                );
                _mm512_storeu_si512(out_ptr.add($blk * 32) as *mut __m512i, packed);
            }};
        }

        macro_rules! emit_side_tail8 {
            ($s8:expr) => {{
                let m8 = _mm512_castsi512_si256(mid_vecs.add(7).read());
                let s8 = $s8;
                let r8 = _mm256_sub_epi32(m8, _mm256_srai_epi32(s8, 1));
                let l8 = _mm256_add_epi32(r8, s8);
                let or8 = _mm256_or_si256(
                    _mm256_add_epi32(l8, bias256),
                    _mm256_add_epi32(r8, bias256),
                );
                v_or = _mm512_mask_or_epi32(v_or, 0x00FF, v_or, _mm512_castsi256_si512(or8));
                let packed8 = _mm256_or_si256(
                    _mm256_and_si256(l8, mask_lo16_256),
                    _mm256_slli_epi32(r8, 16),
                );
                _mm256_storeu_si256(out_ptr.add(112 * 2) as *mut __m256i, packed8);
            }};
        }

        if s_nibs == 0 {
            for blk in 0..7usize {
                let m = mid_vecs.add(blk).read();
                v_or = _mm512_or_si512(v_or, _mm512_add_epi32(m, bias512));
                let packed = _mm512_or_si512(
                    _mm512_and_si512(m, mask_lo16_512),
                    _mm512_slli_epi32(m, 16),
                );
                _mm512_storeu_si512(out_ptr.add(blk * 32) as *mut __m512i, packed);
            }
            let m8 = _mm512_castsi512_si256(mid_vecs.add(7).read());
            v_or = _mm512_mask_or_epi32(
                v_or,
                0x00FF,
                v_or,
                _mm512_castsi256_si512(_mm256_add_epi32(m8, bias256)),
            );
            let packed8 = _mm256_or_si256(
                _mm256_and_si256(m8, mask_lo16_256),
                _mm256_slli_epi32(m8, 16),
            );
            _mm256_storeu_si256(out_ptr.add(112 * 2) as *mut __m256i, packed8);
        } else {
            let mut nibs = s_nibs;
            match s_ord {
                0 => {
                    for blk in 0..7usize {
                        let n0 = (nibs & 0x0F) as u8;
                        let n1 = ((nibs >> 4) & 0x0F) as u8;
                        nibs >>= 8;
                        let s = if (n0 | n1) == 0 {
                            zero512
                        } else {
                            unpack16_unzigzag!(p, p_end, n0, n1)
                        };
                        emit_side_zmm!(blk, s);
                    }
                    let zz8 = unpack8_zz!(p, p_end, (nibs & 0x0F) as u8);
                    let _ = p;
                    let s8 = _mm256_xor_si256(
                        _mm256_srli_epi32(zz8, 1),
                        _mm256_sub_epi32(zero256, _mm256_and_si256(zz8, ones256)),
                    );
                    emit_side_tail8!(s8);
                }
                1 => {
                    let mut carry = zero512;
                    for blk in 0..7usize {
                        let n0 = (nibs & 0x0F) as u8;
                        let n1 = ((nibs >> 4) & 0x0F) as u8;
                        nibs >>= 8;
                        if (n0 | n1) == 0 {
                            emit_side_zmm!(blk, carry);
                            continue;
                        }
                        let res = unpack16_unzigzag!(p, p_end, n0, n1);
                        let p1 = local_prefix_sum16!(res);
                        let p1_last = _mm512_permutexvar_epi32(idx_bcast15, p1);
                        let s = _mm512_add_epi32(p1, carry);
                        carry = _mm512_add_epi32(carry, p1_last);
                        emit_side_zmm!(blk, s);
                    }
                    let zz8 = unpack8_zz!(p, p_end, (nibs & 0x0F) as u8);
                    let _ = p;
                    let res8 = _mm256_xor_si256(
                        _mm256_srli_epi32(zz8, 1),
                        _mm256_sub_epi32(zero256, _mm256_and_si256(zz8, ones256)),
                    );
                    let p1_8 = local_prefix_sum8!(res8);
                    let s8 = _mm256_add_epi32(p1_8, _mm512_castsi512_si256(carry));
                    emit_side_tail8!(s8);
                }
                _ => {
                    let n0 = (nibs & 0x0F) as u8;
                    let n1 = ((nibs >> 4) & 0x0F) as u8;
                    nibs >>= 8;
                    let res0 = if (n0 | n1) == 0 {
                        zero512
                    } else {
                        unpack16_unzigzag!(p, p_end, n0, n1)
                    };
                    let x0_bcast = _mm512_permutexvar_epi32(zero512, res0);
                    let d1_in0 = _mm512_maskz_mov_epi32(0xFFFE, res0);
                    let p1_0 = local_prefix_sum16!(d1_in0);
                    let p2_0 = local_prefix_sum16!(p1_0);
                    let s_0 = _mm512_add_epi32(p2_0, x0_bcast);
                    emit_side_zmm!(0usize, s_0);
                    let mut carry_d1 = _mm512_permutexvar_epi32(idx_bcast15, p1_0);
                    let mut carry_x = _mm512_permutexvar_epi32(idx_bcast15, s_0);

                    if nibs == 0 && _mm_cvtsi128_si32(_mm512_castsi512_si128(carry_d1)) == 0 {
                        // Constant Side channel (blocks 1..15 all zero and slope == 0).
                        for blk in 1..7usize {
                            emit_side_zmm!(blk, carry_x);
                        }
                        emit_side_tail8!(_mm512_castsi512_si256(carry_x));
                    } else {
                        for blk in 1..7usize {
                            let na = (nibs & 0x0F) as u8;
                            let nb = ((nibs >> 4) & 0x0F) as u8;
                            nibs >>= 8;
                            let d1 = if (na | nb) == 0 {
                                carry_d1
                            } else {
                                let res = unpack16_unzigzag!(p, p_end, na, nb);
                                let p1 = local_prefix_sum16!(res);
                                let p1_last = _mm512_permutexvar_epi32(idx_bcast15, p1);
                                let d1_v = _mm512_add_epi32(p1, carry_d1);
                                carry_d1 = _mm512_add_epi32(carry_d1, p1_last);
                                d1_v
                            };
                            let s_local = local_prefix_sum16!(d1);
                            let s_local_last = _mm512_permutexvar_epi32(idx_bcast15, s_local);
                            let s = _mm512_add_epi32(s_local, carry_x);
                            carry_x = _mm512_add_epi32(carry_x, s_local_last);
                            emit_side_zmm!(blk, s);
                        }
                        let zz8 = unpack8_zz!(p, p_end, (nibs & 0x0F) as u8);
                        let _ = p;
                        let res8 = _mm256_xor_si256(
                            _mm256_srli_epi32(zz8, 1),
                            _mm256_sub_epi32(zero256, _mm256_and_si256(zz8, ones256)),
                        );
                        let d1_8 = _mm256_add_epi32(
                            local_prefix_sum8!(res8),
                            _mm512_castsi512_si256(carry_d1),
                        );
                        let s8 = _mm256_add_epi32(
                            local_prefix_sum8!(d1_8),
                            _mm512_castsi512_si256(carry_x),
                        );
                        emit_side_tail8!(s8);
                    }
                }
            }
        }

        if (_mm512_reduce_or_epi32(v_or) as u32) > 65_535 {
            return Err("Corrupt LPC residual out of i16 range");
        }
        Ok(())
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "bmi2")]
unsafe fn decode_lossless_adaptive_avx2_bmi2(
    encoded: &[u8],
    m_ord: u8,
    s_ord: u8,
    out_pcm: &mut [i16; SUBFRAME_STEREO_SAMPLES],
) -> Result<(), &'static str> {
    unsafe {
        use core::arch::x86_64::*;
        use std::mem::MaybeUninit;

        let enc_ptr = encoded.as_ptr();
        let enc_len = encoded.len();
        let out_ptr = out_pcm.as_mut_ptr();

        // Pre-load all 30 4-bit block widths (bytes 2..17) via two unaligned u64 loads.
        // Caller verified `enc_len >= 17`, so bytes 2..10 and 9..17 are always in bounds.
        let nib_lo_w = u64::from_le((enc_ptr.add(2) as *const u64).read_unaligned());
        let nib_hi_w = u64::from_le((enc_ptr.add(9) as *const u64).read_unaligned());
        let m_nibs = nib_lo_w & 0x0FFF_FFFF_FFFF_FFFF;
        let s_nibs = (nib_hi_w >> 4) & 0x0FFF_FFFF_FFFF_FFFF;

        // Instant digital silence fast path: both channels all-zero blocks.
        if (m_nibs | s_nibs) == 0 {
            if enc_len != 17 {
                return Err("Trailing bytes after adaptive LPC subframe");
            }
            core::ptr::write_bytes(out_ptr, 0, SUBFRAME_STEREO_SAMPLES);
            return Ok(());
        }

        // Pre-validate exact total payload byte length ONCE up front via SSE2 SAD.
        let raw16 = _mm_set_epi64x((nib_hi_w >> 8) as i64, nib_lo_w as i64);
        let mask_0f = _mm_set1_epi8(0x0F);
        let lo_nibs = _mm_and_si128(raw16, mask_0f);
        let hi_nibs = _mm_and_si128(_mm_srli_epi16(raw16, 4), mask_0f);
        let f15 = _mm_set1_epi8(15);
        let lo_bw = _mm_sub_epi8(lo_nibs, _mm_cmpeq_epi8(lo_nibs, f15));
        let hi_bw = _mm_sub_epi8(hi_nibs, _mm_cmpeq_epi8(hi_nibs, f15));
        let sum_v = _mm_sad_epu8(_mm_add_epi8(lo_bw, hi_bw), _mm_setzero_si128());
        let total_payload = (_mm_cvtsi128_si32(sum_v) + _mm_extract_epi32(sum_v, 2)) as usize;
        if 17 + total_payload != enc_len {
            return Err(if 17 + total_payload > enc_len {
                "Truncated adaptive LPC block payload"
            } else {
                "Trailing bytes after adaptive LPC subframe"
            });
        }

        let zero256 = _mm256_setzero_si256();
        let ones256 = _mm256_set1_epi32(1);
        let mask_not_lane0 = _mm256_setr_epi32(0, -1, -1, -1, -1, -1, -1, -1);

        macro_rules! read_tail_u64 {
            ($ptr:expr, $len:expr) => {{
                let tp: *const u8 = $ptr;
                let tl: usize = $len;
                let mut acc = 0u64;
                let mut k = 0usize;
                while k < tl {
                    acc |= (*tp.add(k) as u64) << (k * 8);
                    k += 1;
                }
                acc
            }};
        }

        macro_rules! unpack8_unzigzag {
            ($p:ident, $p_end:ident, $nib:expr) => {{
                let nib: u8 = $nib;
                if nib == 0 {
                    zero256
                } else {
                    let bw = if nib == 15 { 16usize } else { nib as usize };
                    let rem = $p_end.offset_from($p) as usize;
                    let cur_p = $p;
                    $p = cur_p.add(bw);
                    let zz = if bw <= 8 {
                        let w = if rem >= 8 {
                            u64::from_le((cur_p as *const u64).read_unaligned())
                        } else {
                            read_tail_u64!(cur_p, bw)
                        };
                        let dep = _pdep_u64(w, *PEXT_PDEP_MASK_U8.get_unchecked(bw));
                        _mm256_cvtepu8_epi32(_mm_cvtsi64_si128(dep as i64))
                    } else if bw == 16 {
                        _mm256_cvtepu16_epi32(_mm_loadu_si128(cur_p as *const __m128i))
                    } else {
                        let (w_lo, w_hi) = if rem >= 16 {
                            (
                                u64::from_le((cur_p as *const u64).read_unaligned()),
                                u64::from_le((cur_p.add(8) as *const u64).read_unaligned()),
                            )
                        } else {
                            (
                                u64::from_le((cur_p as *const u64).read_unaligned()),
                                read_tail_u64!(cur_p.add(8), bw - 8),
                            )
                        };
                        let s = (bw as u32) << 2;
                        let hi4 = (w_lo >> s) | (w_hi << (64 - s));
                        let mask = *PEXT_PDEP_MASK_U16.get_unchecked(bw);
                        let dep_lo = _pdep_u64(w_lo, mask);
                        let dep_hi = _pdep_u64(hi4, mask);
                        _mm256_cvtepu16_epi32(_mm_set_epi64x(dep_hi as i64, dep_lo as i64))
                    };
                    _mm256_xor_si256(
                        _mm256_srli_epi32(zz, 1),
                        _mm256_sub_epi32(zero256, _mm256_and_si256(zz, ones256)),
                    )
                }
            }};
        }

        // Pure AVX2 8-lane inclusive prefix sum (no AVX-512VL k-masks).
        macro_rules! local_prefix_sum8_avx2 {
            ($v:expr) => {{
                let v_in = $v;
                let s1 = _mm256_add_epi32(v_in, _mm256_slli_si256(v_in, 4));
                let s2 = _mm256_add_epi32(s1, _mm256_slli_si256(s1, 8));
                let lane3 = _mm_shuffle_epi32(_mm256_castsi256_si128(s2), 0xFF);
                _mm256_add_epi32(s2, _mm256_inserti128_si256(zero256, lane3, 1))
            }};
        }

        macro_rules! bcast7_avx2 {
            ($v:expr) => {{
                let hi128 = _mm256_extracti128_si256($v, 1);
                _mm256_broadcastd_epi32(_mm_shuffle_epi32(hi128, 0xFF))
            }};
        }

        let mut mid_uninit = MaybeUninit::<[__m256i; 15]>::uninit();
        let mid_vecs = mid_uninit.as_mut_ptr() as *mut __m256i;
        let mut p = enc_ptr.add(17);
        let p_end = enc_ptr.add(enc_len);

        // ---- Channel 0: Decode Mid into `mid_vecs[0..15]` ----
        if m_nibs == 0 {
            for blk in 0..15usize {
                mid_vecs.add(blk).write(zero256);
            }
        } else {
            let mut nibs = m_nibs;
            match m_ord {
                0 => {
                    for blk in 0..15usize {
                        let n = (nibs & 0x0F) as u8;
                        nibs >>= 4;
                        let v = unpack8_unzigzag!(p, p_end, n);
                        mid_vecs.add(blk).write(v);
                    }
                }
                1 => {
                    let mut carry = zero256;
                    for blk in 0..15usize {
                        let n = (nibs & 0x0F) as u8;
                        nibs >>= 4;
                        if n == 0 {
                            mid_vecs.add(blk).write(carry);
                            continue;
                        }
                        let res = unpack8_unzigzag!(p, p_end, n);
                        let p1 = local_prefix_sum8_avx2!(res);
                        let p1_last = bcast7_avx2!(p1);
                        let x = _mm256_add_epi32(p1, carry);
                        carry = _mm256_add_epi32(carry, p1_last);
                        mid_vecs.add(blk).write(x);
                    }
                }
                _ => {
                    let n0 = (nibs & 0x0F) as u8;
                    nibs >>= 4;
                    let res0 = unpack8_unzigzag!(p, p_end, n0);
                    let x0_bcast = _mm256_broadcastd_epi32(_mm256_castsi256_si128(res0));
                    let d1_in0 = _mm256_and_si256(res0, mask_not_lane0);
                    let p1_0 = local_prefix_sum8_avx2!(d1_in0);
                    let p2_0 = local_prefix_sum8_avx2!(p1_0);
                    let x_0 = _mm256_add_epi32(p2_0, x0_bcast);
                    mid_vecs.write(x_0);
                    let mut carry_d1 = bcast7_avx2!(p1_0);
                    let mut carry_x = bcast7_avx2!(x_0);

                    for blk in 1..15usize {
                        let n = (nibs & 0x0F) as u8;
                        nibs >>= 4;
                        let d1 = if n == 0 {
                            carry_d1
                        } else {
                            let res = unpack8_unzigzag!(p, p_end, n);
                            let p1 = local_prefix_sum8_avx2!(res);
                            let p1_last = bcast7_avx2!(p1);
                            let d1_v = _mm256_add_epi32(p1, carry_d1);
                            carry_d1 = _mm256_add_epi32(carry_d1, p1_last);
                            d1_v
                        };
                        let x_local = local_prefix_sum8_avx2!(d1);
                        let x_local_last = bcast7_avx2!(x_local);
                        let x = _mm256_add_epi32(x_local, carry_x);
                        carry_x = _mm256_add_epi32(carry_x, x_local_last);
                        mid_vecs.add(blk).write(x);
                    }
                }
            }
        }

        // ---- Channel 1: Decode Side fused directly with Mid-Side inverse + i16 range check ----
        let mask_lo16 = _mm256_set1_epi32(0x0000_FFFF);
        let bias256 = _mm256_set1_epi32(32_768);
        let mut v_or = zero256;

        macro_rules! emit_side_ymm {
            ($blk:expr, $s_vec:expr) => {{
                let m = mid_vecs.add($blk).read();
                let s = $s_vec;
                let r = _mm256_sub_epi32(m, _mm256_srai_epi32(s, 1));
                let l = _mm256_add_epi32(r, s);
                v_or = _mm256_or_si256(
                    v_or,
                    _mm256_or_si256(_mm256_add_epi32(l, bias256), _mm256_add_epi32(r, bias256)),
                );
                let packed = _mm256_or_si256(
                    _mm256_and_si256(l, mask_lo16),
                    _mm256_slli_epi32(r, 16),
                );
                _mm256_storeu_si256(out_ptr.add($blk * 16) as *mut __m256i, packed);
            }};
        }

        if s_nibs == 0 {
            for blk in 0..15usize {
                let m = mid_vecs.add(blk).read();
                v_or = _mm256_or_si256(v_or, _mm256_add_epi32(m, bias256));
                let packed = _mm256_or_si256(
                    _mm256_and_si256(m, mask_lo16),
                    _mm256_slli_epi32(m, 16),
                );
                _mm256_storeu_si256(out_ptr.add(blk * 16) as *mut __m256i, packed);
            }
        } else {
            let mut nibs = s_nibs;
            match s_ord {
                0 => {
                    for blk in 0..15usize {
                        let n = (nibs & 0x0F) as u8;
                        nibs >>= 4;
                        let s = unpack8_unzigzag!(p, p_end, n);
                        emit_side_ymm!(blk, s);
                    }
                    let _ = p;
                }
                1 => {
                    let mut carry = zero256;
                    for blk in 0..15usize {
                        let n = (nibs & 0x0F) as u8;
                        nibs >>= 4;
                        if n == 0 {
                            emit_side_ymm!(blk, carry);
                            continue;
                        }
                        let res = unpack8_unzigzag!(p, p_end, n);
                        let p1 = local_prefix_sum8_avx2!(res);
                        let p1_last = bcast7_avx2!(p1);
                        let s = _mm256_add_epi32(p1, carry);
                        carry = _mm256_add_epi32(carry, p1_last);
                        emit_side_ymm!(blk, s);
                    }
                    let _ = p;
                }
                _ => {
                    let n0 = (nibs & 0x0F) as u8;
                    nibs >>= 4;
                    let res0 = unpack8_unzigzag!(p, p_end, n0);
                    let x0_bcast = _mm256_broadcastd_epi32(_mm256_castsi256_si128(res0));
                    let d1_in0 = _mm256_and_si256(res0, mask_not_lane0);
                    let p1_0 = local_prefix_sum8_avx2!(d1_in0);
                    let p2_0 = local_prefix_sum8_avx2!(p1_0);
                    let s_0 = _mm256_add_epi32(p2_0, x0_bcast);
                    emit_side_ymm!(0usize, s_0);
                    let mut carry_d1 = bcast7_avx2!(p1_0);
                    let mut carry_x = bcast7_avx2!(s_0);

                    if nibs == 0 && _mm_cvtsi128_si32(_mm256_castsi256_si128(carry_d1)) == 0 {
                        for blk in 1..15usize {
                            emit_side_ymm!(blk, carry_x);
                        }
                    } else {
                        for blk in 1..15usize {
                            let n = (nibs & 0x0F) as u8;
                            nibs >>= 4;
                            let d1 = if n == 0 {
                                carry_d1
                            } else {
                                let res = unpack8_unzigzag!(p, p_end, n);
                                let p1 = local_prefix_sum8_avx2!(res);
                                let p1_last = bcast7_avx2!(p1);
                                let d1_v = _mm256_add_epi32(p1, carry_d1);
                                carry_d1 = _mm256_add_epi32(carry_d1, p1_last);
                                d1_v
                            };
                            let s_local = local_prefix_sum8_avx2!(d1);
                            let s_local_last = bcast7_avx2!(s_local);
                            let s = _mm256_add_epi32(s_local, carry_x);
                            carry_x = _mm256_add_epi32(carry_x, s_local_last);
                            emit_side_ymm!(blk, s);
                        }
                        let _ = p;
                    }
                }
            }
        }

        let or128 = _mm_or_si128(
            _mm256_castsi256_si128(v_or),
            _mm256_extracti128_si256(v_or, 1),
        );
        let or64 = _mm_or_si128(or128, _mm_srli_si128(or128, 8));
        let or32 = _mm_or_si128(or64, _mm_srli_si128(or64, 4));
        if (_mm_cvtsi128_si32(or32) as u32) > 65_535 {
            return Err("Corrupt LPC residual out of i16 range");
        }
        Ok(())
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
unsafe fn decode_lossless_adaptive_avx512(
    encoded: &[u8],
    m_ord: u8,
    s_ord: u8,
    out_pcm: &mut [i16; SUBFRAME_STEREO_SAMPLES],
) -> Result<(), &'static str> {
    unsafe {
        use core::arch::x86_64::*;

        // Precomputed per-bit-width ZMM right-shift counts for 8 lanes:
        // - For bw in 1..=7: all 8 lanes come from a single u64 at `ptr`: shifts [0, bw, 2*bw, ..., 7*bw].
        // - For bw in 9..=14: lanes 0..4 come from u64 at `ptr` (shifts [0, bw, 2*bw, 3*bw]),
        //   lanes 4..8 come from u64 at `ptr + (4*bw)/8` (shifts [rem, rem+bw, rem+2*bw, rem+3*bw], rem = (4*bw)&7).
        #[repr(align(64))]
        struct ShiftLut([[i64; 8]; 15]);
        static SHIFT_LUT: ShiftLut = ShiftLut([
            [0, 0, 0, 0, 0, 0, 0, 0],       // 0 (unused)
            [0, 1, 2, 3, 4, 5, 6, 7],       // 1
            [0, 2, 4, 6, 8, 10, 12, 14],    // 2
            [0, 3, 6, 9, 12, 15, 18, 21],   // 3
            [0, 4, 8, 12, 16, 20, 24, 28],  // 4
            [0, 5, 10, 15, 20, 25, 30, 35], // 5
            [0, 6, 12, 18, 24, 30, 36, 42], // 6
            [0, 7, 14, 21, 28, 35, 42, 49], // 7
            [0, 0, 0, 0, 0, 0, 0, 0],       // 8 (vpmovzxbd fast path)
            [0, 9, 18, 27, 4, 13, 22, 31],  // 9  (4*9=36 -> off=4, rem=4)
            [0, 10, 20, 30, 0, 10, 20, 30], // 10 (4*10=40 -> off=5, rem=0)
            [0, 11, 22, 33, 4, 15, 26, 37], // 11 (4*11=44 -> off=5, rem=4)
            [0, 12, 24, 36, 0, 12, 24, 36], // 12 (4*12=48 -> off=6, rem=0)
            [0, 13, 26, 39, 4, 17, 30, 43], // 13 (4*13=52 -> off=6, rem=4)
            [0, 14, 28, 42, 0, 14, 28, 42], // 14 (4*14=56 -> off=7, rem=0)
        ]);

        let zero256 = _mm256_setzero_si256();
        let ones256 = _mm256_set1_epi32(1);
        let enc_ptr = encoded.as_ptr();
        let enc_len = encoded.len();

        // Unpack 8 zigzag-encoded samples and un-zigzag into 8 signed i32 lanes in YMM.
        #[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
        #[inline]
        unsafe fn unpack_unzigzag8(
            enc_ptr: *const u8,
            enc_len: usize,
            cursor: &mut usize,
            bw: u8,
            zero256: __m256i,
            ones256: __m256i,
        ) -> Result<__m256i, &'static str> {
            unsafe {
                if bw == 0 {
                    return Ok(zero256);
                }
                let c = *cursor;
                let block_bytes = bw as usize;
                if c + block_bytes > enc_len {
                    return Err("Truncated adaptive LPC block payload");
                }
                *cursor = c + block_bytes;
                let p = enc_ptr.add(c);
                let zz: __m256i = if bw == 8 {
                    _mm256_cvtepu8_epi32(_mm_loadl_epi64(p as *const __m128i))
                } else if bw == 16 {
                    _mm256_cvtepu16_epi32(_mm_loadu_si128(p as *const __m128i))
                } else if bw < 8 {
                    let w = if c + 8 <= enc_len {
                        u64::from_le((p as *const u64).read_unaligned())
                    } else {
                        let mut tmp = [0u8; 8];
                        core::ptr::copy_nonoverlapping(p, tmp.as_mut_ptr(), block_bytes);
                        u64::from_le_bytes(tmp)
                    };
                    let shifts = _mm512_load_si512(SHIFT_LUT.0[block_bytes].as_ptr() as *const __m512i);
                    let shifted = _mm512_srlv_epi64(_mm512_set1_epi64(w as i64), shifts);
                    let mask = _mm256_set1_epi32(((1u32 << bw) - 1) as i32);
                    _mm256_and_si256(_mm512_cvtepi64_epi32(shifted), mask)
                } else {
                    // bw in 9..=14
                    let off = (block_bytes * 4) >> 3;
                    let (w0, w1) = if c + off + 8 <= enc_len {
                        (
                            u64::from_le((p as *const u64).read_unaligned()),
                            u64::from_le((p.add(off) as *const u64).read_unaligned()),
                        )
                    } else {
                        let mut tmp = [0u8; 16];
                        core::ptr::copy_nonoverlapping(p, tmp.as_mut_ptr(), block_bytes);
                        (
                            u64::from_le((tmp.as_ptr() as *const u64).read_unaligned()),
                            u64::from_le((tmp.as_ptr().add(off) as *const u64).read_unaligned()),
                        )
                    };
                    let v0 = _mm512_set1_epi64(w0 as i64);
                    let v = _mm512_mask_mov_epi64(v0, 0xF0, _mm512_set1_epi64(w1 as i64));
                    let shifts = _mm512_load_si512(SHIFT_LUT.0[block_bytes].as_ptr() as *const __m512i);
                    let shifted = _mm512_srlv_epi64(v, shifts);
                    let mask = _mm256_set1_epi32(((1u32 << bw) - 1) as i32);
                    _mm256_and_si256(_mm512_cvtepi64_epi32(shifted), mask)
                };
                // Un-zigzag: (zz >> 1) ^ -(zz & 1)
                Ok(_mm256_xor_si256(
                    _mm256_srli_epi32(zz, 1),
                    _mm256_sub_epi32(zero256, _mm256_and_si256(zz, ones256)),
                ))
            }
        }

        // 8-lane inclusive wrapping i32 prefix sum in YMM (4 instructions!).
        #[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
        #[inline]
        unsafe fn prefix_sum8_epi32(v: __m256i, carry: __m256i, zero256: __m256i) -> (__m256i, __m256i) {
            let s1 = _mm256_add_epi32(v, _mm256_slli_si256(v, 4));
                let s2 = _mm256_add_epi32(s1, _mm256_slli_si256(s1, 8));
                let lo3 = _mm256_shuffle_epi32(s2, 0xFF);
                let hi_add = _mm256_permute2x128_si256(zero256, lo3, 0x20);
                let pref = _mm256_add_epi32(_mm256_add_epi32(s2, hi_add), carry);
            let last = _mm256_permutexvar_epi32(_mm256_set1_epi32(7), pref);
            (pref, last)
        }

        let mut mid_buf = [0i32; SUBFRAME_FRAMES];
        let mut side_buf = [0i32; SUBFRAME_FRAMES];
        let mut cursor = 17usize;
        let mut block_idx = 0usize;

        for (out_ch, order) in [(&mut mid_buf, m_ord), (&mut side_buf, s_ord)] {
            let ch_ptr = out_ch.as_mut_ptr();
            let mut next_bw = || -> u8 {
                let packed_w = *enc_ptr.add(2 + (block_idx >> 1));
                let nib = if (block_idx & 1) == 0 {
                    packed_w & 0x0F
                } else {
                    packed_w >> 4
                };
                block_idx += 1;
                if nib == 15 { 16 } else { nib }
            };

            match order {
                0 => {
                    for b in 0..15usize {
                        let bw = next_bw();
                        let v = unpack_unzigzag8(enc_ptr, enc_len, &mut cursor, bw, zero256, ones256)?;
                        _mm256_storeu_si256(ch_ptr.add(b * 8) as *mut __m256i, v);
                    }
                }
                1 => {
                    let mut carry = zero256;
                    for b in 0..15usize {
                        let bw = next_bw();
                        let res = unpack_unzigzag8(enc_ptr, enc_len, &mut cursor, bw, zero256, ones256)?;
                        let (vals, next_carry) = prefix_sum8_epi32(res, carry, zero256);
                        _mm256_storeu_si256(ch_ptr.add(b * 8) as *mut __m256i, vals);
                        carry = next_carry;
                    }
                }
                _ => {
                    // Block 0: res[0] = x[0], res[1] = d1[1], res[2..8] = d1[k] - d1[k-1].
                    let bw0 = next_bw();
                    let res0 = unpack_unzigzag8(enc_ptr, enc_len, &mut cursor, bw0, zero256, ones256)?;
                    let x0_bcast = _mm256_permutexvar_epi32(zero256, res0);
                    let d1_in0 = _mm256_maskz_mov_epi32(0xFE, res0);
                    let (d1_0, mut carry_d1) = prefix_sum8_epi32(d1_in0, zero256, zero256);
                    let (x_0, mut carry_x) = prefix_sum8_epi32(d1_0, x0_bcast, zero256);
                    _mm256_storeu_si256(ch_ptr as *mut __m256i, x_0);

                    for b in 1..15usize {
                        let bw = next_bw();
                        let res = unpack_unzigzag8(enc_ptr, enc_len, &mut cursor, bw, zero256, ones256)?;
                        let (d1, next_d1) = prefix_sum8_epi32(res, carry_d1, zero256);
                        let (x, next_x) = prefix_sum8_epi32(d1, carry_x, zero256);
                        _mm256_storeu_si256(ch_ptr.add(b * 8) as *mut __m256i, x);
                        carry_d1 = next_d1;
                        carry_x = next_x;
                    }
                }
            }
        }

        if cursor != enc_len {
            return Err("Trailing bytes after adaptive LPC subframe");
        }

        let range_or = reconstruct_mid_side_avx512(&mid_buf, &side_buf, out_pcm);
        if range_or > 65_535 {
            return Err("Corrupt LPC residual out of i16 range");
        }
        Ok(())
    }
}

#[inline(never)]
fn decode_lossless_adaptive_scalar(
    encoded: &[u8],
    m_ord: u8,
    s_ord: u8,
    out_pcm: &mut [i16; SUBFRAME_STEREO_SAMPLES],
) -> Result<(), &'static str> {
    let mut mid_buf = [0i32; SUBFRAME_FRAMES];
    let mut side_buf = [0i32; SUBFRAME_FRAMES];
    let mut cursor = 17usize;
    let mut block_idx = 0usize;

    for (out_ch, order) in [(&mut mid_buf, m_ord), (&mut side_buf, s_ord)] {
        let mut blk = [0u32; 8];
        let mut read_blk = |blk: &mut [u32; 8]| -> Result<(), &'static str> {
        let packed_w = encoded[2 + (block_idx >> 1)];
        let nib = if (block_idx & 1) == 0 {
            packed_w & 0x0F
        } else {
            packed_w >> 4
        };
        block_idx += 1;
        let bit_width = if nib == 15 { 16 } else { nib };
        if bit_width == 0 {
            *blk = [0u32; 8];
        } else {
            let block_bytes = bit_width as usize;
            if cursor + block_bytes > encoded.len() {
            return Err("Truncated adaptive LPC block payload");
            }
            unpack_block8_u64(encoded, cursor, bit_width, blk);
            cursor += block_bytes;
        }
        Ok(())
        };

        match order {
        0 => {
            let mut b = 0usize;
            while b < SUBFRAME_FRAMES {
            read_blk(&mut blk)?;
            for k in 0..8usize {
                out_ch[b + k] = zigzag_decode(blk[k]);
            }
            b += 8;
            }
        }
        1 => {
            read_blk(&mut blk)?;
            let mut prev1 = zigzag_decode(blk[0]);
            out_ch[0] = prev1;
            for k in 1..8usize {
            prev1 = prev1.wrapping_add(zigzag_decode(blk[k]));
            out_ch[k] = prev1;
            }
            let mut b = 8usize;
            while b < SUBFRAME_FRAMES {
            read_blk(&mut blk)?;
            for k in 0..8usize {
                prev1 = prev1.wrapping_add(zigzag_decode(blk[k]));
                out_ch[b + k] = prev1;
            }
            b += 8;
            }
        }
        _ => {
            read_blk(&mut blk)?;
            let mut prev2 = zigzag_decode(blk[0]);
            let mut prev1 = prev2.wrapping_add(zigzag_decode(blk[1]));
            out_ch[0] = prev2;
            out_ch[1] = prev1;
            for k in 2..8usize {
            let pred = prev1.wrapping_shl(1).wrapping_sub(prev2);
            let cur = pred.wrapping_add(zigzag_decode(blk[k]));
            out_ch[k] = cur;
            prev2 = prev1;
            prev1 = cur;
            }
            let mut b = 8usize;
            while b < SUBFRAME_FRAMES {
            read_blk(&mut blk)?;
            for k in 0..8usize {
                let pred = prev1.wrapping_shl(1).wrapping_sub(prev2);
                let cur = pred.wrapping_add(zigzag_decode(blk[k]));
                out_ch[b + k] = cur;
                prev2 = prev1;
                prev1 = cur;
            }
            b += 8;
            }
        }
        }
    }
    if cursor != encoded.len() {
        return Err("Trailing bytes after adaptive LPC subframe");
    }

    let mut range_or = 0u32;
    for i in 0..SUBFRAME_FRAMES {
        let mid = mid_buf[i];
        let side = side_buf[i];
        let r = mid.wrapping_sub(side >> 1);
        let l = r.wrapping_add(side);
        range_or |= (l.wrapping_add(32_768) | r.wrapping_add(32_768)) as u32;
        out_pcm[i * 2] = l as i16;
        out_pcm[i * 2 + 1] = r as i16;
    }
    if range_or > 65_535 {
        return Err("Corrupt LPC residual out of i16 range");
    }
    Ok(())
}

/// Decode a lossless subframe (`TAG_RAW_PCM16`, `TAG_LPC_PACKED`, or
/// `TAG_LPC_ADAPTIVE`) back into 240 bit-exact stereo i16 samples.
pub fn decode_lossless_subframe(
    encoded: &[u8],
    out_pcm: &mut [i16; SUBFRAME_STEREO_SAMPLES],
) -> Result<(), &'static str> {
    if encoded.is_empty() {
        return Err("Empty lossless subframe");
    }

    if encoded[0] == TAG_RAW_PCM16 {
        // A raw fallback is always exactly one tag plus 480 PCM bytes.
        // Anything else is corrupt or carries unexpected trailing data.
        if encoded.len() != MAX_LOSSLESS_SUBFRAME_BYTES {
            return Err("Invalid raw PCM16 subframe length");
        }
        decode_raw_pcm16_bytes(&encoded[1..MAX_LOSSLESS_SUBFRAME_BYTES], out_pcm);
        return Ok(());
    }

    if encoded[0] == TAG_LPC_ADAPTIVE {
        if encoded.len() < 17 {
            return Err("Truncated adaptive LPC header");
        }
        let orders = encoded[1];
        if (orders & 0xF0) != 0 {
            return Err("Invalid adaptive LPC order flags");
        }
        let m_ord = orders & 0x03;
        let s_ord = (orders >> 2) & 0x03;
        if m_ord > 2 || s_ord > 2 {
            return Err("Invalid adaptive LPC predictor order");
        }

        #[cfg(target_arch = "x86_64")]
        {
            let f = cpu_feat_flags();
            if (f & CPU_FEAT_AVX512_F_BW_VL_BMI2) != 0 {
                // SAFETY: Validated header + orders; gated by 1-to-1 AVX-512F+BW+VL+BMI2 detection.
                return unsafe {
                    decode_lossless_adaptive_avx512_bmi2(encoded, m_ord, s_ord, out_pcm)
                };
            }
            if (f & CPU_FEAT_AVX512_F_BW_VL) != 0 {
                // SAFETY: Validated header + orders; gated by 1-to-1 AVX-512F+BW+VL detection.
                return unsafe { decode_lossless_adaptive_avx512(encoded, m_ord, s_ord, out_pcm) };
            }
            if (f & CPU_FEAT_AVX2_BMI2) != 0 {
                // SAFETY: Validated header + orders; gated by 1-to-1 AVX2+BMI2 detection.
                return unsafe {
                    decode_lossless_adaptive_avx2_bmi2(encoded, m_ord, s_ord, out_pcm)
                };
            }
        }

        return decode_lossless_adaptive_scalar(encoded, m_ord, s_ord, out_pcm);
    }

    let mut mid_zz = [0u32; SUBFRAME_FRAMES];
    let mut side_zz = [0u32; SUBFRAME_FRAMES];
    let (m_order, s_order) = match encoded[0] {
        TAG_LPC_PACKED => {
            let mut cursor = 1usize;
            for channel_zz in [&mut mid_zz, &mut side_zz] {
                for block in channel_zz.as_chunks_mut::<8>().0 {
                    if cursor >= encoded.len() {
                        return Err("Truncated LPC block header");
                    }
                    let bit_width = encoded[cursor];
                    cursor += 1;

                    if bit_width == 0 {
                        block.fill(0);
                    } else {
                        let block_bytes = bit_width as usize;
                        if cursor + block_bytes > encoded.len() || block_bytes > 16 {
                            return Err("Truncated or invalid LPC block payload");
                        }
                        unpack_block8_u64(encoded, cursor, bit_width, block);
                        cursor += block_bytes;
                    }
                }
            }
            if cursor != encoded.len() {
                return Err("Trailing bytes after LPC subframe");
            }
            (2u8, 2u8)
        }
        _ => return Err("Unknown lossless subframe tag"),
    };

    let mut mid_buf = [0i32; SUBFRAME_FRAMES];
    let mut side_buf = [0i32; SUBFRAME_FRAMES];
    decode_channel_lpc(&mid_zz, m_order, &mut mid_buf);
    decode_channel_lpc(&side_zz, s_order, &mut side_buf);

    let mut range_or = 0u32;
    for i in 0..SUBFRAME_FRAMES {
        let mid = mid_buf[i];
        let side = side_buf[i];
        let r = mid.wrapping_sub(side >> 1);
        let l = r.wrapping_add(side);

        range_or |= (l.wrapping_add(32_768) | r.wrapping_add(32_768)) as u32;
        out_pcm[i * 2] = l as i16;
        out_pcm[i * 2 + 1] = r as i16;
    }
    if range_or > 65_535 {
        return Err("Corrupt LPC residual out of i16 range");
    }

    Ok(())
}

/// Encode a stateless Hybrid Exact-LPC (`shift=0`) / 9-bit LPC-RED (`shift=7`)
/// backup subframe into `out`.
///
/// Layout: `[TAG_LPC_RED, shift, <lossless subframe payload>]`.
/// - When `exact_encoded` (or a fresh lossless encode of `pcm_stereo`) fits
///   within `max_bytes` (including the 2-byte header), emits `shift = 0` for
///   100% bit-exact lossless recovery.
/// - Otherwise right-shifts every sample by `shift = 7` (rounded 9-bit signed
///   PCM, ~54 dB SNR, completely stateless across subframes) and encodes via
///   [`encode_lossless_subframe`].
pub fn encode_lpc_red_subframe(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    exact_encoded: Option<&[u8]>,
    max_bytes: usize,
    out: &mut [u8],
) -> Option<usize> {
    let limit = max_bytes.min(out.len());
    if limit < 3 {
        return None;
    }

    let mut tmp = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let exact_slice = if let Some(pre) = exact_encoded {
        pre
    } else {
        let len = encode_lossless_subframe(pcm_stereo, &mut tmp);
        &tmp[..len]
    };

    if !exact_slice.is_empty() && 2 + exact_slice.len() <= limit {
        out[0] = TAG_LPC_RED;
        out[1] = 0;
        out[2..2 + exact_slice.len()].copy_from_slice(exact_slice);
        return Some(2 + exact_slice.len());
    }

    // Stateless 9-bit fallback (`shift = 7`): rounded quantization to [-256, 255].
    let mut shifted = [0i16; SUBFRAME_STEREO_SAMPLES];
    for (dst, &s) in shifted.iter_mut().zip(pcm_stereo.iter()) {
        *dst = ((s as i32 + 64) >> 7).clamp(-256, 255) as i16;
    }
    let q_len = encode_lossless_subframe(&shifted, &mut tmp);
    if 2 + q_len <= limit {
        out[0] = TAG_LPC_RED;
        out[1] = 7;
        out[2..2 + q_len].copy_from_slice(&tmp[..q_len]);
        Some(2 + q_len)
    } else {
        None
    }
}

/// Decode a stateless Hybrid Exact-LPC / 9-bit LPC-RED backup subframe into
/// normalized `f32` stereo samples.
pub fn decode_lpc_red_to_f32(
    encoded: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if encoded.len() < 3 || encoded[0] != TAG_LPC_RED {
        return false;
    }
    let shift = encoded[1];
    if shift > 7 {
        return false;
    }
    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    if decode_lossless_subframe(&encoded[2..], &mut pcm).is_err() {
        return false;
    }
    if shift == 0 {
        for (dst, &s) in out_f32.iter_mut().zip(pcm.iter()) {
            *dst = (s as f32) * (1.0 / 32_768.0);
        }
    } else {
        for (dst, &s) in out_f32.iter_mut().zip(pcm.iter()) {
            let s16 = ((s as i32) << shift).clamp(-32_768, 32_767);
            *dst = (s16 as f32) * (1.0 / 32_768.0);
        }
    }
    true
}

// =============================================================================
// Ultra-Fast Stereo IMA-ADPCM Codec for [N-1] and [N-2] Piggybacked FEC Backups
// =============================================================================

const IMA_INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Byte 4 marker ranges for FEC frames.
///
/// - `0x00`: pre-nb16 layout. Right channel shares the left initial index.
/// - `0x80..=0xD8`: nb16 layout. Bits 0..6 carry the right initial index.
/// - `0xD9..=0xFE`: late-transient layout. The low bits encode an onset
///   bucket; both channels share one transient-sized initial index and the
///   zero deadzone holds the predictor still through the silent lead-in.
/// - `0xFF`: reserved.
///
/// Choosing values old encoders never wrote keeps new decoders bit-exact on
/// every legacy payload while giving late-transient frames their own mode.
const FEC_RIGHT_INDEX_MARKER_MAX: u8 = 0xD8;
const FEC_TRANSIENT_MARKER_BASE: u8 = 0xD9;
const FEC_TRANSIENT_MARKER_MAX: u8 = 0xFC;
const FEC_TRANSIENT_BUCKETS: usize = 12;

/// Map an onset sample to the bucket stored in the byte-4 marker.
#[inline]
fn fec_onset_bucket(onset_k: usize) -> usize {
    ((onset_k * FEC_TRANSIENT_BUCKETS) / SUBFRAME_FRAMES).min(FEC_TRANSIENT_BUCKETS - 1)
}

/// Recover the onset sample both encoder and decoder use for the deadzone.
/// Floor division ensures `deadzone_until <= onset_k` so the onset sample is
/// never suppressed by the lead-in deadzone.
#[inline]
fn fec_bucket_onset(bucket: usize) -> usize {
    (bucket * SUBFRAME_FRAMES) / FEC_TRANSIENT_BUCKETS
}

#[inline(always)]
fn encode_adpcm_sample(
    sample: i16,
    pred: &mut i32,
    idx: &mut i8,
    min_idx: i8,
    zero_deadzone: bool,
) -> u8 {
    let step_idx = *idx as usize;
    let step = IMA_STEP_TABLE[step_idx];
    let raw_diff = (sample as i32) - *pred;
    let sign = u8::from(raw_diff < 0) << 3;
    let mut diff = raw_diff.abs();
    let mut mag = 0u8;
    if diff >= step {
        mag |= 4;
        diff -= step;
    }
    let s2 = step >> 1;
    if diff >= s2 {
        mag |= 2;
        diff -= s2;
    }
    if diff >= (step >> 2) {
        mag |= 1;
    }
    let nibble = sign | mag;
    // Mid-tread zero deadzone: when magnitude nibble is 0 (`|diff| < step / 4`),
    // keep the predictor stationary so a large transient-sized `step` does not
    // inject a `step / 8` (up to 4,095 LSB) jump during a silent lead-in.
    let delta = if zero_deadzone && mag == 0 {
        0
    } else {
        IMA_SIGNED_VPDIFF_TABLE[step_idx][nibble as usize]
    };
    *pred = (*pred + delta).clamp(-32768, 32767);
    *idx = (*idx + IMA_INDEX_TABLE[nibble as usize]).clamp(min_idx, 88);
    nibble
}

/// Precomputed bit-exact signed IMA-ADPCM step deltas `[step_idx][nibble & 0x0F]`,
/// eliminating 4 data-dependent branches per decoded sample.
const IMA_SIGNED_VPDIFF_TABLE: [[i32; 16]; 89] = {
    let mut table = [[0i32; 16]; 89];
    let mut idx = 0usize;
    while idx < 89 {
        let step = IMA_STEP_TABLE[idx];
        let mut nib = 0usize;
        while nib < 16 {
            let mut vpdiff = step >> 3;
            if (nib & 4) != 0 {
                vpdiff += step;
            }
            if (nib & 2) != 0 {
                vpdiff += step >> 1;
            }
            if (nib & 1) != 0 {
                vpdiff += step >> 2;
            }
            table[idx][nib] = if (nib & 8) != 0 { -vpdiff } else { vpdiff };
            nib += 1;
        }
        idx += 1;
    }
    table
};

#[inline(always)]
fn decode_adpcm_sample(
    nibble: u8,
    pred: &mut i32,
    idx: &mut i8,
    min_idx: i8,
    zero_deadzone: bool,
) -> i16 {
    let nib = (nibble & 0x0F) as usize;
    let delta = if zero_deadzone && (nib & 7) == 0 {
        0
    } else {
        IMA_SIGNED_VPDIFF_TABLE[*idx as usize][nib]
    };
    *pred = (*pred + delta).clamp(-32768, 32767);
    *idx = (*idx + IMA_INDEX_TABLE[nib]).clamp(min_idx, 88);
    *pred as i16
}

/// Precomputed 1-step next ADPCM step index `[idx][nib & 7]` (712 bytes, L1-resident).
const IMA_NEXT_IDX_1: [[u8; 8]; 89] = {
    let mut table = [[0u8; 8]; 89];
    let mut idx = 0usize;
    while idx < 89 {
        let mut nib = 0usize;
        while nib < 8 {
            let next = idx as i32 + IMA_INDEX_TABLE[nib] as i32;
            table[idx][nib] = if next < 0 {
                0
            } else if next > 88 {
                88
            } else {
                next as u8
            };
            nib += 1;
        }
        idx += 1;
    }
    table
};

/// Precomputed 2-step next ADPCM step index scaled by 64 (row stride of `IMA_NEXT_IDX_2_SCALED`
/// in `u16` elements), eliminating `shl` from the critical path.
/// Layout: `IMA_NEXT_IDX_2_SCALED[idx * 64 + ((n0 & 7) << 3) + (n1 & 7)] = next_idx * 64`.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
const IMA_NEXT_IDX_2_SCALED: [u16; 89 * 64] = {
    let mut table = [0u16; 89 * 64];
    let mut idx = 0usize;
    while idx < 89 {
        let mut n0 = 0usize;
        while n0 < 8 {
            let mid = IMA_NEXT_IDX_1[idx][n0] as usize;
            let mut n1 = 0usize;
            while n1 < 8 {
                table[idx * 64 + ((n0 << 3) | n1)] = (IMA_NEXT_IDX_1[mid][n1] as u16) << 6;
                n1 += 1;
            }
            n0 += 1;
        }
        idx += 1;
    }
    table
};

/// Precomputed bit-exact signed IMA-ADPCM step deltas as `i16` for `idx <= 81`
/// (where `|delta| <= 31533 <= i16::MAX`), enabling single-cycle `vpaddsw` saturating
/// addition in the FEC decoder hot loop.
const IMA_SIGNED_VPDIFF_I16_TABLE: [[i16; 16]; 82] = {
    let mut table = [[0i16; 16]; 82];
    let mut idx = 0usize;
    while idx < 82 {
        let mut nib = 0usize;
        while nib < 16 {
            table[idx][nib] = IMA_SIGNED_VPDIFF_TABLE[idx][nib] as i16;
            nib += 1;
        }
        idx += 1;
    }
    table
};

/// Precomputed packed 1-step next ADPCM state: `(next_idx as u32) | ((next_step as u32) << 16)`.
/// Eliminates the back-to-back `IMA_NEXT_IDX_1 -> IMA_STEP_TABLE` L1 pointer chase when `diff >= step`.
const IMA_NEXT_STATE: [[u32; 8]; 89] = {
    let mut table = [[0u32; 8]; 89];
    let mut idx = 0usize;
    while idx < 89 {
        let mut nib = 0usize;
        while nib < 8 {
            let next = IMA_NEXT_IDX_1[idx][nib] as usize;
            let step = IMA_STEP_TABLE[next] as u32;
            table[idx][nib] = (next as u32) | (step << 16);
            nib += 1;
        }
        idx += 1;
    }
    table
};

/// Fast bit-exact single-channel IMA-ADPCM encode step (`deadzone == false`, `min_idx == 0`).
/// Splits on `diff < step` (`mag < 4`, the common steady-state case):
/// - When `diff < step`, `next_idx = idx.saturating_sub(1)` is independent of `b1`/`b0`,
///   allowing the out-of-order CPU to fetch `IMA_STEP_TABLE[next_idx]` in parallel with
///   quantizing `b1`/`b0` and updating `pred`.
/// - When `diff >= step`, `IMA_NEXT_STATE[idx][mag]` fetches `(next_idx, next_step)` in 1 load.
#[inline(always)]
fn encode_adpcm_step_fast(sample: i16, pred: &mut i32, idx: &mut usize, step: &mut i32) -> u8 {
    let st = *step;
    let s = sample as i32;
    let raw = s - *pred;
    let s2 = st >> 1;
    let s4 = st >> 2;
    let s8 = st >> 3;

    let mut next_pred: i32;
    let nib: u8;
    if raw >= 0 {
        let mut d = raw;
        let mag: usize;
        if d < st {
            let next_idx = (*idx).saturating_sub(1);
            *idx = next_idx;
            // SAFETY: `next_idx <= *idx <= 88`.
            *step = unsafe { *IMA_STEP_TABLE.get_unchecked(next_idx) };
            let mut m = 0usize;
            if d >= s2 {
                m = 2;
                d -= s2;
            }
            if d >= s4 {
                m |= 1;
                d -= s4;
            }
            mag = m;
        } else {
            d -= st;
            let mut m = 4usize;
            if d >= s2 {
                m = 6;
                d -= s2;
            }
            if d >= s4 {
                m |= 1;
                d -= s4;
            }
            mag = m;
            // SAFETY: `*idx <= 88` and `mag <= 7`.
            let st_next = unsafe { *IMA_NEXT_STATE.get_unchecked(*idx).get_unchecked(mag) };
            *idx = (st_next & 0xFFFF) as usize;
            *step = (st_next >> 16) as i32;
        }
        next_pred = (s + s8) - d;
        nib = mag as u8;
    } else {
        let mut d = -raw;
        let mag: usize;
        if d < st {
            let next_idx = (*idx).saturating_sub(1);
            *idx = next_idx;
            // SAFETY: `next_idx <= *idx <= 88`.
            *step = unsafe { *IMA_STEP_TABLE.get_unchecked(next_idx) };
            let mut m = 0usize;
            if d >= s2 {
                m = 2;
                d -= s2;
            }
            if d >= s4 {
                m |= 1;
                d -= s4;
            }
            mag = m;
        } else {
            d -= st;
            let mut m = 4usize;
            if d >= s2 {
                m = 6;
                d -= s2;
            }
            if d >= s4 {
                m |= 1;
                d -= s4;
            }
            mag = m;
            // SAFETY: `*idx <= 88` and `mag <= 7`.
            let st_next = unsafe { *IMA_NEXT_STATE.get_unchecked(*idx).get_unchecked(mag) };
            *idx = (st_next & 0xFFFF) as usize;
            *step = (st_next >> 16) as i32;
        }
        next_pred = (s - s8) + d;
        nib = 8 | (mag as u8);
    }
    if ((next_pred + 32768) as u32) > 65535 {
        next_pred = next_pred.clamp(-32768, 32767);
    }
    *pred = next_pred;
    nib
}

/// Scalar GPR loop for the 119 stereo ADPCM frames (`deadzone_until == 0`).
/// Kept outside AVX-512 `#[target_feature]` so LLVM does not SLP-vectorize L+R into slow k-mask chains.
#[inline(never)]
fn encode_fec_adpcm_loop_gpr(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; ADPCM_FEC_BYTES],
    mut pred_l: i32,
    mut pred_r: i32,
    mut idx_l: usize,
    mut idx_r: usize,
) {
    let p = pcm_stereo.as_ptr();
    let out_ptr = out.as_mut_ptr();
    // SAFETY: `idx_l` and `idx_r` are clamped to `0..=88`.
    let mut step_l = unsafe { *IMA_STEP_TABLE.get_unchecked(idx_l) };
    let mut step_r = unsafe { *IMA_STEP_TABLE.get_unchecked(idx_r) };
    for i in 1..SUBFRAME_FRAMES {
        // SAFETY: `i` is in `1..120`, `pcm_stereo` has 240 elements, `out` has 124 bytes.
        unsafe {
            let sl = *p.add(i * 2);
            let sr = *p.add(i * 2 + 1);
            let nib_l = encode_adpcm_step_fast(sl, &mut pred_l, &mut idx_l, &mut step_l);
            let nib_r = encode_adpcm_step_fast(sr, &mut pred_r, &mut idx_r, &mut step_r);
            *out_ptr.add(4 + i) = nib_l | (nib_r << 4);
        }
    }
}

/// Self-contained 124-byte FEC encoder for a 2.5ms stereo subframe
pub fn encode_fec_subframe(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; ADPCM_FEC_BYTES],
) {
    #[cfg(target_arch = "x86_64")]
    {
        let f = cpu_feat_flags();
        if (f & CPU_FEAT_AVX512_F_BW_VL) != 0 {
            // SAFETY: Fixed-size arrays and gated by 1-to-1 AVX-512F+BW+VL detection.
            unsafe {
                encode_fec_subframe_avx512(pcm_stereo, out);
            }
            return;
        }
        if (f & CPU_FEAT_AVX2) != 0 {
            // SAFETY: Fixed-size arrays and gated by 1-to-1 AVX2 detection.
            unsafe {
                encode_fec_subframe_avx2(pcm_stereo, out);
            }
            return;
        }
    }
    encode_fec_subframe_scalar(pcm_stereo, out);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f", enable = "avx512bw", enable = "avx512vl")]
unsafe fn encode_fec_subframe_avx512(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; ADPCM_FEC_BYTES],
) {
    use std::arch::x86_64::*;

    let (early_slope_l, early_slope_r) = unsafe {
        let p = pcm_stereo.as_ptr();
        let prev0 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.cast()));
        let curr0 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(2).cast()));
        let diff0 = _mm512_abs_epi32(_mm512_sub_epi32(curr0, prev0));

        let prev1 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(14).cast()));
        let curr1 = _mm512_cvtepi16_epi32(_mm256_loadu_si256(p.add(16).cast()));
        let diff1 = _mm512_abs_epi32(_mm512_sub_epi32(curr1, prev1));

        let quiet_mask = _mm256_cmpgt_epi32_mask(
            _mm256_abs_epi32(_mm512_castsi512_si256(prev0)),
            _mm256_set1_epi32(SILENT_LEAD_IN_PEAK_LSB),
        );
        let early_quiet_4 = quiet_mask == 0;

        if early_quiet_4 {
            let v_thresh = _mm512_set1_epi32(ONSET_SLOPE_THRESHOLD);
            let m0 = _mm512_cmpgt_epi32_mask(diff0, v_thresh);
            if (m0 & 0x3F) == 0 {
                encode_fec_subframe_scalar(pcm_stereo, out);
                return;
            }
        }

        let dmax = _mm512_max_epi32(diff0, diff1);
        let v256 = _mm256_max_epi32(
            _mm512_castsi512_si256(dmax),
            _mm512_extracti64x4_epi64(dmax, 1),
        );
        let v128 = _mm_max_epi32(
            _mm256_castsi256_si128(v256),
            _mm256_extracti128_si256(v256, 1),
        );
        let v64 = _mm_max_epi32(v128, _mm_srli_si128(v128, 8));
        (_mm_cvtsi128_si32(v64), _mm_extract_epi32(v64, 1))
    };

    let init_l = IMA_STEP_TABLE
        .partition_point(|&s| s < early_slope_l)
        .min(IMA_STEP_TABLE.len() - 1);
    let init_r = IMA_STEP_TABLE
        .partition_point(|&s| s < early_slope_r)
        .min(IMA_STEP_TABLE.len() - 1);

    let l_tagged = (pcm_stereo[0] & !0x007F) | ((init_l as i16) & 0x007F);
    out[0..2].copy_from_slice(&l_tagged.to_le_bytes());
    out[2..4].copy_from_slice(&pcm_stereo[1].to_le_bytes());
    out[4] = 0x80 | (init_r as u8 & 0x7F);

    encode_fec_adpcm_loop_gpr(
        pcm_stereo,
        out,
        l_tagged as i32,
        pcm_stereo[1] as i32,
        init_l,
        init_r,
    );
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn encode_fec_subframe_avx2(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; ADPCM_FEC_BYTES],
) {
    use std::arch::x86_64::*;

    let (early_slope_l, early_slope_r) = unsafe {
        let p = pcm_stereo.as_ptr();
        let prev0 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.cast()));
        let curr0 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(2).cast()));
        let diff0 = _mm256_abs_epi32(_mm256_sub_epi32(curr0, prev0));

        let quiet_cmp = _mm256_cmpgt_epi32(
            _mm256_abs_epi32(prev0),
            _mm256_set1_epi32(SILENT_LEAD_IN_PEAK_LSB),
        );
        let early_quiet_4 = _mm256_movemask_ps(_mm256_castsi256_ps(quiet_cmp)) == 0;

        if early_quiet_4 {
            let v_thresh = _mm256_set1_epi32(ONSET_SLOPE_THRESHOLD);
            let m0 =
                _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(diff0, v_thresh))) as u32;
            if (m0 & 0x3F) == 0 {
                encode_fec_subframe_scalar(pcm_stereo, out);
                return;
            }
        }

        let prev1 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(8).cast()));
        let curr1 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(10).cast()));
        let diff1 = _mm256_abs_epi32(_mm256_sub_epi32(curr1, prev1));

        let prev2 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(16).cast()));
        let curr2 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(18).cast()));
        let diff2 = _mm256_abs_epi32(_mm256_sub_epi32(curr2, prev2));

        let prev3 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(22).cast()));
        let curr3 = _mm256_cvtepi16_epi32(_mm_loadu_si128(p.add(24).cast()));
        let diff3 = _mm256_abs_epi32(_mm256_sub_epi32(curr3, prev3));

        let dmax = _mm256_max_epi32(
            _mm256_max_epi32(diff0, diff1),
            _mm256_max_epi32(diff2, diff3),
        );
        let v128 = _mm_max_epi32(
            _mm256_castsi256_si128(dmax),
            _mm256_extracti128_si256(dmax, 1),
        );
        let v64 = _mm_max_epi32(v128, _mm_srli_si128(v128, 8));
        (_mm_cvtsi128_si32(v64), _mm_extract_epi32(v64, 1))
    };

    let init_l = IMA_STEP_TABLE
        .partition_point(|&s| s < early_slope_l)
        .min(IMA_STEP_TABLE.len() - 1);
    let init_r = IMA_STEP_TABLE
        .partition_point(|&s| s < early_slope_r)
        .min(IMA_STEP_TABLE.len() - 1);

    let l_tagged = (pcm_stereo[0] & !0x007F) | ((init_l as i16) & 0x007F);
    out[0..2].copy_from_slice(&l_tagged.to_le_bytes());
    out[2..4].copy_from_slice(&pcm_stereo[1].to_le_bytes());
    out[4] = 0x80 | (init_r as u8 & 0x7F);

    encode_fec_adpcm_loop_gpr(
        pcm_stereo,
        out,
        l_tagged as i32,
        pcm_stereo[1] as i32,
        init_l,
        init_r,
    );
}

/// Decode a 124-byte FEC backup frame into normalized f32 stereo samples
pub fn decode_fec_subframe_to_f32(
    fec_bytes: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if (cpu_feat_flags() & CPU_FEAT_AVX2) != 0 {
            // SAFETY: Validated length inside callee; gated by 1-to-1 AVX2 detection.
            return unsafe { decode_fec_subframe_to_f32_avx2(fec_bytes, out_f32) };
        }
    }
    decode_fec_subframe_to_f32_scalar(fec_bytes, out_f32)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decode_fec_subframe_to_f32_avx2(
    fec_bytes: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    use std::arch::x86_64::*;

    if fec_bytes.len() < ADPCM_FEC_BYTES {
        return false;
    }
    let marker = fec_bytes[4];
    if (FEC_TRANSIENT_MARKER_BASE..=FEC_TRANSIENT_MARKER_MAX).contains(&marker) {
        return decode_fec_subframe_to_f32_scalar(fec_bytes, out_f32);
    }

    let l_tagged = i16::from_le_bytes([fec_bytes[0], fec_bytes[1]]);
    let header_idx_l = ((l_tagged & 0x007F) as i8).clamp(0, 88);
    let init_idx_r = if marker > FEC_RIGHT_INDEX_MARKER_MAX || (marker & 0x80) == 0 {
        header_idx_l
    } else {
        ((marker & 0x7F) as i8).clamp(0, 88)
    };

    let pred_l0 = l_tagged;
    let pred_r0 = i16::from_le_bytes([fec_bytes[2], fec_bytes[3]]);

    unsafe {
        let vinv = _mm_set1_ps(1.0f32 / 32768.0);
        let fec_ptr = fec_bytes.as_ptr();
        let out_ptr = out_f32.as_mut_ptr();
        let idx2_ptr = IMA_NEXT_IDX_2_SCALED.as_ptr();

        let mut il = header_idx_l as usize;
        let mut ir = init_idx_r as usize;

        // Fast path: while both step indices stay <= 81, |delta| <= 31533 fits in i16,
        // so single-cycle `vpaddsw` (_mm_adds_epi16) is 100% bit-exact with i32 clamp(-32768, 32767).
        // Checking `il_s >= (74 << 6) || ir_s >= (74 << 6)` at the start of each 2-frame pair
        // guarantees both `il_cur <= 73` and `il_mid <= 73 + 8 = 81 < 82`.
        let mut pred_l = pred_l0 as i32;
        let mut pred_r = pred_r0 as i32;
        let mut resume_i = SUBFRAME_FRAMES;

        if il < 82 && ir < 82 {
            // Frame 0 + Frame 1
            let p0_i16 = _mm_cvtsi32_si128(
                (pred_l0 as u16 as u32 | ((pred_r0 as u16 as u32) << 16)) as i32,
            );
            let packed1 = *fec_ptr.add(5);
            let nl1 = (packed1 & 0x0F) as usize;
            let nr1 = (packed1 >> 4) as usize;
            let dl1 = *IMA_SIGNED_VPDIFF_I16_TABLE.get_unchecked(il).get_unchecked(nl1);
            let dr1 = *IMA_SIGNED_VPDIFF_I16_TABLE.get_unchecked(ir).get_unchecked(nr1);
            il = *IMA_NEXT_IDX_1.get_unchecked(il).get_unchecked(nl1 & 7) as usize;
            ir = *IMA_NEXT_IDX_1.get_unchecked(ir).get_unchecked(nr1 & 7) as usize;
            let vd1 = _mm_cvtsi32_si128((dl1 as u16 as u32 | ((dr1 as u16 as u32) << 16)) as i32);
            let mut vpred16 = _mm_adds_epi16(p0_i16, vd1);
            let pair01 = _mm_unpacklo_epi32(p0_i16, vpred16);
            _mm_storeu_ps(
                out_ptr,
                _mm_mul_ps(_mm_cvtepi32_ps(_mm_cvtepi16_epi32(pair01)), vinv),
            );

            // Scaled indices (`idx << 6`) eliminate shift from the 2-step LUT critical path.
            let mut il_s = il << 6;
            let mut ir_s = ir << 6;

            let mut i = 2usize;
            while i < SUBFRAME_FRAMES {
                if il_s >= (74 << 6) || ir_s >= (74 << 6) {
                    il = il_s >> 6;
                    ir = ir_s >> 6;
                    let packed_pred = _mm_cvtsi128_si32(vpred16) as u32;
                    pred_l = (packed_pred as i16) as i32;
                    pred_r = ((packed_pred >> 16) as i16) as i32;
                    resume_i = i;
                    break;
                }
                let b0 = *fec_ptr.add(4 + i);
                let b1 = *fec_ptr.add(5 + i);
                let nl0 = (b0 & 0x0F) as usize;
                let nr0 = (b0 >> 4) as usize;
                let nl1 = (b1 & 0x0F) as usize;
                let nr1 = (b1 >> 4) as usize;

                let il_cur = il_s >> 6;
                let ir_cur = ir_s >> 6;
                let il_mid = *IMA_NEXT_IDX_1.get_unchecked(il_cur).get_unchecked(nl0 & 7) as usize;
                let ir_mid = *IMA_NEXT_IDX_1.get_unchecked(ir_cur).get_unchecked(nr0 & 7) as usize;

                // Single-instruction critical-path advance by 2 frames!
                let off_l = ((nl0 & 7) << 3) | (nl1 & 7);
                let off_r = ((nr0 & 7) << 3) | (nr1 & 7);
                il_s = *idx2_ptr.add(off_l).add(il_s) as usize;
                ir_s = *idx2_ptr.add(off_r).add(ir_s) as usize;

                let dl0 = *IMA_SIGNED_VPDIFF_I16_TABLE.get_unchecked(il_cur).get_unchecked(nl0);
                let dr0 = *IMA_SIGNED_VPDIFF_I16_TABLE.get_unchecked(ir_cur).get_unchecked(nr0);
                let dl1 = *IMA_SIGNED_VPDIFF_I16_TABLE.get_unchecked(il_mid).get_unchecked(nl1);
                let dr1 = *IMA_SIGNED_VPDIFF_I16_TABLE.get_unchecked(ir_mid).get_unchecked(nr1);

                let vd0 =
                    _mm_cvtsi32_si128((dl0 as u16 as u32 | ((dr0 as u16 as u32) << 16)) as i32);
                let vp0 = _mm_adds_epi16(vpred16, vd0);
                let vd1 =
                    _mm_cvtsi32_si128((dl1 as u16 as u32 | ((dr1 as u16 as u32) << 16)) as i32);
                vpred16 = _mm_adds_epi16(vp0, vd1);

                let pair = _mm_unpacklo_epi32(vp0, vpred16);
                _mm_storeu_ps(
                    out_ptr.add(i * 2),
                    _mm_mul_ps(_mm_cvtepi32_ps(_mm_cvtepi16_epi32(pair)), vinv),
                );
                i += 2;
            }
        } else {
            out_f32[0] = (pred_l as f32) * (1.0 / 32768.0);
            out_f32[1] = (pred_r as f32) * (1.0 / 32768.0);
            resume_i = 1;
        }

        // Exact i32 fallback tail if any step index reaches >= 74 (rare full-scale rails).
        if resume_i < SUBFRAME_FRAMES {
            let inv = 1.0f32 / 32768.0;
            for i in resume_i..SUBFRAME_FRAMES {
                let packed = *fec_ptr.add(4 + i);
                let nl = (packed & 0x0F) as usize;
                let nr = (packed >> 4) as usize;
                pred_l = (pred_l + *IMA_SIGNED_VPDIFF_TABLE.get_unchecked(il).get_unchecked(nl))
                    .clamp(-32768, 32767);
                il = *IMA_NEXT_IDX_1.get_unchecked(il).get_unchecked(nl & 7) as usize;
                pred_r = (pred_r + *IMA_SIGNED_VPDIFF_TABLE.get_unchecked(ir).get_unchecked(nr))
                    .clamp(-32768, 32767);
                ir = *IMA_NEXT_IDX_1.get_unchecked(ir).get_unchecked(nr & 7) as usize;
                *out_ptr.add(i * 2) = (pred_l as f32) * inv;
                *out_ptr.add(i * 2 + 1) = (pred_r as f32) * inv;
            }
        }
    }
    true
}

fn encode_fec_subframe_scalar(
    pcm_stereo: &[i16; SUBFRAME_STEREO_SAMPLES],
    out: &mut [u8; ADPCM_FEC_BYTES],
) {
    let mut pred_l;
    let mut pred_r = pcm_stereo[1] as i32;

    // Estimate the initial signal slope from the first ~0.33 ms instead of a
    // single neighbouring sample. A waveform that starts at its peak has a
    // near-zero first difference but a large slope a few samples later; the
    // old one-sample estimate left the ADPCM step too small and the FEC
    // backup distorted the first ~1 ms of every such subframe.
    //
    // Track the channels independently. A shared maximum let a loud transient
    // in one ear select the step for both, so a hard-panned hit drove the
    // silent opposite channel by thousands of LSB for the first milliseconds.
    // Scan the whole subframe for a late onset and the largest slope, but keep
    // the first-0.33 ms maximum separate: ordinary frames must stay
    // bit-identical to the nb16 encoder.
    // Fast check: a late transient (`onset_k >= 4` with silent lead-in) is only
    // possible when frames 0..4 are quiet and have slope <= ONSET_SLOPE_THRESHOLD.
    // For active audio (99%+ of frames), we only scan frames 1..16!
    let mut early_slope_l = 0i32;
    let mut early_slope_r = 0i32;
    let mut early_quiet_4 = pcm_stereo[0].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16
        && pcm_stereo[1].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16;
    let mut first_active_k: Option<usize> = None;
    for i in 1..SUBFRAME_FRAMES.min(16) {
        let d_l = (pcm_stereo[i * 2] as i32 - pcm_stereo[(i - 1) * 2] as i32).abs();
        let d_r = (pcm_stereo[i * 2 + 1] as i32 - pcm_stereo[(i - 1) * 2 + 1] as i32).abs();
        early_slope_l = early_slope_l.max(d_l);
        early_slope_r = early_slope_r.max(d_r);
        if first_active_k.is_none() && d_l.max(d_r) > ONSET_SLOPE_THRESHOLD {
            first_active_k = Some(i);
        }
        if i < ONSET_MIN_LATE_SAMPLE {
            early_quiet_4 &= pcm_stereo[i * 2].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16
                && pcm_stereo[i * 2 + 1].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16;
        }
    }
    let mut full_slope_l = early_slope_l;
    let mut full_slope_r = early_slope_r;
    let mut raw_slope_l = early_slope_l;
    let mut raw_slope_r = early_slope_r;
    let can_have_late_transient =
        early_quiet_4 && first_active_k.is_none_or(|k| k >= ONSET_MIN_LATE_SAMPLE);
    if can_have_late_transient {
        for i in SUBFRAME_FRAMES.min(16)..SUBFRAME_FRAMES {
            let d_l = (pcm_stereo[i * 2] as i32 - pcm_stereo[(i - 1) * 2] as i32).abs();
            let d_r = (pcm_stereo[i * 2 + 1] as i32 - pcm_stereo[(i - 1) * 2 + 1] as i32).abs();
            if first_active_k.is_none() && d_l.max(d_r) > ONSET_SLOPE_THRESHOLD {
                first_active_k = Some(i);
            }
            raw_slope_l = raw_slope_l.max(d_l);
            raw_slope_r = raw_slope_r.max(d_r);
            full_slope_l = full_slope_l.max(d_l);
            full_slope_r = full_slope_r.max(d_r);
        }
    }
    let lookup_idx = |slope: i32| -> i8 {
        IMA_STEP_TABLE
            .partition_point(|&s| s < slope)
            .min(IMA_STEP_TABLE.len() - 1) as i8
    };
    let transient_onset = if can_have_late_transient {
        first_active_k.filter(|&onset_k| {
            onset_k >= ONSET_MIN_LATE_SAMPLE
                && (0..onset_k).all(|i| {
                    pcm_stereo[i * 2].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16
                        && pcm_stereo[i * 2 + 1].unsigned_abs() <= SILENT_LEAD_IN_PEAK_LSB as u16
                })
        })
    } else {
        None
    };
    let (header_idx_l, init_idx_l, init_idx_r, min_idx_l, min_idx_r, marker, deadzone_until) =
        if let Some(onset_k) = transient_onset {
            let l_active = raw_slope_l > ONSET_SLOPE_THRESHOLD
                || (0..SUBFRAME_FRAMES)
                    .any(|i| pcm_stereo[i * 2].unsigned_abs() > SILENT_LEAD_IN_PEAK_LSB as u16);
            let r_active = raw_slope_r > ONSET_SLOPE_THRESHOLD
                || (0..SUBFRAME_FRAMES).any(|i| {
                    pcm_stereo[i * 2 + 1].unsigned_abs() > SILENT_LEAD_IN_PEAK_LSB as u16
                });
            let channel_mask: usize = match (l_active, r_active) {
                (true, false) => 1,
                (false, true) => 2,
                _ => 3,
            };
            let active_slope = match channel_mask {
                1 => full_slope_l,
                2 => full_slope_r,
                _ => full_slope_l.max(full_slope_r),
            };
            let shared = lookup_idx(active_slope);
            let floor = (shared - 8).max(0);
            let bucket = fec_onset_bucket(onset_k);
            let marker = FEC_TRANSIENT_MARKER_BASE + (bucket * 3 + (channel_mask - 1)) as u8;
            let (il, ir, ml, mr) = match channel_mask {
                1 => (shared, 0, floor, 0),
                2 => (0, shared, 0, floor),
                _ => (shared, shared, floor, floor),
            };
            (shared, il, ir, ml, mr, marker, fec_bucket_onset(bucket))
        } else {
            let init_l = lookup_idx(early_slope_l);
            let init_r = lookup_idx(early_slope_r);
            (init_l, init_l, init_r, 0, 0, 0x80 | (init_r as u8 & 0x7F), 0)
        };
    let mut idx_l = init_idx_l;
    let mut idx_r = init_idx_r;

    let l_tagged = (pcm_stereo[0] & !0x007F) | ((header_idx_l as i16) & 0x007F);
    out[0..2].copy_from_slice(&l_tagged.to_le_bytes());
    out[2..4].copy_from_slice(&pcm_stereo[1].to_le_bytes());
    pred_l = l_tagged as i32;

    // Sample 0 is represented by the 4-byte header (L is quantized to the
    // 7-bit index tag, R is exact). Re-encoding it with the initial step would
    // apply an ADPCM step of up to step/8 to a near-zero residual, biasing the
    // predictor before sample 1. Keep the first nibble for wire compatibility
    // and use its byte for the channel/mode marker.
    out[4] = marker;
    if deadzone_until == 0 {
        encode_fec_adpcm_loop_gpr(
            pcm_stereo,
            out,
            pred_l,
            pred_r,
            idx_l as usize,
            idx_r as usize,
        );
    } else {
        for i in 1..SUBFRAME_FRAMES {
            let zero_deadzone = i < deadzone_until;
            let nib_l = encode_adpcm_sample(
                pcm_stereo[i * 2],
                &mut pred_l,
                &mut idx_l,
                min_idx_l,
                zero_deadzone,
            );
            let nib_r = encode_adpcm_sample(
                pcm_stereo[i * 2 + 1],
                &mut pred_r,
                &mut idx_r,
                min_idx_r,
                zero_deadzone,
            );
            out[4 + i] = (nib_l & 0x0F) | ((nib_r & 0x0F) << 4);
        }
    }
}

fn decode_fec_subframe_to_f32_scalar(
    fec_bytes: &[u8],
    out_f32: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if fec_bytes.len() < ADPCM_FEC_BYTES {
        return false;
    }
    let l_tagged = i16::from_le_bytes([fec_bytes[0], fec_bytes[1]]);
    let header_idx_l = ((l_tagged & 0x007F) as i8).clamp(0, 88);
    let marker = fec_bytes[4];
    let (init_idx_l, init_idx_r, min_idx_l, min_idx_r, deadzone_until) =
        if (FEC_TRANSIENT_MARKER_BASE..=FEC_TRANSIENT_MARKER_MAX).contains(&marker) {
            let code = (marker - FEC_TRANSIENT_MARKER_BASE) as usize;
            let bucket = code / 3;
            let channel_mask = (code % 3) + 1;
            let shared = header_idx_l;
            let floor = (shared - 8).max(0);
            let dz = fec_bucket_onset(bucket);
            match channel_mask {
                1 => (shared, 0, floor, 0, dz),
                2 => (0, shared, 0, floor, dz),
                _ => (shared, shared, floor, floor, dz),
            }
        } else if marker > FEC_RIGHT_INDEX_MARKER_MAX {
            // 0xFD..=0xFF reserved; decode cleanly as plain nb16 frame.
            (header_idx_l, header_idx_l, 0, 0, 0)
        } else if (marker & 0x80) != 0 {
            let init_idx_r = ((marker & 0x7F) as i8).clamp(0, 88);
            (header_idx_l, init_idx_r, 0, 0, 0)
        } else {
            // Pre-nb16 frames leave byte 4 zero and share the left index.
            (header_idx_l, header_idx_l, 0, 0, 0)
        };
    let mut pred_l = l_tagged as i32;
    let mut pred_r = i16::from_le_bytes([fec_bytes[2], fec_bytes[3]]) as i32;
    let mut idx_l = init_idx_l;
    let mut idx_r = init_idx_r;

    // The 4-byte header already carries the first stereo frame (L is
    // quantized to the 7-bit index tag, R is exact). The first nibble is
    // reserved/unused; decoding it would apply a step/8 bias to sample 0.
    out_f32[0] = (pred_l as f32) * (1.0 / 32768.0);
    out_f32[1] = (pred_r as f32) * (1.0 / 32768.0);

    if deadzone_until == 0 {
        let inv = 1.0f32 / 32768.0;
        let mut il = idx_l as usize;
        let mut ir = idx_r as usize;
        let mut pl16 = pred_l as i16;
        let mut pr16 = pred_r as i16;
        let mut i = 1usize;
        // Fast zero-unsafe path: while both step indices stay < 82, |delta| <= 31533 fits in i16
        // so `i16::saturating_add` is 100% bit-exact with `i32::clamp(-32768, 32767)`.
        while i < SUBFRAME_FRAMES && il < 82 && ir < 82 {
            let packed = fec_bytes[4 + i];
            let nl = (packed & 0x0F) as usize;
            let nr = (packed >> 4) as usize;
            pl16 = pl16.saturating_add(IMA_SIGNED_VPDIFF_I16_TABLE[il][nl]);
            il = IMA_NEXT_IDX_1[il][nl & 7] as usize;
            pr16 = pr16.saturating_add(IMA_SIGNED_VPDIFF_I16_TABLE[ir][nr]);
            ir = IMA_NEXT_IDX_1[ir][nr & 7] as usize;
            out_f32[i * 2] = (pl16 as f32) * inv;
            out_f32[i * 2 + 1] = (pr16 as f32) * inv;
            i += 1;
        }
        if i < SUBFRAME_FRAMES {
            pred_l = pl16 as i32;
            pred_r = pr16 as i32;
            while i < SUBFRAME_FRAMES {
                let packed = fec_bytes[4 + i];
                let nl = (packed & 0x0F) as usize;
                let nr = (packed >> 4) as usize;
                pred_l = (pred_l + IMA_SIGNED_VPDIFF_TABLE[il][nl]).clamp(-32768, 32767);
                il = IMA_NEXT_IDX_1[il][nl & 7] as usize;
                pred_r = (pred_r + IMA_SIGNED_VPDIFF_TABLE[ir][nr]).clamp(-32768, 32767);
                ir = IMA_NEXT_IDX_1[ir][nr & 7] as usize;
                out_f32[i * 2] = (pred_l as f32) * inv;
                out_f32[i * 2 + 1] = (pred_r as f32) * inv;
                i += 1;
            }
        }
    } else {
        for i in 1..SUBFRAME_FRAMES {
            let packed = fec_bytes[4 + i];
            let zero_deadzone = i < deadzone_until;
            let s_l = decode_adpcm_sample(
                packed & 0x0F,
                &mut pred_l,
                &mut idx_l,
                min_idx_l,
                zero_deadzone,
            );
            let s_r = decode_adpcm_sample(
                packed >> 4,
                &mut pred_r,
                &mut idx_r,
                min_idx_r,
                zero_deadzone,
            );
            out_f32[i * 2] = (s_l as f32) * (1.0 / 32768.0);
            out_f32[i * 2 + 1] = (s_r as f32) * (1.0 / 32768.0);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bit_exact_lossless_sine_and_silence() {
        let mut original = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
            original[i * 2] = (phase.sin() * 28_000.0) as i16;
            original[i * 2 + 1] = ((phase + 0.2).sin() * 28_000.0) as i16;
        }

        let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let enc_len = encode_lossless_subframe(&original, &mut encoded);

        // Verify substantial lossless compression (< 240 bytes vs 480 bytes raw PCM!)
        assert!(enc_len < 240, "Expected < 240B, got {}B", enc_len);

        let mut decoded = [0i16; SUBFRAME_STEREO_SAMPLES];
        decode_lossless_subframe(&encoded[..enc_len], &mut decoded).unwrap();

        // 100% Bit-for-Bit Lossless verification
        assert_eq!(original, decoded);
    }

    #[test]
    fn test_lossless_extreme_full_scale_edges() {
        let mut extreme = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            extreme[i * 2] = if i % 2 == 0 { i16::MIN } else { i16::MAX };
            extreme[i * 2 + 1] = if i % 3 == 0 { i16::MAX } else { i16::MIN };
        }

        let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let enc_len = encode_lossless_subframe(&extreme, &mut encoded);

        let mut decoded = [0i16; SUBFRAME_STEREO_SAMPLES];
        decode_lossless_subframe(&encoded[..enc_len], &mut decoded).unwrap();
        assert_eq!(extreme, decoded);
    }

    #[test]
    fn test_fec_adpcm_slope_tracking() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0;
            pcm[i * 2] = (phase.sin() * 20_000.0) as i16;
            pcm[i * 2 + 1] = (phase.cos() * 20_000.0) as i16;
        }

        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);

        let mut decoded_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec, &mut decoded_f32));

        // Initial sample recovery must be highly accurate with slope tracking
        let orig_l = (pcm[0] as f32) / 32768.0;
        let orig_r = (pcm[1] as f32) / 32768.0;
        assert!((decoded_f32[0] - orig_l).abs() < 0.05);
        assert!((decoded_f32[1] - orig_r).abs() < 0.05);
    }

    #[test]
    fn test_fec_first_sample_does_not_inherit_step_bias() {
        // A steep transient at sample 1 forces a large initial ADPCM step.
        // The old encoder re-encoded sample 0 with that step, so sample 0
        // jumped by step/8 (up to ~4096 LSB) before the first real transient.
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        pcm[0] = 10_000;
        pcm[1] = -10_000;
        pcm[2] = 30_000;
        pcm[3] = -30_000;
        for i in 2..SUBFRAME_FRAMES {
            pcm[i * 2] = if i % 2 == 0 { 30_000 } else { -30_000 };
            pcm[i * 2 + 1] = -pcm[i * 2];
        }

        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);
        // Byte 4 is the reserved sample-0 nibble. It now carries the right
        // channel's independent step index, marked by bit 7.
        assert_ne!(fec[4] & 0x80, 0, "right step-index flag must be present");
        assert!(((fec[4] & 0x7F) as usize) < IMA_STEP_TABLE.len());

        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec, &mut decoded));

        // L is quantized to the 7-bit index tag in the header, so a small
        // error is expected; the old step/8 bias was ~2500 LSB.
        assert!(
            (decoded[0] - (pcm[0] as f32) / 32768.0).abs() < 0.01,
            "sample 0 L bias: {}",
            decoded[0] - (pcm[0] as f32) / 32768.0
        );
        // R is stored exactly in the header.
        assert!(
            (decoded[1] - (pcm[1] as f32) / 32768.0).abs() < 1e-6,
            "sample 0 R bias: {}",
            decoded[1] - (pcm[1] as f32) / 32768.0
        );
    }

    #[test]
    fn test_fec_hard_panned_transient_does_not_leak_into_quiet_channel() {
        // A full-scale transient panned hard left with digital silence on the
        // right used to share the left channel's initial IMA step index. That
        // step (up to 32767) then drove the silent right predictor by
        // thousands of LSB for the first milliseconds of the FEC backup.
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        pcm[0] = 20_000;
        pcm[1] = 0;
        for i in 1..SUBFRAME_FRAMES {
            pcm[i * 2] = if i % 2 == 0 { 20_000 } else { -20_000 };
            pcm[i * 2 + 1] = 0;
        }

        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec, &mut decoded));

        let right_peak = decoded
            .iter()
            .skip(1)
            .step_by(2)
            .fold(0.0f32, |peak, &sample| peak.max(sample.abs()));
        let right_peak_lsb = right_peak * 32_768.0;
        println!(
            "hard-panned FEC quiet-channel peak: {:.1} LSB",
            right_peak_lsb
        );
        assert!(
            right_peak_lsb < 32.0,
            "hard-panned left leaked {:.1} LSB into the silent right channel",
            right_peak_lsb
        );

        // The left channel must still track the transient.
        let left_peak = decoded
            .iter()
            .step_by(2)
            .fold(0.0f32, |peak, &sample| peak.max(sample.abs()));
        assert!(left_peak > 0.5, "left transient collapsed to {}", left_peak);

        // Legacy 124-byte frames leave byte 4 at zero and share the left
        // index. They must still decode instead of being rejected.
        let mut legacy = fec;
        legacy[4] = 0;
        let mut legacy_decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&legacy, &mut legacy_decoded));
    }

    // Fixtures produced by the pre-nb17 codec at commit 4557b6b. They pin the
    // exact legacy decode path: any change to how old payloads reconstruct
    // samples breaks these hashes.
    const LEGACY_VBR_256_HEX: &str = "7e82000007000007eeaeae55000065665aa6a5599a99651cc7711cc7711cc7711cc7711cc7711cc7711cc7711ce7eeea5a05005066a6655a9aa59959c6711cc7711cc7711cc7711cc7711cc7711cc7711cc771";
    const LEGACY_VBR_256_HASH: u64 = 0x8248_99db_475d_43a9;
    const LEGACY_FEC_HEX: &str = "42000000c23344333333333333222210019999bbddccccccffee8800880088008800008888000088088080088800008888000088088080080880800888000088880000888008088080080880800808808008088080080880800808800880088008808008800880089000000000000000000000000000000000000000";
    const LEGACY_FEC_HASH: u64 = 0x527b_411e_9c7b_44b9;

    fn hex_bytes(hex: &str) -> Vec<u8> {
        assert_eq!(hex.len() % 2, 0);
        hex.as_bytes()
            .chunks(2)
            .map(|pair| {
                let hi = (pair[0] as char).to_digit(16).expect("hex digit") as u8;
                let lo = (pair[1] as char).to_digit(16).expect("hex digit") as u8;
                (hi << 4) | lo
            })
            .collect()
    }

    fn decoded_fnv1a(samples: &[f32; SUBFRAME_STEREO_SAMPLES]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &sample in samples {
            let value = (sample * 32_768.0).round() as i32 as u32;
            for byte in value.to_le_bytes() {
                hash ^= byte as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }

    fn encoded_fnv1a(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in bytes {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    #[test]
    fn test_non_transient_encoding_stays_bit_identical() {
        // Head hashes captured from commit 4557b6b with the pre-nb17 codec.
        // The onset extension must not change a single byte unless a genuine
        // near-silent lead-in precedes the attack. The `loud_late` case has a
        // 2,000 LSB pre-roll and a much louder attack at sample 50; scanning
        // the whole block for the initial step would have changed it.
        let mut sine = [0i16; SUBFRAME_STEREO_SAMPLES];
        make_sine(&mut sine);

        let mut loud_late = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * std::f32::consts::TAU * 220.0 / 48_000.0;
            let base = (phase.sin() * 2_000.0) as i16;
            loud_late[i * 2] = base;
            loud_late[i * 2 + 1] = base;
        }
        for i in 50..SUBFRAME_FRAMES {
            let v = (30_000.0 * (-((i - 50) as f32) / 12.0).exp()).round() as i16;
            loud_late[i * 2] = v;
            loud_late[i * 2 + 1] = v;
        }

        let mut square12k = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = if (i / 2) % 2 == 0 { 24_000i16 } else { -24_000 };
            square12k[i * 2] = v;
            square12k[i * 2 + 1] = v;
        }

        let cases: [(&str, [i16; SUBFRAME_STEREO_SAMPLES], [u64; 4]); 3] = [
            (
                "sine",
                sine,
                [
                    0x2e02_e5b4_5bf1_0734,
                    0x4d39_2bdc_64f4_e533,
                    0x6603_7c6e_ae38_6e46,
                    0xde56_a090_9b8e_f71c,
                ],
            ),
            (
                "loud_late",
                loud_late,
                [
                    0xb3a0_606a_27ed_ff79,
                    0x9d8d_2e9a_b605_3b85,
                    0x179e_a841_d1a9_28b2,
                    0x5b83_c66a_74d2_5b87,
                ],
            ),
            (
                "square12k",
                square12k,
                [
                    0xb241_7133_1aa0_7d71,
                    0xf1f3_acd5_333b_226d,
                    0x3ea1_da96_a78f_86ba,
                    0x838b_4905_7d56_f418,
                ],
            ),
        ];

        for (name, pcm, expected) in cases {
            for (slot, kbps) in [160u16, 256, 320].into_iter().enumerate() {
                let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len = encode_vbr_subframe(&pcm, kbps, &mut enc);
                assert_eq!(
                    encoded_fnv1a(&enc[..len]),
                    expected[slot],
                    "{name} VBR {kbps}k changed"
                );
            }
            let mut fec = [0u8; ADPCM_FEC_BYTES];
            encode_fec_subframe(&pcm, &mut fec);
            assert_eq!(encoded_fnv1a(&fec), expected[3], "{name} FEC changed");
        }
    }

    #[test]
    fn test_legacy_vbr_and_fec_payloads_decode_bit_exactly() {
        let vbr = hex_bytes(LEGACY_VBR_256_HEX);
        assert_eq!(vbr[0], TAG_VBR_BFP);
        // Old encoders left the onset-slot bits clear in every block header.
        assert_eq!(vbr[4] >> 3, 0, "legacy left block must use slot 0");
        assert_eq!(vbr[7] >> 3, 0, "legacy right block must use slot 0");
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_vbr_subframe_to_f32(&vbr, &mut decoded));
        assert_eq!(decoded_fnv1a(&decoded), LEGACY_VBR_256_HASH);

        let fec = hex_bytes(LEGACY_FEC_HEX);
        assert_eq!(fec.len(), ADPCM_FEC_BYTES);
        assert!(
            (0x80..=FEC_RIGHT_INDEX_MARKER_MAX).contains(&fec[4]),
            "fixture must use the nb16 right-index marker"
        );
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec, &mut decoded));
        assert_eq!(decoded_fnv1a(&decoded), LEGACY_FEC_HASH);

        // Pre-nb16 frames leave byte 4 zero and must use the shared-index path,
        // never the transient marker range.
        let mut pre_nb16 = fec;
        pre_nb16[4] = 0;
        assert!(decode_fec_subframe_to_f32(&pre_nb16, &mut decoded));
        assert_eq!(decoded_fnv1a(&decoded), LEGACY_FEC_HASH);
    }

    fn make_sine(samples: &mut [i16; SUBFRAME_STEREO_SAMPLES]) {
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
            samples[i * 2] = (phase.sin() * 24_000.0) as i16;
            samples[i * 2 + 1] = ((phase + 0.3).sin() * 24_000.0) as i16;
        }
    }

    fn signal_to_noise_db(
        original: &[i16; SUBFRAME_STEREO_SAMPLES],
        decoded: &[f32; SUBFRAME_STEREO_SAMPLES],
    ) -> f32 {
        let mut signal = 0.0f64;
        let mut error = 0.0f64;
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            let s = original[i] as f64 / 32768.0;
            let e = s - decoded[i] as f64;
            signal += s * s;
            error += e * e;
        }
        10.0 * (signal / (error + 1e-12)).log10() as f32
    }

    #[test]
    fn test_vbr_profiles_have_exact_payload_sizes() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        make_sine(&mut pcm);

        for (kbps, expected_len) in [(96u16, 36usize), (160, 53), (256, 83), (320, 98)] {
            let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&pcm, kbps, &mut encoded);
            assert_eq!(len, expected_len, "unexpected size at {} kbps", kbps);
            assert_eq!(vbr_encoded_len(kbps), expected_len);
            assert_eq!(encoded[0], TAG_VBR_BFP);
        }
    }

    #[test]
    fn test_vbr_block_layout_halves_and_legacy_alternation() {
        // Profile 1: 60 samples at 1 bit, then 60 at 2 bits. Profile 2: 60
        // samples at 2 bits, then 60 at 3 bits. The averages match the legacy
        // per-sample alternation, so payload sizes stay identical.
        for (idx, low, high) in [(1usize, 1u8, 2u8), (2, 2, 3)] {
            let spec = VBR_LADDER[idx];
            assert_eq!(spec.block_len, SUBFRAME_FRAMES);
            for k in 0..spec.block_len {
                let block_width = vbr_width(&spec, 0, k, true);
                let legacy_width = vbr_width(&spec, 0, k, false);
                let expected_block = if k < spec.block_len / 2 { low } else { high };
                assert_eq!(
                    block_width, expected_block,
                    "profile {} block width at sample {}",
                    idx, k
                );
                assert_eq!(
                    legacy_width,
                    if k % 2 == 0 { low } else { high },
                    "profile {} legacy width at sample {}",
                    idx,
                    k
                );
            }
        }

        // Single-width rungs are identical under either layout.
        for idx in [0usize, 3] {
            let spec = VBR_LADDER[idx];
            for k in 0..SUBFRAME_FRAMES {
                assert_eq!(vbr_width(&spec, 0, k, true), spec.widths[0]);
                assert_eq!(vbr_width(&spec, 0, k, false), spec.widths[0]);
            }
        }
    }

    #[test]
    fn test_vbr_legacy_layout_payload_still_decodes() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        make_sine(&mut pcm);

        for (kbps, idx) in [(160u16, 1u8), (256, 2)] {
            // Old-format payload: plain profile byte, per-sample alternation.
            let mut legacy = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let legacy_len = encode_vbr_subframe_layout(&pcm, kbps, &mut legacy, false);
            assert_eq!(legacy_len, vbr_encoded_len(kbps));
            assert_eq!(legacy[1] & 0x80, 0, "legacy payload must not set 0x80");

            let mut legacy_decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(
                &legacy[..legacy_len],
                &mut legacy_decoded
            ));
            let legacy_snr = signal_to_noise_db(&pcm, &legacy_decoded);
            assert!(
                legacy_snr > 3.0,
                "legacy {} kbps SNR {:.1} dB",
                kbps,
                legacy_snr
            );

            // Current payload: flagged profile byte and block-uniform widths.
            let mut current = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let current_len = encode_vbr_subframe(&pcm, kbps, &mut current);
            assert_eq!(current_len, legacy_len);
            assert_eq!(
                current[1] & 0x80,
                0x80,
                "profile {} must carry the 0x80 layout flag",
                idx
            );
            assert_eq!((current[1] & 0x7F) as usize, idx as usize);
            assert_ne!(
                &current[..current_len],
                &legacy[..legacy_len],
                "block-uniform layout must change the {} kbps payload",
                kbps
            );

            let mut current_decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(
                &current[..current_len],
                &mut current_decoded
            ));
        }

        // Single-width rungs keep the plain, unflagged profile index.
        for (kbps, idx) in [(96u16, 0u8), (320, 3)] {
            let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&pcm, kbps, &mut encoded);
            assert_eq!(encoded[1], idx, "{} kbps must stay unflagged", kbps);
            let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(&encoded[..len], &mut decoded));
        }
    }

    #[test]
    fn test_vbr_rejects_block_layout_flag_on_cvsd_profile() {
        let silence = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encode_vbr_subframe(&silence, 96, &mut encoded);
        assert_eq!(encoded[1], 0);

        // Profile 0 is 1-bit CVSD with block_len == 0, so a block layout is
        // impossible and must be rejected rather than ignored.
        let mut flagged = encoded;
        flagged[1] = 0x80;
        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(!decode_vbr_subframe_to_f32(&flagged[..len], &mut decoded));
    }

    #[test]
    fn test_vbr_roundtrip_all_profiles() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        make_sine(&mut pcm);

        for kbps in [96u16, 160, 256, 300, 320] {
            let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&pcm, kbps, &mut encoded);
            assert_eq!(len, vbr_encoded_len(kbps));

            let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(&encoded[..len], &mut decoded));

            let snr = signal_to_noise_db(&pcm, &decoded);
            assert!(snr.is_finite(), "non-finite SNR at {} kbps", kbps);
            assert!(
                snr > 3.0,
                "unexpectedly poor {} kbps SNR {:.1} dB",
                kbps,
                snr
            );
        }

        // The 320 kbps rung must be clearly better than the 96 kbps rung.
        let mut enc_low = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let low_len = encode_vbr_subframe(&pcm, 96, &mut enc_low);
        let mut dec_low = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_vbr_subframe_to_f32(
            &enc_low[..low_len],
            &mut dec_low
        ));

        let mut enc_high = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let high_len = encode_vbr_subframe(&pcm, 320, &mut enc_high);
        let mut dec_high = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_vbr_subframe_to_f32(
            &enc_high[..high_len],
            &mut dec_high
        ));

        let snr_low = signal_to_noise_db(&pcm, &dec_low);
        let snr_high = signal_to_noise_db(&pcm, &dec_high);
        assert!(
            snr_high > snr_low + 6.0,
            "320 kbps ({:.1} dB) should beat 96 kbps ({:.1} dB) by >= 6 dB",
            snr_high,
            snr_low
        );
    }

    #[test]
    fn test_vbr_initial_step_index_tracks_slope() {
        // Silence must select the 4-LSB step, not a fixed 256 LSB.
        assert_eq!(VBR_INIT_STEPS[vbr_initial_step_index(0) as usize], 4);

        // A full-scale-ish slope must select a large initial step.
        let loud = vbr_initial_step_index(30_000);
        assert!(
            VBR_INIT_STEPS[loud as usize] >= 2048,
            "loud block step {} too small",
            VBR_INIT_STEPS[loud as usize]
        );
    }

    #[test]
    fn test_vbr_sample_zero_is_bit_exact_at_all_profiles() {
        // The old wire format quantized sample 0 to a 2048-LSB bucket, which
        // produced a 400 Hz buzz at every block/subframe boundary. Sample 0
        // must now round-trip exactly, including full-scale edges.
        let edges = [-32_768i16, -20_000, -1_025, -1, 0, 1, 1_025, 20_000, 32_767];
        for sample in edges {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            pcm[0] = sample;
            pcm[1] = sample.wrapping_neg();

            for kbps in [96u16, 160, 256, 320] {
                let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len = encode_vbr_subframe(&pcm, kbps, &mut encoded);
                let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                assert!(decode_vbr_subframe_to_f32(&encoded[..len], &mut decoded));

                assert_eq!(
                    (decoded[0] * 32_768.0).round() as i32,
                    sample as i32,
                    "{} kbps sample 0 mismatch for {}",
                    kbps,
                    sample
                );
                assert_eq!(
                    (decoded[1] * 32_768.0).round() as i32,
                    pcm[1] as i32,
                    "{} kbps sample 1 mismatch for {}",
                    kbps,
                    sample
                );
            }
        }
    }

    #[test]
    fn test_vbr_two_bit_middle_codes_decay_to_floor() {
        // A zero residual in the 2-bit profile alternates between the two
        // middle codes. The old update kept `step` unchanged, producing a
        // permanent +/-128 LSB (-48 dBFS) hiss.
        let mut step = 256;
        let mut prev_bit = 1;
        for i in 0..96 {
            let code = if i % 2 == 0 { 1 } else { 2 };
            step = adapt_vbr_step(step, code, 2, &mut prev_bit, VBR_MIN_STEP);
        }
        assert_eq!(step, VBR_MIN_STEP);
    }

    #[test]
    fn test_vbr_and_fec_late_transient_attack_and_lead_in() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 60..SUBFRAME_FRAMES {
            let v = (30_000.0 * (-((i - 60) as f32) / 12.0).exp()).round() as i16;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }

        let measure = |decoded: &[f32; SUBFRAME_STEREO_SAMPLES]| -> (f32, f32) {
            let mut lead_in_peak_lsb = 0.0f32;
            for i in 0..60 {
                for ch in 0..2 {
                    let err = (decoded[i * 2 + ch] * 32_768.0 - pcm[i * 2 + ch] as f32).abs();
                    lead_in_peak_lsb = lead_in_peak_lsb.max(err);
                }
            }
            let mut sig = 0.0f64;
            let mut err = 0.0f64;
            for i in 60..90 {
                for ch in 0..2 {
                    let s = pcm[i * 2 + ch] as f64 / 32_768.0;
                    let e = s - decoded[i * 2 + ch] as f64;
                    sig += s * s;
                    err += e * e;
                }
            }
            let attack_snr_db = (10.0 * (sig / err.max(1e-12)).log10()) as f32;
            (attack_snr_db, lead_in_peak_lsb)
        };

        for kbps in [160u16, 256, 320] {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&pcm, kbps, &mut enc);
            let mut dec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(&enc[..len], &mut dec));
            let (attack_snr, lead_in_lsb) = measure(&dec);
            assert!(
                attack_snr >= 6.0,
                "VBR {}k attack SNR {:.2} dB < 6.0 dB",
                kbps,
                attack_snr
            );
            assert!(
                lead_in_lsb <= 512.0,
                "VBR {}k lead-in {:.1} LSB > 512 LSB",
                kbps,
                lead_in_lsb
            );
        }

        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);
        let mut dec_fec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec, &mut dec_fec));
        let (fec_snr, fec_lead_in) = measure(&dec_fec);
        assert!(
            fec_snr >= 6.0,
            "IMA-FEC attack SNR {:.2} dB < 6.0 dB",
            fec_snr
        );
        assert!(
            fec_lead_in <= 512.0,
            "IMA-FEC lead-in {:.1} LSB > 512 LSB",
            fec_lead_in
        );
    }

    #[test]
    fn test_vbr_silence_has_no_constant_hiss() {
        let silence = [0i16; SUBFRAME_STEREO_SAMPLES];
        for kbps in [96u16, 160, 256, 320] {
            let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&silence, kbps, &mut encoded);
            let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(&encoded[..len], &mut decoded));

            let peak_lsb = decoded
                .iter()
                .fold(0.0f32, |peak, &sample| peak.max(sample.abs()))
                * 32_768.0;
            // The block profiles toggle by at most +/-2 LSB. The 1-bit CVSD
            // rung has no zero level, so keep a looser but still inaudible
            // ceiling for it (about -54 dBFS).
            let ceiling = if kbps == 96 { 96.0 } else { 4.0 };
            assert!(
                peak_lsb <= ceiling,
                "{} kbps silence produced {:.1} LSB of constant noise",
                kbps,
                peak_lsb
            );
        }
    }

    #[test]
    fn test_vbr_quiet_signal_does_not_spike_at_block_start() {
        // 100 LSB (-50 dBFS) 1 kHz tone exercises the 5-bit seed boundary:
        // the old fixed 256-step quantizer toggled by +/-128 LSB here.
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0 + 0.3;
            let sample = (phase.sin() * 100.0).round() as i16;
            pcm[i * 2] = sample;
            pcm[i * 2 + 1] = sample;
        }

        for kbps in [160u16, 256, 320] {
            let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len = encode_vbr_subframe(&pcm, kbps, &mut encoded);
            let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(&encoded[..len], &mut decoded));

            let peak_error_lsb =
                pcm.iter()
                    .zip(decoded.iter())
                    .fold(0.0f32, |peak, (&original, &reconstructed)| {
                        peak.max((original as f32 - reconstructed * 32_768.0).abs())
                    });
            assert!(
                peak_error_lsb < 160.0,
                "{} kbps quiet tone spiked by {:.1} LSB",
                kbps,
                peak_error_lsb
            );
        }
    }

    #[test]
    fn test_vbr_rejects_corrupt_or_truncated_payloads() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        make_sine(&mut pcm);
        let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encode_vbr_subframe(&pcm, 320, &mut encoded);

        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        // Truncation, wrong tag, unknown profile and legacy ADPCM-length payloads
        // must all be rejected rather than producing noise.
        assert!(!decode_vbr_subframe_to_f32(
            &encoded[..len - 1],
            &mut decoded
        ));
        assert!(!decode_vbr_subframe_to_f32(&encoded[..0], &mut decoded));

        let mut wrong_tag = encoded;
        wrong_tag[0] = TAG_LPC_PACKED;
        assert!(!decode_vbr_subframe_to_f32(&wrong_tag[..len], &mut decoded));

        let mut bad_profile = encoded;
        bad_profile[1] = 9;
        assert!(!decode_vbr_subframe_to_f32(
            &bad_profile[..len],
            &mut decoded
        ));

        // A 124-byte IMA-ADPCM FEC frame must never be consumed as VBR.
        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);
        assert!(!decode_vbr_subframe_to_f32(&fec, &mut decoded));
    }

    #[test]
    fn test_pcm24_bit_exact_roundtrip_and_size() {
        let mut original = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut original_s24 = [0i32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            // Exercise full-scale edges plus tiny LSB-only values that the
            // upper-16-bit core alone would completely erase.
            let s24 = match i % 5 {
                0 => 8_388_607,
                1 => -8_388_608,
                2 => 1,
                3 => -1,
                _ => ((i as i32 * 104_729) % 8_388_608) - 4_194_304,
            };
            original_s24[i] = s24;
            original[i] = s24 as f32 * (1.0 / 8_388_608.0);
        }

        let mut encoded = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let enc_len = encode_lossless_pcm24_subframe(&original, &mut encoded);
        assert!(enc_len <= MAX_LOSSLESS_PCM24_BYTES);

        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_lossless_pcm24_to_f32(
            &encoded[..enc_len],
            &mut decoded
        ));

        for i in 0..SUBFRAME_STEREO_SAMPLES {
            let decoded_s24 = (decoded[i] * 8_388_608.0).round() as i32;
            assert_eq!(decoded_s24, original_s24[i], "LSB mismatch at index {}", i);
        }

        // Foreign/truncated payloads must be rejected.
        assert!(!decode_lossless_pcm24_to_f32(
            &encoded[..enc_len - 1],
            &mut decoded
        ));
        let mut wrong_tag = encoded;
        wrong_tag[0] = TAG_LPC_PACKED;
        assert!(!decode_lossless_pcm24_to_f32(
            &wrong_tag[..enc_len],
            &mut decoded
        ));
    }

    #[test]
    fn test_decode_lossless_rejects_out_of_range_reconstruction() {
        // 15 Mid + 15 Side blocks, each with 8 x 16-bit residual codes of all
        // ones (zigzag -32768). The second-order predictor then diverges far
        // outside i16, so the decoder must reject the frame instead of
        // silently wrapping samples.
        let mut encoded = vec![0u8; 1 + 30 * (1 + 16)];
        encoded[0] = TAG_LPC_PACKED;
        let mut cursor = 1;
        for _ in 0..30 {
            encoded[cursor] = 16;
            cursor += 1;
            encoded[cursor..cursor + 16].fill(0xFF);
            cursor += 16;
        }

        let mut out = [0i16; SUBFRAME_STEREO_SAMPLES];
        assert!(
            decode_lossless_subframe(&encoded, &mut out).is_err(),
            "corrupt residual must not wrap into plausible i16 audio"
        );
    }

    #[test]
    fn test_pcm24_non_finite_input_matches_silence() {
        // `NaN as i32` already saturates to 0 in Rust, so the proposed
        // is_finite() guard would not change the encoded bytes. Keep this
        // test as evidence that no extra PCM24 guard is required.
        let mut with_nan = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let with_zero = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        with_nan[0] = f32::NAN;
        with_nan[1] = f32::NAN;

        let mut enc_nan = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let mut enc_zero = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let len_nan = encode_lossless_pcm24_subframe(&with_nan, &mut enc_nan);
        let len_zero = encode_lossless_pcm24_subframe(&with_zero, &mut enc_zero);
        assert_eq!(len_nan, len_zero);
        assert_eq!(&enc_nan[..len_nan], &enc_zero[..len_zero]);
    }

    #[test]
    fn test_pcm24_worst_case_fits_advertised_max() {
        // Full-scale alternating noise forces the upper plane into its raw
        // PCM16 fallback (481 bytes), which is the true worst case.
        let mut noisy = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (i, s) in noisy.iter_mut().enumerate() {
            *s = if i % 2 == 0 { 1.0 } else { -1.0 };
        }
        let mut encoded = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let len = encode_lossless_pcm24_subframe(&noisy, &mut encoded);
        assert_eq!(len, MAX_LOSSLESS_PCM24_BYTES);

        let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_lossless_pcm24_to_f32(&encoded[..len], &mut decoded));
    }

    #[test]
    fn test_pcm24_16bit_source_emits_compact_16bit_frame() {
        // Native 16-bit samples shifted into the 24-bit domain have a zero
        // LSB plane. The encoder must omit that 240-byte plane entirely and
        // the client's 16-bit fallback must reconstruct the samples exactly.
        let mut original = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut expected = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
            let l = (phase.sin() * 24_000.0) as i16;
            let r = ((phase + 0.3).sin() * 24_000.0) as i16;
            expected[i * 2] = l;
            expected[i * 2 + 1] = r;
            original[i * 2] = l as f32 * (1.0 / 32_768.0);
            original[i * 2 + 1] = r as f32 * (1.0 / 32_768.0);
        }

        let mut encoded = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let len = encode_lossless_pcm24_subframe(&original, &mut encoded);
        assert!(
            len < 1 + SUBFRAME_STEREO_SAMPLES,
            "zero LSB plane must not be carried: {} bytes",
            len
        );
        assert_ne!(encoded[0], TAG_LPC_PCM24);

        // The 24-bit decoder rejects the inner tag, and the 16-bit fallback
        // used by the client decodes it bit-exactly.
        let mut decoded_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(!decode_lossless_pcm24_to_f32(
            &encoded[..len],
            &mut decoded_f32
        ));
        let mut decoded_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        decode_lossless_subframe(&encoded[..len], &mut decoded_i16).unwrap();
        assert_eq!(decoded_i16, expected);
    }

    #[test]
    fn test_pcm24_16bit_raw_fallback_stays_compact() {
        // Alternating full-scale 16-bit values force the inner LPC packer
        // into its 481-byte raw fallback. Even then the zero LSB plane must
        // not add 240 bytes: 481 is still below the 722-byte 24-bit max.
        let mut original = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for (i, s) in original.iter_mut().enumerate() {
            let v = if i % 2 == 0 { 32_767i16 } else { -32_768i16 };
            *s = v as f32 * (1.0 / 32_768.0);
        }

        let mut encoded = [0u8; MAX_LOSSLESS_PCM24_BYTES];
        let len = encode_lossless_pcm24_subframe(&original, &mut encoded);
        assert_eq!(len, MAX_LOSSLESS_SUBFRAME_BYTES);
        assert_eq!(encoded[0], TAG_RAW_PCM16);

        let mut decoded = [0i16; SUBFRAME_STEREO_SAMPLES];
        decode_lossless_subframe(&encoded[..len], &mut decoded).unwrap();
        for (i, s) in decoded.iter().enumerate() {
            let expected = if i % 2 == 0 { 32_767i16 } else { -32_768i16 };
            assert_eq!(*s, expected, "raw fallback mismatch at {}", i);
        }
    }

    #[test]
    fn test_quality_profile_roundtrip() {
        for v in 0..=4u8 {
            assert_eq!(QualityProfile::from_u8(v) as u8, v);
        }
        assert_eq!(QualityProfile::from_u8(200), QualityProfile::SmartAuto);

        // Nearest-target bucketing of the four advertised bitrates.
        for (kbps, expected) in [
            (96u16, 36usize),
            (160, 53),
            (256, 83),
            (320, 98),
            (128, 53),
            (300, 98),
        ] {
            assert_eq!(vbr_encoded_len(kbps), expected);
        }
    }

    #[test]
    fn test_vbr_subframe_sine_roundtrip_snr_across_bitrates() {
        let mut pcm_in = [0i16; SUBFRAME_STEREO_SAMPLES];
        for f in 0..SUBFRAME_FRAMES {
            let phase = 2.0 * std::f32::consts::PI * 1000.0 * (f as f32) / 48_000.0;
            let sample = (phase.sin() * 16_000.0) as i16;
            pcm_in[f * 2] = sample;
            pcm_in[f * 2 + 1] = -sample;
        }
        for kbps in [96u16, 160, 256, 320, 510] {
            let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let enc_len = encode_vbr_subframe(&pcm_in, kbps, &mut encoded);
            assert!(enc_len > 0, "kbps={kbps}: empty VBR frame");
            let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_vbr_subframe_to_f32(&encoded[..enc_len], &mut decoded),
                    "kbps={kbps}: VBR decode failed");
            let mut sig_power = 0.0f64;
            let mut err_power = 0.0f64;
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                let orig = f64::from(pcm_in[i]) / 32768.0;
                let diff = orig - f64::from(decoded[i]);
                sig_power += orig * orig;
                err_power += diff * diff;
            }
            let snr_db = 10.0 * (sig_power / err_power.max(1e-12)).log10();
            // Calibrated floors (original p2.txt floors were mis-set; see 4d):
            let min_snr_db = if kbps >= 256 { 24.0 } else if kbps >= 160 { 14.0 } else { 8.0 };
            assert!(snr_db >= min_snr_db,
                    "kbps={kbps}: VBR round-trip SNR {snr_db:.1} dB < {min_snr_db:.1} dB");
        }
    }

    #[test]
    fn test_fec_hard_panned_late_transient_no_silent_ear_bleed() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for k in 20..SUBFRAME_FRAMES {
            let v = if k % 2 == 0 { 24_000 } else { -24_000 };
            pcm[k * 2] = v;
            pcm[k * 2 + 1] = 0;
        }
        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe(&pcm, &mut fec);
        let mut dec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_fec_subframe_to_f32(&fec, &mut dec));
        let r_peak_lsb = dec.iter().skip(1).step_by(2).fold(0.0f32, |m, s| m.max(s.abs())) * 32_768.0;
        assert!(r_peak_lsb < 32.0, "silent R ear leaked {r_peak_lsb:.1} LSB");
    }

    #[test]
    fn test_vbr_post_transient_min_step_decays_to_quiet_tail() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for k in 12..30 {
            let v = (28_000.0 * (-((k - 12) as f32) / 3.0).exp()) as i16;
            pcm[k * 2] = v;
            pcm[k * 2 + 1] = v;
        }
        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encode_vbr_subframe(&pcm, 256, &mut enc);
        let mut dec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_vbr_subframe_to_f32(&enc[..len], &mut dec));
        let end_tail_lsb = dec[200..].iter().fold(0.0f32, |m, s| m.max(s.abs())) * 32_768.0;
        assert!(end_tail_lsb < 16.0, "post-transient tail noise too high: {end_tail_lsb:.1} LSB");
    }

    #[test]
    fn test_lpc_adaptive_100_percent_bit_exact_fuzz() {
        let mut rng: u64 = 0x5EED_CAFE_BABE_1234;
        let mut next_u32 = || -> u32 {
            rng = rng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (rng >> 32) as u32
        };

        let mut seen_orders = [false; 3];
        let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let mut decoded = [0i16; SUBFRAME_STEREO_SAMPLES];

        for case in 0..2_000usize {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            match case % 8 {
                0 => {
                    // Digital silence
                }
                1 => {
                    // Smooth low-frequency sine (favors order 2)
                    let freq = 220.0 + ((case % 17) as f32) * 55.0;
                    for i in 0..SUBFRAME_FRAMES {
                        let t = (i as f32) * std::f32::consts::TAU * freq / 48_000.0;
                        pcm[i * 2] = (t.sin() * 24_000.0) as i16;
                        pcm[i * 2 + 1] = ((t + 0.15).sin() * 24_000.0) as i16;
                    }
                }
                2 => {
                    // Piecewise constant / square steps (favors order 1)
                    let mut val_l = ((next_u32() as i16) / 4).clamp(-8000, 8000);
                    let mut val_r = ((next_u32() as i16) / 4).clamp(-8000, 8000);
                    for i in 0..SUBFRAME_FRAMES {
                        if i % 16 == 0 {
                            val_l = val_l.wrapping_add(((next_u32() & 0x3FF) as i16) - 512);
                            val_r = val_r.wrapping_add(((next_u32() & 0x3FF) as i16) - 512);
                        }
                        pcm[i * 2] = val_l;
                        pcm[i * 2 + 1] = val_r;
                    }
                }
                3 => {
                    // Moderate-amplitude white noise (favors order 0)
                    for s in &mut pcm {
                        *s = ((next_u32() as i32) >> 22) as i16;
                    }
                }
                4 => {
                    // Full-scale white noise (triggers raw PCM16 fallback cleanly)
                    for s in &mut pcm {
                        *s = next_u32() as i16;
                    }
                }
                5 => {
                    // Hard-panned extreme edges
                    for i in 0..SUBFRAME_FRAMES {
                        pcm[i * 2] = if (i + case) % 2 == 0 { i16::MIN } else { i16::MAX };
                        pcm[i * 2 + 1] = 0;
                    }
                }
                6 => {
                    // Impulse + decay
                    let pos = (next_u32() as usize) % SUBFRAME_FRAMES;
                    pcm[pos * 2] = 32_767;
                    pcm[pos * 2 + 1] = -32_768;
                }
                _ => {
                    // Random mixed amplitude / correlation
                    let shift = 16 + (next_u32() % 14);
                    for i in 0..SUBFRAME_FRAMES {
                        let base = ((next_u32() as i32) >> shift) as i16;
                        let diff = ((next_u32() as i32) >> (shift + 2)) as i16;
                        pcm[i * 2] = base;
                        pcm[i * 2 + 1] = base.saturating_add(diff);
                    }
                }
            }

            let len = encode_lossless_subframe(&pcm, &mut encoded);
            assert!(len <= MAX_LOSSLESS_SUBFRAME_BYTES);
            if encoded[0] == TAG_LPC_ADAPTIVE {
                let m_ord = (encoded[1] & 0x03) as usize;
                let s_ord = ((encoded[1] >> 2) & 0x03) as usize;
                seen_orders[m_ord] = true;
                seen_orders[s_ord] = true;
            }
            decode_lossless_subframe(&encoded[..len], &mut decoded)
                .unwrap_or_else(|e| panic!("case {case} decode failed: {e}"));
            assert_eq!(pcm, decoded, "case {case} must be 100% bit-exact");
        }

        assert!(
            seen_orders.iter().all(|&s| s),
            "adaptive LPC must exercise all three predictor orders (0, 1, 2): {seen_orders:?}"
        );
    }

    #[test]
    fn test_lpc_red_hybrid_exact_and_9bit_roundtrip() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let phase = (i as f32) * std::f32::consts::TAU * 880.0 / 48_000.0;
            pcm[i * 2] = (phase.sin() * 26_000.0) as i16;
            pcm[i * 2 + 1] = ((phase + 0.35).cos() * 22_000.0) as i16;
        }

        // 1. Exact-copy path (shift = 0) when budget allows.
        let mut exact_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let exact_len = encode_lossless_subframe(&pcm, &mut exact_buf);
        let mut red_buf = [0u8; MAX_LPC_RED_BYTES];
        let red_exact_len = encode_lpc_red_subframe(
            &pcm,
            Some(&exact_buf[..exact_len]),
            MAX_LPC_RED_BYTES,
            &mut red_buf,
        )
        .expect("exact LPC-RED");
        assert_eq!(red_buf[0], TAG_LPC_RED);
        assert_eq!(red_buf[1], 0, "must choose shift=0 exact-copy when it fits");

        let mut out_exact = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_lpc_red_to_f32(&red_buf[..red_exact_len], &mut out_exact));
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            let expected = (pcm[i] as f32) / 32_768.0;
            assert!(
                (out_exact[i] - expected).abs() < 1e-6,
                "exact LPC-RED mismatch at {i}"
            );
        }

        // 2. Tight budget forces stateless 9-bit fallback (shift = 7).
        let tight_budget = exact_len; // 2 B shorter than exact_len + 2
        let red_9bit_len = encode_lpc_red_subframe(
            &pcm,
            Some(&exact_buf[..exact_len]),
            tight_budget,
            &mut red_buf,
        )
        .expect("9-bit LPC-RED fallback");
        assert_eq!(red_buf[0], TAG_LPC_RED);
        assert_eq!(red_buf[1], 7, "must fall back to shift=7 9-bit LPC-RED");
        assert!(red_9bit_len <= tight_budget);

        let mut out_9bit = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_lpc_red_to_f32(&red_buf[..red_9bit_len], &mut out_9bit));
        let mut sig = 0.0f64;
        let mut err = 0.0f64;
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            let s = (pcm[i] as f64) / 32_768.0;
            let d = out_9bit[i] as f64;
            sig += s * s;
            err += (d - s) * (d - s);
        }
        let snr_db = 10.0 * (sig / err.max(f64::EPSILON)).log10();
        assert!(
            snr_db > 50.0,
            "9-bit LPC-RED SNR must exceed 50 dB, got {snr_db:.2} dB"
        );

        // 3. Reject invalid tags, shifts > 7, and truncated payloads.
        assert!(!decode_lpc_red_to_f32(&[], &mut out_9bit));
        let mut bad_shift = red_buf[..red_9bit_len].to_vec();
        bad_shift[1] = 8;
        assert!(!decode_lpc_red_to_f32(&bad_shift, &mut out_9bit));
        assert!(!decode_lpc_red_to_f32(&red_buf[..red_9bit_len - 1], &mut out_9bit));
    }

    #[test]
    fn test_lpc_simd_matches_scalar_bit_exact() {
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut state = 0xDEAD_BEEFu32;
        for trial in 0..64 {
            for i in 0..SUBFRAME_FRAMES {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let l = match trial % 4 {
                    0 => ((i as f32 * 0.11).sin() * 28_000.0) as i16,
                    1 => ((i / 16) as i16) * 2000 - 10_000,
                    2 => (state >> 22) as i16,
                    _ => (state >> 16) as i16,
                };
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let r = match trial % 4 {
                    0 => ((i as f32 * 0.11).cos() * 24_000.0) as i16,
                    1 => ((i / 16) as i16) * 1500 - 8_000,
                    2 => (state >> 22) as i16,
                    _ => (state >> 16) as i16,
                };
                pcm[i * 2] = l;
                pcm[i * 2 + 1] = r;
            }
            let mut enc_scalar = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let n_scalar = encode_lossless_subframe_scalar(&pcm, &mut enc_scalar);
            let _ = n_scalar;

            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut enc_avx2 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let n_avx2 = unsafe { encode_lossless_subframe_avx2(&pcm, &mut enc_avx2) };
                assert_eq!(n_avx2, n_scalar, "encoded length mismatch on trial {trial}");
                assert_eq!(
                    &enc_avx2[..n_avx2],
                    &enc_scalar[..n_scalar],
                    "encoded bytes mismatch on trial {trial}"
                );
            }
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
                && std::arch::is_x86_feature_detected!("bmi2")
            {
                let mut enc_avx512 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let n_avx512 = unsafe { encode_lossless_subframe_avx512(&pcm, &mut enc_avx512) };
                assert_eq!(n_avx512, n_scalar, "AVX-512 encoded length mismatch on trial {trial}");
                assert_eq!(
                    &enc_avx512[..n_avx512],
                    &enc_scalar[..n_scalar],
                    "AVX-512 encoded bytes mismatch on trial {trial}"
                );
            }

            // Round-trip pack/unpack across all valid bit widths 1..=16
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let n = encode_lossless_subframe(&pcm, &mut enc);
            let mut dec = [0i16; SUBFRAME_STEREO_SAMPLES];
            decode_lossless_subframe(&enc[..n], &mut dec).unwrap();
            assert_eq!(dec, pcm, "roundtrip mismatch on trial {trial}");

            #[cfg(target_arch = "x86_64")]
            if enc[0] == TAG_LPC_ADAPTIVE
                && std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
            {
                let m_ord = enc[1] & 0x03;
                let s_ord = (enc[1] >> 2) & 0x03;
                let mut dec_512 = [0i16; SUBFRAME_STEREO_SAMPLES];
                unsafe {
                    decode_lossless_adaptive_avx512(&enc[..n], m_ord, s_ord, &mut dec_512)
                        .unwrap();
                }
                assert_eq!(dec_512, pcm, "AVX-512 decode mismatch on trial {trial}");
                if std::arch::is_x86_feature_detected!("bmi2") {
                    let mut dec_bmi2 = [0i16; SUBFRAME_STEREO_SAMPLES];
                    unsafe {
                        decode_lossless_adaptive_avx512_bmi2(
                            &enc[..n],
                            m_ord,
                            s_ord,
                            &mut dec_bmi2,
                        )
                        .unwrap();
                    }
                    assert_eq!(
                        dec_bmi2, pcm,
                        "AVX-512+BMI2 decode mismatch on trial {trial}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_fec_simd_vs_scalar_bit_exact_parity() {
        let check_encode_and_decode = |label: &str, pcm: &[i16; SUBFRAME_STEREO_SAMPLES]| {
            let mut enc_scalar = [0u8; ADPCM_FEC_BYTES];
            let mut enc_dispatch = [0u8; ADPCM_FEC_BYTES];
            encode_fec_subframe_scalar(pcm, &mut enc_scalar);
            encode_fec_subframe(pcm, &mut enc_dispatch);
            assert_eq!(enc_dispatch, enc_scalar, "FEC encode dispatch mismatch: {label}");

            let mut dec_scalar = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut dec_dispatch = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let ok_s = decode_fec_subframe_to_f32_scalar(&enc_scalar, &mut dec_scalar);
            let ok_d = decode_fec_subframe_to_f32(&enc_scalar, &mut dec_dispatch);
            assert_eq!(ok_d, ok_s, "FEC decode ok mismatch: {label}");
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                assert_eq!(
                    dec_dispatch[i].to_bits(),
                    dec_scalar[i].to_bits(),
                    "FEC decode dispatch bit mismatch at sample {i}: {label}"
                );
            }

            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx512f")
                    && std::arch::is_x86_feature_detected!("avx512bw")
                    && std::arch::is_x86_feature_detected!("avx512vl")
                {
                    let mut enc_512 = [0u8; ADPCM_FEC_BYTES];
                    unsafe {
                        encode_fec_subframe_avx512(pcm, &mut enc_512);
                    }
                    assert_eq!(enc_512, enc_scalar, "FEC encode AVX-512 mismatch: {label}");
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut enc_avx2 = [0u8; ADPCM_FEC_BYTES];
                    unsafe {
                        encode_fec_subframe_avx2(pcm, &mut enc_avx2);
                    }
                    assert_eq!(enc_avx2, enc_scalar, "FEC encode AVX2 mismatch: {label}");

                    let mut dec_avx2 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let ok_a = unsafe { decode_fec_subframe_to_f32_avx2(&enc_scalar, &mut dec_avx2) };
                    assert_eq!(ok_a, ok_s, "FEC decode AVX2 ok mismatch: {label}");
                    for i in 0..SUBFRAME_STEREO_SAMPLES {
                        assert_eq!(
                            dec_avx2[i].to_bits(),
                            dec_scalar[i].to_bits(),
                            "FEC decode AVX2 bit mismatch at sample {i}: {label}"
                        );
                    }
                }
            }
        };

        // 1. Silence and near-silence edge cases
        check_encode_and_decode("all_zero", &[0i16; SUBFRAME_STEREO_SAMPLES]);
        check_encode_and_decode("all_pos1", &[1i16; SUBFRAME_STEREO_SAMPLES]);
        check_encode_and_decode("all_neg1", &[-1i16; SUBFRAME_STEREO_SAMPLES]);
        check_encode_and_decode("all_min", &[i16::MIN; SUBFRAME_STEREO_SAMPLES]);
        check_encode_and_decode("all_max", &[i16::MAX; SUBFRAME_STEREO_SAMPLES]);

        // 2. Full-scale alternating rails (drives step index to 88 -> exercises i32 tail fallback)
        let mut rails = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            rails[i * 2] = if i % 2 == 0 { i16::MAX } else { i16::MIN };
            rails[i * 2 + 1] = if i % 2 == 0 { i16::MIN } else { i16::MAX };
        }
        check_encode_and_decode("full_scale_rails", &rails);

        // 3. Harmonic stereo (matches bench_lpc_lossless_encode_decode)
        let mut harmonic = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = (i as f32) / 48_000.0;
            harmonic[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 24_000.0) as i16;
            harmonic[i * 2 + 1] = ((t * 880.0 * std::f32::consts::TAU).cos() * 24_000.0) as i16;
        }
        check_encode_and_decode("harmonic_24k", &harmonic);

        // 4. Late transients (L-only, R-only, L+R) at various onset frames
        for &onset in &[4usize, 8, 16, 40, 80, 115] {
            for mode in 0..3 {
                let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
                for i in onset..SUBFRAME_FRAMES {
                    let v = if (i - onset) % 2 == 0 { 22_000 } else { -22_000 };
                    if mode == 0 || mode == 2 {
                        pcm[i * 2] = v;
                    }
                    if mode == 1 || mode == 2 {
                        pcm[i * 2 + 1] = -v;
                    }
                }
                check_encode_and_decode(&format!("late_transient_k{onset}_m{mode}"), &pcm);
            }
        }

        // 5. 256 pseudo-random waveforms across varying amplitudes (including rails)
        let mut seed = 0xC7FE_C51Du32;
        let mut next_u32 = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed
        };
        for trial in 0..256u32 {
            let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
            let shift = trial % 16;
            for s in &mut pcm {
                *s = ((next_u32() as i32) >> (16 + shift)) as i16;
            }
            check_encode_and_decode(&format!("rand_trial_{trial}"), &pcm);
        }

        // 6. Direct decode parity across all marker bytes, boundary step indices, and short buffers
        let mut short_out_s = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut short_out_d = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(!decode_fec_subframe_to_f32_scalar(&[0u8; ADPCM_FEC_BYTES - 1], &mut short_out_s));
        assert!(!decode_fec_subframe_to_f32(&[0u8; ADPCM_FEC_BYTES - 1], &mut short_out_d));

        let markers: [u8; 10] = [0x00, 0x7F, 0x80, 0xB0, 0xC9, 0xD2, 0xD8, 0xD9, 0xFC, 0xFF];
        let boundary_indices: [i16; 8] = [0, 32, 73, 74, 80, 81, 82, 88];
        for &marker in &markers {
            for &idx_l in &boundary_indices {
                let mut fec = [0u8; ADPCM_FEC_BYTES];
                let l_hdr = (0x5500u16 as i16 & !0x007F) | (idx_l & 0x007F);
                fec[0..2].copy_from_slice(&l_hdr.to_le_bytes());
                fec[2..4].copy_from_slice(&(-12345i16).to_le_bytes());
                fec[4] = marker;
                for b in &mut fec[5..] {
                    *b = (next_u32() >> 24) as u8;
                }
                let mut dec_s = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dec_d = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let ok_s = decode_fec_subframe_to_f32_scalar(&fec, &mut dec_s);
                let ok_d = decode_fec_subframe_to_f32(&fec, &mut dec_d);
                assert_eq!(ok_d, ok_s);
                for i in 0..SUBFRAME_STEREO_SAMPLES {
                    assert_eq!(
                        dec_d[i].to_bits(),
                        dec_s[i].to_bits(),
                        "direct decode mismatch marker={marker:#x} idx_l={idx_l} sample={i}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn bench_lpc_lossless_encode_decode() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Order-2 harmonic stereo (same as ci_quality_gate)
        let mut pcm_ord2 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = ((i as f32 * 0.09).sin() * 14_000.0) as i16;
            pcm_ord2[i * 2] = v;
            pcm_ord2[i * 2 + 1] = v.saturating_sub(120);
        }
        // 2. Order-2 wide stereo (same as as-ultra benchmark)
        let mut pcm_bench = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = (i as f32) / 48_000.0;
            pcm_bench[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 24_000.0) as i16;
            pcm_bench[i * 2 + 1] = ((t * 880.0 * std::f32::consts::TAU).cos() * 24_000.0) as i16;
        }
        // 3. Order-1 piecewise step
        let mut pcm_ord1 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let step = ((i / 16) as i16) * 2000 - 10_000;
            pcm_ord1[i * 2] = step;
            pcm_ord1[i * 2 + 1] = step / 2;
        }
        // 4. Order-0 moderate noise
        let mut pcm_ord0 = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut st = 0x1234_5678u32;
        for s in &mut pcm_ord0 {
            st = st.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *s = ((st as i32) >> 22) as i16;
        }

        let cases: [(&str, &[i16; SUBFRAME_STEREO_SAMPLES]); 4] = [
            ("ord2_gate", &pcm_ord2),
            ("ord2_bench", &pcm_bench),
            ("ord1_step", &pcm_ord1),
            ("ord0_noise", &pcm_ord0),
        ];

        // Warmup CPU turbo & caches
        {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let mut dec = [0i16; SUBFRAME_STEREO_SAMPLES];
            for _ in 0..20_000 {
                let n = encode_lossless_subframe(black_box(&pcm_ord2), black_box(&mut enc));
                let _ = decode_lossless_subframe(black_box(&enc[..n]), black_box(&mut dec));
            }
        }
        let iters = 200_000u32;
        for (name, pcm) in cases {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let enc_len = encode_lossless_subframe(pcm, &mut enc);
            let mut dec = [0i16; SUBFRAME_STEREO_SAMPLES];
            decode_lossless_subframe(&enc[..enc_len], &mut dec).unwrap();
            assert_eq!(&dec, pcm);

            let t0 = Instant::now();
            for _ in 0..iters {
                let n = encode_lossless_subframe(black_box(pcm), black_box(&mut enc));
                black_box(n);
            }
            let enc_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

            let slice = &enc[..enc_len];
            let t1 = Instant::now();
            for _ in 0..iters {
                let _ = decode_lossless_subframe(black_box(slice), black_box(&mut dec));
                black_box(dec[0]);
            }
            let dec_ns = t1.elapsed().as_nanos() as f64 / iters as f64;

            eprintln!(
                "bench {name:10}: len={enc_len:3}B ord=({},{}) | encode={enc_ns:5.1} ns | decode={dec_ns:5.1} ns",
                enc[1] & 3,
                (enc[1] >> 2) & 3
            );
        }

        let mut fec = [0u8; ADPCM_FEC_BYTES];
        let mut out_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        encode_fec_subframe(&pcm_bench, &mut fec);
        let t_fe = Instant::now();
        for _ in 0..iters {
            encode_fec_subframe(black_box(&pcm_bench), black_box(&mut fec));
            black_box(fec[0]);
        }
        let fe_ns = t_fe.elapsed().as_nanos() as f64 / iters as f64;
        let t_fd = Instant::now();
        for _ in 0..iters {
            let ok = decode_fec_subframe_to_f32(black_box(&fec), black_box(&mut out_f32));
            black_box(ok);
        }
        let fd_ns = t_fd.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!("bench fec_bench : encode_fec={fe_ns:5.1} ns | decode_fec={fd_ns:5.1} ns");
    }

    #[test]
    fn test_vbr_simd_vs_scalar_bit_exact_parity() {
        let mut cases: Vec<(&str, [i16; SUBFRAME_STEREO_SAMPLES])> = Vec::new();

        cases.push(("silence", [0i16; SUBFRAME_STEREO_SAMPLES]));

        let mut rails = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            rails[i * 2] = if i % 2 == 0 { i16::MIN } else { i16::MAX };
            rails[i * 2 + 1] = if i % 3 == 0 { i16::MAX } else { i16::MIN };
        }
        cases.push(("rails_alt", rails));
        cases.push(("rails_min", [i16::MIN; SUBFRAME_STEREO_SAMPLES]));
        cases.push(("rails_max", [i16::MAX; SUBFRAME_STEREO_SAMPLES]));

        let mut sine = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = (i as f32) / 48_000.0;
            sine[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 24_000.0) as i16;
            sine[i * 2 + 1] = ((t * 880.0 * std::f32::consts::TAU).cos() * 24_000.0) as i16;
        }
        cases.push(("sine_active", sine));

        for &onset in &[4usize, 15, 60, 119] {
            let mut tr_both = [0i16; SUBFRAME_STEREO_SAMPLES];
            let mut tr_l = [0i16; SUBFRAME_STEREO_SAMPLES];
            let mut tr_r = [0i16; SUBFRAME_STEREO_SAMPLES];
            for i in onset..SUBFRAME_FRAMES {
                let v = if (i - onset) % 2 == 0 { 28_000 } else { -28_000 };
                tr_both[i * 2] = v;
                tr_both[i * 2 + 1] = -v;
                tr_l[i * 2] = v;
                tr_r[i * 2 + 1] = v;
            }
            cases.push(("late_transient_both", tr_both));
            cases.push(("late_transient_l", tr_l));
            cases.push(("late_transient_r", tr_r));
        }

        let mut panned = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            panned[i * 2] = ((i as f32 * 0.25).sin() * 20_000.0) as i16;
            panned[i * 2 + 1] = if i >= 40 { 12_000 } else { 0 };
        }
        cases.push(("hard_panned_late_r", panned));

        let mut rng = 0xDEAD_BEEF_CAFE_BABEu64;
        for shift in [0u32, 2, 5, 9, 13] {
            for _ in 0..8 {
                let mut fuzz = [0i16; SUBFRAME_STEREO_SAMPLES];
                for s in &mut fuzz {
                    rng = rng
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    *s = ((rng >> 48) as i16) >> shift;
                }
                cases.push(("fuzz", fuzz));
            }
        }

        for (name, pcm) in &cases {
            for kbps in [96u16, 160, 256, 320] {
                let mut enc_fast = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let mut enc_scalar = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len_fast = encode_vbr_subframe(pcm, kbps, &mut enc_fast);
                let len_scalar = encode_vbr_subframe_layout_scalar(pcm, kbps, &mut enc_scalar, true);
                assert_eq!(len_fast, len_scalar, "len mismatch case={name} kbps={kbps}");
                assert_eq!(
                    &enc_fast[..len_fast],
                    &enc_scalar[..len_scalar],
                    "encode bytes mismatch case={name} kbps={kbps}"
                );

                let mut dec_fast = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dec_scalar = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                assert!(decode_vbr_subframe_to_f32(&enc_fast[..len_fast], &mut dec_fast));
                assert!(decode_vbr_subframe_to_f32_scalar(&enc_fast[..len_fast], &mut dec_scalar));
                for i in 0..SUBFRAME_STEREO_SAMPLES {
                    assert_eq!(
                        dec_fast[i].to_bits(),
                        dec_scalar[i].to_bits(),
                        "decode mismatch case={name} kbps={kbps} sample={i}"
                    );
                }

                let mut enc_leg = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len_leg = encode_vbr_subframe_layout_scalar(pcm, kbps, &mut enc_leg, false);
                let mut dec_leg_fast = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dec_leg_scalar = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                assert!(decode_vbr_subframe_to_f32(&enc_leg[..len_leg], &mut dec_leg_fast));
                assert!(decode_vbr_subframe_to_f32_scalar(&enc_leg[..len_leg], &mut dec_leg_scalar));
                for i in 0..SUBFRAME_STEREO_SAMPLES {
                    assert_eq!(
                        dec_leg_fast[i].to_bits(),
                        dec_leg_scalar[i].to_bits(),
                        "legacy decode mismatch case={name} kbps={kbps} sample={i}"
                    );
                }
            }
        }

        let mut rng2 = 0x1234_5678_9ABC_DEF0u64;
        for (idx, &len) in VBR_ENCODED_LENS.iter().enumerate() {
            for &flag in &[0x00u8, 0x80u8] {
                let mut raw = vec![0u8; len];
                for b in &mut raw {
                    rng2 = rng2.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    *b = (rng2 >> 56) as u8;
                }
                raw[0] = TAG_VBR_BFP;
                raw[1] = (idx as u8) | flag;
                if idx > 0 {
                    raw[4] &= 0x07;
                    raw[7] &= 0x07;
                }
                let mut dec_fast = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dec_scalar = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let ok_fast = decode_vbr_subframe_to_f32(&raw, &mut dec_fast);
                let ok_scalar = decode_vbr_subframe_to_f32_scalar(&raw, &mut dec_scalar);
                assert_eq!(ok_fast, ok_scalar, "arbitrary ok mismatch idx={idx} flag={flag:#x}");
                if ok_fast {
                    for i in 0..SUBFRAME_STEREO_SAMPLES {
                        assert_eq!(
                            dec_fast[i].to_bits(),
                            dec_scalar[i].to_bits(),
                            "arbitrary decode mismatch idx={idx} flag={flag:#x} sample={i}"
                        );
                    }
                }
            }
        }

        let mut dec_f = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut dec_s = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for bad in [&[][..], &[TAG_VBR_BFP][..], &[TAG_VBR_BFP, 0x80][..], &[TAG_VBR_BFP, 9][..], &[0x00; 36][..]] {
            assert_eq!(
                decode_vbr_subframe_to_f32(bad, &mut dec_f),
                decode_vbr_subframe_to_f32_scalar(bad, &mut dec_s),
            );
        }
    }

    #[test]
    #[ignore]
    fn bench_vbr_encode_decode() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut pcm_bench = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = (i as f32) / 48_000.0;
            pcm_bench[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 24_000.0) as i16;
            pcm_bench[i * 2 + 1] = ((t * 880.0 * std::f32::consts::TAU).cos() * 24_000.0) as i16;
        }

        {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let mut dec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for _ in 0..20_000 {
                let n = encode_vbr_subframe(black_box(&pcm_bench), 256, black_box(&mut enc));
                let _ = decode_vbr_subframe_to_f32(black_box(&enc[..n]), black_box(&mut dec));
            }
        }

        let iters = 200_000u32;
        for kbps in [96u16, 160, 256, 320] {
            let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let mut dec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let enc_len = encode_vbr_subframe(&pcm_bench, kbps, &mut enc);
            assert!(decode_vbr_subframe_to_f32(&enc[..enc_len], &mut dec));

            let t0 = Instant::now();
            for _ in 0..iters {
                let n = encode_vbr_subframe(black_box(&pcm_bench), kbps, black_box(&mut enc));
                black_box(n);
            }
            let enc_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

            let slice = &enc[..enc_len];
            let t1 = Instant::now();
            for _ in 0..iters {
                let ok = decode_vbr_subframe_to_f32(black_box(slice), black_box(&mut dec));
                black_box(ok);
            }
            let dec_ns = t1.elapsed().as_nanos() as f64 / iters as f64;

            eprintln!(
                "bench vbr_{kbps:3}k : len={enc_len:2}B | encode_vbr={enc_ns:6.1} ns | decode_vbr={dec_ns:6.1} ns"
            );
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn decode_lossless_adaptive_avx2_bmi2_matches_scalar_bit_exact() {
        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("bmi2"))
        {
            return;
        }

        let mut signals: Vec<[i16; SUBFRAME_STEREO_SAMPLES]> = Vec::new();
        signals.push([0i16; SUBFRAME_STEREO_SAMPLES]);

        let mut mono = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = ((i as f32 * 0.15).sin() * 20_000.0) as i16;
            mono[i * 2] = v;
            mono[i * 2 + 1] = v;
        }
        signals.push(mono);

        let mut const_side = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let v = ((i as f32 * 0.08).sin() * 15_000.0) as i16;
            const_side[i * 2] = v.saturating_add(123);
            const_side[i * 2 + 1] = v;
        }
        signals.push(const_side);

        let mut sine = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = (i as f32) / 48_000.0;
            sine[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 24_000.0) as i16;
            sine[i * 2 + 1] = ((t * 880.0 * std::f32::consts::TAU).cos() * 24_000.0) as i16;
        }
        signals.push(sine);

        let mut rng = 0x1234_5678u32;
        for scale in [4i32, 31, 255, 2047, 16383, 32767] {
            let mut noisy = [0i16; SUBFRAME_STEREO_SAMPLES];
            for s in noisy.iter_mut() {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let v = ((rng >> 16) as i16) as i32;
                *s = ((v * scale) >> 15) as i16;
            }
            signals.push(noisy);
        }

        let mut mixed = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..16 {
            mixed[i * 2] = if i % 2 == 0 { i16::MAX } else { i16::MIN };
            mixed[i * 2 + 1] = if i % 2 == 0 { i16::MIN } else { i16::MAX };
        }
        for i in 96..SUBFRAME_FRAMES {
            mixed[i * 2] = ((i as i32 - 96) * 137) as i16;
            mixed[i * 2 + 1] = -((i as i32 - 96) * 73) as i16;
        }
        signals.push(mixed);

        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        for sig in &signals {
            let n = encode_lossless_subframe(sig, &mut enc);
            if enc[0] == TAG_LPC_ADAPTIVE {
                let m_ord = enc[1] & 0x03;
                let s_ord = (enc[1] >> 2) & 0x03;
                let mut out_scalar = [0i16; SUBFRAME_STEREO_SAMPLES];
                let mut out_avx2 = [0i16; SUBFRAME_STEREO_SAMPLES];
                let r_s = decode_lossless_adaptive_scalar(&enc[..n], m_ord, s_ord, &mut out_scalar);
                let r_a = unsafe {
                    decode_lossless_adaptive_avx2_bmi2(&enc[..n], m_ord, s_ord, &mut out_avx2)
                };
                assert_eq!(r_s, Ok(()));
                assert_eq!(r_a, Ok(()));
                assert_eq!(out_avx2, out_scalar, "AVX2+BMI2 diverged from scalar");
                assert_eq!(out_avx2, *sig, "AVX2+BMI2 round-trip diverged from input");
            }
        }

        for m_ord in 0..=2u8 {
            for s_ord in 0..=2u8 {
                let mut pkt = vec![TAG_LPC_ADAPTIVE, (s_ord << 2) | m_ord];
                let mut nibs = [0u8; 30];
                for (i, nb) in nibs.iter_mut().enumerate() {
                    *nb = ((i + m_ord as usize * 3 + s_ord as usize) % 16) as u8;
                }
                for pair in nibs.as_chunks::<2>().0 {
                    pkt.push((pair[0] & 0x0F) | ((pair[1] & 0x0F) << 4));
                }
                let mut prng = 0xCAFE_BABEu32 ^ ((m_ord as u32) << 8) ^ (s_ord as u32);
                for &nb in &nibs {
                    let bw = if nb == 15 { 16usize } else { nb as usize };
                    for _ in 0..bw {
                        prng = prng.wrapping_mul(1664525).wrapping_add(1013904223);
                        pkt.push(((prng >> 24) as u8) & 0x03);
                    }
                }
                let mut out_s = [0i16; SUBFRAME_STEREO_SAMPLES];
                let mut out_a = [0i16; SUBFRAME_STEREO_SAMPLES];
                let r_s = decode_lossless_adaptive_scalar(&pkt, m_ord, s_ord, &mut out_s);
                let r_a = unsafe { decode_lossless_adaptive_avx2_bmi2(&pkt, m_ord, s_ord, &mut out_a) };
                assert_eq!(r_a, r_s, "result mismatch for orders ({m_ord}, {s_ord})");
                if r_s.is_ok() {
                    assert_eq!(out_a, out_s, "PCM mismatch for orders ({m_ord}, {s_ord})");
                }

                if pkt.len() > 17 {
                    assert_eq!(
                        unsafe {
                            decode_lossless_adaptive_avx2_bmi2(
                                &pkt[..pkt.len() - 1],
                                m_ord,
                                s_ord,
                                &mut out_a,
                            )
                        },
                        decode_lossless_adaptive_scalar(
                            &pkt[..pkt.len() - 1],
                            m_ord,
                            s_ord,
                            &mut out_s,
                        )
                    );
                }
                let mut trailing = pkt.clone();
                trailing.push(0xAA);
                assert_eq!(
                    unsafe {
                        decode_lossless_adaptive_avx2_bmi2(&trailing, m_ord, s_ord, &mut out_a)
                    },
                    decode_lossless_adaptive_scalar(&trailing, m_ord, s_ord, &mut out_s)
                );
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore]
    fn bench_c9_lpc_decode_scalar_vs_avx2() {
        use std::hint::black_box;
        use std::time::Instant;

        if !(std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("bmi2"))
        {
            return;
        }

        let mut pcm_music = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = (i as f32) / 48_000.0;
            pcm_music[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 24_000.0
                + (t * 1320.0 * std::f32::consts::TAU).sin() * 4_000.0) as i16;
            pcm_music[i * 2 + 1] = ((t * 880.0 * std::f32::consts::TAU).cos() * 22_000.0
                + (t * 2640.0 * std::f32::consts::TAU).sin() * 3_000.0) as i16;
        }

        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let enc_len = encode_lossless_subframe(&pcm_music, &mut enc);
        assert_eq!(enc[0], TAG_LPC_ADAPTIVE);
        let m_ord = enc[1] & 0x03;
        let s_ord = (enc[1] >> 2) & 0x03;
        let slice = &enc[..enc_len];

        let mut out_s = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut out_a = [0i16; SUBFRAME_STEREO_SAMPLES];
        for _ in 0..20_000 {
            let _ = decode_lossless_adaptive_scalar(black_box(slice), m_ord, s_ord, black_box(&mut out_s));
            let _ = unsafe {
                decode_lossless_adaptive_avx2_bmi2(black_box(slice), m_ord, s_ord, black_box(&mut out_a))
            };
        }
        assert_eq!(out_a, out_s);

        let iters = 300_000u32;
        let t0 = Instant::now();
        for _ in 0..iters {
            let r = decode_lossless_adaptive_scalar(black_box(slice), m_ord, s_ord, black_box(&mut out_s));
            let _ = black_box(r);
        }
        let scalar_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            let r = unsafe {
                decode_lossless_adaptive_avx2_bmi2(black_box(slice), m_ord, s_ord, black_box(&mut out_a))
            };
            let _ = black_box(r);
        }
        let avx2_ns = t1.elapsed().as_nanos() as f64 / iters as f64;

        eprintln!(
            "c9_bench decode_lossless_adaptive : len={enc_len}B ord=({m_ord},{s_ord}) | scalar={scalar_ns:6.1} ns | avx2_bmi2={avx2_ns:6.1} ns | speedup={:.2}x",
            scalar_ns / avx2_ns
        );
    }

    #[test]
    #[ignore]
    fn bench_c10_speed_lpc() {
        use std::hint::black_box;
        use std::time::Instant;


        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = i as f32 * 0.09;
            pcm[i * 2] = ((t.sin() * 14_000.0) + ((t * 2.7).cos() * 4_000.0)) as i16;
            pcm[i * 2 + 1] = ((t.cos() * 14_000.0) - ((t * 1.9).sin() * 4_000.0)) as i16;
        }

        fn bench(iters: u32, mut f: impl FnMut()) -> f64 {
            let mut runs = [0.0f64; 3];
            for r in &mut runs {
                let t0 = Instant::now();
                for _ in 0..iters {
                    f();
                }
                *r = t0.elapsed().as_nanos() as f64 / iters as f64;
            }
            runs.sort_by(|a, b| a.total_cmp(b));
            runs[1]
        }

        let mut enc_vbr = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let vbr_len = encode_vbr_subframe_layout_scalar(&pcm, 320, &mut enc_vbr, true);
        let mut dec_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let vbr_enc_s = bench(50_000, || {
            let n = encode_vbr_subframe_layout_scalar(black_box(&pcm), 320, black_box(&mut enc_vbr), true);
            black_box(n);
        });
        let vbr_enc_d = bench(50_000, || {
            let n = encode_vbr_subframe_fast(black_box(&pcm), 320, black_box(&mut enc_vbr));
            black_box(n);
        });
        let vbr_dec_s = bench(50_000, || {
            let ok = decode_vbr_subframe_to_f32_scalar(black_box(&enc_vbr[..vbr_len]), black_box(&mut dec_f32));
            black_box(ok);
        });
        let vbr_dec_d = bench(50_000, || {
            let ok = decode_vbr_subframe_to_f32(black_box(&enc_vbr[..vbr_len]), black_box(&mut dec_f32));
            black_box(ok);
        });

        let mut fec = [0u8; ADPCM_FEC_BYTES];
        encode_fec_subframe_scalar(&pcm, &mut fec);
        let fec_enc_s = bench(50_000, || {
            encode_fec_subframe_scalar(black_box(&pcm), black_box(&mut fec));
        });
        let fec_enc_d = bench(50_000, || {
            encode_fec_subframe(black_box(&pcm), black_box(&mut fec));
        });
        let fec_dec_s = bench(50_000, || {
            let ok = decode_fec_subframe_to_f32_scalar(black_box(&fec), black_box(&mut dec_f32));
            black_box(ok);
        });
        let fec_dec_d = bench(50_000, || {
            let ok = decode_fec_subframe_to_f32(black_box(&fec), black_box(&mut dec_f32));
            black_box(ok);
        });

        let vbr_enc_gpr = bench(50_000, || {
            let (sl, sr) = vbr_prescan_early_slopes_scalar(black_box(&pcm)).unwrap();
            let sil = vbr_initial_step_index(sl) & 0x07;
            let sir = vbr_initial_step_index(sr) & 0x07;
            enc_vbr[0] = TAG_VBR_BFP;
            enc_vbr[1] = 3;
            enc_vbr[2..4].copy_from_slice(&pcm[0].to_le_bytes());
            enc_vbr[4] = sil;
            enc_vbr[5..7].copy_from_slice(&pcm[1].to_le_bytes());
            enc_vbr[7] = sir;
            encode_vbr_bfp_loop_gpr(
                black_box(&pcm),
                3,
                VBR_INIT_STEPS[sil as usize],
                VBR_INIT_STEPS[sir as usize],
                black_box(&mut enc_vbr[8..98]),
            );
            black_box(98usize);
        });
        let vbr_dec_gpr = bench(50_000, || {
            let ok = decode_vbr_subframe_to_f32_gpr(black_box(&enc_vbr[..vbr_len]), black_box(&mut dec_f32));
            black_box(ok);
        });
        eprintln!("C10_BENCH vbr_enc_320_scalar    : {vbr_enc_s:8.1} ns");
        eprintln!("C10_BENCH vbr_enc_320_gpr_port  : {vbr_enc_gpr:8.1} ns");
        eprintln!("C10_BENCH vbr_enc_320_fast      : {vbr_enc_d:8.1} ns");
        eprintln!("C10_BENCH vbr_dec_320_scalar    : {vbr_dec_s:8.1} ns");
        eprintln!("C10_BENCH vbr_dec_320_gpr_port  : {vbr_dec_gpr:8.1} ns");
        eprintln!("C10_BENCH vbr_dec_320_fast      : {vbr_dec_d:8.1} ns");
        eprintln!("C10_BENCH fec_enc_scalar        : {fec_enc_s:8.1} ns");
        eprintln!("C10_BENCH fec_enc_fast          : {fec_enc_d:8.1} ns");
        eprintln!("C10_BENCH fec_dec_scalar        : {fec_dec_s:8.1} ns");
        eprintln!("C10_BENCH fec_dec_fast          : {fec_dec_d:8.1} ns");
    }


    #[test]
    fn c10_s2_vbr_and_fec_portable_gpr_bit_exact() {
        // Test active stereo, full-scale rails, and silent lead-in late-transient
        let mut active = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut rails = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut transient = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = i as f32 * 0.09;
            active[i * 2] = ((t.sin() * 14_000.0) + ((t * 2.7).cos() * 4_000.0)) as i16;
            active[i * 2 + 1] = ((t.cos() * 14_000.0) - ((t * 1.9).sin() * 4_000.0)) as i16;
            rails[i * 2] = if i % 2 == 0 { i16::MAX } else { i16::MIN };
            rails[i * 2 + 1] = if i % 3 == 0 { i16::MIN } else { i16::MAX };
            if i >= 40 {
                transient[i * 2] = (t.sin() * 20_000.0) as i16;
                transient[i * 2 + 1] = (t.cos() * 20_000.0) as i16;
            }
        }

        for pcm in [&active, &rails, &transient] {
            // 1. VBR prescan scalar vs GPR encode vs reference scalar across all 4 profiles
            for &kbps in &[96u16, 160, 256, 320] {
                let mut enc_ref = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len_ref = encode_vbr_subframe_layout_scalar(pcm, kbps, &mut enc_ref, true);

                let mut enc_fast = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                let len_fast = encode_vbr_subframe_fast(pcm, kbps, &mut enc_fast);
                assert_eq!(len_fast, len_ref);
                assert_eq!(&enc_fast[..len_fast], &enc_ref[..len_ref], "VBR fast encode mismatch kbps={kbps}");

                // Directly test portable prescan + GPR encoder path (ARM64 path)
                let idx = vbr_profile_index(kbps);
                if idx > 0 {
                    if let Some((sl, sr)) = vbr_prescan_early_slopes_scalar(pcm) {
                        let mut enc_gpr = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                        let elen = VBR_ENCODED_LENS[idx];
                        let spec = VBR_LADDER[idx];
                        enc_gpr[0] = TAG_VBR_BFP;
                        enc_gpr[1] = if spec.widths.len() > 1 { idx as u8 | 0x80 } else { idx as u8 };
                        let sil = vbr_initial_step_index(sl) & 0x07;
                        let sir = vbr_initial_step_index(sr) & 0x07;
                        enc_gpr[2..4].copy_from_slice(&pcm[0].to_le_bytes());
                        enc_gpr[4] = sil;
                        enc_gpr[5..7].copy_from_slice(&pcm[1].to_le_bytes());
                        enc_gpr[7] = sir;
                        encode_vbr_bfp_loop_gpr(pcm, idx, VBR_INIT_STEPS[sil as usize], VBR_INIT_STEPS[sir as usize], &mut enc_gpr[8..elen]);
                        assert_eq!(&enc_gpr[..elen], &enc_ref[..len_ref], "VBR portable GPR encode mismatch kbps={kbps}");
                    }
                }

                // 2. VBR portable GPR decode vs reference scalar decode (100% bit-exact)
                let mut dec_ref = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dec_gpr = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dec_disp = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                assert!(decode_vbr_subframe_to_f32_scalar(&enc_ref[..len_ref], &mut dec_ref));
                assert!(decode_vbr_subframe_to_f32_gpr(&enc_ref[..len_ref], &mut dec_gpr));
                assert!(decode_vbr_subframe_to_f32(&enc_ref[..len_ref], &mut dec_disp));
                for i in 0..SUBFRAME_STEREO_SAMPLES {
                    assert_eq!(dec_gpr[i].to_bits(), dec_ref[i].to_bits(), "VBR GPR decode mismatch kbps={kbps} i={i}");
                    assert_eq!(dec_disp[i].to_bits(), dec_ref[i].to_bits(), "VBR disp decode mismatch kbps={kbps} i={i}");
                }
            }

            // 3. FEC ADPCM scalar (with GPR loop) vs dispatched SIMD (100% bit-exact)
            let mut fec_s = [0u8; ADPCM_FEC_BYTES];
            let mut fec_d = [0u8; ADPCM_FEC_BYTES];
            encode_fec_subframe_scalar(pcm, &mut fec_s);
            encode_fec_subframe(pcm, &mut fec_d);
            assert_eq!(fec_s, fec_d, "FEC encode scalar vs dispatched mismatch");

            let mut fdec_s = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let mut fdec_d = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            assert!(decode_fec_subframe_to_f32_scalar(&fec_s, &mut fdec_s));
            assert!(decode_fec_subframe_to_f32(&fec_s, &mut fdec_d));
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                assert_eq!(fdec_s[i].to_bits(), fdec_d[i].to_bits(), "FEC decode mismatch i={i}");
            }
        }
    }


    #[test]
    fn test_p3_raw_pcm16_bulk_encode_decode_bit_exact_parity() {
        // Test empty, odd, boundary, and full subframe lengths including i16::MIN/MAX extremes.
        let test_lens = [0usize, 1, 2, 3, 7, 15, 16, 17, 63, 64, 127, 239, 240, 241];
        let extremes = [i16::MIN, i16::MAX, -1, 0, 1, -32_767, 32_766, 0x1234, -0x5678];

        for &len in &test_lens {
            let mut pcm = Vec::with_capacity(len);
            let mut rng = 0x9E37_79B9u32 ^ (len as u32);
            for i in 0..len {
                if i < extremes.len() {
                    pcm.push(extremes[i]);
                } else {
                    rng ^= rng << 13;
                    rng ^= rng >> 17;
                    rng ^= rng << 5;
                    pcm.push((rng as u16) as i16);
                }
            }

            // Reference byte-by-byte little-endian encoding
            let mut ref_bytes = vec![0u8; len * 2];
            for (chunk, &s) in ref_bytes.as_chunks_mut::<2>().0.iter_mut().zip(pcm.iter()) {
                *chunk = s.to_le_bytes();
            }

            let mut fast_bytes = vec![0xAAu8; len * 2];
            encode_raw_pcm16_bytes(&pcm, &mut fast_bytes);
            assert_eq!(fast_bytes, ref_bytes, "raw pcm16 encode mismatch for len={len}");

            let mut decoded = vec![0x5555i16; len];
            decode_raw_pcm16_bytes(&fast_bytes, &mut decoded);
            assert_eq!(decoded, pcm, "raw pcm16 decode mismatch for len={len}");
        }

        // Full subframe TAG_RAW_PCM16 fallback round-trip + invalid length rejection.
        let mut full_scale = [0i16; SUBFRAME_STEREO_SAMPLES];
        for (i, s) in full_scale.iter_mut().enumerate() {
            *s = if i % 2 == 0 { i16::MIN } else { i16::MAX };
        }
        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let enc_len = encode_lossless_subframe(&full_scale, &mut enc);
        assert_eq!(enc_len, MAX_LOSSLESS_SUBFRAME_BYTES);
        assert_eq!(enc[0], TAG_RAW_PCM16);

        let mut dec = [0i16; SUBFRAME_STEREO_SAMPLES];
        decode_lossless_subframe(&enc[..enc_len], &mut dec).unwrap();
        assert_eq!(dec, full_scale);

        // Verify scalar fallback matches dispatched encoder byte-for-byte.
        let mut enc_scalar = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let scalar_len = encode_lossless_subframe_scalar(&full_scale, &mut enc_scalar);
        assert_eq!(scalar_len, enc_len);
        assert_eq!(&enc_scalar[..scalar_len], &enc[..enc_len]);

        // Reject truncated (480) and oversized (482) TAG_RAW_PCM16 payloads.
        assert!(decode_lossless_subframe(&enc[..480], &mut dec).is_err());
        let mut over = vec![0u8; 482];
        over[..481].copy_from_slice(&enc);
        assert!(decode_lossless_subframe(&over, &mut dec).is_err());
    }

    #[test]
    fn test_p3_pcm24_encode_decode_bit_exact_and_non_finite_parity() {
        // Reference scalar implementation of PCM24 encode/decode.
        fn ref_encode_pcm24(
            pcm_f32: &[f32; SUBFRAME_STEREO_SAMPLES],
            out: &mut [u8; MAX_LOSSLESS_PCM24_BYTES],
        ) -> usize {
            let mut upper16 = [0i16; SUBFRAME_STEREO_SAMPLES];
            let mut lower8 = [0u8; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                let s24 = (pcm_f32[i].clamp(-1.0, 1.0) * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                upper16[i] = (s24 >> 8) as i16;
                lower8[i] = (s24 & 0xFF) as u8;
            }
            let mut enc16 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
            let len16 = encode_lossless_subframe(&upper16, &mut enc16);
            if lower8.iter().all(|&b| b == 0) {
                out[..len16].copy_from_slice(&enc16[..len16]);
                return len16;
            }
            out[0] = TAG_LPC_PCM24;
            out[1..1 + len16].copy_from_slice(&enc16[..len16]);
            out[1 + len16..1 + len16 + SUBFRAME_STEREO_SAMPLES].copy_from_slice(&lower8);
            1 + len16 + SUBFRAME_STEREO_SAMPLES
        }

        // Case 1: Mixed full-scale, NaN, +/-Inf, -0.0, subnormals, out-of-range, and 24-bit LSBs.
        let mut mixed = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        mixed[0] = f32::NAN;
        mixed[1] = f32::INFINITY;
        mixed[2] = f32::NEG_INFINITY;
        mixed[3] = -0.0;
        mixed[4] = 1.0;
        mixed[5] = -1.0;
        mixed[6] = 2.5;
        mixed[7] = -2.5;
        mixed[8] = f32::MIN_POSITIVE;
        mixed[9] = -f32::MIN_POSITIVE;
        mixed[10] = 1.0 / 8_388_608.0;
        mixed[11] = -1.0 / 8_388_608.0;
        for (i, sample) in mixed.iter_mut().enumerate().skip(12) {
            let s24 = ((i as i32 * 7919) % 16_777_215) - 8_388_608;
            *sample = (s24 as f32) * (1.0 / 8_388_608.0);
        }

        let mut enc_fast = [0xCCu8; MAX_LOSSLESS_PCM24_BYTES];
        let mut enc_ref = [0xDDu8; MAX_LOSSLESS_PCM24_BYTES];
        let len_fast = encode_lossless_pcm24_subframe(&mixed, &mut enc_fast);
        let len_ref = ref_encode_pcm24(&mixed, &mut enc_ref);
        assert_eq!(len_fast, len_ref);
        assert_eq!(&enc_fast[..len_fast], &enc_ref[..len_ref]);

        let mut dec = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_lossless_pcm24_to_f32(&enc_fast[..len_fast], &mut dec));
        assert_eq!(dec[0], 0.0, "NaN must decode to 0.0");
        assert_eq!(dec[1], 8_388_607.0 / 8_388_608.0, "+Inf must clamp to +FS");
        assert_eq!(dec[2], -1.0, "-Inf must clamp to -FS");
        assert_eq!(dec[4], 8_388_607.0 / 8_388_608.0);
        assert_eq!(dec[5], -1.0);
        assert_eq!(dec[6], 8_388_607.0 / 8_388_608.0);
        assert_eq!(dec[7], -1.0);
        assert_eq!(dec[10], 1.0 / 8_388_608.0);
        assert_eq!(dec[11], -1.0 / 8_388_608.0);

        // Case 2: Pure NaN/Inf/zero-LSB 16-bit fast path (no TAG_LPC_PCM24 wrapper).
        let mut only_16 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        only_16[0] = f32::NAN;
        only_16[1] = f32::NEG_INFINITY; // -8388608 has LSB 0
        only_16[2] = -1.0;
        only_16[3] = 32_767.0 / 32_768.0;
        let len_fast_16 = encode_lossless_pcm24_subframe(&only_16, &mut enc_fast);
        let len_ref_16 = ref_encode_pcm24(&only_16, &mut enc_ref);
        assert_eq!(len_fast_16, len_ref_16);
        assert_eq!(&enc_fast[..len_fast_16], &enc_ref[..len_ref_16]);
        assert_ne!(enc_fast[0], TAG_LPC_PCM24);
    }

    #[test]
    fn test_p8_opt_04_i16_subframe_to_f32_exhaustive_bit_exact() {
        let mut src = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut dst_fast = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut dst_scalar = [0.0f32; SUBFRAME_STEREO_SAMPLES];

        let mut val = i16::MIN as i32;
        while val <= i16::MAX as i32 {
            let chunk_start = val;
            for slot in &mut src {
                *slot = if val <= i16::MAX as i32 {
                    let s = val as i16;
                    val += 1;
                    s
                } else {
                    0
                };
            }
            i16_subframe_to_f32(&src, &mut dst_fast);
            i16_subframe_to_f32_scalar(&src, &mut dst_scalar);
            for (idx, ((&s, &f), &sc)) in src
                .iter()
                .zip(dst_fast.iter())
                .zip(dst_scalar.iter())
                .enumerate()
            {
                let div_ref = (s as f32) / 32768.0;
                assert_eq!(
                    f.to_bits(),
                    sc.to_bits(),
                    "fast vs scalar bit mismatch at chunk_start={chunk_start} idx={idx} s={s}"
                );
                assert_eq!(
                    f.to_bits(),
                    div_ref.to_bits(),
                    "fast vs div bit mismatch at chunk_start={chunk_start} idx={idx} s={s}"
                );
            }
        }
    }


    #[test]
    fn decode_lossless_adaptive_scalar_extreme_residuals_return_err_without_overflow() {
        // Order-2 mid & side with 30 blocks at nib=15 (bit_width=16) of 0xFF (max magnitude residuals)
        // previously overflowed non-wrapping `mid - (side >> 1)` / `r + side` in debug builds.
        // Header layout: [TAG_LPC_ADAPTIVE, (s_order << 2) | m_order, widths[15]] (17 bytes).
        let mut encoded = Vec::with_capacity(17 + 30 * 16);
        encoded.push(TAG_LPC_ADAPTIVE);
        encoded.push((2u8 << 2) | 2u8); // m_ord = 2, s_ord = 2
        encoded.extend_from_slice(&[0xFFu8; 15]); // all 30 block nibbles = 15 (16-bit)
        encoded.extend_from_slice(&[0xFFu8; 30 * 16]);
        let mut out = [0i16; SUBFRAME_STEREO_SAMPLES];
        let res_scalar = decode_lossless_adaptive_scalar(&encoded, 2, 2, &mut out);
        assert_eq!(res_scalar, Err("Corrupt LPC residual out of i16 range"));
        let res = decode_lossless_subframe(&encoded, &mut out);
        assert_eq!(res, Err("Corrupt LPC residual out of i16 range"));
    }

    #[test]
    fn decode_lossless_packed_extreme_residuals_return_err_without_overflow() {
        // Order-2 TAG_LPC_PACKED frame with 30 blocks at bit_width=16 of 0xFF (max magnitude residuals).
        let mut encoded = Vec::with_capacity(1 + 30 * 17);
        encoded.push(TAG_LPC_PACKED);
        for _ in 0..30 {
            encoded.push(16u8);
            encoded.extend_from_slice(&[0xFFu8; 16]);
        }
        let mut out = [0i16; SUBFRAME_STEREO_SAMPLES];
        let res = decode_lossless_subframe(&encoded, &mut out);
        assert_eq!(res, Err("Corrupt LPC residual out of i16 range"));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_adpcm_step_fast_matches_scalar() {
        let sample: i16 = kani::any();
        let pred_init: i32 = kani::any();
        let idx_init: usize = kani::any();
        kani::assume((-32768..=32767).contains(&pred_init));
        kani::assume(idx_init <= 88);

        let mut pred_fast = pred_init;
        let mut idx_fast = idx_init;
        let mut step_fast = IMA_STEP_TABLE[idx_init];
        let nib_fast = encode_adpcm_step_fast(sample, &mut pred_fast, &mut idx_fast, &mut step_fast);

        let mut pred_scalar = pred_init;
        let mut idx_scalar = idx_init as i8;
        let nib_scalar = encode_adpcm_sample(sample, &mut pred_scalar, &mut idx_scalar, 0, false);
        let step_scalar = IMA_STEP_TABLE[idx_scalar as usize];

        assert_eq!(nib_fast, nib_scalar);
        assert_eq!(pred_fast, pred_scalar);
        assert_eq!(idx_fast, idx_scalar as usize);
        assert_eq!(step_fast, step_scalar);
    }

    #[kani::proof]
    fn verify_adpcm_step_invariants() {
        let sample: i16 = kani::any();
        let mut pred: i32 = kani::any();
        let mut idx: usize = kani::any();
        kani::assume((-32768..=32767).contains(&pred));
        kani::assume(idx <= 88);
        let mut step = IMA_STEP_TABLE[idx];

        let nib = encode_adpcm_step_fast(sample, &mut pred, &mut idx, &mut step);
        assert!(nib <= 15);
        assert!(idx <= 88);
        assert_eq!(step, IMA_STEP_TABLE[idx]);
        assert!((-32768..=32767).contains(&pred));
    }

    #[kani::proof]
    fn verify_vbr_enc_step_w3_matches_scalar() {
        let sample: i16 = kani::any();
        let prev_init: i32 = kani::any();
        let step_init: i32 = kani::any();
        kani::assume((-32768..=32767).contains(&prev_init));
        kani::assume((VBR_MIN_STEP..=8192).contains(&step_init));

        let mut prev_fast = prev_init;
        let mut step_fast = step_init;
        let code_fast = vbr_enc_step_w3(sample as i32, &mut prev_fast, &mut step_fast);

        let residual = (sample as i32) - prev_init;
        let s2 = step_init << 1;
        let code_sc: u32 = if residual >= 0 {
            if residual >= s2 {
                6 + u32::from(residual >= s2 + step_init)
            } else {
                4 + u32::from(residual >= step_init)
            }
        } else if residual >= -s2 {
            2 + u32::from(residual >= -step_init)
        } else {
            u32::from(residual >= -(s2 + step_init))
        };
        let dequant = ((2 * code_sc as i32 + 1 - 8) * step_init) >> 1;
        let prev_sc = (prev_init + dequant).clamp(-32_768, 32_767);
        let mut prev_bit = 0u8;
        let step_sc = adapt_vbr_step(step_init, code_sc, 3, &mut prev_bit, VBR_MIN_STEP);

        assert_eq!(code_fast, code_sc as u64);
        assert_eq!(prev_fast, prev_sc);
        assert_eq!(step_fast, step_sc);
    }

    #[kani::proof]
    fn verify_zigzag_roundtrip() {
        let v: i32 = kani::any();
        assert_eq!(zigzag_decode(zigzag_encode(v)), v);
    }
}

#[cfg(kani)]
mod kani_e04_proofs {
    use super::*;

    #[kani::proof]
    fn proof_cvsd_step_update_equiv() {
        let step: i32 = kani::any();
        kani::assume((2..=16_384).contains(&step));
        let mut hist_fast: u8 = kani::any();
        kani::assume(hist_fast <= 7);
        let mut hist_ref = hist_fast;
        let bit: u8 = kani::any();
        kani::assume(bit <= 1);

        let fast_step = cvsd_step_update_branchless(step, &mut hist_fast, bit);

        hist_ref = ((hist_ref << 1) | (bit & 1)) & 0x07;
        let ref_step = if hist_ref == 0 || hist_ref == 0x07 {
            (step + (step >> 2) + 1).min(16_384)
        } else {
            (step - (step >> 3).max(1)).max(2)
        };

        assert_eq!(fast_step, ref_step);
        assert_eq!(hist_fast, hist_ref);
    }

    #[kani::proof]
    fn proof_div_64_trunc_equiv() {
        let x: i32 = kani::any();
        kani::assume((-65_535..=65_535).contains(&x));
        assert_eq!(div_64_trunc_i32(x), x / 64);
    }

    #[kani::proof]
    fn proof_encode_adpcm_step_equiv() {
        let sample: i16 = kani::any();
        let pred_init: i32 = kani::any();
        kani::assume((-32_768..=32_767).contains(&pred_init));
        let idx_init: usize = kani::any();
        kani::assume(idx_init < IMA_STEP_TABLE.len());

        let mut pred_fast = pred_init;
        let mut idx_fast = idx_init;
        let mut step_fast = IMA_STEP_TABLE[idx_init];
        let nib_fast = encode_adpcm_step_fast(sample, &mut pred_fast, &mut idx_fast, &mut step_fast);

        let mut pred_ref = pred_init;
        let mut idx_ref = idx_init as i8;
        let nib_ref = encode_adpcm_sample(sample, &mut pred_ref, &mut idx_ref, 0, false);

        assert_eq!(nib_fast, nib_ref);
        assert_eq!(pred_fast, pred_ref);
        assert_eq!(idx_fast, idx_ref as usize);
        assert_eq!(step_fast, IMA_STEP_TABLE[idx_fast]);
    }
}

