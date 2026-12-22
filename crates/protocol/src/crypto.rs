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

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac_array;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::wire::{WireHeader, CONTROL_FEEDBACK_BODY_LEN, HEADER_AAD_LEN, HOST_STATE_BODY_LEN, WIRE_MAGIC};

const PIN_KDF_SALT: &[u8] = b"AudioShareUltra-v2-PBKDF2-SHA256";
const PIN_KDF_ROUNDS: u32 = 65_536;
const FEEDBACK_MAC_DOMAIN: &[u8] = b"ASULCTR3-MAC";
const HOST_STATE_MAC_DOMAIN: &[u8] = b"ASULHST3-MAC";
const HANDSHAKE_MAC_DOMAIN: &[u8] = b"ASULHSK3-MAC";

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

/// 256-bit symmetric session key derived from a pairing PIN or QR token,
/// caching pre-keyed AEAD and HMAC instances and zeroizing on `Drop`.
#[derive(Clone)]
pub struct SessionKey {
    key: [u8; 32],
    session_salt: [u8; NONCE_SALT_LEN],
    cipher: ChaCha20Poly1305,
    feedback_mac: Hmac<Sha256>,
}

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionKey(<redacted>)")
    }
}

impl PartialEq for SessionKey {
    fn eq(&self, other: &Self) -> bool {
        // Constant-time comparison of the derived key only: the random nonce
        // salt differs per instance even for the same PIN.
        bool::from(self.key.ct_eq(&other.key))
    }
}
impl Eq for SessionKey {}

impl SessionKey {
    /// Derive a 256-bit key with 65,536 PBKDF2-HMAC-SHA256 rounds and draw a
    /// fresh OS-CPRNG 4-byte session nonce salt.
    pub fn from_pin(pin: &str) -> Self {
        let key = pbkdf2_hmac_array::<Sha256, 32>(pin.as_bytes(), PIN_KDF_SALT, PIN_KDF_ROUNDS);
        let mut session_salt = [0u8; NONCE_SALT_LEN];
        if getrandom::getrandom(&mut session_salt).is_err() {
            session_salt = Self::fallback_session_salt();
        }
        let cipher = ChaCha20Poly1305::new_from_slice(&key).expect("32-byte key");
        let mut feedback_mac = <Hmac<Sha256> as Mac>::new_from_slice(&key).expect("32-byte key");
        feedback_mac.update(FEEDBACK_MAC_DOMAIN);
        Self {
            key,
            session_salt,
            cipher,
            feedback_mac,
        }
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

    /// Scrub the 256-bit key and 4-byte session salt from memory using
    /// volatile writes and a `SeqCst` compiler fence so the optimizer cannot
    /// elide the wipe on disconnect or PIN change.
    pub fn zeroize(&mut self) {
        // SAFETY: Every element reference in `self.key` and `self.session_salt`
        // points to valid, aligned, exclusively-owned memory for `&mut self`.
        unsafe {
            for byte in &mut self.key {
                core::ptr::write_volatile(byte, 0);
            }
            for byte in &mut self.session_salt {
                core::ptr::write_volatile(byte, 0);
            }
        }
        // Overwrite cached key schedules with an all-zero key so no live key
        // material remains in the pre-keyed cipher or HMAC state.
        self.cipher = ChaCha20Poly1305::new_from_slice(&[0u8; 32]).expect("32-byte zero key");
        let mut zero_mac =
            <Hmac<Sha256> as Mac>::new_from_slice(&[0u8; 32]).expect("32-byte zero key");
        zero_mac.update(FEEDBACK_MAC_DOMAIN);
        self.feedback_mac = zero_mac;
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

    /// Encrypt `payload` in place, authenticating the 16-byte wire header body
    /// and the 4-byte session salt as AAD. Returns the salt and detached Poly1305 tag.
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
        let nonce = Nonce::from(Self::audio_nonce(&self.session_salt, header));
        let mut aad = [0u8; HEADER_AAD_LEN + NONCE_SALT_LEN];
        aad[..HEADER_AAD_LEN].copy_from_slice(header_16);
        aad[HEADER_AAD_LEN..].copy_from_slice(&self.session_salt);
        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce, &aad, payload)
            .expect("AEAD encrypt in place");
        (self.session_salt, tag.into())
    }

    /// Constant-time verify + decrypt. Returns `false` on any tag mismatch
    /// without decrypting into plaintext.
    #[inline]
    pub fn decrypt_audio_in_place(
        &self,
        header_16: &[u8; HEADER_AAD_LEN],
        header: &WireHeader,
        salt: &[u8; NONCE_SALT_LEN],
        payload: &mut [u8],
        tag: &[u8; AEAD_TAG_LEN],
    ) -> bool {
        let nonce = Nonce::from(Self::audio_nonce(salt, header));
        let mut aad = [0u8; HEADER_AAD_LEN + NONCE_SALT_LEN];
        aad[..HEADER_AAD_LEN].copy_from_slice(header_16);
        aad[HEADER_AAD_LEN..].copy_from_slice(salt);
        let tag_arr = Tag::from(*tag);
        self.cipher
            .decrypt_in_place_detached(&nonce, &aad, payload, &tag_arr)
            .is_ok()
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
        let expected = self.sign_host_state(body_16, state_seq);
        bool::from(expected.ct_eq(tag))
    }

    /// Compute a domain-separated 128-bit truncated HMAC-SHA256 tag over a
    /// `CONTROL_MAGIC_BYE` (`ASULBYE1`) packet bound to `bye_seq` so
    /// PIN-encrypted non-loopback peers can authenticate graceful departure
    /// (e.g. Wi-Fi -> USB handoff) with replay resistance.
    #[inline]
    pub fn sign_bye(&self, bye_seq: u32) -> [u8; AEAD_TAG_LEN] {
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
        if bye_seq == 0 {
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
        if salt.is_zero() {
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

        println!(
            "[BENCH C8-CRYPTO] aead_enc_240b={enc_ns:.1} ns | aead_dec_240b={dec_ns:.1} ns | fb_sign={fb_sign_ns:.1} ns | fb_verify={fb_verify_ns:.1} ns"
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
}
