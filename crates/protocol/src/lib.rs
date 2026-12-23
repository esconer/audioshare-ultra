#![forbid(unsafe_op_in_unsafe_fn)]

pub mod bundle;
pub mod crypto;
pub mod diagnostics;
pub mod dsp;
pub mod latency;
pub mod lpc_lossless;
pub mod net_qos;
pub mod opus_codec;
pub mod sequencer;
pub mod sync_and_eq;
pub mod transport;
pub mod wire;

pub use net_qos::{apply_udp_dscp, DscpClass};
pub use sync_and_eq::{SonarCalibrationSession, SonarLagEstimate};
pub use transport::{MockPacketTransport, PacketTransport};
pub use wire::{
    negotiate_capabilities, CapabilityPacket, HostStatePacket, StreamPreset, CAPABILITY_BODY_LEN,
    CAPABILITY_LEN, CAPABILITY_PROTOCOL_VERSION, CAPABILITY_ROLE_ACK, CAPABILITY_ROLE_HOST,
    CAP_ASULVID1, CAP_EXT_NEGOTIATION, CAP_GOLOMB_RICE_LPC, CAP_SPAKE2, CONTROL_MAGIC_CAPABILITY,
    HOST_STATE_LEN, HOST_STATE_MAGIC, LOCAL_SUPPORTED_CAPS, NowPlayingPacket,
    NOW_PLAYING_HEADER_LEN, NOW_PLAYING_MAGIC,
};

/// Standard real-time operating sample rate (48,000 Hz)
pub const SAMPLE_RATE: u32 = 48_000;

/// Internal DSP & Sub-frame quantum: 2.5 ms at 48 kHz = 120 frames per channel
pub const SUBFRAME_FRAMES: usize = 120;

/// Stereo channel count
pub const CHANNELS: usize = 2;

/// Total interleaved stereo samples per 2.5 ms subframe (120 * 2 = 240 samples)
pub const SUBFRAME_STEREO_SAMPLES: usize = SUBFRAME_FRAMES * CHANNELS;

/// Maximum UDP payload size to strictly prevent IP fragmentation on any Wi-Fi/VLAN MTU (1500B)
pub const MAX_SAFE_UDP_PAYLOAD: usize = 1380;
