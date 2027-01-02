//! RFC 8439 ChaCha20-Poly1305 AEAD for AudioShare Ultra v3 wire format.
//!
//! The session key is PBKDF2-HMAC-SHA256(65,536 rounds) over the pairing PIN
//! with a fixed domain salt. Each `SessionKey::from_pin` also draws a random
//! 4-byte per-session nonce salt, so restarting a host with the same PIN never
//! reuses a keystream (no two-time pad). Audio uses a 12-byte nonce derived from
//! that salt; feedback uses a truncated HMAC-SHA256 (nonce-misuse resistant).
//!
//! # Memory Zeroization & Pre-Keyed Ciphers
//! `SessionKey` is non-`Copy`, implements `Clone`, and caches the initialized
//! `ChaCha20Poly1305` cipher and pre-keyed `Hmac<Sha256>` instance so the
//! per-packet hot path avoids re-running key schedules on every datagram.
//! `SessionKey::zeroize(&mut self)` wipes key and salt bytes with volatile
//! writes + a `SeqCst` compiler fence and overwrites cached cipher/HMAC state,
//! and `Drop` invokes `zeroize()` automatically. [`ZeroizingSessionKey`]
//! remains available as a compatible RAII wrapper.
//!
//! # Nonce Uniqueness Contract
//! Audio packets use a 12-byte nonce:
//! `salt(4) | tx_timestamp_us(4) | sequence(2) | stream_id(1) | 0xA5(1)`.
//! - `tx_timestamp_us` is a `u32` microsecond counter that wraps every ~71.58
//!   minutes (`2^32 us`). Senders must call [`SessionKey::rotate_session_salt`]
//!   at least every [`RECOMMENDED_SALT_ROTATION_SECS`] (30 minutes) and on
//!   every stream restart or PIN re-apply.
//! - `sequence` wraps every 65,536 frames (~2.73 minutes at 2.5 ms/frame) and
//!   is disambiguated by `tx_timestamp_us`.
//! - Retransmissions must resend the already-encrypted datagram bytes verbatim
//!   rather than re-encrypting modified plaintext under the same
//!   `(tx_timestamp_us, sequence, stream_id)`.
//! - Synthetic/test senders using `tx_timestamp_us == 0` must advance
//!   `sequence`, vary `stream_id`, or call `rotate_session_salt()` before
//!   encrypting a distinct payload.

use core::ops::{Deref, DerefMut};
use core::sync::atomic::{compiler_fence, Ordering};

use aes_gcm::{Aes128Gcm, Nonce as AesNonce, Tag as AesTag};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac_array;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::wire::{WireHeader, CONTROL_FEEDBACK_BODY_LEN, HEADER_AAD_LEN, HOST_STATE_BODY_LEN, MIC_CONFIG_BODY_LEN, WIRE_MAGIC};

const PIN_KDF_SALT: &[u8] = b"AudioShareUltra-v2-PBKDF2-SHA256";
const PIN_KDF_ROUNDS: u32 = 65_536;
const FEEDBACK_MAC_DOMAIN: &[u8] = b"ASULCTR3-MAC";
const HOST_STATE_MAC_DOMAIN: &[u8] = b"ASULHST3-MAC";
const MIC_CONFIG_MAC_DOMAIN: &[u8] = b"ASULMIC1-MAC";
const HANDSHAKE_MAC_DOMAIN: &[u8] = b"ASULHSK3-MAC";
const AES128_GCM_KEY_DOMAIN: &[u8] = b"ASUL-AES128GCM-KEY-v1";
const NOW_PLAYING_KEY_DOMAIN: &[u8] = b"ASULMET1-KEY-v1";
/// Nonce length for AEAD-encrypted host-to-client Now-Playing packets (`ASULMET1`).
pub const NOW_PLAYING_NONCE_LEN: usize = 12;

/// Per-session nonce salt length (also transmitted in the AEAD trailer).
pub const NONCE_SALT_LEN: usize = 4;
/// Tag length: Poly1305 for audio, truncated HMAC-SHA256 for feedback.
/// The full wire trailer is salt + tag = 20 bytes.
pub const AEAD_TAG_LEN: usize = 16;
/// Length in bytes of a per-session handshake salt (128-bit session binding).
pub const HANDSHAKE_SALT_LEN: usize = 16;
/// Length in bytes of a truncated HMAC-SHA256 session handshake digest.
pub const HANDSHAKE_MAC_LEN: usize = AEAD_TAG_LEN;

/// 128-bit per-session handshake salt binding session handshakes to a specific
/// connection instance so peers sharing a static PIN cannot replay handshake
/// authentication digests across sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionHandshakeSalt([u8; HANDSHAKE_SALT_LEN]);

impl SessionHandshakeSalt {
    /// Draw a fresh 128-bit per-session handshake salt from the OS CSPRNG,
    /// falling back to a monotonic-counter + PID + timestamp SHA-256 mix if
    /// `getrandom` is unavailable.
    pub fn generate() -> Self {
        let mut bytes = [0u8; HANDSHAKE_SALT_LEN];
        if getrandom::getrandom(&mut bytes).is_err() || bytes == [0u8; HANDSHAKE_SALT_LEN] {
            bytes = Self::fallback_salt();
        }
        Self(bytes)
    }

    fn fallback_salt() -> [u8; HANDSHAKE_SALT_LEN] {
        static HANDSHAKE_FALLBACK_COUNTER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let seq = HANDSHAKE_FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut hasher = Sha256::new();
        hasher.update(HANDSHAKE_MAC_DOMAIN);
        hasher.update(seq.to_be_bytes());
        hasher.update(std::process::id().to_be_bytes());
        hasher.update(nanos.to_be_bytes());
        let digest = hasher.finalize();
        let mut out = [0u8; HANDSHAKE_SALT_LEN];
        out.copy_from_slice(&digest[..HANDSHAKE_SALT_LEN]);
        if out == [0u8; HANDSHAKE_SALT_LEN] {
            out[0] = 1;
        }
        out
    }

    /// Construct a handshake salt from an exact 16-byte wire representation.
    #[inline]
    pub const fn from_bytes(bytes: [u8; HANDSHAKE_SALT_LEN]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw 16-byte handshake salt.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; HANDSHAKE_SALT_LEN] {
        &self.0
    }

    /// Returns `true` when all 16 salt bytes are zero (uninitialized).
    #[inline]
    pub const fn is_zero(&self) -> bool {
        let mut i = 0;
        while i < HANDSHAKE_SALT_LEN {
            if self.0[i] != 0 {
                return false;
            }
            i += 1;
        }
        true
    }
}
/// Constant-time byte-slice equality backed by `subtle::ConstantTimeEq`.
#[inline]
pub fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

/// Recommended upper bound between [`SessionKey::rotate_session_salt`] calls
/// (30 minutes), safely below the ~71.58-minute `u32` microsecond wrap.
pub const RECOMMENDED_SALT_ROTATION_SECS: u64 = 30 * 60;

/// Selectable AEAD cipher suite for AudioShare Ultra audio packets.
///
/// [`CipherSuite::ChaCha20Poly1305`] is the default for 100% v3 wire
/// compatibility. [`CipherSuite::Aes128Gcm`] enables hardware-accelerated
/// AES-NI + CLMUL authenticated encryption on x86_64 / ARMv8 Crypto hosts
/// using a domain-separated 128-bit subkey derived from the session key.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CipherSuite {
    /// RFC 8439 ChaCha20-Poly1305 (256-bit key, 96-bit nonce, 128-bit tag).
    #[default]
    ChaCha20Poly1305 = 0,
    /// NIST SP 800-38D AES-128-GCM (128-bit domain-separated subkey, 96-bit nonce, 128-bit tag).
    Aes128Gcm = 1,
}

impl CipherSuite {
    /// Encode the cipher suite identifier as a wire byte.
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decode a wire byte into a [`CipherSuite`], rejecting unknown values.
    #[inline]
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::ChaCha20Poly1305),
            1 => Some(Self::Aes128Gcm),
            _ => None,
        }
    }
}

/// Detect whether the current CPU provides hardware-accelerated AES-GCM instructions.
///
/// - `x86_64`: requires both `aes` (AES-NI) and `pclmulqdq` (CLMUL GHASH).
/// - `aarch64`: requires `aes` (ARMv8 Crypto Extensions).
/// - Other targets: returns `false` so [`CipherSuite::ChaCha20Poly1305`] is used.
#[inline]
pub fn platform_has_hw_aes() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
    }
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("aes")
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        false
    }
}

/// Scrub sensitive stack or heap bytes with volatile writes and a `SeqCst`
/// compiler fence so the optimizer cannot elide the wipe.
#[inline]
fn volatile_zero_bytes(bytes: &mut [u8]) {
    // SAFETY: Every reference in `bytes` points to valid, aligned, exclusively-owned memory.
    unsafe {
        for b in bytes {
            core::ptr::write_volatile(b, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Derive a domain-separated 128-bit AES-128-GCM subkey from the 256-bit
/// PBKDF2 master session key so both cipher suites have independent keys.
#[inline]
fn derive_aes128_key(master_key: &[u8; 32]) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(AES128_GCM_KEY_DOMAIN);
    hasher.update(master_key);
    let mut digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    volatile_zero_bytes(digest.as_mut_slice());
    out
}

/// 256-bit symmetric session key derived from a pairing PIN or QR token,
/// caching pre-keyed AEAD (ChaCha20-Poly1305 and AES-128-GCM) and HMAC
/// instances and zeroizing on `Drop`.
#[derive(Clone)]
pub struct SessionKey {
    key: [u8; 32],
    session_salt: [u8; NONCE_SALT_LEN],
    cipher_suite: CipherSuite,
    cipher: ChaCha20Poly1305,
    aes_cipher: Aes128Gcm,
    feedback_mac: Hmac<Sha256>,
    zeroized: bool,
}

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionKey(<redacted>)")
    }
}

impl PartialEq for SessionKey {
    fn eq(&self, other: &Self) -> bool {
        if self.zeroized || other.zeroized {
            return false;
        }
        // Constant-time comparison of the derived key only: the random nonce
        // salt differs per instance even for the same PIN.
        bool::from(self.key.ct_eq(&other.key))
    }
}
impl Eq for SessionKey {}

impl SessionKey {
    /// Derive a 256-bit key with 65,536 PBKDF2-HMAC-SHA256 rounds and draw a
    /// fresh OS-CPRNG 4-byte session nonce salt using the default
    /// [`CipherSuite::ChaCha20Poly1305`] suite.
    pub fn from_pin(pin: &str) -> Self {
        Self::from_pin_with_suite(pin, CipherSuite::ChaCha20Poly1305)
    }

    /// Derive a session key from `pin` configured with the specified
    /// [`CipherSuite`] for audio packet encryption/decryption.
    pub fn from_pin_with_suite(pin: &str, cipher_suite: CipherSuite) -> Self {
        let key = pbkdf2_hmac_array::<Sha256, 32>(pin.as_bytes(), PIN_KDF_SALT, PIN_KDF_ROUNDS);
        let mut session_salt = [0u8; NONCE_SALT_LEN];
        if getrandom::getrandom(&mut session_salt).is_err() {
            session_salt = Self::fallback_session_salt();
        }
        let cipher = ChaCha20Poly1305::new_from_slice(&key).expect("32-byte key");
        let mut aes_key = derive_aes128_key(&key);
        let aes_cipher = Aes128Gcm::new_from_slice(&aes_key).expect("16-byte AES-128 key");
        volatile_zero_bytes(&mut aes_key);
        let mut feedback_mac = <Hmac<Sha256> as Mac>::new_from_slice(&key).expect("32-byte key");
        feedback_mac.update(FEEDBACK_MAC_DOMAIN);
        Self {
            key,
            session_salt,
            cipher_suite,
            cipher,
            aes_cipher,
            feedback_mac,
            zeroized: false,
        }
    }

    /// Return the active [`CipherSuite`] used by [`Self::encrypt_audio_in_place`]
    /// and [`Self::decrypt_audio_in_place`].
    #[inline]
    pub fn cipher_suite(&self) -> CipherSuite {
        self.cipher_suite
    }

    /// Switch the active [`CipherSuite`] in place without re-running PBKDF2.
    #[inline]
    pub fn set_cipher_suite(&mut self, suite: CipherSuite) {
        self.cipher_suite = suite;
    }

    /// Return a clone of this key configured with the specified [`CipherSuite`].
    #[inline]
    pub fn with_cipher_suite(&self, suite: CipherSuite) -> Self {
        let mut cloned = self.clone();
        cloned.cipher_suite = suite;
        cloned
    }

    /// Monotonic-counter + PID + nanosecond-clock fallback salt used only when
    /// OS CSPRNG (`getrandom`) returns an error, preventing duplicate salts on
    /// coarse-clock rapid reconnects.
    fn fallback_session_salt() -> [u8; NONCE_SALT_LEN] {
        static FALLBACK_COUNTER: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(1);
        let seq = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut x = (nanos as u32)
            ^ ((nanos >> 32) as u32)
            ^ std::process::id().rotate_left(13)
            ^ seq.wrapping_mul(0x9E37_79B9);
        x ^= x >> 16;
        x = x.wrapping_mul(0x85EB_CA6B);
        x ^= x >> 13;
        x = x.wrapping_mul(0xC2B2_AE35);
        x ^= x >> 16;
        x.to_be_bytes()
    }

    /// Return the current 4-byte per-session nonce salt.
    #[inline]
    pub fn session_salt(&self) -> [u8; NONCE_SALT_LEN] {
        self.session_salt
    }

    /// Scrub the 256-bit key, 4-byte session salt, and cached key schedules
    /// from memory using volatile writes and a `SeqCst` compiler fence so the
    /// optimizer cannot elide the wipe on disconnect, PIN change, or `Drop`.
    pub fn zeroize(&mut self) {
        volatile_zero_bytes(&mut self.key);
        volatile_zero_bytes(&mut self.session_salt);
        // `ChaCha20Poly1305` implements `Drop` (`ZeroizeOnDrop`), so replacing
        // it scrubs the previous key schedule automatically.
        self.cipher = ChaCha20Poly1305::new_from_slice(&[0u8; 32]).expect("32-byte zero key");
        let zero_aes = Aes128Gcm::new_from_slice(&[0u8; 16]).expect("16-byte zero key");
        let mut zero_mac =
            <Hmac<Sha256> as Mac>::new_from_slice(&[0u8; 32]).expect("32-byte zero key");
        zero_mac.update(FEEDBACK_MAC_DOMAIN);
        // SAFETY: Neither `Aes128Gcm` nor `Hmac<Sha256>` owns heap allocations;
        // volatile writes prevent LLVM from dead-store eliminating the wipe in `Drop`.
        unsafe {
            core::ptr::write_volatile(&mut self.aes_cipher, zero_aes);
            core::ptr::write_volatile(&mut self.feedback_mac, zero_mac);
            core::ptr::write_volatile(&mut self.zeroized, true);
        }
        compiler_fence(Ordering::SeqCst);
    }

    /// Return a clone of this key with a freshly rotated 4-byte session salt.
    pub fn with_rotated_salt(&self) -> Self {
        let mut cloned = self.clone();
        cloned.rotate_session_salt();
        cloned
    }

    /// Rotate the 4-byte session nonce salt to a fresh value while leaving the
    /// derived key untouched. Draws from the OS CSPRNG; if that fails or the
    /// RNG happens to return the current salt, advance the previous salt by
    /// one instead so the salt is always different (no nonce reuse).
    pub fn rotate_session_salt(&mut self) {
        if self.zeroized {
            return;
        }
        let prev = self.session_salt;
        let mut fresh = [0u8; NONCE_SALT_LEN];
        let changed = getrandom::getrandom(&mut fresh).is_ok() && fresh != prev;
        self.session_salt = if changed {
            fresh
        } else {
            u32::from_be_bytes(prev).wrapping_add(1).to_be_bytes()
        };
    }

    /// 12-byte nonce for an audio packet:
    /// `salt(4) | tx_timestamp_us(4) | seq(2) | stream_id(1) | domain(1)`.
    ///
    /// Wire-compatible with AudioShare Ultra v3. Uniqueness requires callers to
    /// rotate `session_salt` before `tx_timestamp_us` wraps (~71.58 min; see
    /// [`RECOMMENDED_SALT_ROTATION_SECS`]) and never re-encrypt distinct
    /// payloads with the same `(salt, tx_timestamp_us, sequence, stream_id)`.
    #[inline]
    fn audio_nonce(salt: &[u8; NONCE_SALT_LEN], header: &WireHeader) -> [u8; 12] {
        let ts = header.tx_timestamp_us.to_be_bytes();
        let seq = header.sequence.to_be_bytes();
        [
            salt[0],
            salt[1],
            salt[2],
            salt[3],
            ts[0],
            ts[1],
            ts[2],
            ts[3],
            seq[0],
            seq[1],
            header.stream_id,
            WIRE_MAGIC,
        ]
    }

    /// Build the 20-byte AAD (`header_16(16) | salt(4)`) authenticating the
    /// packet header and per-session nonce salt for both AEAD cipher suites.
    #[inline]
    fn audio_aad(
        header_16: &[u8; HEADER_AAD_LEN],
        salt: &[u8; NONCE_SALT_LEN],
    ) -> [u8; HEADER_AAD_LEN + NONCE_SALT_LEN] {
        let mut aad = [0u8; HEADER_AAD_LEN + NONCE_SALT_LEN];
        aad[..HEADER_AAD_LEN].copy_from_slice(header_16);
        aad[HEADER_AAD_LEN..].copy_from_slice(salt);
        aad
    }

    /// Encrypt `payload` in place, authenticating the 16-byte wire header body
    /// and the 4-byte session salt as AAD. Returns the salt and detached 16-byte tag.
    ///
    /// Dispatches to the active [`CipherSuite`] (ChaCha20-Poly1305 by default,
    /// or hardware-accelerated AES-128-GCM when configured).
    ///
    /// Callers must never pass two different plaintexts with the same
    /// `(session_salt, header.tx_timestamp_us, header.sequence, header.stream_id)`;
    /// retransmits must resend the already-encrypted datagram bytes verbatim.
    #[inline]
    pub fn encrypt_audio_in_place(
        &self,
        header_16: &[u8; HEADER_AAD_LEN],
        header: &WireHeader,
        payload: &mut [u8],
    ) -> ([u8; NONCE_SALT_LEN], [u8; AEAD_TAG_LEN]) {
        debug_assert!(!self.zeroized, "encrypt_audio_in_place called on zeroized SessionKey");
        if self.zeroized {
            return ([0u8; NONCE_SALT_LEN], [0u8; AEAD_TAG_LEN]);
        }
        let nonce_bytes = Self::audio_nonce(&self.session_salt, header);
        let aad = Self::audio_aad(header_16, &self.session_salt);
        let tag: [u8; AEAD_TAG_LEN] = match self.cipher_suite {
            CipherSuite::ChaCha20Poly1305 => {
                let nonce = Nonce::from(nonce_bytes);
                self.cipher
                    .encrypt_in_place_detached(&nonce, &aad, payload)
                    .expect("AEAD encrypt in place")
                    .into()
            }
            CipherSuite::Aes128Gcm => {
                let nonce = AesNonce::from(nonce_bytes);
                self.aes_cipher
                    .encrypt_in_place_detached(&nonce, &aad, payload)
                    .expect("AES-128-GCM encrypt in place")
                    .into()
            }
        };
        (self.session_salt, tag)
    }

    /// Constant-time verify + decrypt using the active [`CipherSuite`]. Returns
    /// `false` on any tag mismatch without decrypting into plaintext.
    #[inline]
    pub fn decrypt_audio_in_place(
        &self,
        header_16: &[u8; HEADER_AAD_LEN],
        header: &WireHeader,
        salt: &[u8; NONCE_SALT_LEN],
        payload: &mut [u8],
        tag: &[u8; AEAD_TAG_LEN],
    ) -> bool {
        if self.zeroized {
            return false;
        }
        let nonce_bytes = Self::audio_nonce(salt, header);
        let aad = Self::audio_aad(header_16, salt);
        match self.cipher_suite {
            CipherSuite::ChaCha20Poly1305 => {
                let nonce = Nonce::from(nonce_bytes);
                let tag_arr = Tag::from(*tag);
                self.cipher
                    .decrypt_in_place_detached(&nonce, &aad, payload, &tag_arr)
                    .is_ok()
            }
            CipherSuite::Aes128Gcm => {
                let nonce = AesNonce::from(nonce_bytes);
                let tag_arr = AesTag::from(*tag);
                self.aes_cipher
                    .decrypt_in_place_detached(&nonce, &aad, payload, &tag_arr)
                    .is_ok()
            }
        }
    }

    /// Compute a 128-bit truncated HMAC-SHA256 tag over the 32-byte feedback
    /// body + sequence using domain `ASULCTR3-MAC`. Unlike Poly1305, HMAC-SHA256
    /// is nonce-misuse resistant when multiple clients or reconnects share the
    /// same PIN and start at seq=1.
    #[inline]
    pub fn sign_feedback(
        &self,
        body_32: &[u8; CONTROL_FEEDBACK_BODY_LEN],
        feedback_seq: u32,
    ) -> [u8; AEAD_TAG_LEN] {
        debug_assert!(!self.zeroized, "sign_feedback called on zeroized SessionKey");
        if self.zeroized {
            return [0u8; AEAD_TAG_LEN];
        }
        let mut msg = [0u8; 4 + CONTROL_FEEDBACK_BODY_LEN];
        msg[..4].copy_from_slice(&feedback_seq.to_be_bytes());
        msg[4..].copy_from_slice(body_32);
        // `self.feedback_mac` is pre-updated with `FEEDBACK_MAC_DOMAIN`.
        let mut mac = self.feedback_mac.clone();
        mac.update(&msg);
        let digest = mac.finalize().into_bytes();
        let mut out = [0u8; AEAD_TAG_LEN];
        out.copy_from_slice(&digest[..AEAD_TAG_LEN]);
        out
    }

    /// Constant-time 128-bit HMAC-SHA256 feedback tag verification.
    #[inline]
    pub fn verify_feedback(
        &self,
        body_32: &[u8; CONTROL_FEEDBACK_BODY_LEN],
        feedback_seq: u32,
        tag: &[u8; AEAD_TAG_LEN],
    ) -> bool {
        if self.zeroized {
            return false;
        }
        let expected = self.sign_feedback(body_32, feedback_seq);
        bool::from(expected.ct_eq(tag))
    }

    /// Compute a domain-separated 128-bit truncated HMAC-SHA256 tag over a
    /// 16-byte Host -> Client state sync packet (`ASULHST3-MAC`).
    #[inline]
    pub fn sign_host_state(
        &self,
        body_16: &[u8; HOST_STATE_BODY_LEN],
        state_seq: u32,
    ) -> [u8; AEAD_TAG_LEN] {
        debug_assert!(!self.zeroized, "sign_host_state called on zeroized SessionKey");
        if self.zeroized {
            return [0u8; AEAD_TAG_LEN];
        }
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.key).expect("32-byte key");
        mac.update(HOST_STATE_MAC_DOMAIN);
        mac.update(&state_seq.to_be_bytes());
        mac.update(body_16);
        let digest = mac.finalize().into_bytes();
        let mut out = [0u8; AEAD_TAG_LEN];
        out.copy_from_slice(&digest[..AEAD_TAG_LEN]);
        out
    }

    /// Constant-time 128-bit HMAC-SHA256 verification for Host -> Client state packets.
    #[inline]
    pub fn verify_host_state(
        &self,
        body_16: &[u8; HOST_STATE_BODY_LEN],
        state_seq: u32,
        tag: &[u8; AEAD_TAG_LEN],
    ) -> bool {
        if self.zeroized {
            return false;
        }
        let expected = self.sign_host_state(body_16, state_seq);
        bool::from(expected.ct_eq(tag))
    }

    /// Compute a domain-separated 128-bit truncated HMAC-SHA256 tag over a
    /// 16-byte Virtual Mic config sync packet (`ASULMIC1-MAC`).
    #[inline]
    pub fn sign_mic_config(
        &self,
        body_16: &[u8; MIC_CONFIG_BODY_LEN],
        config_seq: u32,
    ) -> [u8; AEAD_TAG_LEN] {
        debug_assert!(!self.zeroized, "sign_mic_config called on zeroized SessionKey");
        if self.zeroized {
            return [0u8; AEAD_TAG_LEN];
        }
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.key).expect("32-byte key");
        mac.update(MIC_CONFIG_MAC_DOMAIN);
        mac.update(&config_seq.to_be_bytes());
        mac.update(body_16);
        let digest = mac.finalize().into_bytes();
        let mut out = [0u8; AEAD_TAG_LEN];
        out.copy_from_slice(&digest[..AEAD_TAG_LEN]);
        out
    }

    /// Constant-time 128-bit HMAC-SHA256 verification for Virtual Mic config packets.
    #[inline]
    pub fn verify_mic_config(
        &self,
        body_16: &[u8; MIC_CONFIG_BODY_LEN],
        config_seq: u32,
        tag: &[u8; AEAD_TAG_LEN],
    ) -> bool {
        if self.zeroized {
            return false;
        }
        let expected = self.sign_mic_config(body_16, config_seq);
        bool::from(expected.ct_eq(tag))
    }

    fn derive_now_playing_cipher(&self) -> ChaCha20Poly1305 {
        let mut hasher = Sha256::new();
        hasher.update(NOW_PLAYING_KEY_DOMAIN);
        hasher.update(self.key);
        let mut subkey = hasher.finalize();
        let cipher = ChaCha20Poly1305::new((&subkey[..]).into());
        volatile_zero_bytes(subkey.as_mut_slice());
        cipher
    }

    fn generate_now_playing_nonce() -> Option<[u8; NOW_PLAYING_NONCE_LEN]> {
        let mut nonce = [0u8; NOW_PLAYING_NONCE_LEN];
        if getrandom::getrandom(&mut nonce).is_err() || nonce == [0u8; NOW_PLAYING_NONCE_LEN] {
            // Fail closed rather than risking nonce reuse under the static per-PIN
            // `ASULMET1` subkey with a predictable PID/wall-clock fallback.
            return None;
        }
        Some(nonce)
    }

    /// AEAD-encrypt a Host -> Client `ASULMET1` metadata body in place using a
    /// domain-separated ChaCha20-Poly1305 subkey and a fresh 96-bit OS-CSPRNG nonce.
    /// The 16-byte wire header is authenticated as AAD. Returns `None` if the key
    /// has been zeroized or the OS CSPRNG fails.
    pub fn encrypt_now_playing(
        &self,
        aad_header: &[u8; 16],
        body: &mut [u8],
    ) -> Option<([u8; NOW_PLAYING_NONCE_LEN], [u8; AEAD_TAG_LEN])> {
        if self.zeroized {
            return None;
        }
        let nonce_bytes = Self::generate_now_playing_nonce()?;
        let cipher = self.derive_now_playing_cipher();
        let nonce = Nonce::from_slice(&nonce_bytes);
        let tag = cipher
            .encrypt_in_place_detached(nonce, aad_header, body)
            .expect("ChaCha20-Poly1305 metadata encryption");
        let mut tag_bytes = [0u8; AEAD_TAG_LEN];
        tag_bytes.copy_from_slice(tag.as_slice());
        Some((nonce_bytes, tag_bytes))
    }

    /// AEAD-decrypt and authenticate a Host -> Client `ASULMET1` metadata body
    /// in place. Returns `false` on any key, nonce, AAD, or ciphertext mismatch.
    pub fn decrypt_now_playing(
        &self,
        aad_header: &[u8; 16],
        nonce_bytes: &[u8; NOW_PLAYING_NONCE_LEN],
        body: &mut [u8],
        tag_bytes: &[u8; AEAD_TAG_LEN],
    ) -> bool {
        if self.zeroized {
            return false;
        }
        let cipher = self.derive_now_playing_cipher();
        let nonce = Nonce::from_slice(nonce_bytes);
        let tag = Tag::from_slice(tag_bytes);
        cipher
            .decrypt_in_place_detached(nonce, aad_header, body, tag)
            .is_ok()
    }

    /// Compute a domain-separated 128-bit truncated HMAC-SHA256 tag over a
    /// `CONTROL_MAGIC_BYE` (`ASULBYE1`) packet bound to `bye_seq` so
    /// PIN-encrypted non-loopback peers can authenticate graceful departure
    /// (e.g. Wi-Fi -> USB handoff) with replay resistance.
    #[inline]
    pub fn sign_bye(&self, bye_seq: u32) -> [u8; AEAD_TAG_LEN] {
        debug_assert!(!self.zeroized, "sign_bye called on zeroized SessionKey");
        if self.zeroized {
            return [0u8; AEAD_TAG_LEN];
        }
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.key).expect("32-byte key");
        mac.update(b"ASULBYE1-MAC");
        mac.update(b"ASULBYE1");
        mac.update(&bye_seq.to_be_bytes());
        let digest = mac.finalize().into_bytes();
        let mut out = [0u8; AEAD_TAG_LEN];
        out.copy_from_slice(&digest[..AEAD_TAG_LEN]);
        out
    }

    /// Constant-time 128-bit HMAC-SHA256 verification for authenticated
    /// `ASULBYE1`, rejecting `bye_seq == 0`.
    #[inline]
    pub fn verify_bye(&self, bye_seq: u32, tag: &[u8; AEAD_TAG_LEN]) -> bool {
        if self.zeroized || bye_seq == 0 {
            return false;
        }
        let expected = self.sign_bye(bye_seq);
        bool::from(expected.ct_eq(tag))
    }

    /// Derive a domain-separated 128-bit truncated HMAC-SHA256 handshake digest
    /// bound to a per-session [`SessionHandshakeSalt`] and arbitrary handshake
    /// `context` bytes (`ASULHSK3-MAC`). Existing v3 audio/feedback/host-state
    /// authentication paths remain unaffected and 100% wire-compatible.
    #[inline]
    pub fn derive_handshake_mac(
        &self,
        salt: &SessionHandshakeSalt,
        context: &[u8],
    ) -> [u8; HANDSHAKE_MAC_LEN] {
        debug_assert!(!self.zeroized, "derive_handshake_mac called on zeroized SessionKey");
        if self.zeroized {
            return [0u8; HANDSHAKE_MAC_LEN];
        }
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.key).expect("32-byte key");
        mac.update(HANDSHAKE_MAC_DOMAIN);
        mac.update(salt.as_bytes());
        mac.update(&(context.len() as u32).to_be_bytes());
        mac.update(context);
        let digest = mac.finalize().into_bytes();
        let mut out = [0u8; HANDSHAKE_MAC_LEN];
        out.copy_from_slice(&digest[..HANDSHAKE_MAC_LEN]);
        out
    }

    /// Constant-time verification of a per-session handshake digest derived via
    /// [`Self::derive_handshake_mac`].
    ///
    /// Rejects all-zero [`SessionHandshakeSalt`] values (uninitialized salts).
    #[inline]
    pub fn verify_handshake_mac(
        &self,
        salt: &SessionHandshakeSalt,
        context: &[u8],
        tag: &[u8; HANDSHAKE_MAC_LEN],
    ) -> bool {
        if self.zeroized || salt.is_zero() {
            return false;
        }
        let expected = self.derive_handshake_mac(salt, context);
        bool::from(expected.ct_eq(tag))
    }
}

/// Derive a per-session handshake authentication digest for `(key, salt, context)`.
#[inline]
pub fn derive_session_handshake_mac(
    key: &SessionKey,
    salt: &SessionHandshakeSalt,
    context: &[u8],
) -> [u8; HANDSHAKE_MAC_LEN] {
    key.derive_handshake_mac(salt, context)
}

/// Constant-time verification of a per-session handshake authentication digest.
#[inline]
pub fn verify_session_handshake_mac(
    key: &SessionKey,
    salt: &SessionHandshakeSalt,
    context: &[u8],
    tag: &[u8; HANDSHAKE_MAC_LEN],
) -> bool {
    key.verify_handshake_mac(salt, context, tag)
}

impl Drop for SessionKey {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// RAII wrapper around [`SessionKey`] that automatically scrubs all key and
/// salt bytes from memory via [`SessionKey::zeroize`] when dropped.
pub struct ZeroizingSessionKey(SessionKey);

impl ZeroizingSessionKey {
    /// Derive a new [`SessionKey`] from `pin` wrapped in an auto-zeroizing guard.
    pub fn from_pin(pin: &str) -> Self {
        Self(SessionKey::from_pin(pin))
    }
}

impl From<SessionKey> for ZeroizingSessionKey {
    fn from(key: SessionKey) -> Self {
        Self(key)
    }
}

impl Deref for ZeroizingSessionKey {
    type Target = SessionKey;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ZeroizingSessionKey {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl std::fmt::Debug for ZeroizingSessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ZeroizingSessionKey(<redacted>)")
    }
}

impl PartialEq for ZeroizingSessionKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl Eq for ZeroizingSessionKey {}

impl Drop for ZeroizingSessionKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ct_eq_bytes_matches_and_rejects_mismatches() {
        assert!(ct_eq_bytes(b"0123456789abcdef", b"0123456789abcdef"));
        assert!(!ct_eq_bytes(b"0123456789abcdef", b"0123456789abcde0"));
        assert!(!ct_eq_bytes(b"0123456789abcdef", b"0123456789abcde"));
        assert!(ct_eq_bytes(b"", b""));
    }
    use crate::wire::{CodecMode, HEADER_LEN};

    fn header() -> WireHeader {
        WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 2,
            encrypted: true,
            sequence: 0,
            tx_timestamp_us: 0,
            primary_len: 64,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        }
    }

    fn header_16(hdr: &WireHeader) -> [u8; HEADER_AAD_LEN] {
        let mut hdr_full = [0u8; HEADER_LEN];
        hdr.encode(&mut hdr_full);
        let mut hdr_bytes = [0u8; HEADER_AAD_LEN];
        hdr_bytes.copy_from_slice(&hdr_full[..HEADER_AAD_LEN]);
        hdr_bytes
    }

    #[test]
    fn test_session_salt_prevents_two_time_pad_and_equality_holds() {
        let a = SessionKey::from_pin("4829");
        let b = SessionKey::from_pin("4829");
        assert_ne!(a.session_salt, b.session_salt, "session salts must be random");
        assert_eq!(a, b, "same PIN must compare equal (key bytes only)");

        let hdr = header();
        let hdr_bytes = header_16(&hdr);
        let plaintext = [0x42u8; 64];
        let mut ca = plaintext.to_vec();
        let mut cb = plaintext.to_vec();
        let (salt_a, tag_a) = a.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut ca);
        let (salt_b, tag_b) = b.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut cb);
        assert_ne!(salt_a, salt_b);
        assert_ne!(
            ca, cb,
            "identical (seq=0,ts=0) packets must have distinct ciphertexts"
        );
        // Each key decrypts the other's ciphertext when the salt travels with it.
        let mut da = ca.clone();
        assert!(b.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt_a, &mut da, &tag_a));
        assert_eq!(da, plaintext);
        let mut db = cb.clone();
        assert!(a.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt_b, &mut db, &tag_b));
        assert_eq!(db, plaintext);
    }

    #[test]
    fn test_feedback_tag_is_domain_separated_and_replay_bound() {
        let key = SessionKey::from_pin("4829");
        let wrong = SessionKey::from_pin("0000");
        let body = [7u8; CONTROL_FEEDBACK_BODY_LEN];
        let tag = key.sign_feedback(&body, 1);
        assert!(key.verify_feedback(&body, 1, &tag));
        assert!(
            !key.verify_feedback(&body, 2, &tag),
            "feedback seq is bound to tag"
        );
        assert!(!wrong.verify_feedback(&body, 1, &tag));
    }

    #[test]
    fn test_rotate_session_salt_changes_salt_but_preserves_key_identity() {
        let mut key = SessionKey::from_pin("4829");
        let before = key.clone();
        let original_salt = key.session_salt();

        key.rotate_session_salt();

        assert_ne!(
            key.session_salt(),
            original_salt,
            "rotation must always change the session salt"
        );
        assert_eq!(
            key, before,
            "rotation must not change the derived key identity"
        );

        // Repeated rotations keep changing the salt while equality still holds.
        for _ in 0..8 {
            let prev = key.session_salt();
            key.rotate_session_salt();
            assert_ne!(key.session_salt(), prev);
            assert_eq!(key, before);
        }
    }

    #[test]
    fn test_zeroize_scrubs_key_and_salt_in_memory() {
        let mut key = SessionKey::from_pin("4829");
        assert_ne!(key.key, [0u8; 32], "derived key must be non-zero");

        key.zeroize();

        assert_eq!(key.key, [0u8; 32], "key bytes must be scrubbed to zero");
        assert_eq!(
            key.session_salt, [0u8; NONCE_SALT_LEN],
            "session salt must be scrubbed to zero"
        );
        assert_ne!(
            key,
            SessionKey::from_pin("4829"),
            "zeroized key must no longer match original PIN key"
        );
    }

    #[test]
    fn test_zeroizing_session_key_scrubs_on_drop() {
        let mut slot = core::mem::ManuallyDrop::new(ZeroizingSessionKey::from_pin("4829"));
        assert_ne!(slot.0.key, [0u8; 32]);

        // SAFETY: `slot` is valid, properly aligned, and never dropped again
        // because it is wrapped in `ManuallyDrop`.
        unsafe {
            core::ptr::drop_in_place(&mut *slot);
            for byte in &slot.0.key {
                assert_eq!(
                    core::ptr::read_volatile(byte),
                    0,
                    "Drop must zeroize every key byte"
                );
            }
            for byte in &slot.0.session_salt {
                assert_eq!(
                    core::ptr::read_volatile(byte),
                    0,
                    "Drop must zeroize every salt byte"
                );
            }
        }
    }

    #[test]
    fn test_debug_output_redacts_key_material() {
        let key = SessionKey::from_pin("4829");
        let guard = ZeroizingSessionKey::from_pin("4829");

        assert_eq!(format!("{key:?}"), "SessionKey(<redacted>)");
        assert_eq!(format!("{guard:?}"), "ZeroizingSessionKey(<redacted>)");
    }

    #[test]
    fn test_audio_nonce_uniqueness_across_wrap_stream_and_zero_timestamp() {
        let salt = [0x11, 0x22, 0x33, 0x44];
        let mut h_base = header();
        h_base.tx_timestamp_us = 0;
        h_base.sequence = 0;
        h_base.stream_id = 1;

        let n_zero_s0 = SessionKey::audio_nonce(&salt, &h_base);

        // Advancing sequence disambiguates even when tx_timestamp_us == 0.
        let mut h_zero_s1 = h_base;
        h_zero_s1.sequence = 1;
        let n_zero_s1 = SessionKey::audio_nonce(&salt, &h_zero_s1);
        assert_ne!(n_zero_s0, n_zero_s1);

        // Distinct stream_id disambiguates identical (salt, ts, seq).
        let mut h_stream2 = h_base;
        h_stream2.stream_id = 2;
        let n_stream2 = SessionKey::audio_nonce(&salt, &h_stream2);
        assert_ne!(n_zero_s0, n_stream2);

        // u32 timestamp wraparound (u32::MAX -> 0) and u16 sequence wrap (u16::MAX -> 0).
        let mut h_max = h_base;
        h_max.tx_timestamp_us = u32::MAX;
        h_max.sequence = u16::MAX;
        let n_max = SessionKey::audio_nonce(&salt, &h_max);
        assert_ne!(n_max, n_zero_s0);

        // Rotating session_salt produces a distinct nonce even if (ts, seq, stream_id) repeat.
        let mut key = SessionKey::from_pin("4829");
        let n_before = SessionKey::audio_nonce(&key.session_salt(), &h_base);
        key.rotate_session_salt();
        let n_after = SessionKey::audio_nonce(&key.session_salt(), &h_base);
        assert_ne!(n_before, n_after);
    }

    #[test]
    fn test_aead_rejects_header_salt_ciphertext_and_tag_tampering() {
        let key = SessionKey::from_pin("4829");
        let wrong = SessionKey::from_pin("9999");
        let hdr = header();
        let hdr_bytes = header_16(&hdr);
        let plaintext = [0xABu8; 64];
        let mut ciphertext = plaintext.to_vec();
        let (salt, tag) = key.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut ciphertext);

        // Tampered header AAD (single bit flip).
        let mut bad_hdr = hdr_bytes;
        bad_hdr[3] ^= 0x01;
        let mut buf = ciphertext.clone();
        assert!(!key.decrypt_audio_in_place(&bad_hdr, &hdr, &salt, &mut buf, &tag));
        assert_eq!(buf, ciphertext, "failed decrypt must not modify payload");

        // Tampered salt (both nonce and AAD).
        let mut bad_salt = salt;
        bad_salt[0] ^= 0x80;
        let mut buf = ciphertext.clone();
        assert!(!key.decrypt_audio_in_place(&hdr_bytes, &hdr, &bad_salt, &mut buf, &tag));

        // Tampered ciphertext byte.
        let mut bad_ct = ciphertext.clone();
        bad_ct[17] ^= 0x04;
        assert!(!key.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut bad_ct, &tag));

        // Tampered Poly1305 tag.
        let mut bad_tag = tag;
        bad_tag[15] ^= 0x01;
        let mut buf = ciphertext.clone();
        assert!(!key.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &bad_tag));

        // Wrong PIN.
        let mut buf = ciphertext.clone();
        assert!(!wrong.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &tag));

        // Unmodified packet still decrypts cleanly.
        let mut buf = ciphertext;
        assert!(key.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &tag));
        assert_eq!(buf, plaintext);
    }

    #[test]
    fn hyp_proto_03_fallback_session_salt_is_unique_across_rapid_calls() {
        let mut seen = std::collections::HashSet::with_capacity(256);
        for _ in 0..256 {
            let salt = SessionKey::fallback_session_salt();
            assert!(
                seen.insert(salt),
                "fallback_session_salt collided across rapid calls: {salt:?}"
            );
        }
    }

    #[test]
    fn test_prekeyed_session_key_roundtrip_with_rotated_salt_and_drop_zeroize() {
        let key = SessionKey::from_pin("7391");
        let rotated = key.with_rotated_salt();
        assert_ne!(
            key.session_salt(),
            rotated.session_salt(),
            "with_rotated_salt must produce a distinct nonce salt"
        );
        assert_eq!(
            key, rotated,
            "PartialEq must hold after with_rotated_salt (key material unchanged)"
        );

        // Pre-keyed AEAD encrypt/decrypt roundtrip across rotated salts.
        let hdr = header();
        let hdr_bytes = header_16(&hdr);
        let plaintext = [0x5Au8; 64];
        let mut buf = plaintext.to_vec();
        let (salt, tag) = rotated.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut buf);
        assert_ne!(buf, plaintext);
        assert!(key.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &tag));
        assert_eq!(buf, plaintext);

        // Pre-keyed HMAC sign/verify roundtrip across rotated salts.
        let body = [0x3Cu8; CONTROL_FEEDBACK_BODY_LEN];
        let mac_tag = key.sign_feedback(&body, 42);
        assert!(rotated.verify_feedback(&body, 42, &mac_tag));
        assert!(!rotated.verify_feedback(&body, 43, &mac_tag));

        // SessionKey itself zeroizes key and salt on Drop (non-Copy).
        let mut slot = core::mem::ManuallyDrop::new(SessionKey::from_pin("7391"));
        assert_ne!(slot.key, [0u8; 32]);
        // SAFETY: `slot` is valid, aligned, and never dropped again.
        unsafe {
            core::ptr::drop_in_place(&mut *slot);
            for byte in &slot.key {
                assert_eq!(
                    core::ptr::read_volatile(byte),
                    0,
                    "SessionKey::drop must zeroize every key byte"
                );
            }
            for byte in &slot.session_salt {
                assert_eq!(
                    core::ptr::read_volatile(byte),
                    0,
                    "SessionKey::drop must zeroize every salt byte"
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn bench_c8_crypto_hotpaths_ns_per_pkt() {
        use std::hint::black_box;
        use std::time::Instant;

        const TRIALS: usize = 21;
        const ITERS: usize = 2_000;

        let median_of = |mut v: Vec<f64>| {
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };

        let key = SessionKey::from_pin("4829");
        let hdr = header();
        let hdr_bytes = header_16(&hdr);
        let plaintext = [0x5Au8; 240];
        let mut payload = plaintext;

        let mut s = Vec::with_capacity(TRIALS);
        let mut last_salt = [0u8; NONCE_SALT_LEN];
        let mut last_tag = [0u8; AEAD_TAG_LEN];
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                payload.copy_from_slice(&plaintext);
                let (salt, tag) = black_box(&key).encrypt_audio_in_place(
                    black_box(&hdr_bytes),
                    black_box(&hdr),
                    black_box(&mut payload),
                );
                last_salt = salt;
                last_tag = tag;
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box((last_salt, last_tag));
        }
        let enc_ns = median_of(s);

        let mut ct = plaintext;
        let (salt, tag) = key.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut ct);

        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            let mut ok_cnt = 0u32;
            for _ in 0..ITERS {
                payload.copy_from_slice(&ct);
                if black_box(&key).decrypt_audio_in_place(
                    black_box(&hdr_bytes),
                    black_box(&hdr),
                    black_box(&salt),
                    black_box(&mut payload),
                    black_box(&tag),
                ) {
                    ok_cnt += 1;
                }
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(ok_cnt);
        }
        let dec_ns = median_of(s);

        let body = [0x3Cu8; CONTROL_FEEDBACK_BODY_LEN];
        let mut s = Vec::with_capacity(TRIALS);
        let mut fb_tag = [0u8; AEAD_TAG_LEN];
        for _ in 0..TRIALS {
            let start = Instant::now();
            for seq in 0..ITERS as u32 {
                fb_tag = black_box(&key).sign_feedback(black_box(&body), black_box(seq));
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(fb_tag);
        }
        let fb_sign_ns = median_of(s);

        let valid_tag = key.sign_feedback(&body, 42);
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            let mut ok_cnt = 0u32;
            for _ in 0..ITERS {
                if black_box(&key).verify_feedback(
                    black_box(&body),
                    black_box(42),
                    black_box(&valid_tag),
                ) {
                    ok_cnt += 1;
                }
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(ok_cnt);
        }
        let fb_verify_ns = median_of(s);

        let aes_key = key.with_cipher_suite(CipherSuite::Aes128Gcm);
        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                payload.copy_from_slice(&plaintext);
                let (salt, tag) = black_box(&aes_key).encrypt_audio_in_place(
                    black_box(&hdr_bytes),
                    black_box(&hdr),
                    black_box(&mut payload),
                );
                last_salt = salt;
                last_tag = tag;
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box((last_salt, last_tag));
        }
        let aes_enc_ns = median_of(s);

        let mut aes_ct = plaintext;
        let (aes_salt, aes_tag) = aes_key.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut aes_ct);

        let mut s = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            let mut ok_cnt = 0u32;
            for _ in 0..ITERS {
                payload.copy_from_slice(&aes_ct);
                if black_box(&aes_key).decrypt_audio_in_place(
                    black_box(&hdr_bytes),
                    black_box(&hdr),
                    black_box(&aes_salt),
                    black_box(&mut payload),
                    black_box(&aes_tag),
                ) {
                    ok_cnt += 1;
                }
            }
            s.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
            black_box(ok_cnt);
        }
        let aes_dec_ns = median_of(s);

        println!(
            "[BENCH C8-CRYPTO] aead_enc_240b={enc_ns:.1} ns | aead_dec_240b={dec_ns:.1} ns | aes128gcm_enc_240b={aes_enc_ns:.1} ns | aes128gcm_dec_240b={aes_dec_ns:.1} ns | fb_sign={fb_sign_ns:.1} ns | fb_verify={fb_verify_ns:.1} ns"
        );
    }

    #[test]
    fn test_session_handshake_salt_and_mac_deterministic_and_v3_compat() {
        assert_eq!(HANDSHAKE_SALT_LEN, 16);
        assert_eq!(HANDSHAKE_MAC_LEN, AEAD_TAG_LEN);

        let key_a = SessionKey::from_pin("4829");
        let key_b = SessionKey::from_pin("4829");
        let wrong_key = SessionKey::from_pin("9999");

        let salt_1 = SessionHandshakeSalt::from_bytes([
            0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED,
            0xFE, 0x0F,
        ]);
        let salt_2 = SessionHandshakeSalt::from_bytes([
            0xF0, 0xE1, 0xD2, 0xC3, 0xB4, 0xA5, 0x96, 0x87, 0x78, 0x69, 0x5A, 0x4B, 0x3C, 0x2D,
            0x1E, 0x0F,
        ]);
        assert!(!salt_1.is_zero());
        assert!(SessionHandshakeSalt::from_bytes([0u8; HANDSHAKE_SALT_LEN]).is_zero());

        let ctx = b"audioshare-v3-cap-handshake";
        let mac_1a = derive_session_handshake_mac(&key_a, &salt_1, ctx);
        let mac_1b = derive_session_handshake_mac(&key_b, &salt_1, ctx);
        let mac_2 = derive_session_handshake_mac(&key_a, &salt_2, ctx);

        // Deterministic across peers sharing the same PIN (even with distinct random audio salts)
        assert_eq!(mac_1a, mac_1b);
        assert_eq!(mac_1a, key_a.derive_handshake_mac(&salt_1, ctx));
        assert!(verify_session_handshake_mac(&key_b, &salt_1, ctx, &mac_1a));
        assert!(key_b.verify_handshake_mac(&salt_1, ctx, &mac_1a));

        // Distinct session salts must produce distinct digests
        assert_ne!(mac_1a, mac_2);
        assert!(!verify_session_handshake_mac(&key_a, &salt_2, ctx, &mac_1a));

        // Distinct context and distinct key must produce distinct digests and fail verify
        let mac_other_ctx = derive_session_handshake_mac(&key_a, &salt_1, b"other-context");
        assert_ne!(mac_1a, mac_other_ctx);
        assert!(!verify_session_handshake_mac(
            &key_a,
            &salt_1,
            b"other-context",
            &mac_1a
        ));
        assert!(!verify_session_handshake_mac(&wrong_key, &salt_1, ctx, &mac_1a));

        // Flipping any single bit in the MAC must fail verification
        for byte_idx in 0..HANDSHAKE_MAC_LEN {
            let mut tampered = mac_1a;
            tampered[byte_idx] ^= 0x01;
            assert!(
                !verify_session_handshake_mac(&key_a, &salt_1, ctx, &tampered),
                "tampered handshake MAC byte {byte_idx} must fail verification"
            );
        }

        // Generated salts must be non-zero and unique across rapid calls
        let mut seen = std::collections::HashSet::with_capacity(64);
        for _ in 0..64 {
            let s = SessionHandshakeSalt::generate();
            assert!(!s.is_zero(), "generated handshake salt must be non-zero");
            assert!(seen.insert(*s.as_bytes()), "generated handshake salt collided");
        }

        // Existing v3 session auth (audio AEAD + feedback HMAC + host-state HMAC) remains 100% compatible
        let fb_body = [0x2Au8; CONTROL_FEEDBACK_BODY_LEN];
        let fb_tag = key_a.sign_feedback(&fb_body, 11);
        assert!(key_b.verify_feedback(&fb_body, 11, &fb_tag));
        let hs_body = [0x4Bu8; HOST_STATE_BODY_LEN];
        let hs_tag = key_a.sign_host_state(&hs_body, 3);
        assert!(key_b.verify_host_state(&hs_body, 3, &hs_tag));
    }

    #[test]
    fn test_bh_pc_h1_verify_handshake_mac_rejects_all_zero_salt() {
        let key = SessionKey::from_pin("4829");
        let zero_salt = SessionHandshakeSalt::from_bytes([0u8; HANDSHAKE_SALT_LEN]);
        assert!(zero_salt.is_zero());

        let ctx = b"audioshare-v3-cap-handshake";
        let tag_for_zero = key.derive_handshake_mac(&zero_salt, ctx);
        assert!(
            !key.verify_handshake_mac(&zero_salt, ctx, &tag_for_zero),
            "verify_handshake_mac must reject all-zero SessionHandshakeSalt"
        );
        assert!(
            !verify_session_handshake_mac(&key, &zero_salt, ctx, &tag_for_zero),
            "verify_session_handshake_mac must reject all-zero SessionHandshakeSalt"
        );

        let mut minimal_nonzero = [0u8; HANDSHAKE_SALT_LEN];
        minimal_nonzero[HANDSHAKE_SALT_LEN - 1] = 0x01;
        let nonzero_salt = SessionHandshakeSalt::from_bytes(minimal_nonzero);
        assert!(!nonzero_salt.is_zero());
        let tag_nonzero = key.derive_handshake_mac(&nonzero_salt, ctx);
        assert!(key.verify_handshake_mac(&nonzero_salt, ctx, &tag_nonzero));
        assert!(verify_session_handshake_mac(&key, &nonzero_salt, ctx, &tag_nonzero));
    }

    #[test]
    fn test_stab1_sign_and_verify_bye_seq_bound_and_rejects_zero() {
        let key = SessionKey::from_pin("4829");
        let wrong_key = SessionKey::from_pin("9999");

        // bye_seq == 0 is always rejected even with a matching tag.
        let zero_tag = key.sign_bye(0);
        assert!(!key.verify_bye(0, &zero_tag));

        // Non-zero bye_seq verifies under the matching key and fails under wrong seq / key / tampered tag.
        let tag_42 = key.sign_bye(42);
        let tag_43 = key.sign_bye(43);
        assert_ne!(tag_42, tag_43);
        assert!(key.verify_bye(42, &tag_42));
        assert!(!key.verify_bye(43, &tag_42));
        assert!(!wrong_key.verify_bye(42, &tag_42));

        let mut tampered = tag_42;
        tampered[0] ^= 0x80;
        assert!(!key.verify_bye(42, &tampered));
    }

    #[test]
    fn test_cipher_suite_byte_encoding_and_default() {
        assert_eq!(CipherSuite::default(), CipherSuite::ChaCha20Poly1305);
        assert_eq!(CipherSuite::from_u8(0), Some(CipherSuite::ChaCha20Poly1305));
        assert_eq!(CipherSuite::from_u8(1), Some(CipherSuite::Aes128Gcm));
        assert_eq!(CipherSuite::from_u8(2), None);
        assert_eq!(CipherSuite::from_u8(255), None);
        assert_eq!(CipherSuite::ChaCha20Poly1305.as_u8(), 0);
        assert_eq!(CipherSuite::Aes128Gcm.as_u8(), 1);
    }

    #[test]
    fn test_aes128_gcm_roundtrip_tamper_cross_cipher_and_key_separation() {
        let chacha = SessionKey::from_pin("4829");
        assert_eq!(chacha.cipher_suite(), CipherSuite::ChaCha20Poly1305);

        let aes = chacha.with_cipher_suite(CipherSuite::Aes128Gcm);
        assert_eq!(aes.cipher_suite(), CipherSuite::Aes128Gcm);
        let aes_peer = SessionKey::from_pin_with_suite("4829", CipherSuite::Aes128Gcm);
        let aes_wrong = SessionKey::from_pin_with_suite("9999", CipherSuite::Aes128Gcm);

        let hdr = header();
        let hdr_bytes = header_16(&hdr);
        let plaintext = [0xC3u8; 240];

        // Roundtrip with AES-128-GCM.
        let mut ct = plaintext;
        let (salt, tag) = aes.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut ct);
        assert_ne!(ct, plaintext, "AES-128-GCM must transform plaintext");
        let mut dec = ct;
        assert!(aes_peer.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut dec, &tag));
        assert_eq!(dec, plaintext);

        // Cross-cipher rejection: ChaCha20-Poly1305 must reject AES-128-GCM ciphertext/tag and vice versa.
        let mut cross = ct;
        assert!(!chacha.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut cross, &tag));
        let mut chacha_ct = plaintext;
        let (c_salt, c_tag) = chacha.encrypt_audio_in_place(&hdr_bytes, &hdr, &mut chacha_ct);
        assert_ne!(chacha_ct, ct, "independent cipher suites must produce distinct ciphertexts");
        let mut cross_aes = chacha_ct;
        assert!(!aes.decrypt_audio_in_place(&hdr_bytes, &hdr, &c_salt, &mut cross_aes, &c_tag));

        // Wrong PIN rejection.
        let mut buf = ct;
        assert!(!aes_wrong.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &tag));

        // 1-bit flip in ciphertext.
        let mut bad_ct = ct;
        bad_ct[120] ^= 0x01;
        assert!(!aes.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut bad_ct, &tag));

        // 1-bit flip in tag.
        let mut bad_tag = tag;
        bad_tag[0] ^= 0x80;
        let mut buf = ct;
        assert!(!aes.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &bad_tag));

        // 1-bit flip in header AAD.
        let mut bad_hdr = hdr_bytes;
        bad_hdr[15] ^= 0x02;
        let mut buf = ct;
        assert!(!aes.decrypt_audio_in_place(&bad_hdr, &hdr, &salt, &mut buf, &tag));

        // 1-bit flip in salt (nonce + AAD).
        let mut bad_salt = salt;
        bad_salt[3] ^= 0x01;
        let mut buf = ct;
        assert!(!aes.decrypt_audio_in_place(&hdr_bytes, &hdr, &bad_salt, &mut buf, &tag));

        // 1-bit flip in nonce header field (sequence).
        let mut bad_hdr_struct = hdr;
        bad_hdr_struct.sequence = hdr.sequence.wrapping_add(1);
        let mut buf = ct;
        assert!(!aes.decrypt_audio_in_place(&hdr_bytes, &bad_hdr_struct, &salt, &mut buf, &tag));

        // Key separation between master key and AES-128-GCM subkey.
        let aes_subkey = derive_aes128_key(&chacha.key);
        assert_ne!(&aes_subkey[..], &chacha.key[..16]);
        assert_ne!(&aes_subkey[..], &chacha.key[16..]);

        // Zeroizing wipes aes_cipher so it can no longer decrypt the original packet.
        let mut z = aes.clone();
        z.zeroize();
        let mut buf = ct;
        assert!(!z.decrypt_audio_in_place(&hdr_bytes, &hdr, &salt, &mut buf, &tag));
    }

    #[test]
    fn test_platform_has_hw_aes_matches_cpu_features() {
        let detected = platform_has_hw_aes();
        #[cfg(target_arch = "x86_64")]
        let expected = std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq");
        #[cfg(target_arch = "aarch64")]
        let expected = std::arch::is_aarch64_feature_detected!("aes");
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let expected = false;
        assert_eq!(detected, expected);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;
    use crate::wire::CodecMode;

    #[kani::proof]
    fn kani_audio_nonce_layout_and_injectivity() {
        let salt1: [u8; NONCE_SALT_LEN] = kani::any();
        let ts1: u32 = kani::any();
        let seq1: u16 = kani::any();
        let sid1: u8 = kani::any();

        let h1 = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: true,
            sequence: seq1,
            tx_timestamp_us: ts1,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: sid1,
            header_crc16: 0,
        };
        let n1 = SessionKey::audio_nonce(&salt1, &h1);

        // Exact layout invariants.
        assert_eq!(&n1[0..4], &salt1);
        assert_eq!(&n1[4..8], &ts1.to_be_bytes());
        assert_eq!(&n1[8..10], &seq1.to_be_bytes());
        assert_eq!(n1[10], sid1);
        assert_eq!(n1[11], WIRE_MAGIC);

        // Injectivity: identical nonces imply identical (salt, ts, seq, stream_id).
        let salt2: [u8; NONCE_SALT_LEN] = kani::any();
        let ts2: u32 = kani::any();
        let seq2: u16 = kani::any();
        let sid2: u8 = kani::any();
        let h2 = WireHeader {
            sequence: seq2,
            tx_timestamp_us: ts2,
            stream_id: sid2,
            ..h1
        };
        let n2 = SessionKey::audio_nonce(&salt2, &h2);
        if n1 == n2 {
            assert_eq!(salt1, salt2);
            assert_eq!(ts1, ts2);
            assert_eq!(seq1, seq2);
            assert_eq!(sid1, sid2);
        }
    }

    #[kani::proof]
    fn kani_audio_aad_binding_exact() {
        let header_16: [u8; HEADER_AAD_LEN] = kani::any();
        let salt: [u8; NONCE_SALT_LEN] = kani::any();
        let aad = SessionKey::audio_aad(&header_16, &salt);
        assert_eq!(aad.len(), HEADER_AAD_LEN + NONCE_SALT_LEN);
        assert_eq!(&aad[..HEADER_AAD_LEN], &header_16);
        assert_eq!(&aad[HEADER_AAD_LEN..], &salt);
    }

    #[kani::proof]
    fn kani_cipher_suite_byte_roundtrip() {
        let b: u8 = kani::any();
        match CipherSuite::from_u8(b) {
            Some(suite) => assert_eq!(suite.as_u8(), b),
            None => assert!(b > 1),
        }
    }
}
