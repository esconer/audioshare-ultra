use crate::crypto::{
    CipherSuite, SessionHandshakeSalt, SessionKey, AEAD_TAG_LEN, HANDSHAKE_SALT_LEN, NONCE_SALT_LEN,
};
use crate::lpc_lossless::QualityProfile;
use crate::MAX_SAFE_UDP_PAYLOAD;

/// Protocol v3 magic. Bumped from 0xA4 (v2) so legacy peers fail cleanly and
/// can be identified via [`is_legacy_v2_packet`].
pub const WIRE_MAGIC: u8 = 0xA5;
/// Legacy protocol v2 magic retained strictly for version-mismatch detection.
pub const WIRE_MAGIC_V2: u8 = 0xA4;
/// Wire v3 header length: 16-byte AAD-protected body + 2-byte CRC-16-CCITT.
pub const HEADER_LEN: usize = 18;
/// `WireHeader` flags bit 6: payload is encrypted with ChaCha20-Poly1305 AEAD.
pub const WIRE_FLAG_ENCRYPTED: u8 = 0x40;
/// `WireHeader` flags bit 7: peer advertises protocol capability extensions
/// (reserved in v3 `0xA5` headers; backward-compatible with legacy v3 decoders).
pub const WIRE_FLAG_CAPABILITY_EXT: u8 = 0x80;
/// Length of the AAD-protected prefix of [`WireHeader`] (bytes `0..16`).
pub const HEADER_AAD_LEN: usize = 16;
/// Encrypted trailer: 4-byte per-session salt + 16-byte Poly1305 tag.
pub const MAC_TAG_LEN: usize = NONCE_SALT_LEN + AEAD_TAG_LEN;
/// Maximum net encrypted payload budget (`primary + fec_n1 + fec_n2`) inside
/// [`MAX_SAFE_UDP_PAYLOAD`] (1380 - 18 - 20 = 1342 bytes).
pub const MAX_ENCRYPTED_PAYLOAD_LEN: usize = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN;

/// Protocol v3 feedback magic (`ASULCTR3`).
pub const CONTROL_FEEDBACK_MAGIC: &[u8; 8] = b"ASULCTR3";
/// Legacy protocol v2 feedback magic retained strictly for version-mismatch detection.
pub const CONTROL_FEEDBACK_MAGIC_V2: &[u8; 8] = b"ASULCTR2";
/// Length of the authenticated feedback body before the 16-byte HMAC-SHA256 tag.
pub const CONTROL_FEEDBACK_BODY_LEN: usize = 32;
/// Total length of a wire v3 [`ClientFeedbackPacket`] (32 B body + 16 B HMAC-SHA256).
pub const CONTROL_FEEDBACK_LEN: usize = CONTROL_FEEDBACK_BODY_LEN + AEAD_TAG_LEN;
/// Protocol v3 Host -> Client state sync magic (`ASULHST3`).
pub const HOST_STATE_MAGIC: &[u8; 8] = b"ASULHST3";
/// Length of the authenticated Host -> Client state body before the 16-byte HMAC-SHA256 tag.
pub const HOST_STATE_BODY_LEN: usize = 16;
/// Total length of a wire v3 [`HostStatePacket`] (16 B body + 16 B HMAC-SHA256).
pub const HOST_STATE_LEN: usize = HOST_STATE_BODY_LEN + AEAD_TAG_LEN;

/// Bidirectional Virtual Mic DSP config sync packet magic (`ASULMIC1`).
pub const MIC_CONFIG_MAGIC: &[u8; 8] = b"ASULMIC1";
/// Unauthenticated body length of a `MicConfigPacket`.
pub const MIC_CONFIG_BODY_LEN: usize = 16;
/// Wire length of a `MicConfigPacket`: 16-byte body + 16-byte truncated HMAC-SHA256 tag.
pub const MIC_CONFIG_LEN: usize = MIC_CONFIG_BODY_LEN + AEAD_TAG_LEN;
/// Flag bit in `MicConfigPacket` indicating RNNoise AI denoising is enabled.
pub const MIC_CONFIG_FLAG_RNNOISE: u8 = 0x01;
/// Flag bit in `MicConfigPacket` indicating this packet is a PC host state echo (PC -> Phone).
pub const MIC_CONFIG_FLAG_FROM_HOST: u8 = 0x02;
/// `HostStatePacket` flags bit 0: 5 ms gaming hard-lock active.
pub const HOST_STATE_FLAG_GAMING_LOCK: u8 = 0x01;
/// Legacy protocol v2 feedback length (20 B body + 16 B HMAC-SHA256).
const CONTROL_FEEDBACK_V2_LEN: usize = 36;
/// Legacy protocol v2 wire header length (14 B body + 2 B CRC-16).
const HEADER_V2_LEN: usize = 16;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecMode {
    /// 0.0ms Lookahead Reversible Mid-Side + Adaptive 0/1/2-Order LPC Lossless
    StudioLosslessLpc = 0,
    /// Uncompressed Raw 16-bit PCM
    RawPcm16 = 1,
    /// Low-bitrate compressed mode. The primary payload is self-identifying:
    /// `TAG_VBR_BFP` for the pure-Rust VBR codec or `TAG_OPUS_RLD` for Opus.
    /// Used by hosts that do not distinguish the two backends at the header
    /// level (and for backward compatibility).
    CompressedLowDelay = 2,
    /// Smart DTX Silence Heartbeat (Zero audio payload, keeps NAT & clock locked)
    SilenceHeartbeat = 3,
    /// Compressed mode encoded by the bundled pure-Rust Opus (`opus-rs`)
    /// backend. The payload still starts with `TAG_OPUS_RLD`, so per-packet
    /// auto-detection remains authoritative. Older clients reject this mode
    /// cleanly instead of misreading Opus bytes as legacy IMA-ADPCM.
    OpusRld = 4,
}

impl CodecMode {
    #[inline]
    pub fn from_u8(val: u8) -> Option<Self> {
        match val {
            0 => Some(Self::StudioLosslessLpc),
            1 => Some(Self::RawPcm16),
            2 => Some(Self::CompressedLowDelay),
            3 => Some(Self::SilenceHeartbeat),
            4 => Some(Self::OpusRld),
            _ => None,
        }
    }
}


/// Legacy `ClientFeedbackPacket::requested_mode` value disabling the 5 ms gaming hard-lock.
pub const REQUESTED_MODE_GAMING_LOCK_OFF: u8 = 40;
/// Legacy `ClientFeedbackPacket::requested_mode` value enabling the 5 ms gaming hard-lock.
pub const REQUESTED_MODE_GAMING_LOCK_ON: u8 = 41;
/// `ClientFeedbackPacket::requested_mode` value selecting [`StreamPreset::Balanced`].
pub const REQUESTED_MODE_PRESET_BALANCED: u8 = 42;
/// `ClientFeedbackPacket::requested_mode` value selecting [`StreamPreset::Gaming`].
pub const REQUESTED_MODE_PRESET_GAMING: u8 = 43;
/// `ClientFeedbackPacket::requested_mode` value selecting [`StreamPreset::Audiophile`].
pub const REQUESTED_MODE_PRESET_AUDIOPHILE: u8 = 44;

/// High-level streaming preset shared across host, client, JNI, CLI, and UIs.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamPreset {
    #[default]
    Balanced = 0,
    Gaming = 1,
    Audiophile = 2,
}

impl StreamPreset {
    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Gaming,
            2 => Self::Audiophile,
            _ => Self::Balanced,
        }
    }

    #[inline]
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced",
            Self::Gaming => "Gaming",
            Self::Audiophile => "Audiophile",
        }
    }

    #[inline]
    pub fn to_requested_mode(self) -> u8 {
        match self {
            Self::Balanced => REQUESTED_MODE_PRESET_BALANCED,
            Self::Gaming => REQUESTED_MODE_PRESET_GAMING,
            Self::Audiophile => REQUESTED_MODE_PRESET_AUDIOPHILE,
        }
    }

    #[inline]
    pub fn from_requested_mode(mode: u8) -> Option<Self> {
        match mode {
            REQUESTED_MODE_PRESET_BALANCED => Some(Self::Balanced),
            REQUESTED_MODE_PRESET_GAMING => Some(Self::Gaming),
            REQUESTED_MODE_PRESET_AUDIOPHILE => Some(Self::Audiophile),
            _ => None,
        }
    }

    #[inline]
    pub fn default_quality_profile(self) -> QualityProfile {
        match self {
            Self::Balanced => QualityProfile::SmartAuto,
            Self::Gaming => QualityProfile::LowLatencyCompressed,
            Self::Audiophile => QualityProfile::StudioLossless,
        }
    }

    #[inline]
    pub fn enables_gaming_lock(self) -> bool {
        matches!(self, Self::Gaming)
    }
}

/// 48-Byte Client -> Host Authenticated & Replay-Protected Feedback Packet (v3)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClientFeedbackPacket {
    /// Rolling FEC recovery rate in permille (0..=1000, where 50 = 5.0% packet loss)
    pub fec_rate_permille: u16,
    /// Genuine downstream Bluetooth A2DP presentation delay in milliseconds
    /// (0 when the phone is not routing audio to Bluetooth).
    pub bluetooth_delay_ms: u16,
    /// Client volume (0..=100) for bidirectional volume sync
    pub client_volume: u8,
    /// Client requested quality profile (0 = no change, 1 = Smart Auto,
    /// 2 = Studio Lossless, 3 = Low-Latency Compressed, 4 = Max Stability 10ms,
    /// 5 = Studio Master 24-bit), a media transport command (10 = play/pause,
    /// 11 = next, 12 = previous), a compressed-codec backend selection
    /// (20 = pure-Rust VBR, 21 = bundled Opus RLD), a compressed bitrate target
    /// (30 = 96, 31 = 160, 32 = 256, 33 = 320, 34 = 510 kbps), or the 5 ms
    /// competitive gaming hard-lock (40 = off, 41 = on), or a high-level
    /// [`StreamPreset`] (42 = Balanced, 43 = Gaming, 44 = Audiophile).
    pub requested_mode: u8,
    /// Measured downstream hardware/DAC presentation latency in milliseconds.
    /// This is intentionally separate from `bluetooth_delay_ms`: the host uses
    /// it for multi-device acoustic alignment, while the Bluetooth UI/lip-sync
    /// path must only react to a genuine A2DP route.
    pub hardware_delay_ms: u16,
    /// Strictly monotonic per-client sequence number preventing command replay.
    pub feedback_seq: u32,
    /// True unrecovered packet loss rate in permille (0..=1000).
    pub true_loss_permille: u16,
    /// Late-arrival drop rate in permille (0..=1000).
    pub late_drop_permille: u16,
    /// 95th-percentile inter-arrival jitter in microseconds (0..=65535 us).
    pub jitter_p95_us: u16,
    /// Signed one-way delay gradient in tenths of a millisecond (ms * 10).
    pub owd_gradient_ms_x10: i16,
    /// Echoed host `WireHeader::tx_timestamp_us` for RTT estimation.
    pub echo_tx_timestamp_us: u32,
    /// 128-bit truncated HMAC-SHA256 tag (zeros when unencrypted).
    pub auth_tag: [u8; AEAD_TAG_LEN],
}

impl ClientFeedbackPacket {
    pub fn encode(&self, out: &mut [u8; CONTROL_FEEDBACK_LEN]) {
        out[0..8].copy_from_slice(CONTROL_FEEDBACK_MAGIC);
        out[8..10].copy_from_slice(&self.fec_rate_permille.to_be_bytes());
        out[10..12].copy_from_slice(&self.bluetooth_delay_ms.to_be_bytes());
        out[12] = self.client_volume;
        out[13] = self.requested_mode;
        out[14..16].copy_from_slice(&self.hardware_delay_ms.to_be_bytes());
        out[16..20].copy_from_slice(&self.feedback_seq.to_be_bytes());
        out[20..22].copy_from_slice(&self.true_loss_permille.to_be_bytes());
        out[22..24].copy_from_slice(&self.late_drop_permille.to_be_bytes());
        out[24..26].copy_from_slice(&self.jitter_p95_us.to_be_bytes());
        out[26..28].copy_from_slice(&self.owd_gradient_ms_x10.to_be_bytes());
        out[28..32].copy_from_slice(&self.echo_tx_timestamp_us.to_be_bytes());
        out[32..48].copy_from_slice(&self.auth_tag);
    }

    /// Encode, signing the 32-byte body when a session key is active. Without
    /// a key the tag is explicitly zeroed (legacy unencrypted LAN/party mode).
    pub fn encode_signed(&self, key: Option<&SessionKey>, out: &mut [u8; CONTROL_FEEDBACK_LEN]) {
        self.encode(out);
        let tag = key
            .map(|k| {
                let body: &[u8; CONTROL_FEEDBACK_BODY_LEN] = out[..CONTROL_FEEDBACK_BODY_LEN]
                    .try_into()
                    .expect("32-byte feedback body");
                k.sign_feedback(body, self.feedback_seq)
            })
            .unwrap_or([0u8; AEAD_TAG_LEN]);
        out[CONTROL_FEEDBACK_BODY_LEN..CONTROL_FEEDBACK_LEN].copy_from_slice(&tag);
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() != CONTROL_FEEDBACK_LEN || &buf[0..8] != CONTROL_FEEDBACK_MAGIC {
            return None;
        }
        let mut auth_tag = [0u8; AEAD_TAG_LEN];
        auth_tag.copy_from_slice(&buf[CONTROL_FEEDBACK_BODY_LEN..CONTROL_FEEDBACK_LEN]);
        Some(Self {
            fec_rate_permille: u16::from_be_bytes([buf[8], buf[9]]),
            bluetooth_delay_ms: u16::from_be_bytes([buf[10], buf[11]]),
            client_volume: buf[12],
            requested_mode: buf[13],
            hardware_delay_ms: u16::from_be_bytes([buf[14], buf[15]]),
            feedback_seq: u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]),
            true_loss_permille: u16::from_be_bytes([buf[20], buf[21]]),
            late_drop_permille: u16::from_be_bytes([buf[22], buf[23]]),
            jitter_p95_us: u16::from_be_bytes([buf[24], buf[25]]),
            owd_gradient_ms_x10: i16::from_be_bytes([buf[26], buf[27]]),
            echo_tx_timestamp_us: u32::from_be_bytes([buf[28], buf[29], buf[30], buf[31]]),
            auth_tag,
        })
    }

    /// Decode and verify the 128-bit HMAC-SHA256 tag. The sequence is bound
    /// into the MAC input so a captured packet cannot be replayed with a new seq.
    pub fn decode_verified(buf: &[u8], key: Option<&SessionKey>) -> Option<Self> {
        let packet = Self::decode(buf)?;
        if let Some(key) = key {
            let body: &[u8; CONTROL_FEEDBACK_BODY_LEN] =
                buf[..CONTROL_FEEDBACK_BODY_LEN].try_into().ok()?;
            if !key.verify_feedback(body, packet.feedback_seq, &packet.auth_tag) {
                return None;
            }
        } else if packet.auth_tag != [0u8; AEAD_TAG_LEN] {
            // Client has a PIN configured while this host is unencrypted.
            return None;
        }
        Some(packet)
    }
}

/// 32-Byte Host -> Client Authenticated State Sync Packet (`ASULHST3`).
///
/// Sent on client join and whenever the host changes its [`StreamPreset`] or
/// [`QualityProfile`], keeping Android / remote client UIs synchronized with
/// the PC host without adding any per-audio-packet wire overhead. Older v3
/// clients that do not recognize `ASULHST3` ignore it cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostStatePacket {
    /// Active [`StreamPreset`] (`0` = Balanced, `1` = Gaming, `2` = Audiophile).
    pub stream_preset: u8,
    /// Active [`QualityProfile`] (`0`..=`4`).
    pub quality_profile: u8,
    /// Whether the 5 ms gaming hard-lock is active for this stream state.
    pub gaming_lock: bool,
    /// Strictly monotonic per-host state revision (starts at `1`).
    pub state_seq: u32,
    /// 128-bit truncated HMAC-SHA256 tag (zeros when unencrypted).
    pub auth_tag: [u8; AEAD_TAG_LEN],
}

impl HostStatePacket {
    pub fn encode(&self, out: &mut [u8; HOST_STATE_LEN]) {
        out[0..8].copy_from_slice(HOST_STATE_MAGIC);
        out[8] = self.stream_preset;
        out[9] = self.quality_profile;
        out[10] = if self.gaming_lock {
            HOST_STATE_FLAG_GAMING_LOCK
        } else {
            0
        };
        out[11] = 0;
        out[12..16].copy_from_slice(&self.state_seq.to_be_bytes());
        out[16..32].copy_from_slice(&self.auth_tag);
    }

    /// Encode and sign with domain-separated HMAC-SHA256 when a session key is active.
    pub fn encode_signed(&self, key: Option<&SessionKey>, out: &mut [u8; HOST_STATE_LEN]) {
        self.encode(out);
        let tag = key
            .map(|k| {
                let body: &[u8; HOST_STATE_BODY_LEN] = out[..HOST_STATE_BODY_LEN]
                    .try_into()
                    .expect("16-byte host state body");
                k.sign_host_state(body, self.state_seq)
            })
            .unwrap_or([0u8; AEAD_TAG_LEN]);
        out[HOST_STATE_BODY_LEN..HOST_STATE_LEN].copy_from_slice(&tag);
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() != HOST_STATE_LEN || &buf[0..8] != HOST_STATE_MAGIC {
            return None;
        }
        if (buf[10] & !HOST_STATE_FLAG_GAMING_LOCK) != 0 || buf[11] != 0 {
            return None;
        }
        let mut auth_tag = [0u8; AEAD_TAG_LEN];
        auth_tag.copy_from_slice(&buf[HOST_STATE_BODY_LEN..HOST_STATE_LEN]);
        Some(Self {
            stream_preset: buf[8],
            quality_profile: buf[9],
            gaming_lock: (buf[10] & HOST_STATE_FLAG_GAMING_LOCK) != 0,
            state_seq: u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]),
            auth_tag,
        })
    }

    /// Decode and verify the 128-bit HMAC-SHA256 tag (or require a zero tag
    /// when unencrypted).
    pub fn decode_verified(buf: &[u8], key: Option<&SessionKey>) -> Option<Self> {
        let packet = Self::decode(buf)?;
        if let Some(key) = key {
            let body: &[u8; HOST_STATE_BODY_LEN] =
                buf[..HOST_STATE_BODY_LEN].try_into().ok()?;
            if !key.verify_host_state(body, packet.state_seq, &packet.auth_tag) {
                return None;
            }
        } else if packet.auth_tag != [0u8; AEAD_TAG_LEN] {
            return None;
        }
        Some(packet)
    }
}

/// Host -> Client Authenticated & Encrypted Now-Playing Metadata Packet (`ASULMET1`).
/// Bidirectional Virtual Mic DSP config sync packet (`ASULMIC1`, 32 bytes).
///
/// Sent Phone -> PC when the user adjusts Pickup Mode, Noise Gate threshold, or
/// RNNoise on Android, and echoed PC -> Phone (with `from_host = true`) so both
/// UIs stay in sync over port 65532.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicConfigPacket {
    /// Active `MicPickupMode` wire discriminant (`0`=Auto, `1`=Close, `2`=Far, `3`=Raw).
    pub pickup_mode: u8,
    /// Manual noise-gate threshold in dBFS (clamped `-65..=-30`, used in Close mode).
    pub gate_threshold_db: i8,
    /// Whether RNNoise AI voice denoising is enabled on the PC virtual mic.
    pub rnnoise_enabled: bool,
    /// True when sent from PC host -> Phone as a state echo; false when Phone -> PC command.
    pub from_host: bool,
    /// Strictly monotonic per-sender config revision (starts at `1`).
    pub config_seq: u32,
    /// 128-bit truncated HMAC-SHA256 tag (zeros when unencrypted).
    pub auth_tag: [u8; AEAD_TAG_LEN],
}

impl Default for MicConfigPacket {
    fn default() -> Self {
        Self {
            pickup_mode: 0,
            gate_threshold_db: crate::sync_and_eq::MIC_GATE_THRESHOLD_DEFAULT_DB,
            rnnoise_enabled: false,
            from_host: false,
            config_seq: 0,
            auth_tag: [0u8; AEAD_TAG_LEN],
        }
    }
}

impl MicConfigPacket {
    pub fn encode(&self, out: &mut [u8; MIC_CONFIG_LEN]) {
        let clamped_db = self.gate_threshold_db.clamp(
            crate::sync_and_eq::MIC_GATE_THRESHOLD_MIN_DB,
            crate::sync_and_eq::MIC_GATE_THRESHOLD_MAX_DB,
        );
        let mut flags = 0u8;
        if self.rnnoise_enabled {
            flags |= MIC_CONFIG_FLAG_RNNOISE;
        }
        if self.from_host {
            flags |= MIC_CONFIG_FLAG_FROM_HOST;
        }
        out[0..8].copy_from_slice(MIC_CONFIG_MAGIC);
        out[8] = self.pickup_mode.min(3);
        out[9] = clamped_db as u8;
        out[10] = flags;
        out[11] = 0;
        out[12..16].copy_from_slice(&self.config_seq.to_be_bytes());
        out[16..32].copy_from_slice(&self.auth_tag);
    }

    /// Encode and sign with domain-separated HMAC-SHA256 when a session key is active.
    pub fn encode_signed(&self, key: Option<&SessionKey>, out: &mut [u8; MIC_CONFIG_LEN]) {
        self.encode(out);
        let tag = key
            .map(|k| {
                let body: &[u8; MIC_CONFIG_BODY_LEN] = out[..MIC_CONFIG_BODY_LEN]
                    .try_into()
                    .expect("16-byte mic config body");
                k.sign_mic_config(body, self.config_seq)
            })
            .unwrap_or([0u8; AEAD_TAG_LEN]);
        out[MIC_CONFIG_BODY_LEN..MIC_CONFIG_LEN].copy_from_slice(&tag);
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() != MIC_CONFIG_LEN || &buf[0..8] != MIC_CONFIG_MAGIC {
            return None;
        }
        if (buf[10] & !(MIC_CONFIG_FLAG_RNNOISE | MIC_CONFIG_FLAG_FROM_HOST)) != 0 || buf[11] != 0 {
            return None;
        }
        let mut auth_tag = [0u8; AEAD_TAG_LEN];
        auth_tag.copy_from_slice(&buf[MIC_CONFIG_BODY_LEN..MIC_CONFIG_LEN]);
        let raw_db = buf[9] as i8;
        let clamped_db = raw_db.clamp(
            crate::sync_and_eq::MIC_GATE_THRESHOLD_MIN_DB,
            crate::sync_and_eq::MIC_GATE_THRESHOLD_MAX_DB,
        );
        Some(Self {
            pickup_mode: buf[8].min(3),
            gate_threshold_db: clamped_db,
            rnnoise_enabled: (buf[10] & MIC_CONFIG_FLAG_RNNOISE) != 0,
            from_host: (buf[10] & MIC_CONFIG_FLAG_FROM_HOST) != 0,
            config_seq: u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]),
            auth_tag,
        })
    }

    /// Decode and verify the 128-bit HMAC-SHA256 tag (or require a zero tag
    /// when unencrypted).
    pub fn decode_verified(buf: &[u8], key: Option<&SessionKey>) -> Option<Self> {
        let packet = Self::decode(buf)?;
        if let Some(key) = key {
            let body: &[u8; MIC_CONFIG_BODY_LEN] =
                buf[..MIC_CONFIG_BODY_LEN].try_into().ok()?;
            if !key.verify_mic_config(body, packet.config_seq, &packet.auth_tag) {
                return None;
            }
        } else if packet.auth_tag != [0u8; AEAD_TAG_LEN] {
            return None;
        }
        Some(packet)
    }
}

pub const NOW_PLAYING_MAGIC: &[u8; 8] = b"ASULMET1";
/// Fixed 16-byte header length for `ASULMET1` (used as AEAD AAD when encrypted).
pub const NOW_PLAYING_HEADER_LEN: usize = 16;
/// `ASULMET1` flags bit 0: host media player is currently playing (1) vs paused/stopped (0).
pub const NOW_PLAYING_FLAG_PLAYING: u8 = 1 << 0;
/// `ASULMET1` flags bit 1: body is AEAD-encrypted with the session key (`ASULMET1-KEY-v1`).
pub const NOW_PLAYING_FLAG_ENCRYPTED: u8 = 1 << 1;
/// Maximum UTF-8 byte length for each metadata field (`title` or `artist`).
pub const NOW_PLAYING_MAX_FIELD_BYTES: usize = 96;
/// Maximum plaintext body length (`[title_len][title][artist_len][artist]`).
pub const NOW_PLAYING_MAX_BODY_LEN: usize = 2 + NOW_PLAYING_MAX_FIELD_BYTES * 2;

/// Host -> Client Now-Playing Metadata Packet (`ASULMET1`).
///
/// Sent unicast only to connected clients on track/state changes (and on join /
/// slow resync), keeping plaintext track metadata out of LAN broadcast beacons.
/// When a Pairing PIN is active, the title and artist body is AEAD-encrypted
/// with a domain-separated ChaCha20-Poly1305 subkey so only authenticated
/// clients can read or verify it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NowPlayingPacket {
    /// Monotonic per-host metadata revision counter (starts at 1).
    pub seq: u32,
    /// `true` when media is actively playing, `false` when paused or cleared.
    pub is_playing: bool,
    /// Sanitized UTF-8 track title (empty when cleared).
    pub title: String,
    /// Sanitized UTF-8 artist name (empty when cleared).
    pub artist: String,
}

impl NowPlayingPacket {
    /// Sanitize and truncate a metadata string cleanly on UTF-8 boundaries.
    pub fn sanitize_field(raw: &str, max_bytes: usize) -> String {
        let mut out = String::new();
        let mut prev_ws = true;
        for ch in raw.chars() {
            let mapped = if ch.is_control() || ch == '|' { ' ' } else { ch };
            if mapped.is_whitespace() {
                if !prev_ws {
                    if out.len() + 1 > max_bytes {
                        break;
                    }
                    out.push(' ');
                    prev_ws = true;
                }
            } else {
                let clen = mapped.len_utf8();
                if out.len() + clen > max_bytes {
                    break;
                }
                out.push(mapped);
                prev_ws = false;
            }
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out
    }

    /// Encode (and AEAD-encrypt when `key` is `Some`) an `ASULMET1` packet.
    pub fn encode_verified(&self, key: Option<&SessionKey>) -> Vec<u8> {
        let title = Self::sanitize_field(&self.title, NOW_PLAYING_MAX_FIELD_BYTES);
        let artist = Self::sanitize_field(&self.artist, NOW_PLAYING_MAX_FIELD_BYTES);
        let mut body = Vec::with_capacity(2 + title.len() + artist.len());
        body.push(title.len() as u8);
        body.extend_from_slice(title.as_bytes());
        body.push(artist.len() as u8);
        body.extend_from_slice(artist.as_bytes());

        let mut flags = if self.is_playing { NOW_PLAYING_FLAG_PLAYING } else { 0 };
        if key.is_some() {
            flags |= NOW_PLAYING_FLAG_ENCRYPTED;
        }
        let mut header = [0u8; NOW_PLAYING_HEADER_LEN];
        header[0..8].copy_from_slice(NOW_PLAYING_MAGIC);
        header[8..12].copy_from_slice(&self.seq.to_be_bytes());
        header[12] = flags;
        header[13] = 0;
        header[14..16].copy_from_slice(&(body.len() as u16).to_be_bytes());

        if let Some(k) = key {
            let Some((nonce, tag)) = k.encrypt_now_playing(&header, &mut body) else {
                return Vec::new();
            };
            let mut out = Vec::with_capacity(
                NOW_PLAYING_HEADER_LEN + crate::crypto::NOW_PLAYING_NONCE_LEN + body.len() + AEAD_TAG_LEN,
            );
            out.extend_from_slice(&header);
            out.extend_from_slice(&nonce);
            out.extend_from_slice(&body);
            out.extend_from_slice(&tag);
            out
        } else {
            let mut out = Vec::with_capacity(NOW_PLAYING_HEADER_LEN + body.len());
            out.extend_from_slice(&header);
            out.extend_from_slice(&body);
            out
        }
    }

    /// Decode and verify (or AEAD-decrypt when `key` is `Some`) an `ASULMET1` packet.
    /// Rejects plaintext downgrade when `key` is `Some`, and rejects encrypted
    /// frames when `key` is `None`.
    pub fn decode_verified(buf: &[u8], key: Option<&SessionKey>) -> Option<Self> {
        if buf.len() < NOW_PLAYING_HEADER_LEN || &buf[0..8] != NOW_PLAYING_MAGIC {
            return None;
        }
        let header: [u8; NOW_PLAYING_HEADER_LEN] = buf[..NOW_PLAYING_HEADER_LEN].try_into().ok()?;
        let seq = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let flags = header[12];
        if header[13] != 0 || (flags & !(NOW_PLAYING_FLAG_PLAYING | NOW_PLAYING_FLAG_ENCRYPTED)) != 0 {
            return None;
        }
        let body_len = u16::from_be_bytes([header[14], header[15]]) as usize;
        if !(2..=NOW_PLAYING_MAX_BODY_LEN).contains(&body_len) {
            return None;
        }
        let is_encrypted = (flags & NOW_PLAYING_FLAG_ENCRYPTED) != 0;
        if is_encrypted != key.is_some() {
            return None;
        }

        let body: Vec<u8> = if let Some(k) = key {
            let nonce_len = crate::crypto::NOW_PLAYING_NONCE_LEN;
            let expected_len = NOW_PLAYING_HEADER_LEN + nonce_len + body_len + AEAD_TAG_LEN;
            if buf.len() != expected_len {
                return None;
            }
            let nonce: [u8; 12] = buf[NOW_PLAYING_HEADER_LEN..NOW_PLAYING_HEADER_LEN + nonce_len]
                .try_into()
                .ok()?;
            let ct_start = NOW_PLAYING_HEADER_LEN + nonce_len;
            let ct_end = ct_start + body_len;
            let mut plain = buf[ct_start..ct_end].to_vec();
            let tag: [u8; AEAD_TAG_LEN] = buf[ct_end..ct_end + AEAD_TAG_LEN].try_into().ok()?;
            if !k.decrypt_now_playing(&header, &nonce, &mut plain, &tag) {
                return None;
            }
            plain
        } else {
            if buf.len() != NOW_PLAYING_HEADER_LEN + body_len {
                return None;
            }
            buf[NOW_PLAYING_HEADER_LEN..NOW_PLAYING_HEADER_LEN + body_len].to_vec()
        };

        let title_len = body[0] as usize;
        if title_len > NOW_PLAYING_MAX_FIELD_BYTES || 1 + title_len >= body.len() {
            return None;
        }
        let title_raw = core::str::from_utf8(&body[1..1 + title_len]).ok()?;
        let artist_len = body[1 + title_len] as usize;
        if artist_len > NOW_PLAYING_MAX_FIELD_BYTES || 2 + title_len + artist_len != body.len() {
            return None;
        }
        let artist_raw = core::str::from_utf8(&body[2 + title_len..]).ok()?;
        Some(Self {
            seq,
            is_playing: (flags & NOW_PLAYING_FLAG_PLAYING) != 0,
            title: Self::sanitize_field(title_raw, NOW_PLAYING_MAX_FIELD_BYTES),
            artist: Self::sanitize_field(artist_raw, NOW_PLAYING_MAX_FIELD_BYTES),
        })
    }
}

/// Wire extension capability negotiation magic (`ASULCAP1`).
pub const CONTROL_MAGIC_CAPABILITY: &[u8; 8] = b"ASULCAP1";
/// Current `ASULCAP1` capability negotiation protocol version.
pub const CAPABILITY_PROTOCOL_VERSION: u8 = 1;
/// Length of the authenticated `ASULCAP1` body prefix before `session_salt` and `auth_tag`.
pub const CAPABILITY_BODY_LEN: usize = 16;
/// Total fixed length of an `ASULCAP1` [`CapabilityPacket`] (16 B body + 16 B salt + 16 B tag).
pub const CAPABILITY_LEN: usize = CAPABILITY_BODY_LEN + HANDSHAKE_SALT_LEN + AEAD_TAG_LEN;
/// `CapabilityPacket` `role_flags` bit 0: packet originated from the host.
pub const CAPABILITY_ROLE_HOST: u8 = 0x01;
/// `CapabilityPacket` `role_flags` bit 1: packet is an acknowledgment reply.
pub const CAPABILITY_ROLE_ACK: u8 = 0x02;
const CAPABILITY_ROLE_KNOWN_MASK: u8 = CAPABILITY_ROLE_HOST | CAPABILITY_ROLE_ACK;

/// Capability bit 0: peer supports `ASULCAP1` wire extension negotiation (`0x80`).
pub const CAP_EXT_NEGOTIATION: u32 = 1 << 0;
/// Capability bit 1: reserved for future `ASULVID1` video extension.
pub const CAP_ASULVID1: u32 = 1 << 1;
/// Capability bit 2: reserved for future SPAKE2 key exchange.
pub const CAP_SPAKE2: u32 = 1 << 2;
/// Capability bit 3: reserved for future Golomb-Rice LPC coding.
pub const CAP_GOLOMB_RICE_LPC: u32 = 1 << 3;
/// Capability bit 4: peer supports hardware-accelerated `AES-128-GCM` audio AEAD.
pub const CAP_CIPHER_AES128_GCM: u32 = 1 << 4;
/// Capability bit 5: peer supports adaptive 2–4 subframe bundling (`bundle.rs`).
pub const CAP_SUBFRAME_BUNDLE: u32 = 1 << 5;
/// Capability bits unconditionally advertised by this build.
pub const LOCAL_SUPPORTED_CAPS: u32 = CAP_EXT_NEGOTIATION | CAP_SUBFRAME_BUNDLE;

/// Capability bits advertised by this build on the current runtime platform.
#[inline]
pub fn local_supported_caps() -> u32 {
    if crate::crypto::platform_has_hw_aes() {
        LOCAL_SUPPORTED_CAPS | CAP_CIPHER_AES128_GCM
    } else {
        LOCAL_SUPPORTED_CAPS
    }
}

/// Compute the mutually supported capability bitmask between local and peer.
#[inline]
pub const fn negotiate_capabilities(local: u32, peer: u32) -> u32 {
    local & peer
}

/// Negotiate the session AEAD [`CipherSuite`] from host and peer `ASULCAP1` bitmasks.
///
/// Returns [`CipherSuite::Aes128Gcm`] **only** when both `host_caps` and `peer_caps`
/// advertise [`CAP_CIPHER_AES128_GCM`]. For all other combinations (including `0` /
/// legacy peers that never send `ASULCAP1`), always falls back to
/// [`CipherSuite::ChaCha20Poly1305`].
#[inline]
pub const fn negotiate_cipher_suite(host_caps: u32, peer_caps: u32) -> CipherSuite {
    if (negotiate_capabilities(host_caps, peer_caps) & CAP_CIPHER_AES128_GCM) != 0 {
        CipherSuite::Aes128Gcm
    } else {
        CipherSuite::ChaCha20Poly1305
    }
}

/// Negotiate adaptive 2–4 subframe bundling (`bundle.rs`) from host and peer
/// `ASULCAP1` bitmasks.
///
/// Returns `true` **only** when both `host_caps` and `peer_caps` advertise
/// [`CAP_SUBFRAME_BUNDLE`]. Legacy peers advertising `0` always fall back to `false`.
#[inline]
pub const fn negotiate_subframe_bundle(host_caps: u32, peer_caps: u32) -> bool {
    (negotiate_capabilities(host_caps, peer_caps) & CAP_SUBFRAME_BUNDLE) != 0
}

/// 48-Byte Wire Extension Capability Negotiation Packet (`ASULCAP1`).
///
/// Layout:
/// `[magic: 8B | cap_version: u8 | role_flags: u8 | reserved: u16 (0) | cap_bits: u32 BE | session_salt: 16B | auth_tag: 16B]`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityPacket {
    /// Protocol version (must be non-zero).
    pub cap_version: u8,
    /// `true` when sent by the host (`role_flags` bit 0).
    pub is_host: bool,
    /// `true` when sent as an acknowledgment reply (`role_flags` bit 1).
    pub is_ack: bool,
    /// Bitmask of advertised or negotiated `CAP_*` flags.
    pub cap_bits: u32,
    /// Per-message 16-byte handshake salt (must be non-zero when authenticated).
    pub session_salt: [u8; HANDSHAKE_SALT_LEN],
    /// 128-bit truncated `ASULHSK3-MAC` tag (zeros when unencrypted).
    pub auth_tag: [u8; AEAD_TAG_LEN],
}

impl CapabilityPacket {
    /// Construct a new capability packet with zeroed salt and tag.
    #[inline]
    pub const fn new(is_host: bool, is_ack: bool, cap_bits: u32) -> Self {
        Self {
            cap_version: CAPABILITY_PROTOCOL_VERSION,
            is_host,
            is_ack,
            cap_bits,
            session_salt: [0u8; HANDSHAKE_SALT_LEN],
            auth_tag: [0u8; AEAD_TAG_LEN],
        }
    }

    #[inline]
    pub const fn role_flags(&self) -> u8 {
        (if self.is_host {
            CAPABILITY_ROLE_HOST
        } else {
            0
        }) | (if self.is_ack { CAPABILITY_ROLE_ACK } else { 0 })
    }

    /// Serialize this packet into a fixed 48-byte buffer without modifying `session_salt` or `auth_tag`.
    pub fn encode(&self, out: &mut [u8; CAPABILITY_LEN]) {
        out[0..8].copy_from_slice(CONTROL_MAGIC_CAPABILITY);
        out[8] = self.cap_version;
        out[9] = self.role_flags();
        out[10] = 0;
        out[11] = 0;
        out[12..16].copy_from_slice(&self.cap_bits.to_be_bytes());
        out[16..32].copy_from_slice(&self.session_salt);
        out[32..48].copy_from_slice(&self.auth_tag);
    }

    /// Serialize and optionally authenticate this packet using `ASULHSK3-MAC`.
    ///
    /// When `session_key` is `Some(k)`, a non-zero `SessionHandshakeSalt` is guaranteed
    /// (generating a fresh CSPRNG salt if `self.session_salt` is all zeros) and bytes
    /// `0..16` are authenticated with `k.derive_handshake_mac`. When `None`, `auth_tag`
    /// is explicitly zeroed.
    pub fn encode_signed(&self, session_key: Option<&SessionKey>, out: &mut [u8; CAPABILITY_LEN]) {
        self.encode(out);
        if let Some(key) = session_key {
            let salt = if self.session_salt == [0u8; HANDSHAKE_SALT_LEN] {
                SessionHandshakeSalt::generate()
            } else {
                SessionHandshakeSalt::from_bytes(self.session_salt)
            };
            out[16..32].copy_from_slice(salt.as_bytes());
            let tag = key.derive_handshake_mac(&salt, &out[..CAPABILITY_BODY_LEN]);
            out[32..48].copy_from_slice(&tag);
        } else {
            out[32..48].copy_from_slice(&[0u8; AEAD_TAG_LEN]);
        }
    }

    /// Decode an `ASULCAP1` frame without cryptographic verification.
    ///
    /// Rejects wrong length, unknown magic, unsupported `cap_version`, unknown `role_flags`
    /// bits (`> 0x03`), and non-zero `reserved` bytes.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() != CAPABILITY_LEN || &buf[0..8] != CONTROL_MAGIC_CAPABILITY {
            return None;
        }
        let cap_version = buf[8];
        if cap_version != CAPABILITY_PROTOCOL_VERSION {
            return None;
        }
        let role_flags = buf[9];
        if (role_flags & !CAPABILITY_ROLE_KNOWN_MASK) != 0 {
            return None;
        }
        if buf[10] != 0 || buf[11] != 0 {
            return None;
        }
        let cap_bits = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
        let mut session_salt = [0u8; HANDSHAKE_SALT_LEN];
        session_salt.copy_from_slice(&buf[16..32]);
        let mut auth_tag = [0u8; AEAD_TAG_LEN];
        auth_tag.copy_from_slice(&buf[32..48]);
        Some(Self {
            cap_version,
            is_host: (role_flags & CAPABILITY_ROLE_HOST) != 0,
            is_ack: (role_flags & CAPABILITY_ROLE_ACK) != 0,
            cap_bits,
            session_salt,
            auth_tag,
        })
    }

    /// Decode and verify an `ASULCAP1` frame against `session_key`.
    ///
    /// When `session_key` is `Some(k)`, requires a non-zero `session_salt` and a valid
    /// `ASULHSK3-MAC` tag over bytes `0..16`. When `None`, requires an all-zero `auth_tag`.
    pub fn decode_verified(buf: &[u8], session_key: Option<&SessionKey>) -> Option<Self> {
        let pkt = Self::decode(buf)?;
        if let Some(key) = session_key {
            let salt = SessionHandshakeSalt::from_bytes(pkt.session_salt);
            if salt.is_zero() {
                return None;
            }
            if !key.verify_handshake_mac(&salt, &buf[..CAPABILITY_BODY_LEN], &pkt.auth_tag) {
                return None;
            }
        } else if pkt.auth_tag != [0u8; AEAD_TAG_LEN] {
            return None;
        }
        Some(pkt)
    }
}

/// Detect a legacy protocol v2 (`ASULCTR2`, >= 36 B) feedback packet so hosts
/// can surface an "Update app to v1.1" version-mismatch banner instead of
/// silently dropping control traffic.
#[inline]
pub fn is_legacy_v2_feedback(buf: &[u8]) -> bool {
    buf.len() >= CONTROL_FEEDBACK_V2_LEN && &buf[0..8] == CONTROL_FEEDBACK_MAGIC_V2
}

/// Detect a legacy protocol v2 (`0xA4`) audio packet with a valid v2 CRC-16
/// over bytes `0..14` so peers can surface an "Update app to v1.1" banner.
#[inline]
pub fn is_legacy_v2_packet(buf: &[u8]) -> bool {
    if buf.len() < HEADER_V2_LEN || buf[0] != WIRE_MAGIC_V2 {
        return false;
    }
    let expected = WireHeader::compute_crc16_slice(&buf[..14]);
    let actual = u16::from_be_bytes([buf[14], buf[15]]);
    expected == actual
}

/// Replay gate for authenticated feedback. Unencrypted LAN/party feedback has
/// no sequence guarantee, so the check applies only when a session key is
/// active.
///
/// Uses signed modular `u32` wraparound arithmetic matching
/// [`FeedbackReplayWindow`] and rejects reserved sequence `0` when
/// authenticated. Prefer [`FeedbackReplayWindow`] for production receivers
/// that need out-of-order tolerance.
#[inline]
pub fn feedback_is_replay(authenticated: bool, seq: u32, last_seq: u32) -> bool {
    if !authenticated {
        return false;
    }
    if seq == 0 {
        return true;
    }
    last_seq != 0 && (seq.wrapping_sub(last_seq) as i32) <= 0
}

/// Sliding replay window for authenticated feedback sequence numbers.
///
/// Tracks the highest accepted sequence (`max_seq`) plus a 64-bit bitmap of
/// the 63 sequence numbers immediately preceding it (bit 0 == `max_seq`).
/// This accepts bounded reordering while rejecting duplicates and packets
/// older than the window. Replaces the single `last_seq` scalar so a single
/// out-of-order delivery no longer permanently blocks later in-order packets.
#[derive(Debug, Clone, Copy, Default)]
pub struct FeedbackReplayWindow {
    max_seq: u32,
    bitmap: u64,
}

impl FeedbackReplayWindow {
    /// Returns `true` if `seq` is fresh and should be accepted, `false` if it
    /// is a replay, duplicate, or stale packet that must be dropped.
    pub fn check_and_accept(&mut self, authenticated: bool, seq: u32) -> bool {
        // Unencrypted LAN/party feedback carries no sequence guarantee and is
        // intentionally never replay-checked (backward compatibility).
        if !authenticated {
            return true;
        }
        // Sequence 0 is reserved/invalid; never let it advance the window.
        if seq == 0 {
            return false;
        }
        if self.bitmap == 0 {
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        let diff = seq.wrapping_sub(self.max_seq) as i32;
        if diff > 0 {
            let delta = diff as u32;
            // Shift the window forward by the jump. A delta of 64 or more
            // subsumes the entire bitmap, so start from a clean one.
            if delta >= 64 {
                self.bitmap = 0;
            } else {
                self.bitmap <<= delta;
            }
            self.bitmap |= 1; // bit 0 records the new maximum
            self.max_seq = seq;
            return true;
        }
        // seq <= max_seq (modular): accept only if it is within the last 63
        // numbers and has not already been seen.
        let delta = self.max_seq.wrapping_sub(seq);
        if delta < 64 {
            let bit = 1u64 << delta;
            if self.bitmap & bit != 0 {
                return false; // already accepted (duplicate/replay)
            }
            self.bitmap |= bit;
            return true;
        }
        // Older than the window.
        false
    }

    /// Returns `true` when no authenticated feedback sequence has been accepted yet.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bitmap == 0
    }

    /// Returns `true` when `self` has a strictly higher replay watermark than `other`.
    /// Any active window (`bitmap != 0`) is ahead of an empty default window (`bitmap == 0`).
    #[inline]
    pub fn is_ahead_of(&self, other: &Self) -> bool {
        if self.bitmap == 0 {
            return false;
        }
        if other.bitmap == 0 {
            return true;
        }
        (self.max_seq.wrapping_sub(other.max_seq) as i32) > 0
    }

    /// Merges another replay window into `self`, keeping the highest watermark
    /// and unioning seen bitmaps across overlapping sequence windows.
    #[inline]
    pub fn merge_watermark(&mut self, other: Self) {
        if other.bitmap == 0 {
            return;
        }
        if self.bitmap == 0 {
            *self = other;
            return;
        }
        if other.is_ahead_of(self) {
            let delta = other.max_seq.wrapping_sub(self.max_seq);
            let shifted_self = if delta < 64 { self.bitmap << delta } else { 0 };
            self.max_seq = other.max_seq;
            self.bitmap = other.bitmap | shifted_self;
        } else {
            let delta = self.max_seq.wrapping_sub(other.max_seq);
            if delta < 64 {
                self.bitmap |= other.bitmap << delta;
            }
        }
    }
}

/// 18-Byte Wire Header v3 (big-endian network serialization, 16 B AAD + 2 B CRC-16)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireHeader {
    pub mode: CodecMode,
    pub subframe_count: u8,
    pub encrypted: bool,
    pub sequence: u16,
    pub tx_timestamp_us: u32,
    pub primary_len: u16,
    pub fec_n1_len: u16,
    pub fec_n2_len: u16,
    pub host_volume: u8,
    pub stream_id: u8,
    pub header_crc16: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    PacketTooShort,
    PacketExceedsMtu,
    InvalidMagic,
    InvalidCodecMode,
    InvalidSubframeCount,
    HeaderCrcMismatch,
    PayloadLengthMismatch,
    AuthenticationFailed,
}

impl WireHeader {
    /// L1-cache Slice-by-16 lookup tables (8 KB) for CRC-16-CCITT (poly 0x1021).
    /// `table[0]` is the standard 1-byte LUT; `table[k]` folds one additional zero
    /// byte per level so 8-byte slices and 16-byte wire headers execute with full ILP.
    const CRC16_SLICE_LUT: [[u16; 256]; 16] = {
        let mut tables = [[0u16; 256]; 16];
        let mut i = 0usize;
        while i < 256 {
            let mut crc = (i as u16) << 8;
            let mut bit = 0;
            while bit < 8 {
                if (crc & 0x8000) != 0 {
                    crc = (crc << 1) ^ 0x1021;
                } else {
                    crc <<= 1;
                }
                bit += 1;
            }
            tables[0][i] = crc;
            i += 1;
        }
        let mut t = 1usize;
        while t < 16 {
            let mut j = 0usize;
            while j < 256 {
                let prev = tables[t - 1][j];
                tables[t][j] = (prev << 8) ^ tables[0][(prev >> 8) as usize];
                j += 1;
            }
            t += 1;
        }
        tables
    };

    #[inline]
    pub(crate) fn compute_crc16_slice(bytes: &[u8]) -> u16 {
        if let Ok(arr) = <&[u8; HEADER_AAD_LEN]>::try_from(bytes) {
            return Self::compute_crc16(arr);
        }
        let t = &Self::CRC16_SLICE_LUT;
        let mut crc: u16 = 0xFFFF;
        let (chunks, rem) = bytes.as_chunks::<8>();
        for c in chunks {
            crc = t[7][(((crc >> 8) as u8) ^ c[0]) as usize]
                ^ t[6][((crc as u8) ^ c[1]) as usize]
                ^ t[5][c[2] as usize]
                ^ t[4][c[3] as usize]
                ^ t[3][c[4] as usize]
                ^ t[2][c[5] as usize]
                ^ t[1][c[6] as usize]
                ^ t[0][c[7] as usize];
        }
        for &b in rem {
            let idx = ((crc >> 8) as u8) ^ b;
            crc = (crc << 8) ^ t[0][idx as usize];
        }
        crc
    }

    #[inline]
    fn compute_crc16_lut(bytes_16: &[u8; HEADER_AAD_LEN]) -> u16 {
        let t = &Self::CRC16_SLICE_LUT;
        // All 16 table lookups are data-independent (init CRC = 0xFFFF XORs into
        // bytes 0 and 1), eliminating serial dependency across the 16-byte header.
        let a = t[15][(bytes_16[0] ^ 0xFF) as usize]
            ^ t[14][(bytes_16[1] ^ 0xFF) as usize]
            ^ t[13][bytes_16[2] as usize]
            ^ t[12][bytes_16[3] as usize];
        let b = t[11][bytes_16[4] as usize]
            ^ t[10][bytes_16[5] as usize]
            ^ t[9][bytes_16[6] as usize]
            ^ t[8][bytes_16[7] as usize];
        let c = t[7][bytes_16[8] as usize]
            ^ t[6][bytes_16[9] as usize]
            ^ t[5][bytes_16[10] as usize]
            ^ t[4][bytes_16[11] as usize];
        let d = t[3][bytes_16[12] as usize]
            ^ t[2][bytes_16[13] as usize]
            ^ t[1][bytes_16[14] as usize]
            ^ t[0][bytes_16[15] as usize];
        (a ^ b) ^ (c ^ d)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "pclmulqdq", enable = "ssse3")]
    unsafe fn compute_crc16_pclmulqdq(bytes_16: &[u8; HEADER_AAD_LEN]) -> u16 {
        unsafe {
            use core::arch::x86_64::*;
            // GF(2)[x] Barrett reduction mod P(x) = x^16 + x^12 + x^5 + 1 (0x11021):
            //   K80  = x^80 mod P = 0xEB23
            //   K48  = x^48 mod P = 0xAA51
            //   MU48 = floor(x^48 / P) = 0x1_1130_3471
            let v_raw = _mm_loadu_si128(bytes_16.as_ptr() as *const __m128i);
            let bswap = _mm_setr_epi8(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0);
            let init = _mm_set_epi64x(0xFFFF_0000_0000_0000u64 as i64, 0);
            let v = _mm_xor_si128(_mm_shuffle_epi8(v_raw, bswap), init);

            let k80_k48 = _mm_set_epi64x(0xAA51, 0xEB23);
            // 128 -> 80 bits: clmul(hi64, K80) ^ (lo64 << 16)
            let p1 = _mm_clmulepi64_si128(v, k80_k48, 0x01);
            let lo_sh = _mm_slli_si128(_mm_move_epi64(v), 2);
            let s = _mm_xor_si128(p1, lo_sh);

            // 80 -> 48 bits: clmul(s >> 48, K48) ^ (s & 0xFFFF_FFFF_FFFF)
            let s_hi32 = _mm_srli_si128(s, 6);
            let p2 = _mm_clmulepi64_si128(s_hi32, k80_k48, 0x10);
            let mask48 = _mm_set_epi64x(0, 0x0000_FFFF_FFFF_FFFF);
            let r48 = _mm_xor_si128(p2, _mm_and_si128(s, mask48));

            // 48 -> 16 bits via Barrett reduction: q = (a32 * MU48) >> 32, crc = (q * P ^ r48) & 0xFFFF
            let mu_p = _mm_set_epi64x(0x1_1021, 0x1_1130_3471);
            let a32 = _mm_srli_epi64(r48, 16);
            let q = _mm_srli_epi64(_mm_clmulepi64_si128(a32, mu_p, 0x00), 32);
            let qp = _mm_clmulepi64_si128(q, mu_p, 0x10);
            _mm_cvtsi128_si32(_mm_xor_si128(qp, r48)) as u16
        }
    }

    #[inline]
    pub fn compute_crc16(bytes_16: &[u8; HEADER_AAD_LEN]) -> u16 {
        #[cfg(target_arch = "x86_64")]
        {
            use std::sync::atomic::{AtomicU8, Ordering};
            static CRC_FEAT_CACHE: AtomicU8 = AtomicU8::new(0);
            let mut f = CRC_FEAT_CACHE.load(Ordering::Relaxed);
            if f == 0 {
                f = if std::arch::is_x86_feature_detected!("pclmulqdq")
                    && std::arch::is_x86_feature_detected!("ssse3")
                {
                    2
                } else {
                    1
                };
                CRC_FEAT_CACHE.store(f, Ordering::Relaxed);
            }
            if f == 2 {
                // SAFETY: Fixed 16-byte array and gated 1-to-1 by PCLMULQDQ+SSSE3 runtime detection.
                return unsafe { Self::compute_crc16_pclmulqdq(bytes_16) };
            }
        }
        Self::compute_crc16_lut(bytes_16)
    }

    /// Compute the serialized v3 `flags` byte (`hdr[1]`), optionally setting
    /// [`WIRE_FLAG_CAPABILITY_EXT`] (bit 7 / `0x80`).
    #[inline]
    pub const fn flags_byte(&self, has_capability_ext: bool) -> u8 {
        ((self.mode as u8) & 0x07)
            | ((self.subframe_count & 0x07) << 3)
            | if self.encrypted {
                WIRE_FLAG_ENCRYPTED
            } else {
                0
            }
            | if has_capability_ext {
                WIRE_FLAG_CAPABILITY_EXT
            } else {
                0
            }
    }

    #[inline]
    pub fn encode(&self, out: &mut [u8; HEADER_LEN]) {
        self.encode_with_capability_ext(false, out);
    }

    /// Encode this header with explicit control over bit 7
    /// ([`WIRE_FLAG_CAPABILITY_EXT`], `0x80`).
    #[inline]
    pub fn encode_with_capability_ext(&self, has_capability_ext: bool, out: &mut [u8; HEADER_LEN]) {
        let flags = self.flags_byte(has_capability_ext);

        // Build the 16-byte AAD header as a single u128 so CRC-16's 16-byte SIMD load
        // avoids a store-to-load forwarding stall from split 8-byte stores.
        let w0: u64 = ((WIRE_MAGIC as u64) << 56)
            | ((flags as u64) << 48)
            | ((self.sequence as u64) << 32)
            | (self.tx_timestamp_us as u64);
        let w1: u64 = ((self.primary_len as u64) << 48)
            | ((self.fec_n1_len as u64) << 32)
            | ((self.fec_n2_len as u64) << 16)
            | ((self.host_volume as u64) << 8)
            | (self.stream_id as u64);
        let first_16: [u8; HEADER_AAD_LEN] = (((w0 as u128) << 64) | (w1 as u128)).to_be_bytes();

        let crc = Self::compute_crc16(&first_16).to_be_bytes();
        out[..HEADER_AAD_LEN].copy_from_slice(&first_16);
        out[16] = crc[0];
        out[17] = crc[1];
    }

    #[inline]
    pub fn decode(buf: &[u8]) -> Result<Self, WireError> {
        Self::decode_with_capability_ext(buf).map(|(header, _)| header)
    }

    /// Decode a v3 wire header and return `(header, has_capability_ext)` where
    /// `has_capability_ext` reflects `flags & WIRE_FLAG_CAPABILITY_EXT != 0`.
    #[inline]
    pub fn decode_with_capability_ext(buf: &[u8]) -> Result<(Self, bool), WireError> {
        if buf.len() < HEADER_LEN {
            return Err(WireError::PacketTooShort);
        }
        if buf.len() > MAX_SAFE_UDP_PAYLOAD {
            return Err(WireError::PacketExceedsMtu);
        }
        let hdr: &[u8; HEADER_LEN] = buf[..HEADER_LEN].try_into().unwrap();
        if hdr[0] != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }

        let first_16: &[u8; HEADER_AAD_LEN] = hdr[..HEADER_AAD_LEN].try_into().unwrap();
        let expected_crc = Self::compute_crc16(first_16);
        let actual_crc = u16::from_be_bytes([hdr[16], hdr[17]]);
        if expected_crc != actual_crc {
            return Err(WireError::HeaderCrcMismatch);
        }

        let flags = hdr[1];
        let mode = CodecMode::from_u8(flags & 0x07).ok_or(WireError::InvalidCodecMode)?;
        let subframe_count = (flags >> 3) & 0x07;
        // The host bundles at most four 2.5ms subframes per datagram, and a
        // non-heartbeat packet must carry at least one. Reject impossible
        // counts before callers iterate over `subframe_count` payloads.
        if subframe_count > 4 || (mode != CodecMode::SilenceHeartbeat && subframe_count == 0) {
            return Err(WireError::InvalidSubframeCount);
        }
        let encrypted = (flags & WIRE_FLAG_ENCRYPTED) != 0;
        let has_capability_ext = (flags & WIRE_FLAG_CAPABILITY_EXT) != 0;

        let w0 = u64::from_be_bytes([
            hdr[0], hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7],
        ]);
        let w1 = u64::from_be_bytes([
            hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13], hdr[14], hdr[15],
        ]);
        let sequence = (w0 >> 32) as u16;
        let tx_timestamp_us = w0 as u32;
        let primary_len = (w1 >> 48) as u16;
        let fec_n1_len = (w1 >> 32) as u16;
        let fec_n2_len = (w1 >> 16) as u16;
        let host_volume = (w1 >> 8) as u8;
        let stream_id = w1 as u8;

        let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
        let total_expected = HEADER_LEN
            + (primary_len as usize)
            + (fec_n1_len as usize)
            + (fec_n2_len as usize)
            + mac_extra;

        if total_expected > MAX_SAFE_UDP_PAYLOAD {
            return Err(WireError::PacketExceedsMtu);
        }
        if buf.len() != total_expected {
            return Err(WireError::PayloadLengthMismatch);
        }

        Ok((
            Self {
                mode,
                subframe_count,
                encrypted,
                sequence,
                tx_timestamp_us,
                primary_len,
                fec_n1_len,
                fec_n2_len,
                host_volume,
                stream_id,
                header_crc16: actual_crc,
            },
            has_capability_ext,
        ))
    }

    /// Validate a v3 datagram header and return whether bit 7
    /// ([`WIRE_FLAG_CAPABILITY_EXT`]) is set.
    #[inline]
    pub fn has_capability_ext(buf: &[u8]) -> Result<bool, WireError> {
        Self::decode_with_capability_ext(buf).map(|(_, cap)| cap)
    }
}

pub struct ParsedPacket<'a> {
    pub header: WireHeader,
    /// Whether bit 7 ([`WIRE_FLAG_CAPABILITY_EXT`], `0x80`) was set in the
    /// authenticated v3 wire header flags byte.
    pub has_capability_ext: bool,
    pub primary_payload: &'a [u8],
    pub fec_n1_payload: &'a [u8],
    pub fec_n2_payload: &'a [u8],
}

impl<'a> ParsedPacket<'a> {
    #[inline]
    pub fn parse(datagram: &'a [u8]) -> Result<Self, WireError> {
        let (header, has_capability_ext) = WireHeader::decode_with_capability_ext(datagram)?;
        if header.encrypted {
            return Err(WireError::AuthenticationFailed);
        }
        let p_start = HEADER_LEN;
        let p_end = p_start + header.primary_len as usize;
        let f1_end = p_end + header.fec_n1_len as usize;
        let f2_end = f1_end + header.fec_n2_len as usize;

        Ok(Self {
            header,
            has_capability_ext,
            primary_payload: &datagram[p_start..p_end],
            fec_n1_payload: &datagram[p_end..f1_end],
            fec_n2_payload: &datagram[f1_end..f2_end],
        })
    }

    /// Parse and verify/decrypt in-place with ChaCha20-Poly1305 AEAD (v3).
    #[inline]
    pub fn parse_and_decrypt(
        datagram: &'a mut [u8],
        session_key: Option<&SessionKey>,
    ) -> Result<Self, WireError> {
        let (header, has_capability_ext) = WireHeader::decode_with_capability_ext(datagram)?;
        let payload_len = (header.primary_len as usize)
            + (header.fec_n1_len as usize)
            + (header.fec_n2_len as usize);
        let payload_end = HEADER_LEN + payload_len;

        if header.encrypted {
            let key = session_key.ok_or(WireError::AuthenticationFailed)?;
            let header_16: [u8; HEADER_AAD_LEN] = datagram[..HEADER_AAD_LEN]
                .try_into()
                .map_err(|_| WireError::PacketTooShort)?;
            let salt: [u8; NONCE_SALT_LEN] = datagram[payload_end..payload_end + NONCE_SALT_LEN]
                .try_into()
                .map_err(|_| WireError::PacketTooShort)?;
            let tag: [u8; AEAD_TAG_LEN] = datagram
                [payload_end + NONCE_SALT_LEN..payload_end + MAC_TAG_LEN]
                .try_into()
                .map_err(|_| WireError::PacketTooShort)?;
            if !key.decrypt_audio_in_place(
                &header_16,
                &header,
                &salt,
                &mut datagram[HEADER_LEN..payload_end],
                &tag,
            ) {
                return Err(WireError::AuthenticationFailed);
            }
        } else if session_key.is_some() {
            return Err(WireError::AuthenticationFailed);
        }

        let p_start = HEADER_LEN;
        let p_end = p_start + header.primary_len as usize;
        let f1_end = p_end + header.fec_n1_len as usize;
        let f2_end = f1_end + header.fec_n2_len as usize;

        Ok(Self {
            header,
            has_capability_ext,
            primary_payload: &datagram[p_start..p_end],
            fec_n1_payload: &datagram[p_end..f1_end],
            fec_n2_payload: &datagram[f1_end..f2_end],
        })
    }
}

pub fn pack_datagram(
    header: WireHeader,
    primary: &[u8],
    fec_n1: &[u8],
    fec_n2: &[u8],
    out_buf: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
) -> Result<usize, WireError> {
    pack_datagram_with_key(header, primary, fec_n1, fec_n2, None, out_buf)
}

pub fn pack_datagram_with_key(
    header: WireHeader,
    primary: &[u8],
    fec_n1: &[u8],
    fec_n2: &[u8],
    session_key: Option<&SessionKey>,
    out_buf: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
) -> Result<usize, WireError> {
    pack_datagram_with_capabilities(header, false, primary, fec_n1, fec_n2, session_key, out_buf)
}

/// Pack and optionally AEAD-encrypt a v3 datagram while controlling bit 7
/// ([`WIRE_FLAG_CAPABILITY_EXT`], `0x80`) in the authenticated header flags byte.
pub fn pack_datagram_with_capabilities(
    mut header: WireHeader,
    has_capability_ext: bool,
    primary: &[u8],
    fec_n1: &[u8],
    fec_n2: &[u8],
    session_key: Option<&SessionKey>,
    out_buf: &mut [u8; MAX_SAFE_UDP_PAYLOAD],
) -> Result<usize, WireError> {
    if header.subframe_count > 4
        || (header.mode != CodecMode::SilenceHeartbeat && header.subframe_count == 0)
    {
        return Err(WireError::InvalidSubframeCount);
    }
    header.encrypted = session_key.is_some();
    let mac_extra = if header.encrypted { MAC_TAG_LEN } else { 0 };
    let total_len = HEADER_LEN
        .saturating_add(primary.len())
        .saturating_add(fec_n1.len())
        .saturating_add(fec_n2.len())
        .saturating_add(mac_extra);

    if total_len > MAX_SAFE_UDP_PAYLOAD {
        return Err(WireError::PacketExceedsMtu);
    }

    header.primary_len = primary.len() as u16;
    header.fec_n1_len = fec_n1.len() as u16;
    header.fec_n2_len = fec_n2.len() as u16;

    {
        let hdr_slot: &mut [u8; HEADER_LEN] = (&mut out_buf[..HEADER_LEN]).try_into().unwrap();
        header.encode_with_capability_ext(has_capability_ext, hdr_slot);
    }

    let mut cursor = HEADER_LEN;
    if !primary.is_empty() {
        out_buf[cursor..cursor + primary.len()].copy_from_slice(primary);
        cursor += primary.len();
    }
    if !fec_n1.is_empty() {
        out_buf[cursor..cursor + fec_n1.len()].copy_from_slice(fec_n1);
        cursor += fec_n1.len();
    }
    if !fec_n2.is_empty() {
        out_buf[cursor..cursor + fec_n2.len()].copy_from_slice(fec_n2);
        cursor += fec_n2.len();
    }

    if let Some(key) = session_key {
        let header_16: [u8; HEADER_AAD_LEN] = out_buf[..HEADER_AAD_LEN]
            .try_into()
            .expect("16-byte wire header prefix");
        let (salt, tag) =
            key.encrypt_audio_in_place(&header_16, &header, &mut out_buf[HEADER_LEN..cursor]);
        out_buf[cursor..cursor + NONCE_SALT_LEN].copy_from_slice(&salt);
        out_buf[cursor + NONCE_SALT_LEN..cursor + MAC_TAG_LEN].copy_from_slice(&tag);
        cursor += MAC_TAG_LEN;
    }

    Ok(cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypted_wire_roundtrip_and_tamper_rejection() {
        let key = SessionKey::from_pin("9942");
        let wrong_key = SessionKey::from_pin("1111");
        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];

        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: true,
            sequence: 77,
            tx_timestamp_us: 123_456,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        };

        let primary = [0xAAu8; 100];
        let fec1 = [0xBBu8; 320]; // > 255 B proves u16 FEC length works
        let fec2 = [0xCCu8; 280];
        let len =
            pack_datagram_with_key(hdr, &primary, &fec1, &fec2, Some(&key), &mut buf).unwrap();

        // Wrong key must fail authentication
        let mut copy_wrong = buf;
        assert_eq!(
            ParsedPacket::parse_and_decrypt(&mut copy_wrong[..len], Some(&wrong_key)).err(),
            Some(WireError::AuthenticationFailed)
        );

        // Correct key decrypts back to exact plaintext
        let parsed = ParsedPacket::parse_and_decrypt(&mut buf[..len], Some(&key)).unwrap();
        assert_eq!(parsed.primary_payload, &primary);
        assert_eq!(parsed.fec_n1_payload, &fec1);
        assert_eq!(parsed.fec_n2_payload, &fec2);
        assert_eq!(parsed.header.fec_n1_len, 320);
        assert_eq!(parsed.header.fec_n2_len, 280);
    }

    #[test]
    fn test_mtu_boundary_1380_pass_and_1381_reject() {
        let key = SessionKey::from_pin("4829");
        let hdr = WireHeader {
            mode: CodecMode::OpusRld,
            subframe_count: 2,
            encrypted: true,
            sequence: 10,
            tx_timestamp_us: 5000,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        assert_eq!(HEADER_LEN, 18);
        assert_eq!(MAX_ENCRYPTED_PAYLOAD_LEN, 1342);

        // Exact 1380 B encrypted datagram (18 + 642 + 350 + 350 + 20 = 1380) must pass.
        let primary = vec![0x11u8; 642];
        let fec1 = vec![0x22u8; 350];
        let fec2 = vec![0x33u8; 350];
        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len =
            pack_datagram_with_key(hdr, &primary, &fec1, &fec2, Some(&key), &mut buf).unwrap();
        assert_eq!(len, MAX_SAFE_UDP_PAYLOAD);
        let mut rx = buf;
        let parsed = ParsedPacket::parse_and_decrypt(&mut rx[..len], Some(&key)).unwrap();
        assert_eq!(parsed.primary_payload.len(), 642);
        assert_eq!(parsed.fec_n1_payload.len(), 350);
        assert_eq!(parsed.fec_n2_payload.len(), 350);

        // 1381 B encrypted datagram must be rejected on pack.
        let primary_over = vec![0x11u8; 643];
        assert_eq!(
            pack_datagram_with_key(hdr, &primary_over, &fec1, &fec2, Some(&key), &mut buf).err(),
            Some(WireError::PacketExceedsMtu)
        );

        // 1381 B slice must be rejected on decode.
        let mut over_buf = vec![0u8; MAX_SAFE_UDP_PAYLOAD + 1];
        over_buf[..MAX_SAFE_UDP_PAYLOAD].copy_from_slice(&buf);
        assert_eq!(
            WireHeader::decode(&over_buf).err(),
            Some(WireError::PacketExceedsMtu)
        );
    }

    #[test]
    fn test_mac_binds_header_fields_against_recomputed_crc_tampering() {
        let key = SessionKey::from_pin("4829");
        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: true,
            sequence: 31,
            tx_timestamp_us: 777_000,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 3,
            header_crc16: 0,
        };
        let primary = [0x5Au8; 64];
        let mut packed = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len = pack_datagram_with_key(hdr, &primary, &[], &[], Some(&key), &mut packed).unwrap();

        // The CRC is deliberately unkeyed, so an attacker can rewrite any
        // header byte and repair bytes 16..18. Fields that influence playback
        // must still be covered by the keyed MAC.
        for (offset, tampered) in [(14usize, 5u8), (15, 9)] {
            let mut copy = packed;
            copy[offset] = tampered;
            let crc = WireHeader::compute_crc16(copy[..HEADER_AAD_LEN].try_into().unwrap())
                .to_be_bytes();
            copy[16] = crc[0];
            copy[17] = crc[1];

            assert_eq!(
                ParsedPacket::parse_and_decrypt(&mut copy[..len], Some(&key)).err(),
                Some(WireError::AuthenticationFailed),
                "tampered header byte {} must fail authentication",
                offset
            );
        }
    }

    #[test]
    fn test_wire_header_rejects_invalid_subframe_count() {
        let mut buf = [0u8; HEADER_LEN];
        let mut hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 0,
            encrypted: false,
            sequence: 1,
            tx_timestamp_us: 0,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };

        hdr.encode(&mut buf);
        assert_eq!(
            WireHeader::decode(&buf).err(),
            Some(WireError::InvalidSubframeCount)
        );

        hdr.subframe_count = 5;
        hdr.encode(&mut buf);
        assert_eq!(
            WireHeader::decode(&buf).err(),
            Some(WireError::InvalidSubframeCount)
        );

        // Heartbeats carry no audio payload, so zero is valid for them.
        hdr.mode = CodecMode::SilenceHeartbeat;
        hdr.subframe_count = 0;
        hdr.encode(&mut buf);
        assert!(WireHeader::decode(&buf).is_ok());

        // Four bundled subframes are the maximum valid non-heartbeat packet.
        hdr.mode = CodecMode::StudioLosslessLpc;
        hdr.subframe_count = 4;
        hdr.encode(&mut buf);
        assert!(WireHeader::decode(&buf).is_ok());
    }

    #[test]
    fn test_opus_wire_mode_roundtrip() {
        let mut buf = [0u8; HEADER_LEN];
        let hdr = WireHeader {
            mode: CodecMode::OpusRld,
            subframe_count: 2,
            encrypted: false,
            sequence: 42,
            tx_timestamp_us: 9_000,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        hdr.encode(&mut buf);
        let decoded = WireHeader::decode(&buf).expect("Opus mode header must decode");
        assert_eq!(decoded.mode, CodecMode::OpusRld);
        assert_eq!(decoded.subframe_count, 2);
    }

    #[test]
    fn test_feedback_v3_roundtrip_and_hmac_tamper_rejection() {
        let key = SessionKey::from_pin("4829");
        let wrong_key = SessionKey::from_pin("0000");
        let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
        let packet = ClientFeedbackPacket {
            fec_rate_permille: 37,
            bluetooth_delay_ms: 142,
            hardware_delay_ms: 21,
            client_volume: 76,
            requested_mode: 20,
            feedback_seq: 1,
            true_loss_permille: 12,
            late_drop_permille: 5,
            jitter_p95_us: 4_850,
            owd_gradient_ms_x10: -35,
            echo_tx_timestamp_us: 0xDEAD_BEEF,
            auth_tag: [0u8; AEAD_TAG_LEN],
        };

        assert_eq!(CONTROL_FEEDBACK_LEN, 48);
        packet.encode_signed(Some(&key), &mut buf);
        let decoded =
            ClientFeedbackPacket::decode_verified(&buf, Some(&key)).expect("signed feedback");
        assert_eq!(decoded.fec_rate_permille, 37);
        assert_eq!(decoded.requested_mode, 20);
        assert_eq!(decoded.bluetooth_delay_ms, 142);
        assert_eq!(decoded.hardware_delay_ms, 21);
        assert_eq!(decoded.true_loss_permille, 12);
        assert_eq!(decoded.late_drop_permille, 5);
        assert_eq!(decoded.jitter_p95_us, 4_850);
        assert_eq!(decoded.owd_gradient_ms_x10, -35);
        assert_eq!(decoded.echo_tx_timestamp_us, 0xDEAD_BEEF);

        // Wrong key and unsigned packets must be rejected while a key is configured.
        assert!(ClientFeedbackPacket::decode_verified(&buf, Some(&wrong_key)).is_none());
        let unsigned = ClientFeedbackPacket {
            auth_tag: [0u8; AEAD_TAG_LEN],
            ..decoded
        };
        unsigned.encode(&mut buf);
        assert!(ClientFeedbackPacket::decode_verified(&buf, Some(&key)).is_none());

        // Flipping ANY single byte in the 48-byte signed feedback packet must fail verification.
        packet.encode_signed(Some(&key), &mut buf);
        for offset in 0..CONTROL_FEEDBACK_LEN {
            let mut tampered = buf;
            tampered[offset] ^= 0x01;
            assert!(
                ClientFeedbackPacket::decode_verified(&tampered, Some(&key)).is_none(),
                "tampered feedback byte {offset} must fail HMAC-SHA256 verification"
            );
        }

        // Without a key the control plane remains backward compatible.
        packet.encode_signed(None, &mut buf);
        assert_eq!(
            &buf[CONTROL_FEEDBACK_BODY_LEN..CONTROL_FEEDBACK_LEN],
            &[0u8; AEAD_TAG_LEN]
        );
        assert!(ClientFeedbackPacket::decode_verified(&buf, None).is_some());
    }

    #[test]
    fn test_unencrypted_host_rejects_signed_feedback_with_nonzero_tag() {
        let key = SessionKey::from_pin("4829");
        let packet = ClientFeedbackPacket {
            fec_rate_permille: 37,
            bluetooth_delay_ms: 142,
            hardware_delay_ms: 21,
            client_volume: 76,
            requested_mode: 20,
            feedback_seq: 1,
            ..Default::default()
        };
        let mut signed_buf = [0u8; CONTROL_FEEDBACK_LEN];
        packet.encode_signed(Some(&key), &mut signed_buf);
        assert_ne!(
            &signed_buf[CONTROL_FEEDBACK_BODY_LEN..CONTROL_FEEDBACK_LEN],
            &[0u8; AEAD_TAG_LEN]
        );
        assert!(
            ClientFeedbackPacket::decode_verified(&signed_buf, None).is_none(),
            "unencrypted host must reject PIN-encrypted feedback"
        );

        // A genuinely unencrypted client (zeroed tag) must still be admitted.
        let mut unsigned_buf = [0u8; CONTROL_FEEDBACK_LEN];
        packet.encode_signed(None, &mut unsigned_buf);
        assert_eq!(
            &unsigned_buf[CONTROL_FEEDBACK_BODY_LEN..CONTROL_FEEDBACK_LEN],
            &[0u8; AEAD_TAG_LEN]
        );
        assert!(ClientFeedbackPacket::decode_verified(&unsigned_buf, None).is_some());
    }

    #[test]
    fn test_tamper_any_byte_fails_authentication() {
        let key = SessionKey::from_pin("4829");
        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 2,
            encrypted: true,
            sequence: 0x1234,
            tx_timestamp_us: 0x0056_78AB,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 2,
            header_crc16: 0,
        };
        let primary = [0x5Au8; 96];
        let mut packed = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len = pack_datagram_with_key(hdr, &primary, &[], &[], Some(&key), &mut packed).unwrap();

        // Header AAD bytes 0..16: repair the unkeyed CRC so decode succeeds,
        // proving the AEAD tag (not the CRC) binds those fields.
        // 8..14 are the length fields: changing them alters framing and is
        // rejected structurally before the AEAD step (still a hard failure).
        for offset in [1usize, 2, 3, 4, 5, 6, 7, 14, 15] {
            let mut copy = packed;
            copy[offset] ^= 0x01;
            let crc = WireHeader::compute_crc16(copy[..HEADER_AAD_LEN].try_into().unwrap())
                .to_be_bytes();
            copy[16] = crc[0];
            copy[17] = crc[1];
            assert_eq!(
                ParsedPacket::parse_and_decrypt(&mut copy[..len], Some(&key)).err(),
                Some(WireError::AuthenticationFailed),
                "header byte {offset} must be AEAD-authenticated"
            );
        }
        for offset in [8usize, 9, 10, 11, 12, 13] {
            let mut copy = packed;
            copy[offset] ^= 0x01;
            let crc = WireHeader::compute_crc16(copy[..HEADER_AAD_LEN].try_into().unwrap())
                .to_be_bytes();
            copy[16] = crc[0];
            copy[17] = crc[1];
            assert!(
                ParsedPacket::parse_and_decrypt(&mut copy[..len], Some(&key)).is_err(),
                "tampered length byte {offset} must be rejected"
            );
        }
        // Salt, ciphertext and tag bits.
        let payload_start = HEADER_LEN + primary.len();
        for offset in [
            payload_start,
            payload_start + NONCE_SALT_LEN,
            payload_start + MAC_TAG_LEN - 1,
            HEADER_LEN,
        ] {
            let mut copy = packed;
            copy[offset] ^= 0x01;
            assert_eq!(
                ParsedPacket::parse_and_decrypt(&mut copy[..len], Some(&key)).err(),
                Some(WireError::AuthenticationFailed),
                "trailer/ciphertext byte {offset} must be AEAD-authenticated"
            );
        }
    }

    #[test]
    fn test_authenticated_feedback_replay_is_rejected() {
        assert!(feedback_is_replay(true, 5, 5));
        assert!(feedback_is_replay(true, 4, 5));
        assert!(!feedback_is_replay(true, 6, 5));
        assert!(!feedback_is_replay(false, 1, 5));
    }

    #[test]
    fn test_feedback_replay_window_in_order_and_duplicates() {
        let mut w = FeedbackReplayWindow::default();
        assert_eq!(w.max_seq, 0);
        assert_eq!(w.bitmap, 0);
        for seq in 1..=4 {
            assert!(w.check_and_accept(true, seq), "fresh seq {seq} must pass");
        }
        assert_eq!(w.max_seq, 4);
        for seq in [4, 3, 2, 1] {
            assert!(
                !w.check_and_accept(true, seq),
                "duplicate seq {seq} must fail"
            );
        }
        assert_eq!(w.max_seq, 4, "rejects must not move the window");
    }

    #[test]
    fn test_feedback_replay_window_reorder_within_63() {
        let mut w = FeedbackReplayWindow::default();
        assert!(w.check_and_accept(true, 100));
        assert!(w.check_and_accept(true, 37));
        for seq in (38..100).rev() {
            assert!(
                w.check_and_accept(true, seq),
                "reordered in-window seq {seq} must pass"
            );
        }
        for seq in [50, 37, 100] {
            assert!(!w.check_and_accept(true, seq), "seen seq {seq} must fail");
        }
        assert_eq!(w.max_seq, 100);
    }

    #[test]
    fn test_feedback_replay_window_rejects_older_than_63() {
        let mut w = FeedbackReplayWindow::default();
        assert!(w.check_and_accept(true, 100));
        assert!(!w.check_and_accept(true, 36));
        assert!(w.check_and_accept(true, 101));
        assert!(!w.check_and_accept(true, 100), "101's predecessor was seen");
    }

    #[test]
    fn test_feedback_replay_window_large_forward_jump_clears_bitmap() {
        let mut w = FeedbackReplayWindow::default();
        assert!(w.check_and_accept(true, 10));
        assert!(w.check_and_accept(true, 20));
        assert!(w.check_and_accept(true, 200));
        assert_eq!(w.max_seq, 200);
        assert_eq!(w.bitmap, 1);
        assert!(!w.check_and_accept(true, 10), "seq 10 is now >63 old");
        assert!(w.check_and_accept(true, 199), "within 63 of the new max");
    }

    #[test]
    fn test_feedback_replay_window_unauthenticated_bypasses_and_zero_rejected() {
        let mut w = FeedbackReplayWindow::default();
        for seq in [0, 42, 42, 7] {
            assert!(w.check_and_accept(false, seq), "unauth seq {seq} must pass");
        }
        assert_eq!(w.max_seq, 0, "unauthenticated packets must not move state");
        assert!(!w.check_and_accept(true, 0));
        assert_eq!(w.max_seq, 0);
        assert!(w.check_and_accept(true, 1));
        assert!(!w.check_and_accept(true, 0));
        assert_eq!(w.max_seq, 1);
    }

    #[test]
    fn test_v3_magic_rejects_and_detects_legacy_v2_peers() {
        assert_eq!(WIRE_MAGIC, 0xA5);
        assert_eq!(WIRE_MAGIC_V2, 0xA4);
        assert_eq!(CONTROL_FEEDBACK_MAGIC, b"ASULCTR3");
        assert_eq!(CONTROL_FEEDBACK_MAGIC_V2, b"ASULCTR2");

        // Construct a genuine legacy v2 header (16 B: 0xA4 + 13 B + 2 B CRC-16).
        let mut v2_pkt = [0u8; 32];
        v2_pkt[0] = WIRE_MAGIC_V2;
        v2_pkt[1] = 0x08; // mode=0, subframe_count=1
        let v2_crc = WireHeader::compute_crc16_slice(&v2_pkt[..14]).to_be_bytes();
        v2_pkt[14] = v2_crc[0];
        v2_pkt[15] = v2_crc[1];

        assert_eq!(
            WireHeader::decode(&v2_pkt).err(),
            Some(WireError::InvalidMagic)
        );
        assert!(is_legacy_v2_packet(&v2_pkt));

        // Corrupt v2 CRC must not trigger false-positive v2 banner.
        let mut bad_v2 = v2_pkt;
        bad_v2[15] ^= 0xFF;
        assert!(!is_legacy_v2_packet(&bad_v2));
        assert!(!is_legacy_v2_packet(&v2_pkt[..15]));

        // Genuine v3 packet is not legacy v2.
        let mut v3_hdr = [0u8; HEADER_LEN];
        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: false,
            sequence: 1,
            tx_timestamp_us: 0,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        hdr.encode(&mut v3_hdr);
        assert!(!is_legacy_v2_packet(&v3_hdr));

        // Legacy v2 feedback detection (`ASULCTR2`, 36 B).
        let mut v2_fb = [0u8; 36];
        v2_fb[0..8].copy_from_slice(CONTROL_FEEDBACK_MAGIC_V2);
        assert!(is_legacy_v2_feedback(&v2_fb));
        assert!(ClientFeedbackPacket::decode(&v2_fb).is_none());
        assert!(!is_legacy_v2_feedback(&v2_fb[..35]));

        let mut v3_fb = [0u8; CONTROL_FEEDBACK_LEN];
        ClientFeedbackPacket::default().encode(&mut v3_fb);
        assert!(!is_legacy_v2_feedback(&v3_fb));
    }

    #[test]
    fn test_crc16_lut_equivalence() {
        let bytes: [u8; HEADER_AAD_LEN] = [
            0xA5, 0x53, 0x01, 0x00, 0x2A, 0x00, 0x01, 0xE2, 0x40, 0x00, 0x78, 0x01, 0x00, 0x90,
            0x64, 0x01,
        ];
        // Bit-by-bit reference calculation
        let mut ref_crc: u16 = 0xFFFF;
        for &b in &bytes {
            ref_crc ^= (b as u16) << 8;
            for _ in 0..8 {
                if (ref_crc & 0x8000) != 0 {
                    ref_crc = (ref_crc << 1) ^ 0x1021;
                } else {
                    ref_crc <<= 1;
                }
            }
        }
        let lut_crc = WireHeader::compute_crc16(&bytes);
        assert_eq!(
            lut_crc, ref_crc,
            "Byte LUT CRC must match bitwise CRC-16-CCITT exactly"
        );

        // Verify Slice-by-8 and Slice-by-16 match bit-by-bit reference across
        // all lengths 0..=64 and deterministic pseudo-random payloads.
        let ref_slice = |data: &[u8]| -> u16 {
            let mut r: u16 = 0xFFFF;
            for &b in data {
                r ^= (b as u16) << 8;
                for _ in 0..8 {
                    if (r & 0x8000) != 0 {
                        r = (r << 1) ^ 0x1021;
                    } else {
                        r <<= 1;
                    }
                }
            }
            r
        };
        let mut state = 0x1234_5678u32;
        let mut buf = [0u8; 64];
        for len in 0..=64usize {
            for b in &mut buf[..len] {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = (state >> 24) as u8;
            }
            let expected = ref_slice(&buf[..len]);
            assert_eq!(
                WireHeader::compute_crc16_slice(&buf[..len]),
                expected,
                "compute_crc16_slice mismatch at len={len}"
            );
            if len == HEADER_AAD_LEN {
                let arr: &[u8; HEADER_AAD_LEN] = buf[..HEADER_AAD_LEN].try_into().unwrap();
                assert_eq!(WireHeader::compute_crc16(arr), expected);
            }
        }
    }


    #[test]
    fn bh_w3_bug2_reject_trailing_unauthenticated_bytes() {
        let key = SessionKey::from_pin("4829");
        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: true,
            sequence: 7,
            tx_timestamp_us: 12_345,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        };
        let primary = [0x42u8; 64];
        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len = pack_datagram_with_key(hdr, &primary, &[], &[], Some(&key), &mut buf)
            .expect("pack encrypted");
        let mut with_trailer = vec![0u8; len + 10];
        with_trailer[..len].copy_from_slice(&buf[..len]);
        with_trailer[len..].fill(0xAA);

        assert_eq!(
            WireHeader::decode(&with_trailer).err(),
            Some(WireError::PayloadLengthMismatch)
        );
        assert_eq!(
            ParsedPacket::parse_and_decrypt(&mut with_trailer, Some(&key)).err(),
            Some(WireError::PayloadLengthMismatch)
        );
        // Exact length still decrypts cleanly.
        assert!(ParsedPacket::parse_and_decrypt(&mut buf[..len], Some(&key)).is_ok());

        // Signed feedback packet with trailing unauthenticated bytes must be rejected.
        let fb = ClientFeedbackPacket {
            feedback_seq: 9,
            client_volume: 85,
            ..ClientFeedbackPacket::default()
        };
        let mut fb_exact = [0u8; CONTROL_FEEDBACK_LEN];
        fb.encode_signed(Some(&key), &mut fb_exact);
        let mut fb_oversized = [0xBBu8; CONTROL_FEEDBACK_LEN + 16];
        fb_oversized[..CONTROL_FEEDBACK_LEN].copy_from_slice(&fb_exact);

        assert!(ClientFeedbackPacket::decode(&fb_oversized).is_none());
        assert!(ClientFeedbackPacket::decode_verified(&fb_oversized, Some(&key)).is_none());
        assert!(ClientFeedbackPacket::decode_verified(&fb_exact, Some(&key)).is_some());
    }

    #[test]
    fn bh_w3_bug7_feedback_replay_window_u32_wraparound() {
        let mut rw = FeedbackReplayWindow::default();
        assert!(rw.check_and_accept(true, u32::MAX - 1));
        assert!(rw.check_and_accept(true, u32::MAX));
        assert!(!rw.check_and_accept(true, 0), "seq 0 must remain rejected");
        assert!(
            rw.check_and_accept(true, 1),
            "seq 1 must be accepted after u32::MAX wraparound"
        );
        assert!(rw.check_and_accept(true, 2));
        // Already-seen packets across the wrap boundary must be rejected.
        assert!(!rw.check_and_accept(true, u32::MAX));
        assert!(!rw.check_and_accept(true, 1));
        // Unseen out-of-order packet within window across wrap boundary is accepted once.
        assert!(rw.check_and_accept(true, u32::MAX - 2));
        assert!(!rw.check_and_accept(true, u32::MAX - 2));

        // Fresh window initialized directly at u32::MAX also wraps cleanly.
        let mut rw2 = FeedbackReplayWindow::default();
        assert!(rw2.check_and_accept(true, u32::MAX));
        assert!(rw2.check_and_accept(true, 1));
        assert!(!rw2.check_and_accept(true, u32::MAX));
    }


    #[test]
    fn test_stream_preset_contract_and_legacy_gaming_lock_compat() {
        use crate::lpc_lossless::QualityProfile;

        assert_eq!(REQUESTED_MODE_GAMING_LOCK_OFF, 40);
        assert_eq!(REQUESTED_MODE_GAMING_LOCK_ON, 41);
        assert_eq!(REQUESTED_MODE_PRESET_BALANCED, 42);
        assert_eq!(REQUESTED_MODE_PRESET_GAMING, 43);
        assert_eq!(REQUESTED_MODE_PRESET_AUDIOPHILE, 44);

        // Default and crate-root re-export
        assert_eq!(crate::StreamPreset::default(), StreamPreset::Balanced);
        assert_eq!(StreamPreset::Balanced.as_u8(), 0);
        assert_eq!(StreamPreset::Gaming.as_u8(), 1);
        assert_eq!(StreamPreset::Audiophile.as_u8(), 2);

        // from_u8 round-trip + fallback
        assert_eq!(StreamPreset::from_u8(0), StreamPreset::Balanced);
        assert_eq!(StreamPreset::from_u8(1), StreamPreset::Gaming);
        assert_eq!(StreamPreset::from_u8(2), StreamPreset::Audiophile);
        assert_eq!(StreamPreset::from_u8(3), StreamPreset::Balanced);
        assert_eq!(StreamPreset::from_u8(255), StreamPreset::Balanced);

        // Labels
        assert_eq!(StreamPreset::Balanced.label(), "Balanced");
        assert_eq!(StreamPreset::Gaming.label(), "Gaming");
        assert_eq!(StreamPreset::Audiophile.label(), "Audiophile");

        // Wire requested_mode round-trip
        for (preset, expected_mode, expected_qp, expected_lock) in [
            (
                StreamPreset::Balanced,
                REQUESTED_MODE_PRESET_BALANCED,
                QualityProfile::SmartAuto,
                false,
            ),
            (
                StreamPreset::Gaming,
                REQUESTED_MODE_PRESET_GAMING,
                QualityProfile::LowLatencyCompressed,
                true,
            ),
            (
                StreamPreset::Audiophile,
                REQUESTED_MODE_PRESET_AUDIOPHILE,
                QualityProfile::StudioLossless,
                false,
            ),
        ] {
            assert_eq!(preset.to_requested_mode(), expected_mode);
            assert_eq!(StreamPreset::from_requested_mode(expected_mode), Some(preset));
            assert_eq!(preset.default_quality_profile(), expected_qp);
            assert_eq!(preset.enables_gaming_lock(), expected_lock);
        }

        // Legacy 40/41 gaming lock and other requested_mode codes must not be misread as presets
        for non_preset in [
            0u8,
            1,
            2,
            3,
            4,
            5,
            10,
            20,
            30,
            REQUESTED_MODE_GAMING_LOCK_OFF,
            REQUESTED_MODE_GAMING_LOCK_ON,
            45,
            255,
        ] {
            assert_eq!(
                StreamPreset::from_requested_mode(non_preset),
                None,
                "mode {non_preset} must not map to StreamPreset"
            );
        }
    }

    #[test]
    fn bug_proto_03_feedback_is_replay_handles_u32_wraparound_and_zero() {
        // Reserved seq 0 must always be treated as replay when authenticated.
        assert!(feedback_is_replay(true, 0, 0));
        assert!(feedback_is_replay(true, 0, 1));
        assert!(!feedback_is_replay(false, 0, 0));

        // First authenticated packet (last_seq == 0) accepts any non-zero seq,
        // including high values near u32::MAX.
        assert!(!feedback_is_replay(true, 1, 0));
        assert!(!feedback_is_replay(true, u32::MAX, 0));

        // Wraparound from u32::MAX -> 1 must be accepted as fresh, not locked out.
        assert!(!feedback_is_replay(true, 1, u32::MAX));
        assert!(!feedback_is_replay(true, 5, u32::MAX - 2));

        // Pre-wrap values after wrapping to 1 must be rejected as replays.
        assert!(feedback_is_replay(true, u32::MAX, 1));
        assert!(feedback_is_replay(true, u32::MAX, u32::MAX));
    }

    #[test]
    #[ignore]
    fn bench_wire_header_encode_decode_ns() {
        use std::hint::black_box;
        use std::time::Instant;

        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: false,
            sequence: 1234,
            tx_timestamp_us: 987_654_321,
            primary_len: 320,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 7,
            header_crc16: 0,
        };
        let mut raw = [0u8; HEADER_LEN + 320];
        let mut hdr_buf = [0u8; HEADER_LEN];
        hdr.encode(&mut hdr_buf);
        raw[..HEADER_LEN].copy_from_slice(&hdr_buf);

        const TRIALS: usize = 21;
        const ITERS: usize = 50_000;

        let mut enc_samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for i in 0..ITERS {
                let mut h = hdr;
                h.sequence = i as u16;
                h.encode(black_box(&mut hdr_buf));
                black_box(&hdr_buf);
            }
            enc_samples.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
        }
        enc_samples.sort_by(|a, b| a.total_cmp(b));

        let mut dec_samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                let d = WireHeader::decode(black_box(&raw)).unwrap();
                black_box(d);
            }
            dec_samples.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
        }
        dec_samples.sort_by(|a, b| a.total_cmp(b));

        println!(
            "[BENCH C7] WireHeader::encode median = {:.2} ns/pkt | WireHeader::decode median = {:.2} ns/pkt",
            enc_samples[TRIALS / 2],
            dec_samples[TRIALS / 2],
        );
    }

    #[test]
    #[ignore]
    fn bench_wire_pack_parse_ns() {
        use std::hint::black_box;
        use std::time::Instant;

        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: false,
            sequence: 42,
            tx_timestamp_us: 123_456,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        };
        let primary = [0xABu8; 320];
        let mut out = [0u8; MAX_SAFE_UDP_PAYLOAD];

        const TRIALS: usize = 21;
        const ITERS: usize = 25_000;

        let mut pack_samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for i in 0..ITERS {
                let mut h = hdr;
                h.sequence = i as u16;
                let n = pack_datagram(h, black_box(&primary), &[], &[], black_box(&mut out)).unwrap();
                black_box(n);
            }
            pack_samples.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
        }
        pack_samples.sort_by(|a, b| a.total_cmp(b));

        let n = pack_datagram(hdr, &primary, &[], &[], &mut out).unwrap();
        let pkt = &out[..n];
        let mut parse_samples = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let start = Instant::now();
            for _ in 0..ITERS {
                let p = ParsedPacket::parse(black_box(pkt)).unwrap();
                black_box(p.primary_payload.len());
            }
            parse_samples.push(start.elapsed().as_nanos() as f64 / ITERS as f64);
        }
        parse_samples.sort_by(|a, b| a.total_cmp(b));

        println!(
            "[BENCH C7] pack_datagram median = {:.2} ns/pkt | ParsedPacket::parse median = {:.2} ns/pkt",
            pack_samples[TRIALS / 2],
            parse_samples[TRIALS / 2],
        );
    }

    #[test]
    fn test_wire_header_encode_decode_bit_exact_vectors() {
        let modes = [
            (CodecMode::StudioLosslessLpc, 1u8),
            (CodecMode::RawPcm16, 2u8),
            (CodecMode::CompressedLowDelay, 3u8),
            (CodecMode::SilenceHeartbeat, 0u8),
            (CodecMode::OpusRld, 4u8),
        ];
        for (idx, &(mode, sf_cnt)) in modes.iter().enumerate() {
            for &encrypted in &[false, true] {
                let hdr = WireHeader {
                    mode,
                    subframe_count: sf_cnt,
                    encrypted,
                    sequence: 0x1234u16.wrapping_add(idx as u16 * 0x1111),
                    tx_timestamp_us: 0xDEAD_BEEFu32.wrapping_add(idx as u32),
                    primary_len: if mode == CodecMode::SilenceHeartbeat { 0 } else { 128 + idx as u16 },
                    fec_n1_len: if idx % 2 == 0 { 0 } else { 32 },
                    fec_n2_len: if idx % 3 == 0 { 0 } else { 16 },
                    host_volume: (idx as u8 * 25).min(100),
                    stream_id: 0xA0 + idx as u8,
                    header_crc16: 0,
                };
                let mut encoded = [0u8; HEADER_LEN];
                hdr.encode(&mut encoded);

                // Bit-exact byte-by-byte verification of big-endian wire v3 layout
                let expected_flags = ((mode as u8) & 0x07)
                    | ((sf_cnt & 0x07) << 3)
                    | (if encrypted { 0x40 } else { 0 });
                assert_eq!(encoded[0], WIRE_MAGIC);
                assert_eq!(encoded[1], expected_flags);
                assert_eq!(&encoded[2..4], &hdr.sequence.to_be_bytes());
                assert_eq!(&encoded[4..8], &hdr.tx_timestamp_us.to_be_bytes());
                assert_eq!(&encoded[8..10], &hdr.primary_len.to_be_bytes());
                assert_eq!(&encoded[10..12], &hdr.fec_n1_len.to_be_bytes());
                assert_eq!(&encoded[12..14], &hdr.fec_n2_len.to_be_bytes());
                assert_eq!(encoded[14], hdr.host_volume);
                assert_eq!(encoded[15], hdr.stream_id);
                let lut_crc = WireHeader::compute_crc16_lut(encoded[..16].try_into().unwrap());
                assert_eq!(&encoded[16..18], &lut_crc.to_be_bytes());

                // Full datagram decode round-trip
                let total = HEADER_LEN
                    + hdr.primary_len as usize
                    + hdr.fec_n1_len as usize
                    + hdr.fec_n2_len as usize
                    + if encrypted { MAC_TAG_LEN } else { 0 };
                let mut pkt = vec![0x5Au8; total];
                pkt[..HEADER_LEN].copy_from_slice(&encoded);
                let decoded = WireHeader::decode(&pkt).expect("valid wire v3 packet");
                assert_eq!(decoded.mode, hdr.mode);
                assert_eq!(decoded.subframe_count, hdr.subframe_count);
                assert_eq!(decoded.encrypted, hdr.encrypted);
                assert_eq!(decoded.sequence, hdr.sequence);
                assert_eq!(decoded.tx_timestamp_us, hdr.tx_timestamp_us);
                assert_eq!(decoded.primary_len, hdr.primary_len);
                assert_eq!(decoded.fec_n1_len, hdr.fec_n1_len);
                assert_eq!(decoded.fec_n2_len, hdr.fec_n2_len);
                assert_eq!(decoded.host_volume, hdr.host_volume);
                assert_eq!(decoded.stream_id, hdr.stream_id);
                assert_eq!(decoded.header_crc16, lut_crc);
            }
        }
    }

    #[test]
    fn test_now_playing_packet_encrypted_confidentiality_and_auth() {
        let key = SessionKey::from_pin("847291");
        let wrong_key = SessionKey::from_pin("000000");
        let pkt = NowPlayingPacket {
            seq: 7,
            is_playing: true,
            title: "Midnight City — 音楽".to_string(),
            artist: "M83".to_string(),
        };

        let wire = pkt.encode_verified(Some(&key));
        assert_eq!(&wire[..8], NOW_PLAYING_MAGIC);
        assert!(
            !wire.windows(13).any(|w| w == b"Midnight City"),
            "plaintext track title must never appear on the wire when PIN-encrypted"
        );
        assert!(
            !wire.windows(3).any(|w| w == b"M83"),
            "plaintext artist must never appear on the wire when PIN-encrypted"
        );

        let decoded = NowPlayingPacket::decode_verified(&wire, Some(&key)).expect("decrypt");
        assert_eq!(decoded, pkt);

        assert!(NowPlayingPacket::decode_verified(&wire, Some(&wrong_key)).is_none());
        assert!(NowPlayingPacket::decode_verified(&wire, None).is_none());

        let mut tampered_aad = wire.clone();
        tampered_aad[11] ^= 0x01;
        assert!(NowPlayingPacket::decode_verified(&tampered_aad, Some(&key)).is_none());

        let mut tampered_ct = wire.clone();
        let mid = NOW_PLAYING_HEADER_LEN + 14;
        tampered_ct[mid] ^= 0xFF;
        assert!(NowPlayingPacket::decode_verified(&tampered_ct, Some(&key)).is_none());

        assert!(NowPlayingPacket::decode_verified(&wire[..wire.len() - 1], Some(&key)).is_none());

        let open_wire = pkt.encode_verified(None);
        assert_eq!(
            NowPlayingPacket::decode_verified(&open_wire, None).expect("open decode"),
            pkt
        );
        assert!(
            NowPlayingPacket::decode_verified(&open_wire, Some(&key)).is_none(),
            "client with PIN must reject unencrypted ASULMET1 downgrade"
        );

        let clear = NowPlayingPacket {
            seq: 8,
            is_playing: false,
            title: String::new(),
            artist: String::new(),
        };
        let clear_wire = clear.encode_verified(Some(&key));
        assert_eq!(
            NowPlayingPacket::decode_verified(&clear_wire, Some(&key)).expect("clear decode"),
            clear
        );

        let long_unicode = NowPlayingPacket {
            seq: 9,
            is_playing: true,
            title: "音".repeat(50),
            artist: "a|b\nc\0d".to_string(),
        };
        let long_wire = long_unicode.encode_verified(Some(&key));
        let long_dec = NowPlayingPacket::decode_verified(&long_wire, Some(&key)).expect("unicode");
        assert!(long_dec.title.len() <= NOW_PLAYING_MAX_FIELD_BYTES);
        assert_eq!(long_dec.artist, "a b c d");
    }

    #[test]
    fn test_host_state_packet_roundtrip_and_hmac_verification() {
        let pkt = HostStatePacket {
            stream_preset: StreamPreset::Gaming.as_u8(),
            quality_profile: QualityProfile::LowLatencyCompressed as u8,
            gaming_lock: true,
            state_seq: 7,
            auth_tag: [0u8; AEAD_TAG_LEN],
        };

        // Unencrypted round-trip
        let mut raw = [0u8; HOST_STATE_LEN];
        pkt.encode_signed(None, &mut raw);
        let decoded = HostStatePacket::decode_verified(&raw, None).expect("unencrypted decode");
        assert_eq!(decoded.stream_preset, StreamPreset::Gaming.as_u8());
        assert_eq!(decoded.quality_profile, QualityProfile::LowLatencyCompressed as u8);
        assert!(decoded.gaming_lock);
        assert_eq!(decoded.state_seq, 7);

        // Authenticated round-trip
        let key = SessionKey::from_pin("8492");
        let wrong_key = SessionKey::from_pin("1111");
        let mut signed = [0u8; HOST_STATE_LEN];
        pkt.encode_signed(Some(&key), &mut signed);
        let verified = HostStatePacket::decode_verified(&signed, Some(&key)).expect("verified");
        assert_eq!(verified.stream_preset, pkt.stream_preset);
        assert_eq!(verified.quality_profile, pkt.quality_profile);
        assert_eq!(verified.gaming_lock, pkt.gaming_lock);
        assert_eq!(verified.state_seq, pkt.state_seq);

        // Wrong key, missing key, or tampered payload must fail verification
        assert!(HostStatePacket::decode_verified(&signed, Some(&wrong_key)).is_none());
        assert!(HostStatePacket::decode_verified(&signed, None).is_none());
        let mut tampered = signed;
        tampered[8] = StreamPreset::Audiophile.as_u8();
        assert!(HostStatePacket::decode_verified(&tampered, Some(&key)).is_none());
        assert!(HostStatePacket::decode_verified(&signed[..HOST_STATE_LEN - 1], Some(&key)).is_none());
    }

    #[test]
    fn bug_proto_02_wire_header_capability_ext_bit_roundtrip_and_v3_compat() {
        assert_eq!(WIRE_FLAG_ENCRYPTED, 0x40);
        assert_eq!(WIRE_FLAG_CAPABILITY_EXT, 0x80);

        let key = SessionKey::from_pin("7419");
        let primary = [0x3Cu8; 120];
        let fec1 = [0x5Au8; 45];
        let fec2 = [0xA5u8; 30];

        for &encrypted in &[false, true] {
            for &cap_ext in &[false, true] {
                let hdr = WireHeader {
                    mode: CodecMode::OpusRld,
                    subframe_count: 3,
                    encrypted,
                    sequence: 0xBEEF,
                    tx_timestamp_us: 0x1234_5678,
                    primary_len: primary.len() as u16,
                    fec_n1_len: fec1.len() as u16,
                    fec_n2_len: fec2.len() as u16,
                    host_volume: 87,
                    stream_id: 19,
                    header_crc16: 0,
                };

                let mut raw_hdr = [0u8; HEADER_LEN];
                hdr.encode_with_capability_ext(cap_ext, &mut raw_hdr);
                assert_eq!(
                    (raw_hdr[1] & WIRE_FLAG_CAPABILITY_EXT) != 0,
                    cap_ext,
                    "bit 7 (0x80) must reflect cap_ext={cap_ext}"
                );
                assert_eq!(
                    (raw_hdr[1] & WIRE_FLAG_ENCRYPTED) != 0,
                    encrypted,
                    "bit 6 (0x40) must reflect encrypted={encrypted}"
                );
                assert_eq!(raw_hdr[1], hdr.flags_byte(cap_ext));

                let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                let active_key = encrypted.then_some(&key);
                let len = pack_datagram_with_capabilities(
                    hdr,
                    cap_ext,
                    &primary,
                    &fec1,
                    &fec2,
                    active_key,
                    &mut dgram,
                )
                .expect("pack_datagram_with_capabilities");

                // Header-level decode_with_capability_ext & has_capability_ext
                let (decoded_hdr, decoded_cap) =
                    WireHeader::decode_with_capability_ext(&dgram[..len])
                        .expect("decode_with_capability_ext");
                assert_eq!(decoded_cap, cap_ext);
                assert_eq!(
                    WireHeader::has_capability_ext(&dgram[..len]),
                    Ok(cap_ext)
                );
                assert_eq!(decoded_hdr.mode, CodecMode::OpusRld);
                assert_eq!(decoded_hdr.subframe_count, 3);
                assert_eq!(decoded_hdr.encrypted, encrypted);
                assert_eq!(decoded_hdr.sequence, 0xBEEF);
                assert_eq!(decoded_hdr.tx_timestamp_us, 0x1234_5678);
                assert_eq!(decoded_hdr.host_volume, 87);
                assert_eq!(decoded_hdr.stream_id, 19);

                // Backward compatibility: legacy v3 WireHeader::decode still succeeds
                let legacy_decoded =
                    WireHeader::decode(&dgram[..len]).expect("legacy v3 decode must accept 0x80");
                assert_eq!(legacy_decoded, decoded_hdr);

                // Full ParsedPacket round-trip
                let mut rx = dgram;
                let parsed = if encrypted {
                    ParsedPacket::parse_and_decrypt(&mut rx[..len], Some(&key))
                        .expect("decrypt with cap_ext")
                } else {
                    ParsedPacket::parse(&rx[..len]).expect("parse with cap_ext")
                };
                assert_eq!(parsed.has_capability_ext, cap_ext);
                assert_eq!(parsed.primary_payload, &primary);
                assert_eq!(parsed.fec_n1_payload, &fec1);
                assert_eq!(parsed.fec_n2_payload, &fec2);

                // AEAD must authenticate bit 7 (0x80) even if CRC-16 is repaired
                if encrypted {
                    let mut tampered = dgram;
                    tampered[1] ^= WIRE_FLAG_CAPABILITY_EXT;
                    let repaired_crc = WireHeader::compute_crc16(
                        tampered[..HEADER_AAD_LEN].try_into().unwrap(),
                    )
                    .to_be_bytes();
                    tampered[16] = repaired_crc[0];
                    tampered[17] = repaired_crc[1];
                    assert_eq!(
                        ParsedPacket::parse_and_decrypt(&mut tampered[..len], Some(&key)).err(),
                        Some(WireError::AuthenticationFailed),
                        "flipping capability bit 0x80 must fail AEAD auth"
                    );
                }
            }
        }

        // Legacy WireHeader::encode must always keep bit 7 cleared (0x00)
        let mut legacy_hdr_buf = [0u8; HEADER_LEN];
        let h = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 2,
            encrypted: false,
            sequence: 7,
            tx_timestamp_us: 99,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        };
        h.encode(&mut legacy_hdr_buf);
        assert_eq!(legacy_hdr_buf[1] & WIRE_FLAG_CAPABILITY_EXT, 0);
    }

    #[test]
    fn t01_capability_packet_roundtrip_auth_and_malformed_rejection() {
        assert_eq!(CONTROL_MAGIC_CAPABILITY, b"ASULCAP1");
        assert_eq!(CAPABILITY_PROTOCOL_VERSION, 1);
        assert_eq!(CAPABILITY_BODY_LEN, 16);
        assert_eq!(CAPABILITY_LEN, 48);
        assert_eq!(CAP_EXT_NEGOTIATION, 1 << 0);
        assert_eq!(CAP_ASULVID1, 1 << 1);
        assert_eq!(CAP_SPAKE2, 1 << 2);
        assert_eq!(CAP_GOLOMB_RICE_LPC, 1 << 3);
        assert_eq!(
            LOCAL_SUPPORTED_CAPS,
            CAP_EXT_NEGOTIATION | CAP_SUBFRAME_BUNDLE
        );

        // Capability negotiation truth table
        assert_eq!(negotiate_capabilities(0, 0), 0);
        assert_eq!(negotiate_capabilities(CAP_EXT_NEGOTIATION, 0), 0);
        assert_eq!(
            negotiate_capabilities(CAP_EXT_NEGOTIATION, CAP_EXT_NEGOTIATION | CAP_ASULVID1),
            CAP_EXT_NEGOTIATION
        );
        assert_eq!(
            negotiate_capabilities(
                CAP_EXT_NEGOTIATION | CAP_SPAKE2,
                CAP_ASULVID1 | CAP_SPAKE2 | CAP_GOLOMB_RICE_LPC
            ),
            CAP_SPAKE2
        );
        assert_eq!(CAP_CIPHER_AES128_GCM, 1 << 4);
        assert_eq!(
            negotiate_cipher_suite(0, 0),
            CipherSuite::ChaCha20Poly1305
        );
        assert_eq!(
            negotiate_cipher_suite(CAP_CIPHER_AES128_GCM, 0),
            CipherSuite::ChaCha20Poly1305
        );
        assert_eq!(
            negotiate_cipher_suite(0, CAP_CIPHER_AES128_GCM),
            CipherSuite::ChaCha20Poly1305
        );
        assert_eq!(
            negotiate_cipher_suite(CAP_EXT_NEGOTIATION, CAP_EXT_NEGOTIATION),
            CipherSuite::ChaCha20Poly1305
        );
        assert_eq!(
            negotiate_cipher_suite(
                CAP_EXT_NEGOTIATION | CAP_CIPHER_AES128_GCM,
                CAP_EXT_NEGOTIATION | CAP_CIPHER_AES128_GCM
            ),
            CipherSuite::Aes128Gcm
        );
        assert_eq!(CAP_SUBFRAME_BUNDLE, 1 << 5);
        assert_ne!(local_supported_caps() & CAP_SUBFRAME_BUNDLE, 0);
        assert!(!negotiate_subframe_bundle(0, 0));
        assert!(!negotiate_subframe_bundle(CAP_SUBFRAME_BUNDLE, 0));
        assert!(!negotiate_subframe_bundle(0, CAP_SUBFRAME_BUNDLE));
        assert!(!negotiate_subframe_bundle(
            CAP_EXT_NEGOTIATION,
            CAP_EXT_NEGOTIATION
        ));
        assert!(negotiate_subframe_bundle(
            CAP_EXT_NEGOTIATION | CAP_SUBFRAME_BUNDLE,
            CAP_EXT_NEGOTIATION | CAP_SUBFRAME_BUNDLE
        ));

        let key = SessionKey::from_pin("8421");
        let wrong_key = SessionKey::from_pin("0000");

        // Signed roundtrip across all 4 valid role combinations
        for &(is_host, is_ack) in &[(false, false), (true, false), (false, true), (true, true)] {
            let pkt = CapabilityPacket::new(
                is_host,
                is_ack,
                CAP_EXT_NEGOTIATION | CAP_ASULVID1 | CAP_GOLOMB_RICE_LPC,
            );
            let mut buf = [0u8; CAPABILITY_LEN];
            pkt.encode_signed(Some(&key), &mut buf);
            // Auto-generated salt must be non-zero
            assert_ne!(&buf[16..32], &[0u8; HANDSHAKE_SALT_LEN]);
            assert_eq!(&buf[10..12], &[0, 0]);

            let decoded = CapabilityPacket::decode_verified(&buf, Some(&key))
                .expect("valid signed ASULCAP1 must decode");
            assert_eq!(decoded.cap_version, CAPABILITY_PROTOCOL_VERSION);
            assert_eq!(decoded.is_host, is_host);
            assert_eq!(decoded.is_ack, is_ack);
            assert_eq!(
                decoded.cap_bits,
                CAP_EXT_NEGOTIATION | CAP_ASULVID1 | CAP_GOLOMB_RICE_LPC
            );
            assert_eq!(decoded.session_salt, buf[16..32]);

            // Wrong key must reject
            assert!(CapabilityPacket::decode_verified(&buf, Some(&wrong_key)).is_none());
            // Unencrypted verifier must reject non-zero MAC
            assert!(CapabilityPacket::decode_verified(&buf, None).is_none());
        }

        // Single-bit flip in ANY of the 48 bytes must fail verified decode
        let pkt = CapabilityPacket::new(false, false, LOCAL_SUPPORTED_CAPS);
        let mut signed = [0u8; CAPABILITY_LEN];
        pkt.encode_signed(Some(&key), &mut signed);
        for idx in 0..CAPABILITY_LEN {
            let mut tampered = signed;
            tampered[idx] ^= 0x01;
            assert!(
                CapabilityPacket::decode_verified(&tampered, Some(&key)).is_none(),
                "flipping byte {idx} of signed ASULCAP1 must fail verification"
            );
        }

        // Zero salt must be rejected even if MAC was computed over zero salt
        let zero_salt = SessionHandshakeSalt::from_bytes([0u8; HANDSHAKE_SALT_LEN]);
        let mut zero_salt_buf = signed;
        zero_salt_buf[16..32].copy_from_slice(&[0u8; HANDSHAKE_SALT_LEN]);
        let forged_tag = key.derive_handshake_mac(&zero_salt, &zero_salt_buf[..CAPABILITY_BODY_LEN]);
        zero_salt_buf[32..48].copy_from_slice(&forged_tag);
        assert!(CapabilityPacket::decode_verified(&zero_salt_buf, Some(&key)).is_none());

        // Unsigned roundtrip requires all-zero auth_tag
        let mut unsigned = [0u8; CAPABILITY_LEN];
        pkt.encode_signed(None, &mut unsigned);
        assert_eq!(&unsigned[32..48], &[0u8; AEAD_TAG_LEN]);
        let dec_unsigned = CapabilityPacket::decode_verified(&unsigned, None)
            .expect("unsigned ASULCAP1 must decode when no key is set");
        assert_eq!(dec_unsigned.cap_bits, LOCAL_SUPPORTED_CAPS);
        // Keyed receiver must reject unsigned packet
        assert!(CapabilityPacket::decode_verified(&unsigned, Some(&key)).is_none());

        // Malformed lengths
        assert!(CapabilityPacket::decode(&unsigned[..CAPABILITY_LEN - 1]).is_none());
        let mut too_long = [0u8; CAPABILITY_LEN + 1];
        too_long[..CAPABILITY_LEN].copy_from_slice(&unsigned);
        assert!(CapabilityPacket::decode(&too_long).is_none());

        // Bad magic
        let mut bad_magic = unsigned;
        bad_magic[7] = b'2';
        assert!(CapabilityPacket::decode(&bad_magic).is_none());

        // cap_version == 0
        let mut zero_ver = unsigned;
        zero_ver[8] = 0;
        assert!(CapabilityPacket::decode(&zero_ver).is_none());

        // Unknown role_flags bits (> 0x03)
        for bad_role in [0x04u8, 0x08, 0x80, 0xFF] {
            let mut bad = unsigned;
            bad[9] = bad_role;
            assert!(CapabilityPacket::decode(&bad).is_none());
        }

        // Non-zero reserved bytes
        let mut bad_res_lo = unsigned;
        bad_res_lo[10] = 1;
        assert!(CapabilityPacket::decode(&bad_res_lo).is_none());
        let mut bad_res_hi = unsigned;
        bad_res_hi[11] = 1;
        assert!(CapabilityPacket::decode(&bad_res_hi).is_none());

        // Non-zero auth_tag rejected when session_key is None
        let mut bad_tag_unsigned = unsigned;
        bad_tag_unsigned[47] = 1;
        assert!(CapabilityPacket::decode_verified(&bad_tag_unsigned, None).is_none());
    }

    #[test]
    fn feedback_replay_window_merge_watermark_preserves_overlapping_bits() {
        // Ahead window {20} merged with behind window {18, 15} in both directions
        // must preserve all three seen sequence numbers.
        let mut ahead = FeedbackReplayWindow::default();
        assert!(ahead.check_and_accept(true, 20));

        let mut behind = FeedbackReplayWindow::default();
        assert!(behind.check_and_accept(true, 18));
        assert!(behind.check_and_accept(true, 15));

        let mut a_into_b = behind;
        a_into_b.merge_watermark(ahead);
        assert!(!a_into_b.check_and_accept(true, 20), "seq 20 must be rejected after merge");
        assert!(!a_into_b.check_and_accept(true, 18), "seq 18 must be preserved after merge");
        assert!(!a_into_b.check_and_accept(true, 15), "seq 15 must be preserved after merge");
        assert!(a_into_b.check_and_accept(true, 19), "unseen seq 19 must still be accepted");

        let mut b_into_a = ahead;
        b_into_a.merge_watermark(behind);
        assert!(!b_into_a.check_and_accept(true, 20), "seq 20 must be rejected after reverse merge");
        assert!(!b_into_a.check_and_accept(true, 18), "seq 18 must be preserved after reverse merge");
        assert!(!b_into_a.check_and_accept(true, 15), "seq 15 must be preserved after reverse merge");
        assert!(b_into_a.check_and_accept(true, 19), "unseen seq 19 must still be accepted");
    }

    #[test]
    fn pack_datagram_with_capabilities_rejects_oversized_slices() {
        let mut out_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: false,
            sequence: 1,
            tx_timestamp_us: 0,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 1,
            header_crc16: 0,
        };
        let oversized = vec![0u8; MAX_SAFE_UDP_PAYLOAD];
        assert_eq!(
            pack_datagram_with_capabilities(hdr, false, &oversized, &[], &[], None, &mut out_buf),
            Err(WireError::PacketExceedsMtu)
        );
        let key = SessionKey::from_pin("4829");
        let max_plain = vec![0u8; MAX_SAFE_UDP_PAYLOAD - HEADER_LEN];
        assert_eq!(
            pack_datagram_with_capabilities(
                hdr,
                true,
                &max_plain,
                &[],
                &[],
                Some(&key),
                &mut out_buf
            ),
            Err(WireError::PacketExceedsMtu)
        );
        // Split across primary, fec_n1, and fec_n2 to exercise all saturating additions.
        assert_eq!(
            pack_datagram_with_capabilities(
                hdr,
                false,
                &max_plain,
                &[1u8],
                &[2u8],
                None,
                &mut out_buf
            ),
            Err(WireError::PacketExceedsMtu)
        );
    }
    #[test]
    fn test_mic_config_packet_signed_and_unsigned_roundtrip() {
        let key = SessionKey::from_pin("847291");
        let wrong_key = SessionKey::from_pin("111111");
        let pkt = MicConfigPacket {
            pickup_mode: 2,
            gate_threshold_db: -52,
            rnnoise_enabled: true,
            from_host: false,
            config_seq: 7,
            auth_tag: [0u8; AEAD_TAG_LEN],
        };
        let mut wire_bytes = [0u8; MIC_CONFIG_LEN];
        pkt.encode_signed(Some(&key), &mut wire_bytes);
        let decoded = MicConfigPacket::decode_verified(&wire_bytes, Some(&key))
            .expect("valid signed mic config");
        assert_eq!(decoded.pickup_mode, 2);
        assert_eq!(decoded.gate_threshold_db, -52);
        assert!(decoded.rnnoise_enabled);
        assert!(!decoded.from_host);
        assert_eq!(decoded.config_seq, 7);

        // Wrong key, missing key, or tampered byte must reject
        assert!(MicConfigPacket::decode_verified(&wire_bytes, Some(&wrong_key)).is_none());
        assert!(MicConfigPacket::decode_verified(&wire_bytes, None).is_none());
        let mut tampered = wire_bytes;
        tampered[8] = 3;
        assert!(MicConfigPacket::decode_verified(&tampered, Some(&key)).is_none());

        // Unsigned round-trip + threshold clamping
        let pkt_plain = MicConfigPacket {
            pickup_mode: 1,
            gate_threshold_db: -10, // clamped to -30
            rnnoise_enabled: false,
            from_host: true,
            config_seq: 1,
            auth_tag: [0u8; AEAD_TAG_LEN],
        };
        pkt_plain.encode_signed(None, &mut wire_bytes);
        let plain_dec = MicConfigPacket::decode_verified(&wire_bytes, None)
            .expect("valid unsigned mic config");
        assert_eq!(plain_dec.gate_threshold_db, crate::sync_and_eq::MIC_GATE_THRESHOLD_MAX_DB);
        assert!(plain_dec.from_host);
        assert!(MicConfigPacket::decode_verified(&wire_bytes, Some(&key)).is_none());
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn kani_feedback_seq_zero_rejected() {
        let mut w = FeedbackReplayWindow::default();
        assert!(w.is_empty());
        assert!(!w.check_and_accept(true, 0));
        assert!(w.is_empty());
    }

    #[kani::proof]
    fn kani_feedback_replay_rejected() {
        let mut w = FeedbackReplayWindow::default();
        let s1: u32 = kani::any();
        kani::assume(s1 != 0);
        assert!(w.check_and_accept(true, s1));
        assert!(!w.is_empty());
        assert!(!w.check_and_accept(true, s1));

        let delta: u32 = kani::any();
        kani::assume(delta >= 1 && delta < 64);
        let s2 = s1.wrapping_add(delta);
        kani::assume(s2 != 0);
        assert!(w.check_and_accept(true, s2));
        assert!(!w.check_and_accept(true, s1));
        assert!(!w.check_and_accept(true, s2));
    }

    #[kani::proof]
    fn kani_feedback_jump_resets_bitmap() {
        let mut w = FeedbackReplayWindow::default();
        let s1: u32 = kani::any();
        kani::assume(s1 != 0);
        assert!(w.check_and_accept(true, s1));

        let jump: u32 = kani::any();
        kani::assume(jump >= 64 && jump <= i32::MAX as u32);
        let s2 = s1.wrapping_add(jump);
        kani::assume(s2 != 0);
        assert!(w.check_and_accept(true, s2));
        assert!(!w.check_and_accept(true, s2));
        assert!(!w.check_and_accept(true, s1));
    }

    #[kani::proof]
    fn kani_feedback_merge_watermark() {
        let mut a = FeedbackReplayWindow::default();
        let mut b = FeedbackReplayWindow::default();
        let s1: u32 = kani::any();
        let off: u32 = kani::any();
        kani::assume(s1 != 0 && off >= 1 && off < 32);
        let s2 = s1.wrapping_add(off);
        kani::assume(s2 != 0);
        assert!(a.check_and_accept(true, s1));
        assert!(b.check_and_accept(true, s2));
        a.merge_watermark(b);
        assert!(!a.check_and_accept(true, s1));
        assert!(!a.check_and_accept(true, s2));
    }

    #[kani::proof]
    fn kani_dtx_silent_pre_dtx_guard_partition() {
        let max_seq: u16 = kani::any();
        let base_seq: u16 = kani::any();
        let is_pre_dtx = (base_seq.wrapping_sub(max_seq) as i16) < 0;
        let dist = base_seq.wrapping_sub(max_seq);
        if dist == 0 || dist <= 32767 {
            assert!(!is_pre_dtx);
        } else {
            assert!(is_pre_dtx);
        }
    }

    #[kani::proof]
    #[kani::stub(WireHeader::compute_crc16, WireHeader::compute_crc16_lut)]
    fn kani_wire_header_roundtrip() {
        let mode_raw: u8 = kani::any();
        let Some(mode) = CodecMode::from_u8(mode_raw) else {
            return;
        };
        let subframe_count: u8 = kani::any();
        kani::assume((1..=4).contains(&subframe_count));
        let primary_len: u16 = kani::any();
        let fec_n1_len: u16 = kani::any();
        let fec_n2_len: u16 = kani::any();
        let encrypted: bool = kani::any();
        kani::assume(
            (primary_len as usize) + (fec_n1_len as usize) + (fec_n2_len as usize) <= 16
        );
        let hdr = WireHeader {
            mode,
            subframe_count,
            encrypted,
            sequence: kani::any(),
            tx_timestamp_us: kani::any(),
            primary_len,
            fec_n1_len,
            fec_n2_len,
            host_volume: kani::any(),
            stream_id: kani::any(),
            header_crc16: 0,
        };
        let mut raw = [0u8; HEADER_LEN];
        hdr.encode(&mut raw);
        let total = HEADER_LEN
            + (primary_len as usize)
            + (fec_n1_len as usize)
            + (fec_n2_len as usize)
            + if encrypted { crate::crypto::AEAD_TAG_LEN } else { 0 };
        let mut pkt = [0u8; HEADER_LEN + 16 + crate::crypto::AEAD_TAG_LEN];
        pkt[..HEADER_LEN].copy_from_slice(&raw);
        let decoded = WireHeader::decode(&pkt[..total]).expect("valid encoded header must decode");
        assert_eq!(decoded.mode, hdr.mode);
        assert_eq!(decoded.subframe_count, hdr.subframe_count);
        assert_eq!(decoded.encrypted, hdr.encrypted);
        assert_eq!(decoded.sequence, hdr.sequence);
        assert_eq!(decoded.tx_timestamp_us, hdr.tx_timestamp_us);
        assert_eq!(decoded.primary_len, hdr.primary_len);
        assert_eq!(decoded.fec_n1_len, hdr.fec_n1_len);
        assert_eq!(decoded.fec_n2_len, hdr.fec_n2_len);
        assert_eq!(decoded.host_volume, hdr.host_volume);
        assert_eq!(decoded.stream_id, hdr.stream_id);
    }

    #[kani::proof]
    #[kani::stub(WireHeader::compute_crc16, WireHeader::compute_crc16_lut)]
    fn kani_parsed_packet_parse_arbitrary_bytes() {
        let buf: [u8; 40] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        if let Ok(pkt) = ParsedPacket::parse(&buf[..len]) {
            assert_eq!(pkt.primary_payload.len(), pkt.header.primary_len as usize);
            assert_eq!(pkt.fec_n1_payload.len(), pkt.header.fec_n1_len as usize);
            assert_eq!(pkt.fec_n2_payload.len(), pkt.header.fec_n2_len as usize);
        }
    }

    #[kani::proof]
    fn kani_client_feedback_roundtrip_bijection() {
        let pkt = ClientFeedbackPacket {
            fec_rate_permille: kani::any(),
            bluetooth_delay_ms: kani::any(),
            client_volume: kani::any(),
            requested_mode: kani::any(),
            hardware_delay_ms: kani::any(),
            feedback_seq: kani::any(),
            true_loss_permille: kani::any(),
            late_drop_permille: kani::any(),
            jitter_p95_us: kani::any(),
            owd_gradient_ms_x10: kani::any(),
            echo_tx_timestamp_us: kani::any(),
            auth_tag: kani::any(),
        };
        let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
        pkt.encode(&mut buf);
        let decoded = ClientFeedbackPacket::decode(&buf).expect("valid feedback must decode");
        assert_eq!(decoded, pkt);
    }

    #[kani::proof]
    fn kani_client_feedback_decode_arbitrary_bytes_no_panic() {
        let buf: [u8; 56] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let res = ClientFeedbackPacket::decode(&buf[..len]);
        if len != CONTROL_FEEDBACK_LEN {
            assert!(res.is_none());
        }
    }

    #[kani::proof]
    fn kani_host_state_roundtrip_bijection() {
        let pkt = HostStatePacket {
            stream_preset: kani::any(),
            quality_profile: kani::any(),
            gaming_lock: kani::any(),
            state_seq: kani::any(),
            auth_tag: kani::any(),
        };
        let mut buf = [0u8; HOST_STATE_LEN];
        pkt.encode(&mut buf);
        assert_eq!(buf[11], 0);
        let decoded = HostStatePacket::decode(&buf).expect("valid host state must decode");
        assert_eq!(decoded, pkt);
    }

    #[kani::proof]
    fn kani_host_state_decode_arbitrary_bytes_no_panic() {
        let buf: [u8; 40] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let res = HostStatePacket::decode(&buf[..len]);
        if len != HOST_STATE_LEN {
            assert!(res.is_none());
        }
    }

    #[kani::proof]
    #[kani::stub(WireHeader::compute_crc16, WireHeader::compute_crc16_lut)]
    fn kani_wire_header_capability_ext_and_heartbeat_roundtrip() {
        let mode_raw: u8 = kani::any();
        let Some(mode) = CodecMode::from_u8(mode_raw) else {
            return;
        };
        let subframe_count: u8 = kani::any();
        let cap_ext: bool = kani::any();
        let hdr = WireHeader {
            mode,
            subframe_count,
            encrypted: false,
            sequence: kani::any(),
            tx_timestamp_us: kani::any(),
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: kani::any(),
            stream_id: kani::any(),
            header_crc16: 0,
        };
        let mut raw = [0u8; HEADER_LEN];
        hdr.encode_with_capability_ext(cap_ext, &mut raw);
        let res = WireHeader::decode_with_capability_ext(&raw);
        let valid_sf = (subframe_count & 0x07) <= 4
            && (mode == CodecMode::SilenceHeartbeat || (subframe_count & 0x07) != 0);
        if valid_sf {
            let (decoded, decoded_cap) = res.expect("valid header must decode");
            assert_eq!(decoded_cap, cap_ext);
            assert_eq!(decoded.mode, mode);
            assert_eq!(decoded.subframe_count, subframe_count & 0x07);
        } else {
            assert_eq!(res.err(), Some(WireError::InvalidSubframeCount));
        }
    }

    #[kani::proof]
    fn kani_negotiate_cipher_suite_iff_both_set_aes_bit() {
        let host_caps: u32 = kani::any();
        let peer_caps: u32 = kani::any();
        let suite = negotiate_cipher_suite(host_caps, peer_caps);
        let both_have_aes = (host_caps & CAP_CIPHER_AES128_GCM) != 0
            && (peer_caps & CAP_CIPHER_AES128_GCM) != 0;
        if both_have_aes {
            assert_eq!(suite, CipherSuite::Aes128Gcm);
        } else {
            assert_eq!(suite, CipherSuite::ChaCha20Poly1305);
        }
        // Legacy peers advertising 0 always fall back to ChaCha20-Poly1305.
        assert_eq!(
            negotiate_cipher_suite(host_caps, 0),
            CipherSuite::ChaCha20Poly1305
        );
        assert_eq!(
            negotiate_cipher_suite(0, peer_caps),
            CipherSuite::ChaCha20Poly1305
        );
    }

    #[kani::proof]
    fn kani_fleet_cipher_intersection_downgrades_if_any_peer_lacks_bit() {
        let host_caps: u32 = kani::any();
        let peer1: u32 = kani::any();
        let peer2: u32 = kani::any();
        let peer3: u32 = kani::any();
        let all_peers = peer1 & peer2 & peer3;
        let suite = negotiate_cipher_suite(host_caps, all_peers);
        let all_support = (host_caps & CAP_CIPHER_AES128_GCM) != 0
            && (peer1 & CAP_CIPHER_AES128_GCM) != 0
            && (peer2 & CAP_CIPHER_AES128_GCM) != 0
            && (peer3 & CAP_CIPHER_AES128_GCM) != 0;
        if all_support {
            assert_eq!(suite, CipherSuite::Aes128Gcm);
        } else {
            assert_eq!(suite, CipherSuite::ChaCha20Poly1305);
        }
    }

    #[kani::proof]
    fn kani_negotiate_subframe_bundle_iff_both_set_bit() {
        let host_caps: u32 = kani::any();
        let peer_caps: u32 = kani::any();
        let enabled = negotiate_subframe_bundle(host_caps, peer_caps);
        let both_have_bit = (host_caps & CAP_SUBFRAME_BUNDLE) != 0
            && (peer_caps & CAP_SUBFRAME_BUNDLE) != 0;
        assert_eq!(enabled, both_have_bit);
        // Legacy peers advertising 0 always fall back to unbundled.
        assert!(!negotiate_subframe_bundle(host_caps, 0));
        assert!(!negotiate_subframe_bundle(0, peer_caps));
    }

}
