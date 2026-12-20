//! Dual-tier mixed-transport fanout classification and planning.

use std::net::SocketAddr;

use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::wire::CodecMode;

use crate::control_plane::{effective_client_loss_permille, ConnectedClient};

/// Maximum packet loss (1.0% = 10 permille) for a USB/wired peer to qualify for
/// the [`TxTransportTier::CleanWired`] lossless tier in mixed-transport
/// `SmartAuto` dual-tier fanout.
pub const DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE: u16 = 10;

/// Maximum p95 inter-arrival jitter (8 ms = 8,000 µs) for a USB/wired peer to
/// qualify for [`TxTransportTier::CleanWired`] lossless delivery.
pub const DUAL_TIER_CLEAN_MAX_JITTER_US: u16 = 8_000;

/// Transport tier classification for per-transport TX fanout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxTransportTier {
    /// Clean USB ADB loopback / USB tethering peer with low loss (< 1%) and low jitter.
    CleanWired,
    /// Wi-Fi, Bluetooth A2DP, or congested peer requiring adaptive compressed delivery.
    AdaptiveWireless,
}

/// Fanout execution plan for a single TX tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualTierFanoutPlan {
    /// Zero-overhead single-tier fast path: encode once and broadcast to all targets.
    SingleTier,
    /// Mixed-transport `SmartAuto` dual-tier fanout:
    /// - Wireless tier receives the primary adaptive compressed datagram at `tx_timestamp_us`.
    /// - Clean wired/USB tier receives a lossless (`StudioLosslessLpc`) datagram at
    ///   `tx_timestamp_us.wrapping_sub(clean_wired_timestamp_offset_us)` so encrypted
    ///   sessions never reuse `(key, nonce)` across different ciphertexts for the same `seq`.
    DualTier {
        wireless_codec: CodecMode,
        clean_wired_codec: CodecMode,
        clean_wired_timestamp_offset_us: u32,
    },
}

/// Classify an active peer into [`TxTransportTier::CleanWired`] or
/// [`TxTransportTier::AdaptiveWireless`].
#[inline]
pub fn classify_peer_transport_tier(client: &ConnectedClient) -> TxTransportTier {
    let effective_loss = effective_client_loss_permille(
        client.fec_rate_permille,
        client.true_loss_permille,
        client.late_drop_permille,
    );
    if client.is_usb
        && client.bluetooth_delay_ms == 0
        && effective_loss < DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE
        && client.jitter_p95_us < DUAL_TIER_CLEAN_MAX_JITTER_US
    {
        TxTransportTier::CleanWired
    } else {
        TxTransportTier::AdaptiveWireless
    }
}

/// Partition unmuted peers into `(clean_wired_out, adaptive_wireless_out)`
/// target lists, reusing caller-provided scratch buffers to avoid allocations
/// on the real-time TX path.
pub fn split_peers_by_transport_tier<'a>(
    clients: impl IntoIterator<Item = &'a ConnectedClient>,
    clean_wired_out: &mut Vec<SocketAddr>,
    adaptive_wireless_out: &mut Vec<SocketAddr>,
) {
    clean_wired_out.clear();
    adaptive_wireless_out.clear();
    for client in clients {
        if client.muted {
            continue;
        }
        match classify_peer_transport_tier(client) {
            TxTransportTier::CleanWired => clean_wired_out.push(client.addr),
            TxTransportTier::AdaptiveWireless => adaptive_wireless_out.push(client.addr),
        }
    }
}

/// Decide whether the current TX tick should use the zero-overhead single-tier
/// fast path or split into dual-tier per-transport fanout.
///
/// Dual-tier fanout activates ONLY when:
/// 1. `profile == QualityProfile::SmartAuto` (manual profiles stay single-tier),
/// 2. both `clean_wired_count > 0` and `adaptive_wireless_count > 0`, and
/// 3. the wireless/adaptive codec has stepped down to a compressed mode
///    (`CodecMode::OpusRld` or `CodecMode::CompressedLowDelay`).
#[inline]
pub const fn plan_dual_tier_fanout(
    profile: QualityProfile,
    wireless_codec: CodecMode,
    clean_wired_count: usize,
    adaptive_wireless_count: usize,
) -> DualTierFanoutPlan {
    if matches!(profile, QualityProfile::SmartAuto)
        && clean_wired_count > 0
        && adaptive_wireless_count > 0
        && matches!(
            wireless_codec,
            CodecMode::OpusRld | CodecMode::CompressedLowDelay
        )
    {
        DualTierFanoutPlan::DualTier {
            wireless_codec,
            clean_wired_codec: CodecMode::StudioLosslessLpc,
            clean_wired_timestamp_offset_us: 1,
        }
    } else {
        DualTierFanoutPlan::SingleTier
    }
}

/// Derive the secondary (`CleanWired`) tier's `tx_timestamp_us` from the
/// primary (`AdaptiveWireless`) tier's timestamp so encrypted dual-tier
/// datagrams emitted for the same `sequence` never reuse a ChaCha20-Poly1305
/// `(key, nonce)` pair.
#[inline]
pub const fn dual_tier_secondary_timestamp_us(
    primary_tx_timestamp_us: u32,
    offset_us: u32,
) -> u32 {
    primary_tx_timestamp_us.wrapping_sub(offset_us)
}

/// Return `true` when the secondary [`TxTransportTier::CleanWired`] lossless
/// fanout must split a bundled tick into individual 1-subframe datagrams.
///
/// Keeping `CleanWired` USB peers on 1-subframe lossless datagrams prevents
/// wireless bundling (`subframes_per_pkt = 2..4`) from inflating the USB
/// receiver's `last_pkt_subframe_count` and Gaming jitter-buffer target from
/// `4 sf (10 ms)` to `6–7 sf (15–17.5 ms)`, while also avoiding MTU
/// fragmentation. Each split datagram carries a unique `tx_timestamp_us`
/// offset via [`dual_tier_secondary_timestamp_us`].
#[inline]
pub const fn clean_wired_should_split_per_subframe(subframes_per_pkt: usize) -> bool {
    subframes_per_pkt > 1
}

