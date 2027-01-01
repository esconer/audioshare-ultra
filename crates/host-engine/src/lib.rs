#![allow(unexpected_cfgs)]
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicI16, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audioshare_protocol::bundle::{
    pack_bundle, BundleMode, MAX_BUNDLE_PAYLOAD, MAX_BUNDLE_SUBFRAMES,
};
use audioshare_protocol::crypto::{CipherSuite, SessionKey, RECOMMENDED_SALT_ROTATION_SECS};
use audioshare_protocol::dsp::BurstDecouplerRing;
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lossless_pcm24_subframe, encode_lossless_subframe,
    encode_vbr_subframe, QualityProfile, ADPCM_FEC_BYTES, MAX_LOSSLESS_PCM24_BYTES,
    MAX_LOSSLESS_SUBFRAME_BYTES, MAX_LPC_RED_BYTES,
};
use audioshare_protocol::opus_codec::{
    OpusRedHistory, OpusStreamEncoder, OPUS_FRAME_10MS_STEREO_SAMPLES,
};
pub use audioshare_protocol::opus_codec::OpusComplexity;
use audioshare_protocol::wire::{
    is_legacy_v2_feedback, is_legacy_v2_packet, local_supported_caps, negotiate_subframe_bundle,
    ClientFeedbackPacket, CodecMode, FeedbackReplayWindow, StreamPreset, WireHeader,
    CONTROL_FEEDBACK_MAGIC, CONTROL_MAGIC_CAPABILITY,
};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};
#[cfg(target_os = "windows")]
use cpal::traits::{DeviceTrait, HostTrait};

pub mod app_routing;
pub mod bt_optimization;
mod capture;
mod control_plane;
pub mod discovery_and_os;
mod dual_tier;
pub mod hal;
pub mod lipsync_sync;
pub mod media_metadata;
mod telemetry;
pub mod virtual_mic;
pub mod web_listener;

use discovery_and_os::HostVolumeMonitor;
pub use web_listener::WebListenerHub;

// Re-export public API from decomposed submodules so downstream crates compile unchanged.
#[cfg(not(target_os = "android"))]
pub use capture::{find_vbcable_output_device_name, HostCaptureStream};
pub use capture::vbcable_output_match_priority;
#[cfg(target_os = "windows")]
pub use capture::WasapiSilentKeepalive;
pub use control_plane::{
    should_broadcast_group_sync, stream_preset_for_quality_profile, ConnectedClient,
};
pub use dual_tier::{
    classify_peer_transport_tier, clean_wired_should_split_per_subframe,
    dual_tier_secondary_timestamp_us, plan_dual_tier_fanout, split_peers_by_transport_tier,
    DualTierFanoutPlan, TxTransportTier, DUAL_TIER_CLEAN_MAX_JITTER_US,
    DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE,
};
pub use telemetry::{
    classify_usb_transport, classify_usb_transport_from_flags, is_usb_subnet_ip,
    list_valid_host_interfaces, HostConfig, HostTelemetry, NetworkInterfaceInfo, UsbTransportKind,
};

impl ConnectedClient {
    /// Classifies this client's wired USB transport without changing
    /// [`ConnectedClient`]'s public struct layout.
    #[inline]
    pub fn usb_transport(&self) -> UsbTransportKind {
        classify_usb_transport(self.addr.ip())
    }
}

// Re-export crate-internal items for sibling modules, `sim_internals`, and unit tests.
#[allow(unused_imports)]
pub(crate) use capture::*;
#[allow(unused_imports)]
pub(crate) use control_plane::*;
#[allow(unused_imports)]
pub(crate) use telemetry::*;

pub const DEFAULT_PORT: u16 = 65530;
/// Minimum manual video lip-sync trim offset in milliseconds.
pub const MANUAL_LIPSYNC_TRIM_MIN_MS: i16 = -200;
/// Maximum manual video lip-sync trim offset in milliseconds.
pub const MANUAL_LIPSYNC_TRIM_MAX_MS: i16 = 400;

/// Pre-keyed ChaCha20-Poly1305 and AES-128-GCM session key pair created once at
/// key derivation / rotation so TX cipher switching has zero heap allocation
/// and zero key-schedule work on the real-time audio path.
pub(crate) struct SessionKeyPair {
    chacha: SessionKey,
    aes: SessionKey,
}

impl SessionKeyPair {
    #[inline]
    pub(crate) fn from_base(key: SessionKey) -> Self {
        let chacha = key.with_cipher_suite(CipherSuite::ChaCha20Poly1305);
        let aes = chacha.with_cipher_suite(CipherSuite::Aes128Gcm);
        Self { chacha, aes }
    }

    #[inline]
    pub(crate) fn for_suite(&self, suite: CipherSuite) -> &SessionKey {
        match suite {
            CipherSuite::ChaCha20Poly1305 => &self.chacha,
            CipherSuite::Aes128Gcm => &self.aes,
        }
    }

    #[inline]
    pub(crate) fn zeroize(&mut self) {
        self.chacha.zeroize();
        self.aes.zeroize();
    }
}

#[inline]
fn batch_cipher_suites(
    host_caps: u32,
    map: &HashMap<SocketAddr, ConnectedClient>,
    all_targets: &[SocketAddr],
    clean_wired_targets: &[SocketAddr],
    adaptive_wireless_targets: &[SocketAddr],
) -> (CipherSuite, CipherSuite, CipherSuite) {
    (
        effective_batch_cipher_suite(host_caps, map, all_targets),
        effective_batch_cipher_suite(host_caps, map, clean_wired_targets),
        effective_batch_cipher_suite(host_caps, map, adaptive_wireless_targets),
    )
}

/// Compute the effective subframe bundle depth (`1`, `2`, or `4`) for a target batch.
///
/// Mixed-fleet safe: returns `1` (unbundled legacy wire output) if `desired_depth <= 1`,
/// `targets` is empty, the host lacks `CAP_SUBFRAME_BUNDLE`, or **any** target in
/// `targets` is untracked or did not negotiate `CAP_SUBFRAME_BUNDLE` via `ASULCAP1`.
#[inline]
pub(crate) fn effective_batch_bundle_depth(
    desired_depth: u8,
    host_caps: u32,
    map: &HashMap<SocketAddr, ConnectedClient>,
    targets: &[SocketAddr],
) -> u8 {
    let clamped = BundleMode::clamp_u8(desired_depth).as_u8();
    if clamped <= 1 || targets.is_empty() {
        return 1;
    }
    let all_capable = targets.iter().all(|addr| {
        map.get(addr)
            .is_some_and(|c| negotiate_subframe_bundle(host_caps, c.negotiated_caps))
    });
    if all_capable {
        clamped
    } else {
        1
    }
}

/// Sentinel stored in `opus_complexity` before any explicit caller override.
/// `OpusComplexity::try_from_u8(0)` returns `None` (auto), while
/// `OpusComplexity::from_u8(0)` still reports `OpusComplexity::Balanced`.
const AUTO_OPUS_COMPLEXITY_RAW: u8 = 0;

/// Compute the context-aware target subframe bundle depth (`1`, `2`, or `4`).
///
/// - If the caller explicitly set `explicit_depth > 1`, honors it (clamped to `2 | 4`).
/// - Otherwise (`explicit_depth <= 1`, auto mode):
///   - `cinema_sync_active` (65 ms floor) -> `4` (10 ms quad bundle)
///   - `all_peers_bt_a2dp` (~150 ms floor) -> `2` (5 ms dual bundle)
///   - otherwise -> `1` (ultra-low-latency 2.5 ms unbundled)
///
/// Always pass the returned value through [`effective_batch_bundle_depth`] so legacy
/// peers without `CAP_SUBFRAME_BUNDLE` safely remain on unbundled depth `1`.
#[inline]
pub const fn recommended_context_bundle_depth(
    explicit_depth: u8,
    cinema_sync_active: bool,
    all_peers_bt_a2dp: bool,
) -> u8 {
    if explicit_depth > 1 {
        return BundleMode::clamp_u8(explicit_depth).as_u8();
    }
    if cinema_sync_active {
        4
    } else if all_peers_bt_a2dp {
        2
    } else {
        1
    }
}

/// Disable subframe bundling (`depth > 1` -> `1`) when observed client true
/// loss reaches or exceeds 4.5% (45‰). S1 simulations showed `depth = 4`
/// produces 20 ms bursts at 5% loss and up to 190 ms gaps at 10% burst loss,
/// whereas `depth = 1` keeps `>= 20 ms` bursts at 0.
pub const BUNDLE_LOSS_DISABLE_PERMILLE: u16 = 45;

/// Re-enable subframe bundling only once observed client true loss recovers
/// to 1.5% (15‰) or lower. Readings in `16..=44` hold the previous state to
/// prevent oscillation.
pub const BUNDLE_LOSS_REENABLE_PERMILLE: u16 = 15;

/// Pure hysteresis transition for loss-gated subframe bundling.
///
/// Returns `true` when bundling above `depth = 1` must be suppressed:
/// - `loss_permille >= BUNDLE_LOSS_DISABLE_PERMILLE` (45‰) -> `true`
/// - `loss_permille <= BUNDLE_LOSS_REENABLE_PERMILLE` (15‰) -> `false`
/// - `16..=44` -> holds `currently_tripped`
#[inline]
pub const fn bundle_loss_gate_step(currently_tripped: bool, loss_permille: u16) -> bool {
    if loss_permille >= BUNDLE_LOSS_DISABLE_PERMILLE {
        true
    } else if loss_permille <= BUNDLE_LOSS_REENABLE_PERMILLE {
        false
    } else {
        currently_tripped
    }
}

/// Apply the loss-gated bundling decision to a target bundle depth.
///
/// When `loss_gate_tripped` is `true`, always caps the returned depth to `1`
/// (overriding `explicit_depth > 1`, `cinema_sync_active`, and `bt_active`) so
/// harsh Wi-Fi loss cannot turn into 190 ms gaps.
#[inline]
pub const fn apply_bundle_loss_gate(target_depth: u8, loss_gate_tripped: bool) -> u8 {
    if loss_gate_tripped {
        1
    } else {
        target_depth
    }
}

/// Zero-alloc hysteresis gate tracking whether subframe bundling is suppressed
/// due to elevated client packet loss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BundleLossGate {
    tripped: bool,
}

impl BundleLossGate {
    #[inline]
    pub const fn new() -> Self {
        Self { tripped: false }
    }

    /// Advance the hysteresis state with the latest loss reading (in permille)
    /// and return `true` if bundling above `depth = 1` is currently suppressed.
    #[inline]
    pub fn update(&mut self, loss_permille: u16) -> bool {
        self.tripped = bundle_loss_gate_step(self.tripped, loss_permille);
        self.tripped
    }

    /// Whether bundling above `depth = 1` is currently suppressed.
    #[inline]
    pub const fn is_tripped(&self) -> bool {
        self.tripped
    }

    /// Reset the gate to the untripped (bundling allowed) state.
    #[inline]
    pub fn reset(&mut self) {
        self.tripped = false;
    }
}

/// Returns `true` when `targets` is non-empty and every tracked target reports
/// an active Bluetooth A2DP output delay (`bluetooth_delay_ms > 0`).
#[inline]
pub(crate) fn all_targets_bt_a2dp(
    map: &HashMap<SocketAddr, ConnectedClient>,
    targets: &[SocketAddr],
) -> bool {
    !targets.is_empty()
        && targets
            .iter()
            .all(|addr| map.get(addr).is_some_and(|c| c.bluetooth_delay_ms > 0))
}

/// Compute the context-aware Opus encoder complexity tier.
///
/// When no explicit override is set and `active_peer_count >= 3` (multi-peer
/// Party Mode), automatically steps down to [`OpusComplexity::LowPower`] to
/// reduce host CPU usage; otherwise returns [`OpusComplexity::Balanced`].
#[inline]
pub const fn recommended_context_opus_complexity(
    explicit_override: Option<OpusComplexity>,
    active_peer_count: usize,
) -> OpusComplexity {
    match explicit_override {
        Some(tier) => tier,
        None if active_peer_count >= 3 => OpusComplexity::LowPower,
        None => OpusComplexity::Balanced,
    }
}


/// Pack legacy `[u16 BE len][payload]` subframes into a `bundle.rs` (`0xB3`) payload
/// with zero heap allocation when `effective_depth > 1`.
///
/// Returns `(written_bytes, true)` when `out_bundle` holds a valid packed `0xB3` bundle,
/// or `(0, false)` when bundling is disabled (`effective_depth <= 1`) or packing fails
/// (caller should send the original unbundled `raw_primary_bundle` unchanged).
#[inline]
pub(crate) fn pack_primary_with_bundle_policy(
    raw_primary_bundle: &[u8],
    subframe_ranges: &[(usize, usize)],
    effective_depth: u8,
    out_bundle: &mut [u8],
) -> (usize, bool) {
    if effective_depth <= 1
        || subframe_ranges.is_empty()
        || subframe_ranges.len() > MAX_BUNDLE_SUBFRAMES
    {
        return (0, false);
    }
    let mut slices: [&[u8]; MAX_BUNDLE_SUBFRAMES] = [&[]; MAX_BUNDLE_SUBFRAMES];
    let count = subframe_ranges.len();
    for (i, &(start, end)) in subframe_ranges.iter().enumerate() {
        let payload_start = match start.checked_add(2) {
            Some(s) if s <= end && end <= raw_primary_bundle.len() => s,
            _ => return (0, false),
        };
        slices[i] = &raw_primary_bundle[payload_start..end];
    }
    match pack_bundle(&slices[..count], out_bundle) {
        Ok(n) => (n, true),
        Err(_) => (0, false),
    }
}

/// Select either the packed `0xB3` bundle payload or the original unbundled
/// payload, falling back to unbundled whenever adding the 2-byte bundle header
/// would push the full datagram past `MAX_SAFE_UDP_PAYLOAD`.
#[inline]
pub(crate) fn select_primary_bundle_payload<'a>(
    raw_primary_bundle: &'a [u8],
    subframe_ranges: &[(usize, usize)],
    effective_depth: u8,
    encrypted: bool,
    fec_bytes: usize,
    out_bundle: &'a mut [u8],
) -> &'a [u8] {
    let (n, packed) = pack_primary_with_bundle_policy(
        raw_primary_bundle,
        subframe_ranges,
        effective_depth,
        out_bundle,
    );
    if packed && datagram_fits(n, encrypted, fec_bytes) {
        &out_bundle[..n]
    } else {
        raw_primary_bundle
    }
}

/// Maximum plausible LAN/Wi-Fi RTT sample accepted from echoed `tx_timestamp_us`
/// (250 ms). Higher deltas come from stale echoes after DTX silence or stalls.
pub(crate) const MAX_PLAUSIBLE_CLIENT_RTT_US: u32 = 250_000;

/// Smooth per-client RTT (µs) with a 1/4 EMA, rejecting zero or implausibly
/// stale samples (> 250 ms) while subtracting half a packet interval of mean
/// client dwell time.
#[inline]
pub(crate) fn update_client_rtt_ema_us(
    prev_ema_us: u32,
    raw_rtt_us: u32,
    tx_packet_interval_us: u32,
) -> u32 {
    if raw_rtt_us == 0 || raw_rtt_us > MAX_PLAUSIBLE_CLIENT_RTT_US {
        return prev_ema_us;
    }
    let adjusted = raw_rtt_us.saturating_sub(tx_packet_interval_us / 2).max(1);
    if prev_ema_us == 0 {
        adjusted
    } else {
        ((u64::from(prev_ema_us) * 3 + u64::from(adjusted)) / 4) as u32
    }
}

/// Smooth host capture-ring backlog (µs) with a 1/16 EMA so OS capture-callback
/// sawtooth oscillations do not reset lip-sync hysteresis hold timers.
#[inline]
pub(crate) fn update_capture_buffer_ema_us(prev_ema_us: u32, sample_us: u32) -> u32 {
    if prev_ema_us == 0 {
        sample_us
    } else {
        ((u64::from(prev_ema_us) * 15 + u64::from(sample_us)) / 16) as u32
    }
}

/// Disable Winsock's legacy `SIO_UDP_CONNRESET` behavior on Windows so an
/// ICMP Port Unreachable from a momentarily restarting peer cannot make
/// `recv()`/`recv_from()` return `WSAECONNRESET` (10054).
pub(crate) fn disable_windows_udp_connreset(socket: &UdpSocket) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "ws2_32")]
        extern "system" {
            fn WSAIoctl(
                s: usize,
                dw_io_control_code: u32,
                lpv_in_buffer: *const core::ffi::c_void,
                cb_in_buffer: u32,
                lpv_out_buffer: *mut core::ffi::c_void,
                cb_out_buffer: u32,
                lpcb_bytes_returned: *mut u32,
                lp_overlapped: *mut core::ffi::c_void,
                lp_completion_routine: *mut core::ffi::c_void,
            ) -> i32;
        }
        const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
        let disable: u32 = 0;
        let mut bytes_returned: u32 = 0;
        WSAIoctl(
            socket.as_raw_socket() as usize,
            SIO_UDP_CONNRESET,
            &disable as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
            core::ptr::null_mut(),
            0,
            &mut bytes_returned,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = socket;
}

pub fn configure_realtime_udp_socket(socket: &UdpSocket) -> std::io::Result<()> {
    let sock_ref = socket2::SockRef::from(socket);
    // Best-effort DSCP / 802.11e WMM tagging (default CS5 = 0xA0 -> AC_VI with
    // full 802.11n/ax MCS & Block-ACK on 2.4 GHz; IP_TOS / IPV6_TCLASS).
    let _ = audioshare_protocol::net_qos::apply_udp_dscp(
        socket,
        audioshare_protocol::net_qos::DscpClass::default(),
    );
    // 1 MB send & receive buffers absorb 5+ Mbps 24-bit Master bursts and
    // 250-350 ms Wi-Fi driver TXOP/A-MPDU aggregation stalls without silent
    // non-blocking `send_to` drops or kernel RX queue overflows.
    let _ = sock_ref.set_send_buffer_size(1_048_576);
    let _ = sock_ref.set_recv_buffer_size(1_048_576);

    disable_windows_udp_connreset(socket);

    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        use std::os::fd::AsRawFd;
        let prio: libc::c_int = 5; // Maps to 802.11e AC_VI (Video/Audio High-Throughput Queue)
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PRIORITY,
            &prio as *const _ as *const libc::c_void,
            std::mem::size_of_val(&prio) as libc::socklen_t,
        );
        // Set DF (Don't Fragment) on IPv4 sockets so Path MTU violations
        // surface as EMSGSIZE rather than silent kernel IP fragmentation.
        if socket.local_addr().is_ok_and(|a| a.is_ipv4()) {
            let pmtu: libc::c_int = libc::IP_PMTUDISC_DO;
            let _ = libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MTU_DISCOVER,
                &pmtu as *const _ as *const libc::c_void,
                std::mem::size_of_val(&pmtu) as libc::socklen_t,
            );
        }
    }
    Ok(())
}

/// RAII wrapper around `promote_thread_realtime()` that pairs the Windows
/// `timeBeginPeriod(1)` with `timeEndPeriod(1)` and reverts the MMCSS
/// `"Pro Audio"` task registration via `AvRevertMmThreadCharacteristics` when
/// the audio thread exits.
pub struct RealtimeThreadGuard {
    #[cfg(target_os = "windows")]
    mmcss_handle: usize,
}

impl RealtimeThreadGuard {
    pub fn enter() -> Self {
        #[cfg(target_os = "windows")]
        let mmcss_handle = promote_thread_realtime_windows();
        #[cfg(not(target_os = "windows"))]
        promote_thread_realtime();
        Self {
            #[cfg(target_os = "windows")]
            mmcss_handle,
        }
    }
}

impl Drop for RealtimeThreadGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics;
            if self.mmcss_handle != 0 {
                AvRevertMmThreadCharacteristics(self.mmcss_handle as HANDLE);
            }
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(u_period: u32) -> u32;
            }
            timeEndPeriod(1);
        }
    }
}

#[cfg(target_os = "windows")]
fn promote_thread_realtime_windows() -> usize {
    unsafe {
        use windows_sys::Win32::System::Threading::{
            AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
            THREAD_PRIORITY_TIME_CRITICAL,
        };
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(u_period: u32) -> u32;
        }
        // Force 1.0ms kernel timer resolution on Windows (default is 15.625ms!)
        timeBeginPeriod(1);

        let mut task_idx = 0u32;
        let name: [u16; 10] = [
            b'P' as u16,
            b'r' as u16,
            b'o' as u16,
            b' ' as u16,
            b'A' as u16,
            b'u' as u16,
            b'd' as u16,
            b'i' as u16,
            b'o' as u16,
            0,
        ];
        let handle = AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut task_idx);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        handle as usize
    }
}

pub fn promote_thread_realtime() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        // Deliberately no process-wide `mlockall(MCL_CURRENT | MCL_FUTURE)`.
        // This function runs in the same process as the desktop GUI and GPU
        // driver, so MCL_FUTURE pins every later wgpu/egui allocation and can
        // fail with ENOMEM against the default RLIMIT_MEMLOCK. It also makes
        // every helper `fork()` (pactl/adb/playerctl) duplicate a much larger
        // set of locked VMAs. SCHED_FIFO + nice -19 + CPU affinity provide the
        // scheduling guarantees without those process-wide side effects.
        libc::setpriority(libc::PRIO_PROCESS, 0, -19);
        // Hard real-time SCHED_FIFO for the audio TX/RX loops. Requires
        // CAP_SYS_NICE/root; failure is non-fatal and falls back to nice -19.
        let param = libc::sched_param { sched_priority: 50 };
        let _ = libc::sched_setscheduler(0, libc::SCHED_FIFO, &param);

        // Pin the audio/network loop to the upper half of the CPU set on ARM
        // big.LITTLE SoCs (Android and ARM64 Linux), where high-numbered cores
        // are the performance cores. This prevents the real-time thread from
        // being scheduled onto a slow LITTLE core. We deliberately skip x86
        // desktops: on Intel hybrid CPUs the upper-numbered cores can be the
        // E-cores. Any failure (restricted cpuset, SELinux, etc.) is non-fatal.
        #[cfg(any(
            target_os = "android",
            all(target_os = "linux", target_arch = "aarch64")
        ))]
        {
            let num_cpus = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);
            if num_cpus >= 4 {
                let first_upper = num_cpus / 2;
                #[allow(clippy::unnecessary_cast)]
                let last = num_cpus.min(libc::CPU_SETSIZE as usize);
                if first_upper < last {
                    let mut cpuset: libc::cpu_set_t = core::mem::zeroed();
                    for cpu in first_upper..last {
                        libc::CPU_SET(cpu, &mut cpuset);
                    }
                    let _ = libc::sched_setaffinity(
                        0,
                        core::mem::size_of::<libc::cpu_set_t>(),
                        &cpuset,
                    );
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    unsafe {
        #[repr(C)]
        struct MachTimebaseInfo {
            numer: u32,
            denom: u32,
        }
        #[repr(C)]
        struct ThreadTimeConstraintPolicy {
            period: u32,
            computation: u32,
            constraint: u32,
            preemptible: i32, // boolean_t (c_int)
        }
        const THREAD_TIME_CONSTRAINT_POLICY: i32 = 2;
        const THREAD_TIME_CONSTRAINT_POLICY_COUNT: u32 =
            (core::mem::size_of::<ThreadTimeConstraintPolicy>() / core::mem::size_of::<i32>())
                as u32;
        extern "C" {
            static mach_task_self_: u32;
            fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
            fn mach_thread_self() -> u32;
            fn mach_port_deallocate(task: u32, name: u32) -> i32;
            fn thread_policy_set(
                thread: u32,
                flavor: i32,
                policy_info: *const ThreadTimeConstraintPolicy,
                count: u32,
            ) -> i32;
        }
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        if mach_timebase_info(&mut info) == 0 && info.numer > 0 && info.denom > 0 {
            let ns_to_ticks = |ns: u64| -> u32 {
                ((ns as u128 * info.denom as u128) / info.numer as u128)
                    .min(u32::MAX as u128) as u32
            };
            let policy = ThreadTimeConstraintPolicy {
                period: ns_to_ticks(2_500_000),      // 2.5 ms subframe cadence
                computation: ns_to_ticks(1_000_000), // 1.0 ms work budget
                constraint: ns_to_ticks(2_000_000),  // 2.0 ms deadline
                preemptible: 1,
            };
            let thread = mach_thread_self();
            let _ = thread_policy_set(
                thread,
                THREAD_TIME_CONSTRAINT_POLICY,
                &policy,
                THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            );
            let _ = mach_port_deallocate(mach_task_self_, thread);
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = promote_thread_realtime_windows();
    }
}


pub struct HostEngine {
    running: Arc<AtomicBool>,
    pub telemetry: Arc<HostTelemetry>,
    clients: Arc<Mutex<HashMap<SocketAddr, ConnectedClient>>>,
    /// Temporary per-IP kick cooldown so a kicked client's periodic 500 ms
    /// feedback packet does not immediately re-admit it unmuted.
    kicked_clients: Arc<Mutex<HashMap<IpAddr, Instant>>>,
    /// Bumped whenever `clients` is mutated from outside the TX loop (mute,
    /// kick, or PIN change) so `cached_targets` refreshes on the very next
    /// 2.5 ms tick instead of waiting up to 1 second for the periodic sweep.
    clients_version: Arc<AtomicU64>,
    session_key: Arc<Mutex<Option<SessionKey>>>,
    /// Bumped whenever `session_key` is swapped (or its nonce salt rotated).
    /// The real-time TX loop only re-locks the key mutex when this changes.
    key_version: Arc<AtomicU64>,
    /// Runtime Opus encoder complexity tier (`OpusComplexity::as_u8()`, or `0` for auto).
    /// Auto selects `LowPower` on 3+ active peers and `Balanced` otherwise.
    opus_complexity: Arc<AtomicU8>,
    /// Runtime subframe bundle depth (`1` = auto/unbundled, `2` = 5 ms, `4` = 10 ms).
    /// In auto mode (`1`), cinema sync promotes to `4` and all-BT-A2DP peers promote to `2`.
    /// Bundling only activates on the wire when every active target negotiated
    /// `CAP_SUBFRAME_BUNDLE` via `ASULCAP1`.
    bundle_depth: Arc<AtomicU8>,
    /// External media player cinema-sync mode flag (65 ms jitter-buffer floor).
    cinema_sync_active: Arc<AtomicBool>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    volume_monitor: Option<HostVolumeMonitor>,
    web_listener: Arc<WebListenerHub>,
}

impl HostEngine {
    pub fn start(config: HostConfig, initial_targets: Vec<SocketAddr>) -> Result<Self, String> {
        Self::start_with_pin(config, initial_targets, None)
    }

    /// Start the host engine with an optional pairing PIN already active before
    /// the UDP listener thread begins accepting handshakes/feedback.
    pub fn start_with_pin(
        config: HostConfig,
        initial_targets: Vec<SocketAddr>,
        pin: Option<&str>,
    ) -> Result<Self, String> {
        let initial_key = pin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(SessionKey::from_pin);
        // Pre-warm the USB interface prefix cache off the RT TX thread.
        UsbSubnetCache::global().refresh_sync();
        let running = Arc::new(AtomicBool::new(true));
        let telemetry = Arc::new(HostTelemetry {
            packets_sent: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            dtx_silent_mode: AtomicBool::new(false),
            enable_smart_dtx: AtomicBool::new(config.enable_smart_dtx),
            use_test_tone: AtomicBool::new(config.use_test_tone),
            configured_subframes_per_packet: AtomicU8::new(config.subframes_per_packet.clamp(1, 4)),
            active_codec_mode: AtomicU8::new(CodecMode::StudioLosslessLpc as u8),
            quality_profile: AtomicU8::new(QualityProfile::SmartAuto as u8),
            stream_preset: AtomicU8::new(StreamPreset::Balanced.as_u8()),
            host_gaming_lock: AtomicBool::new(false),
            prefer_opus: AtomicBool::new(true),
            client_gaming_lock: AtomicBool::new(false),
            any_wifi_client: AtomicBool::new(
                initial_targets.iter().any(|a| !is_usb_subnet_ip(a.ip())),
            ),
            all_clients_usb: AtomicBool::new(
                !initial_targets.is_empty()
                    && initial_targets.iter().all(|a| is_usb_subnet_ip(a.ip())),
            ),
            enable_group_sync: AtomicBool::new(false),
            manual_group_sync_trim_ms: AtomicU16::new(0),
            manual_lipsync_trim_ms: AtomicI16::new(0),
            non_bt_lipsync_engaged: AtomicBool::new(false),
            target_bitrate_kbps: AtomicU16::new(256),
            effective_bitrate_kbps: AtomicU16::new(256),
            host_volume: AtomicU8::new(discovery_and_os::UNITY_HOST_VOLUME),
            volume_mirror_enabled: AtomicBool::new(false),
            volume_mirror_resync_needed: AtomicBool::new(false),
            virtual_speaker_active: AtomicBool::new(false),
            capture_endpoint_missing: AtomicBool::new(false),
            os_output_muted: AtomicBool::new(false),
            host_mac_address: Mutex::new(discovery_and_os::detect_primary_mac_address()),
            now_playing: Mutex::new(None),
            now_playing_version: AtomicU64::new(0),
            host_vu_peak_pct: AtomicU8::new(0),
            active_clients_count: AtomicU8::new(initial_targets.len().min(u8::MAX as usize) as u8),
            max_client_bt_delay_ms: AtomicU16::new(0),
            max_client_downstream_delay_ms: AtomicU16::new(0),
            max_client_non_bt_downstream_delay_ms: AtomicU16::new(0),
            max_client_downstream_hyst_streak: AtomicI8::new(0),
            hotplug_rebinds: AtomicU16::new(0),
            trigger_sonar_ping: AtomicBool::new(false),
            sonar_tx_timestamp_us: AtomicU64::new(0),
            tx_subframes_per_packet: AtomicU8::new(config.subframes_per_packet.clamp(1, 4)),
            tx_packet_interval_us: AtomicU32::new(
                (config.subframes_per_packet.clamp(1, 4) as u32) * 2500,
            ),
            capture_buffer_us: AtomicU32::new(0),
            capture_buffer_ema_us: AtomicU32::new(0),
            max_client_rtt_us: AtomicU32::new(0),
            rejected_handshakes: AtomicU64::new(0),
            capture_cb_max_gap_ms: AtomicU16::new(0),
            capture_cb_gaps_over_20ms: AtomicU64::new(0),
            capture_ring_overflows: AtomicU64::new(0),
            tx_send_errors: AtomicU64::new(0),
            max_client_true_loss_permille: AtomicU16::new(0),
            max_client_late_drop_permille: AtomicU16::new(0),
            max_client_jitter_p95_us: AtomicU16::new(0),
            max_client_owd_gradient_ms_x10: AtomicI16::new(0),
            legacy_v2_mismatch_packets: AtomicU64::new(0),
            bt_10ms_gate_active: AtomicBool::new(false),
            dual_tier_fanout_packets: AtomicU64::new(0),
            dual_tier_fanout_active: AtomicBool::new(false),
            #[cfg(test)]
            opus_encoder_allocs: AtomicU64::new(0),
        });

        let mut client_map = HashMap::new();
        for addr in initial_targets {
            if !Self::can_admit_client(&client_map, addr) {
                continue;
            }
            let is_usb = is_usb_subnet_ip(addr.ip());
            client_map.insert(
                addr,
                ConnectedClient {
                    addr,
                    last_seen: Instant::now(),
                    is_usb,
                    muted: false,
                    fec_rate_permille: 0,
                    true_loss_permille: 0,
                    late_drop_permille: 0,
                    jitter_p95_us: 0,
                    owd_gradient_ms_x10: 0,
                    bluetooth_delay_ms: 0,
                    hardware_delay_ms: 0,
                    client_volume: 100,
                    gaming_lock: false,
                    feedback_window: FeedbackReplayWindow::default(),
                    consecutive_send_errors: 0,
                    negotiated_caps: 0,
                },
            );
        }
        // Seed the count from the admitted map, not the raw request list:
        // initial_targets may exceed MAX_CONNECTED_CLIENTS and the map dedups.
        telemetry.active_clients_count.store(
            client_map.len().min(u8::MAX as usize) as u8,
            Ordering::Relaxed,
        );
        let clients = Arc::new(Mutex::new(client_map));
        let kicked_clients = Arc::new(Mutex::new(HashMap::<IpAddr, Instant>::new()));
        let clients_version = Arc::new(AtomicU64::new(0));
        let session_key = Arc::new(Mutex::new(initial_key));
        let key_version = Arc::new(AtomicU64::new(0));
        let opus_complexity = Arc::new(AtomicU8::new(AUTO_OPUS_COMPLEXITY_RAW));
        let bundle_depth = Arc::new(AtomicU8::new(BundleMode::Single.as_u8()));
        let cinema_sync_active = Arc::new(AtomicBool::new(false));

        // Poll the OS master sink volume/mute state on a dedicated, non-RT
        // thread so physical PC keyboard Vol+/Vol-/Mute keys propagate to the
        // phone without ever blocking the real-time TX loop on `pactl`.
        let volume_monitor = Some(HostVolumeMonitor::start(Arc::clone(&telemetry)));

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], config.bind_port));
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("Failed to bind UDP port {}: {}", config.bind_port, e))?;
        configure_realtime_udp_socket(&socket)
            .map_err(|e| format!("Failed to set real-time socket options: {}", e))?;
        // Tighten the host TX socket's kernel send buffer to 128 KB (keeping
        // 1 MB SO_RCVBUF on receivers) to prevent multi-second kernel queueing
        // on stalled Wi-Fi links.
        let _ = socket2::SockRef::from(&socket).set_send_buffer_size(131_072);
        let _ = socket.set_nonblocking(true);

        let ring = Arc::new(BurstDecouplerRing::new());
        let last_capture_heartbeat_ms = Arc::new(AtomicU64::new(0));

        let running_clone = Arc::clone(&running);
        let telemetry_clone = Arc::clone(&telemetry);
        let clients_clone = Arc::clone(&clients);
        let kicked_clients_clone = Arc::clone(&kicked_clients);
        let clients_version_clone = Arc::clone(&clients_version);
        let key_clone = Arc::clone(&session_key);
        let key_version_clone = Arc::clone(&key_version);
        let opus_complexity_clone = Arc::clone(&opus_complexity);
        let bundle_depth_clone = Arc::clone(&bundle_depth);
        let cinema_sync_active_clone = Arc::clone(&cinema_sync_active);
        let web_listener = Arc::new(WebListenerHub::new());
        let web_listener_clone = Arc::clone(&web_listener);

        let worker_handle = std::thread::Builder::new()
            .name("as-ultra-host-tx".into())
            .spawn(move || {
                let _rt_guard = RealtimeThreadGuard::enter();

                Self::realtime_tx_loop(
                    socket,
                    config,
                    ring,
                    last_capture_heartbeat_ms,
                    running_clone,
                    telemetry_clone,
                    clients_clone,
                    kicked_clients_clone,
                    clients_version_clone,
                    key_clone,
                    key_version_clone,
                    opus_complexity_clone,
                    bundle_depth_clone,
                    cinema_sync_active_clone,
                    web_listener_clone,
                );
            })
            .map_err(|e| format!("Failed to spawn real-time TX thread: {}", e))?;

        audioshare_protocol::diagnostics::info(
            "host",
            format!(
                "start: port={} subframes={} test_tone={} smart_dtx={} clients={}",
                config.bind_port,
                config.subframes_per_packet,
                config.use_test_tone,
                config.enable_smart_dtx,
                telemetry.active_clients_count.load(Ordering::Relaxed),
            ),
        );

        Ok(Self {
            running,
            telemetry,
            clients,
            kicked_clients,
            clients_version,
            session_key,
            key_version,
            opus_complexity,
            bundle_depth,
            cinema_sync_active,
            worker_handle: Some(worker_handle),
            volume_monitor,
            web_listener,
        })
    }

    pub fn set_encryption_pin(&self, pin: Option<&str>) {
        let key = pin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(SessionKey::from_pin);
        self.set_session_key(key);
    }

    /// Replace the session key directly (e.g. one derived from a QR token)
    /// and publish a new version so the real-time TX loop refreshes its local
    /// cache instead of locking the key mutex on every packet.
    pub fn set_session_key(&self, key: Option<SessionKey>) {
        let mut guard = self.session_key.lock().unwrap_or_else(|e| e.into_inner());
        let has_key = key.is_some();
        let changed = *guard != key;
        if changed {
            if let Some(ref mut old) = *guard {
                old.zeroize();
            }
        }
        *guard = key;
        drop(guard);
        self.key_version.fetch_add(1, Ordering::AcqRel);
        self.telemetry.rejected_handshakes.store(0, Ordering::Relaxed);
        if changed {
            // Reset per-client replay windows so a legitimate client reconnecting
            // with the updated PIN from the same socket at `feedback_seq = 1`
            // is accepted immediately instead of rejected as a replay until idle
            // expiry; when enabling/changing encryption, also clear stale
            // previously-unauthenticated peers so they must re-authenticate.
            let mut map = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            if has_key {
                map.clear();
                self.telemetry
                    .active_clients_count
                    .store(0, Ordering::Relaxed);
                Self::refresh_client_delay_telemetry(&map, &self.telemetry);
                Self::refresh_gaming_lock_telemetry(&map, &self.telemetry);
            } else {
                for client in map.values_mut() {
                    client.feedback_window = FeedbackReplayWindow::default();
                }
            }
            drop(map);
            self.clients_version.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn connected_clients(&self) -> Vec<ConnectedClient> {
        let mut list: Vec<ConnectedClient> = self
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        // Deterministic ordering so GUI client rows never jump under the cursor
        // when HashMap rehashes on join/leave.
        list.sort_by_key(|c| c.addr);
        list
    }

    /// Count a rejected handshake and log only the first one and every 50th
    /// after that. A bad-PIN flood or a legacy-client scan must not evict the
    /// useful entries from the 128-line diagnostics ring.
    fn note_rejected_handshake(telemetry: &HostTelemetry, reason: &str) {
        let count = telemetry.rejected_handshakes.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 || count.is_multiple_of(50) {
            audioshare_protocol::diagnostics::warn(
                "host-handshake",
                format!("rejected handshake #{count}: {reason}"),
            );
        }
    }

    /// A socket address already in the map is an existing client whose
    /// telemetry may be updated; a genuinely new address is only admitted
    /// while the hard cap has room. Never evict an active peer for a newcomer.
    fn can_admit_client(map: &HashMap<SocketAddr, ConnectedClient>, addr: SocketAddr) -> bool {
        map.contains_key(&addr) || map.len() < MAX_CONNECTED_CLIENTS
    }

    /// Recompute both delay maxima from the live client map.
    ///
    /// `max_client_bt_delay_ms` drives the Bluetooth banner / video lip-sync,
    /// while `max_client_downstream_delay_ms` drives multi-device acoustic
    /// alignment. Keeping them separate prevents a measured DAC latency (or a
    /// stale disconnected client) from being mistaken for Bluetooth. Muted
    /// clients are excluded because they receive no audio and therefore
    /// cannot contribute to either delay.
    /// Drop older sockets from the same non-loopback IP when a client
    /// reconnects with a new source port. Without this, the stale entry keeps
    /// receiving audio for the 10-second sweep window and makes
    /// `cached_targets.len() >= 2` enable group sync for a single phone.
    ///
    /// Loopback is exempt so local multi-client tests can share 127.0.0.1.
    fn evict_same_ip_stale_ports(
        map: &mut HashMap<SocketAddr, ConnectedClient>,
        src_addr: SocketAddr,
    ) -> Vec<SocketAddr> {
        if src_addr.ip().is_loopback() {
            return Vec::new();
        }
        let mut evicted = Vec::new();
        map.retain(|addr, _| {
            let keep = addr.ip() != src_addr.ip() || addr.port() == src_addr.port();
            if !keep {
                evicted.push(*addr);
            }
            keep
        });
        evicted
    }

    /// Count of legacy protocol v2 (`0xA4` / `ASULCTR2`) packets detected by
    /// this host so Desktop GUI can render a v2/v3 version-mismatch banner.
    pub fn legacy_v2_mismatch_count(&self) -> u64 {
        self.telemetry
            .legacy_v2_mismatch_packets
            .load(Ordering::Relaxed)
    }

    /// True once at least one legacy protocol v2 (`0xA4` / `ASULCTR2`) peer
    /// packet has been detected.
    pub fn has_legacy_v2_mismatch(&self) -> bool {
        self.legacy_v2_mismatch_count() > 0
    }

    /// Clear the legacy protocol v2 mismatch counter (e.g. after user dismisses
    /// or updates the peer).
    pub fn clear_legacy_v2_mismatch(&self) {
        self.telemetry
            .legacy_v2_mismatch_packets
            .store(0, Ordering::Relaxed);
    }

    fn refresh_client_delay_telemetry(
        map: &HashMap<SocketAddr, ConnectedClient>,
        telemetry: &HostTelemetry,
    ) {
        let now = Instant::now();
        let mut max_bt = 0u16;
        let mut max_downstream = 0u16;
        let mut max_non_bt_downstream = 0u16;
        let mut max_true_loss = 0u16;
        let mut max_late_drop = 0u16;
        let mut max_jitter_p95 = 0u16;
        let mut max_owd_grad = i16::MIN;
        let mut any_fresh = false;
        for c in map.values() {
            if c.muted {
                continue;
            }
            max_bt = max_bt.max(c.bluetooth_delay_ms);
            max_downstream = max_downstream.max(c.bluetooth_delay_ms.max(c.hardware_delay_ms));
            max_non_bt_downstream =
                max_non_bt_downstream.max(c.hardware_delay_ms.saturating_sub(c.bluetooth_delay_ms));
            if now.saturating_duration_since(c.last_seen) < Duration::from_secs(3) {
                any_fresh = true;
                max_true_loss = max_true_loss.max(c.true_loss_permille);
                max_late_drop = max_late_drop.max(c.late_drop_permille);
                max_jitter_p95 = max_jitter_p95.max(c.jitter_p95_us);
                max_owd_grad = max_owd_grad.max(c.owd_gradient_ms_x10);
            }
        }
        telemetry
            .max_client_bt_delay_ms
            .store(max_bt, Ordering::Relaxed);
        telemetry.update_max_client_downstream_delay_ms(max_downstream);
        telemetry
            .max_client_non_bt_downstream_delay_ms
            .store(max_non_bt_downstream, Ordering::Relaxed);
        telemetry
            .max_client_true_loss_permille
            .store(max_true_loss, Ordering::Relaxed);
        telemetry
            .max_client_late_drop_permille
            .store(max_late_drop, Ordering::Relaxed);
        telemetry
            .max_client_jitter_p95_us
            .store(max_jitter_p95, Ordering::Relaxed);
        telemetry.max_client_owd_gradient_ms_x10.store(
            if any_fresh { max_owd_grad } else { 0 },
            Ordering::Relaxed,
        );
    }

    /// Recompute the session-wide 5 ms hard-lock flag. At least one unmuted
    /// gaming client tightens packetization; when that client mutes, leaves,
    /// or disables the lock, the session returns to the configured framing.
    fn refresh_gaming_lock_telemetry(
        map: &HashMap<SocketAddr, ConnectedClient>,
        telemetry: &HostTelemetry,
    ) {
        let mut any_unmuted = false;
        let mut any_gaming_lock = false;
        let mut any_wifi = false;
        let mut all_usb = true;
        for c in map.values() {
            if c.muted {
                continue;
            }
            any_unmuted = true;
            if c.gaming_lock {
                any_gaming_lock = true;
            }
            if !c.is_usb {
                any_wifi = true;
                all_usb = false;
            }
        }
        telemetry
            .client_gaming_lock
            .store(any_gaming_lock, Ordering::Relaxed);
        telemetry.any_wifi_client.store(any_wifi, Ordering::Relaxed);
        // Reuse the same unmuted-client predicate the TX loop caches in
        // `cached_all_usb`: an empty map or any Wi-Fi client disables the
        // low-latency USB fast path.
        telemetry
            .all_clients_usb
            .store(any_unmuted && all_usb, Ordering::Relaxed);
    }

    /// Pure computation behind [`Self::refresh_gaming_lock_telemetry`].
    /// Muted clients receive no audio, so they cannot request framing.
    #[cfg(test)]
    fn any_client_gaming_lock(map: &HashMap<SocketAddr, ConnectedClient>) -> bool {
        map.values().any(|c| !c.muted && c.gaming_lock)
    }

    /// Refresh an existing client's liveness timestamp on `HELLO`. If the peer
    /// has been silent for >= 3 s, clear its stale feedback metrics first so
    /// the empty `HELLO` cannot revive expired loss/jitter/OWD telemetry.
    pub(crate) fn refresh_client_on_hello(entry: &mut ConnectedClient, now: Instant) {
        if now.saturating_duration_since(entry.last_seen) >= Duration::from_secs(3) {
            entry.fec_rate_permille = 0;
            entry.true_loss_permille = 0;
            entry.late_drop_permille = 0;
            entry.jitter_p95_us = 0;
            entry.owd_gradient_ms_x10 = 0;
        }
        entry.last_seen = now;
        entry.consecutive_send_errors = 0;
    }

    /// Recompute `telemetry.max_client_rtt_us` across unmuted clients heard
    /// within the last 3 s so stale/expired peers cannot inflate lip-sync RTT/2.
    #[inline]
    pub(crate) fn recompute_max_client_rtt_us(
        map: &HashMap<SocketAddr, ConnectedClient>,
        client_rtt_us: &HashMap<SocketAddr, u32>,
        telemetry: &HostTelemetry,
        now: Instant,
    ) {
        let max_rtt_us = map
            .values()
            .filter(|c| {
                !c.muted && now.saturating_duration_since(c.last_seen) < Duration::from_secs(3)
            })
            .filter_map(|c| client_rtt_us.get(&c.addr).copied())
            .max()
            .unwrap_or(0);
        telemetry
            .max_client_rtt_us
            .store(max_rtt_us, Ordering::Relaxed);
    }

    /// Fused single-pass synchronization of all client-derived telemetry
    /// atomics, target lists, transport-tier partitions, and (optionally)
    /// fresh-feedback worst loss while holding the `clients` mutex.
    ///
    /// Replaces 9+ separate `HashMap::values()` scans with one pass over
    /// `map.values()`, preserving identical outputs for every telemetry atomic
    /// (with the 3 s freshness guard applied to loss, late-drop, jitter, and
    /// OWD-gradient feedback), delay maximum, USB/Wi-Fi flag, target list, and
    /// fresh worst-loss value.
    pub(crate) fn sync_targets_and_telemetry(
        map: &HashMap<SocketAddr, ConnectedClient>,
        telemetry: &HostTelemetry,
        cached_targets: &mut Vec<SocketAddr>,
        cached_all_usb: &mut bool,
        cached_clean_wired_targets: &mut Vec<SocketAddr>,
        cached_adaptive_wireless_targets: &mut Vec<SocketAddr>,
        now_for_loss: Option<Instant>,
    ) -> u16 {
        cached_targets.clear();
        cached_clean_wired_targets.clear();
        cached_adaptive_wireless_targets.clear();

        let mut any_unmuted = false;
        let mut any_fresh = false;
        let mut all_usb = true;
        let mut any_wifi = false;
        let mut any_gaming_lock = false;
        let mut max_bt = 0u16;
        let mut max_downstream = 0u16;
        let mut max_non_bt_downstream = 0u16;
        let mut max_true_loss = 0u16;
        let mut max_late_drop = 0u16;
        let mut max_jitter_p95 = 0u16;
        let mut max_owd_grad = i16::MIN;
        let mut worst_loss_permille = 0u16;
        let jitter_now = now_for_loss.unwrap_or_else(Instant::now);

        for c in map.values() {
            if c.muted {
                continue;
            }
            any_unmuted = true;
            cached_targets.push(c.addr);

            if !c.is_usb {
                all_usb = false;
                any_wifi = true;
            }
            if c.gaming_lock {
                any_gaming_lock = true;
            }

            max_bt = max_bt.max(c.bluetooth_delay_ms);
            max_downstream = max_downstream.max(c.bluetooth_delay_ms.max(c.hardware_delay_ms));
            max_non_bt_downstream =
                max_non_bt_downstream.max(c.hardware_delay_ms.saturating_sub(c.bluetooth_delay_ms));

            match classify_peer_transport_tier(c) {
                TxTransportTier::CleanWired => cached_clean_wired_targets.push(c.addr),
                TxTransportTier::AdaptiveWireless => cached_adaptive_wireless_targets.push(c.addr),
            }

            if jitter_now.saturating_duration_since(c.last_seen) < Duration::from_secs(3) {
                any_fresh = true;
                max_true_loss = max_true_loss.max(c.true_loss_permille);
                max_late_drop = max_late_drop.max(c.late_drop_permille);
                max_jitter_p95 = max_jitter_p95.max(c.jitter_p95_us);
                max_owd_grad = max_owd_grad.max(c.owd_gradient_ms_x10);
                if now_for_loss.is_some() {
                    let eff = effective_client_loss_permille(
                        c.fec_rate_permille,
                        c.true_loss_permille,
                        c.late_drop_permille,
                    );
                    worst_loss_permille = worst_loss_permille.max(eff);
                }
            }
        }

        let effective_all_usb = any_unmuted && all_usb;
        *cached_all_usb = effective_all_usb;

        telemetry
            .max_client_bt_delay_ms
            .store(max_bt, Ordering::Relaxed);
        telemetry.update_max_client_downstream_delay_ms(max_downstream);
        telemetry
            .max_client_non_bt_downstream_delay_ms
            .store(max_non_bt_downstream, Ordering::Relaxed);
        telemetry
            .max_client_true_loss_permille
            .store(max_true_loss, Ordering::Relaxed);
        telemetry
            .max_client_late_drop_permille
            .store(max_late_drop, Ordering::Relaxed);
        telemetry
            .max_client_jitter_p95_us
            .store(max_jitter_p95, Ordering::Relaxed);
        telemetry.max_client_owd_gradient_ms_x10.store(
            if any_fresh { max_owd_grad } else { 0 },
            Ordering::Relaxed,
        );
        telemetry
            .client_gaming_lock
            .store(any_gaming_lock, Ordering::Relaxed);
        telemetry.any_wifi_client.store(any_wifi, Ordering::Relaxed);
        telemetry
            .all_clients_usb
            .store(effective_all_usb, Ordering::Relaxed);

        worst_loss_permille
    }

    /// True when every unmuted client is on a USB-tethered subnet. Wired USB
    /// links have ample headroom, so Smart Auto Tier 0 does not need to keep an
    /// Opus encoder warm for a possible loss spike on those sessions.
    #[cfg(test)]
    fn all_active_targets_are_usb(map: &HashMap<SocketAddr, ConnectedClient>) -> bool {
        let mut any = false;
        for client in map.values() {
            if client.muted {
                continue;
            }
            any = true;
            if !client.is_usb {
                return false;
            }
        }
        any
    }

    /// Pure computation behind [`Self::refresh_client_delay_telemetry`].
    ///
    /// Returns `(max_bt, max_downstream)`. Muted clients are excluded from
    /// both because the host no longer sends them audio.
    #[cfg(test)]
    fn client_delay_maxima(map: &HashMap<SocketAddr, ConnectedClient>) -> (u16, u16) {
        let mut max_bt = 0u16;
        let mut max_downstream = 0u16;
        for c in map.values() {
            if c.muted {
                continue;
            }
            max_bt = max_bt.max(c.bluetooth_delay_ms);
            max_downstream = max_downstream.max(c.bluetooth_delay_ms.max(c.hardware_delay_ms));
        }
        (max_bt, max_downstream)
    }

    pub fn set_client_muted(&self, addr: SocketAddr, muted: bool) {
        let mut map = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = map.get_mut(&addr) {
            client.muted = muted;
        }
        Self::refresh_client_delay_telemetry(&map, &self.telemetry);
        Self::refresh_gaming_lock_telemetry(&map, &self.telemetry);
        drop(map);
        self.clients_version.fetch_add(1, Ordering::AcqRel);
    }

    pub fn kick_client(&self, addr: SocketAddr) {
        // Hold a 15-second kick cooldown for this peer IP so its periodic
        // 500 ms feedback heartbeat does not immediately re-admit it unmuted.
        const KICK_COOLDOWN: Duration = Duration::from_secs(15);
        let mut map = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        let removed = map.remove(&addr).is_some();
        self.telemetry
            .active_clients_count
            .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);
        Self::refresh_client_delay_telemetry(&map, &self.telemetry);
        Self::refresh_gaming_lock_telemetry(&map, &self.telemetry);
        // Acquire `kicked_clients` BEFORE dropping `clients` (preserving the
        // global `clients` -> `kicked_clients` lock order used in FEEDBACK)
        // so a concurrent FEEDBACK packet cannot re-admit the kicked peer in
        // the gap between removal and cooldown insertion.
        {
            let mut kicked = self.kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            kicked.retain(|_, until| *until > now);
            kicked.insert(addr.ip(), now + KICK_COOLDOWN);
        }
        drop(map);
        if removed {
            self.clients_version.fetch_add(1, Ordering::AcqRel);
            audioshare_protocol::diagnostics::info(
                "host-clients",
                format!(
                    "kick {} (15s cooldown; remaining {})",
                    addr,
                    self.telemetry.active_clients_count.load(Ordering::Relaxed)
                ),
            );
        }
    }

    /// Start the zero-install HTTP + RFC 6455 WebSocket WebAudio party listener.
    /// Pass `0` to bind an ephemeral port. Returns the bound TCP port.
    pub fn start_web_listener(&self, port: u16) -> std::io::Result<u16> {
        self.web_listener.start(port)
    }

    /// Stop the WebAudio party listener and disconnect all browser clients.
    pub fn stop_web_listener(&self) {
        self.web_listener.stop();
    }

    /// Return the browser listener URL (`http://<host_ip>:<port>/?token=<hex>`) if active.
    pub fn web_listener_url(&self, host_ip: &str) -> Option<String> {
        self.web_listener.url(host_ip)
    }

    /// Return the active ephemeral QR pairing token for the WebAudio listener, if running.
    pub fn web_listener_token(&self) -> Option<String> {
        self.web_listener.token()
    }

    /// Return the number of currently connected browser WebAudio listeners.
    pub fn web_listener_client_count(&self) -> usize {
        self.web_listener.client_count()
    }

    /// Set the runtime Opus encoder complexity tier (`LowPower(5)`,
    /// `Balanced(8)`, or `HighQuality(10)`). Changes take effect on the next
    /// TX tick without reallocating the encoder.
    #[inline]
    pub fn set_opus_complexity(&self, tier: OpusComplexity) {
        self.opus_complexity.store(tier.as_u8(), Ordering::Release);
    }

    /// Return the currently configured runtime Opus encoder complexity tier.
    #[inline]
    pub fn opus_complexity(&self) -> OpusComplexity {
        OpusComplexity::from_u8(self.opus_complexity.load(Ordering::Acquire))
    }

    /// Set the runtime adaptive subframe bundle depth (`1` = unbundled
    /// ultra-low-latency, `2` = 5 ms battery-saver, `4` = 10 ms max Wi-Fi/battery
    /// efficiency). Arbitrary values are clamped to `1 | 2 | 4`.
    ///
    /// Bundling only activates on the wire when `depth > 1` **and** every active
    /// target in the batch negotiated `CAP_SUBFRAME_BUNDLE` via `ASULCAP1`.
    #[inline]
    pub fn set_bundle_depth(&self, depth: u8) {
        self.bundle_depth
            .store(BundleMode::clamp_u8(depth).as_u8(), Ordering::Release);
    }

    /// Return the currently configured runtime subframe bundle depth (`1`, `2`, or `4`).
    #[inline]
    pub fn bundle_depth(&self) -> u8 {
        BundleMode::clamp_u8(self.bundle_depth.load(Ordering::Acquire)).as_u8()
    }

    /// Notify the host TX loop whether external media-player cinema sync is active.
    /// In auto `bundle_depth` mode (`1`), active cinema sync promotes bundling to `4`
    /// (gated safely on `CAP_SUBFRAME_BUNDLE` for every active target).
    #[inline]
    pub fn set_cinema_sync_active(&self, active: bool) {
        self.cinema_sync_active.store(active, Ordering::Release);
    }

    /// Return whether cinema sync mode is currently flagged active on the host.
    #[inline]
    pub fn cinema_sync_active(&self) -> bool {
        self.cinema_sync_active.load(Ordering::Acquire)
    }

    pub fn cinema_sync_active_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cinema_sync_active)
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        self.web_listener.stop();
        let had_worker = if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
            true
        } else {
            false
        };
        // Dropping the monitor stops and joins its polling thread.
        self.volume_monitor = None;
        // Clear any leftover per-app isolation PID so a fresh HostEngine
        // session does not silently inherit an old PID.
        app_routing::clear_windows_target_capture_pid();
        // Final snapshot after the TX thread has stopped: useful when a
        // session ends unexpectedly and the report is pulled offline.
        // Guard behind `had_worker` so `Drop::drop` calling `stop()` after an
        // explicit `stop()` never emits a duplicate `[host] stop:` entry.
        if had_worker {
            audioshare_protocol::diagnostics::info(
                "host",
                format!("stop: {}", self.telemetry.diagnostics_summary().replace('\n', " | ")),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn realtime_tx_loop(
        socket: UdpSocket,
        config: HostConfig,
        ring: Arc<BurstDecouplerRing>,
        capture_heartbeat_ms: Arc<AtomicU64>,
        running: Arc<AtomicBool>,
        telemetry: Arc<HostTelemetry>,
        clients: Arc<Mutex<HashMap<SocketAddr, ConnectedClient>>>,
        kicked_clients: Arc<Mutex<HashMap<IpAddr, Instant>>>,
        clients_version: Arc<AtomicU64>,
        session_key: Arc<Mutex<Option<SessionKey>>>,
        key_version: Arc<AtomicU64>,
        opus_complexity: Arc<AtomicU8>,
        bundle_depth: Arc<AtomicU8>,
        cinema_sync_active: Arc<AtomicBool>,
        web_listener: Arc<WebListenerHub>,
    ) {
        #[cfg(target_os = "android")]
        let _ = &capture_heartbeat_ms;
        let start_instant = Instant::now();
        // Shared by every capture producer below. The RT callback only bumps
        // an atomic and signals a condvar; the TX loop parks here instead of
        // polling on a 500 us sleep (which averages ~1 ms on Windows timers).
        let capture_wakeup = Arc::new(CaptureWakeup::new());
        #[cfg(not(target_os = "android"))]
        let capture_stream_error = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "windows")]
        let _output_monitor = crate::hal::WindowsOutputMonitor::start(Arc::clone(&running));
        #[cfg(target_os = "windows")]
        use crate::hal::EndpointChangeMonitor as _;
        #[cfg(not(target_os = "android"))]
        let last_loopback_err = std::cell::RefCell::new(Option::<String>::None);
        #[cfg(not(target_os = "android"))]
        let spawn_loopback = || {
            match Self::spawn_loopback_capture(
                Arc::clone(&ring),
                Arc::clone(&capture_wakeup),
                Arc::clone(&capture_heartbeat_ms),
                Arc::clone(&capture_stream_error),
                Arc::clone(&running),
                start_instant,
            ) {
                Ok(stream) => {
                    *last_loopback_err.borrow_mut() = None;
                    telemetry
                        .capture_endpoint_missing
                        .store(false, Ordering::Relaxed);
                    Some(stream)
                }
                Err(err) => {
                    telemetry.capture_endpoint_missing.store(
                        is_missing_capture_endpoint_error(&err),
                        Ordering::Relaxed,
                    );
                    let mut prev = last_loopback_err.borrow_mut();
                    if prev.as_deref() != Some(err.as_str()) {
                        audioshare_protocol::diagnostics::warn(
                            "host-capture",
                            format!("loopback capture init failed: {err}"),
                        );
                        *prev = Some(err);
                    }
                    None
                }
            }
        };
        #[cfg(target_os = "windows")]
        let mut bound_output_generation = _output_monitor.generation();
        #[cfg(target_os = "windows")]
        let mut bound_output_name = _output_monitor.current_endpoint_name();
        #[cfg(target_os = "windows")]
        let mut bound_target_pid: u32 = app_routing::windows_target_capture_pid();
        #[cfg(target_os = "windows")]
        let mut active_stream = if !config.use_test_tone {
            if bound_target_pid != 0 {
                match app_routing::spawn_windows_process_loopback(
                    bound_target_pid,
                    Arc::clone(&ring),
                    Arc::clone(&capture_wakeup),
                    Arc::clone(&capture_heartbeat_ms),
                    Arc::clone(&capture_stream_error),
                    Arc::clone(&running),
                    start_instant,
                ) {
                    Ok(proc_stream) => {
                        telemetry
                            .capture_endpoint_missing
                            .store(false, Ordering::Relaxed);
                        Some(HostCaptureStream::WindowsProcess(proc_stream))
                    }
                    Err(err) => {
                        app_routing::clear_windows_target_capture_pid();
                        app_routing::set_windows_app_isolation_error(Some(format!(
                            "App isolation (PID {bound_target_pid}) failed: {err} — fell back to Full System Audio"
                        )));
                        bound_target_pid = 0;
                        spawn_loopback()
                    }
                }
            } else {
                spawn_loopback()
            }
        } else {
            None
        };
        #[cfg(target_os = "windows")]
        let mut last_watchdog_check = Instant::now();

        #[cfg(not(any(target_os = "android", target_os = "windows")))]
        let mut active_stream = if !config.use_test_tone {
            spawn_loopback()
        } else {
            None
        };

        let mut subframes_per_pkt = config.subframes_per_packet.clamp(1, 4) as usize;
        let mut packet_interval = Duration::from_micros((2500 * subframes_per_pkt) as u64);
        let mut next_tick = start_instant + packet_interval;
        let mut last_tx_instant = start_instant;

        let mut seq: u16 = 0;
        // Sliding FEC history, newest first. Normal framing sends history[0]
        // as N-1 and history[1] as N-2. Four-subframe 10 ms framing packs
        // [N-1, N-2] into the first FEC field and [N-3, N-4] into the second
        // so one lost 10 ms packet is fully healed by the next packet.
        let mut fec_hist = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut fec_head: usize = 0;
        let mut fec_hist_len: usize = 0;
        // Stateless Hybrid Exact-LPC / 9-bit LPC-RED side-FEC history for
        // lossless streams (`[N-1]` at `lpc_red_head`, `[N-2]` at `(lpc_red_head + 1) & 3`).
        let mut lpc_red_hist = [[0u8; MAX_LPC_RED_BYTES]; 4];
        let mut lpc_red_hist_lens = [0usize; 4];
        let mut lpc_red_head: usize = 0;
        let mut lpc_red_hist_len: usize = 0;
        // Opus RED [P-1]/[P-2]: exact previously-sent Opus packets piggybacked
        // in `fec_n1`/`fec_n2` while the wire mode is `OpusRld` on a Wi-Fi
        // stream. Reset on DTX silence, codec-mode switch and pure-USB sessions.
        let mut opus_red = OpusRedHistory::new();

        let mut silent_subframes: u32 = 0;
        let mut tone_phase: f32 = 0.0;
        let mut ctrl_buf = [0u8; 64];
        let mut dynamic_codec_mode;
        let mut tx_bitrate_kbps;
        let loop_started_at = Instant::now();
        let mut loss_governor = LossGovernor::new(loop_started_at);
        // Two consecutive high-loss windows gate Smart Auto's 2 sf -> 4 sf
        // escalation. Session-local (single TX thread), so no atomic needed.
        let mut high_loss_gate = HighLossWindowGate::new();
        let mut bt_coex_10ms_gate = BtCoex10msGate::new();
        let mut bundle_loss_gate = BundleLossGate::new();
        let mut probe_gate = SmartAutoProbeGate::new();
        let mut opus_retry = OpusEncoderRetry::new(loop_started_at);
        let mut clean_link_promoter = CleanLinkPromoter::new();
        let mut noise_shaper = audioshare_protocol::sync_and_eq::NoiseShapedQuantizer::new();
        // Lazily created on the first compressed packet after the user enables
        // the Opus backend. Smart Auto also keeps it warm through Tier 0 so
        // entering the compressed tier does not emit lookahead silence.
        // Other lossless profiles drop it so a later switch starts clean.
        let mut opus_encoder: Option<OpusStreamEncoder> = None;
        let mut applied_opus_complexity = OpusComplexity::default();
        let mut wire_bundle_buf = [0u8; MAX_BUNDLE_PAYLOAD];
        let mut opus_last_active_at: Option<Instant> = None;
        let mut apply_overflow_fade_in = false;
        // Retain the most recently transmitted live f32 subframe so switching
        // from Lossless/24-bit/VBR into Opus mid-stream can immediately prime
        // the new encoder's 2.5 ms lookahead instead of emitting a silence hole.
        let mut prev_f32_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut has_prev_subframe = false;
        // Load version/generation counters BEFORE locking `clients` so a
        // concurrent `set_client_muted`/`kick_client`/`set_session_key` or USB
        // subnet cache refresh during TX thread startup cannot be masked by
        // reading the new counter after cloning the stale map.
        let mut clients_version_seen = clients_version.load(Ordering::Acquire);
        let mut usb_cache_generation = UsbSubnetCache::global().generation();
        let mut cached_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut cached_clean_wired_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut cached_adaptive_wireless_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut cached_all_usb = false;
        let host_caps = local_supported_caps();
        let (
            mut cached_all_cap_ext,
            mut cached_clean_wired_cap_ext,
            mut cached_adaptive_wireless_cap_ext,
            mut cached_all_cipher_suite,
            mut cached_clean_wired_cipher_suite,
            mut cached_adaptive_wireless_cipher_suite,
        ) = {
            let map = clients.lock().unwrap_or_else(|e| e.into_inner());
            Self::sync_targets_and_telemetry(
                &map,
                &telemetry,
                &mut cached_targets,
                &mut cached_all_usb,
                &mut cached_clean_wired_targets,
                &mut cached_adaptive_wireless_targets,
                None,
            );
            let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                host_caps,
                &map,
                &cached_targets,
                &cached_clean_wired_targets,
                &cached_adaptive_wireless_targets,
            );
            (
                batch_has_capability_ext(&map, &cached_targets),
                batch_has_capability_ext(&map, &cached_clean_wired_targets),
                batch_has_capability_ext(&map, &cached_adaptive_wireless_targets),
                all_cs,
                cw_cs,
                aw_cs,
            )
        };
        // Cache the session key locally. The UI swaps it through
        // `set_session_key`/`set_encryption_pin`, which bump `key_version`; the
        // loop only re-locks the key mutex when the version actually changes.
        let mut key_version_seen = key_version.load(Ordering::Acquire);
        let mut active_key_cache = session_key.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut active_key_pair = active_key_cache.clone().map(SessionKeyPair::from_base);
        let mut last_salt_rotation = Instant::now();
        const SALT_ROTATION_INTERVAL: Duration = Duration::from_secs(RECOMMENDED_SALT_ROTATION_SECS);
        let mut last_client_sweep = Instant::now();
        let mut last_dtx_heartbeat = Instant::now();
        let mut was_dtx_active = false;
        let mut dtx_entry_confirm_pending = false;
        let mut any_peer_has_send_errors = false;
        let mut send_outcomes: Vec<(SocketAddr, PeerSendOutcome)> =
            Vec::with_capacity(MAX_CONNECTED_CLIENTS);
        let capture_idle_ms: u64 = default_capture_idle_ms(cfg!(target_os = "windows"));
        // Suppresses connect-time quality/bitrate overrides from legacy APKs
        // joining a session that already has another active receiver.
        let mut join_override_grace: HashMap<IpAddr, Instant> = HashMap::new();
        let mut client_last_feedback_seq: HashMap<SocketAddr, u32> = HashMap::new();
        let mut client_rtt_us: HashMap<SocketAddr, u32> = HashMap::new();
        let mut capture_buf_ema_us: u32 = 0;
        let mut client_seen_cap_salts: HashMap<SocketAddr, std::collections::VecDeque<[u8; 16]>> =
            HashMap::new();
        let mut consumed_byes: std::collections::VecDeque<(
            SocketAddr,
            u32,
            [u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
        )> = std::collections::VecDeque::new();
        // Capture-callback gap instrumentation. Anchors are reset when the
        // capture source changes, so a rebind's fresh heartbeat is never
        // compared against the old stream's epoch.
        let mut last_observed_cb_ms: u64 = 0;
        let mut last_observed_rebinds: u16 = 0;
        let mut capture_warmup_since = start_instant;
        // Edge-triggered TX logs: only write when the framing actually moves.
        let mut last_logged_codec_mode = telemetry.active_codec_mode.load(Ordering::Relaxed);
        let mut last_logged_subframes = telemetry.tx_subframes_per_packet.load(Ordering::Relaxed);
        let mut last_logged_bitrate_kbps = telemetry.effective_bitrate_kbps.load(Ordering::Relaxed);
        let mut last_logged_dual_tier = false;
        let mut last_profile =
            QualityProfile::from_u8(telemetry.quality_profile.load(Ordering::Relaxed));
        let mut host_state_seq: u32 = 1;
        let mut ever_sent_host_state = false;
        let mut prev_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut newly_active_targets: Vec<SocketAddr> = Vec::with_capacity(8);
        let mut last_broadcast_host_state = (
            telemetry.stream_preset.load(Ordering::Relaxed),
            telemetry.quality_profile.load(Ordering::Relaxed),
            telemetry.host_gaming_lock.load(Ordering::Relaxed),
        );
        let mut host_state_repeat_at: Option<Instant> = None;
        let mut now_playing_seq: u32 = 0;
        let mut last_now_playing_version: u64 = 0;
        let mut now_playing_repeat_at: Option<Instant> = None;
        let mut legacy_gaming_lock_suppress_until: Option<Instant> = None;

        // Hoist large RT TX scratch buffers outside the 2.5-5 ms tick loop so
        // every tick avoids ~12 KB of stack zero-initialization.
        let mut primary_bundle = [0u8; MAX_LOSSLESS_PCM24_BYTES * 4 + 12];
        let mut packet_fec = [[0u8; ADPCM_FEC_BYTES]; 4];
        let mut packet_lpc_red = [[0u8; MAX_LPC_RED_BYTES]; 4];
        let mut packet_lpc_red_lens = [0usize; 4];
        let mut f32_subframes = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
        let mut opus_frame_f32 = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
        let mut i16_subframes = [[0i16; SUBFRAME_STEREO_SAMPLES]; 4];
        let mut datagram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut fec_pair_1 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut fec_pair_2 = [0u8; ADPCM_FEC_BYTES * 2];
        // Dual-tier per-transport fanout scratch buffers (unused on the single-tier fast path).
        let mut dual_lossless_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 4 + 12];
        let mut dual_lossless_ranges = [(0usize, 0usize); 4];
        let mut dual_lossless_noise_shaper =
            audioshare_protocol::sync_and_eq::NoiseShapedQuantizer::new();

        while running.load(Ordering::Relaxed) {
            let use_test_tone = telemetry.use_test_tone.load(Ordering::Relaxed);
            let tick_now = Instant::now();

            let current_key_version = key_version.load(Ordering::Acquire);
            if current_key_version != key_version_seen {
                if let Some(ref mut old_key) = active_key_cache {
                    old_key.zeroize();
                }
                if let Some(ref mut old_pair) = active_key_pair {
                    old_pair.zeroize();
                }
                active_key_cache = session_key.lock().unwrap_or_else(|e| e.into_inner()).clone();
                active_key_pair = active_key_cache.clone().map(SessionKeyPair::from_base);
                key_version_seen = current_key_version;
                client_last_feedback_seq.clear();
                client_rtt_us.clear();
                telemetry.max_client_rtt_us.store(0, Ordering::Relaxed);
                client_seen_cap_salts.clear();
                consumed_byes.clear();
            }
            let prev_host_gaming_lock = last_broadcast_host_state.2;
            let current_host_state = (
                telemetry.stream_preset.load(Ordering::Relaxed),
                telemetry.quality_profile.load(Ordering::Relaxed),
                telemetry.host_gaming_lock.load(Ordering::Relaxed),
            );
            if prev_host_gaming_lock && !current_host_state.2 {
                clear_all_peer_gaming_locks(&clients, &telemetry);
            }
            if advance_host_state_broadcast(
                current_host_state,
                &mut last_broadcast_host_state,
                &mut host_state_seq,
                !cached_targets.is_empty(),
                ever_sent_host_state,
            ) {
                send_host_state_packet(
                    &socket,
                    &cached_targets,
                    active_key_cache.as_ref(),
                    current_host_state.0,
                    current_host_state.1,
                    current_host_state.2,
                    host_state_seq,
                );
                ever_sent_host_state = true;
                host_state_repeat_at = Some(tick_now + Duration::from_millis(120));
                legacy_gaming_lock_suppress_until =
                    Some(tick_now + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW);
            } else if host_state_repeat_at.is_some_and(|at| tick_now >= at) {
                host_state_repeat_at = None;
                if !cached_targets.is_empty() {
                    send_host_state_packet(
                        &socket,
                        &cached_targets,
                        active_key_cache.as_ref(),
                        last_broadcast_host_state.0,
                        last_broadcast_host_state.1,
                        last_broadcast_host_state.2,
                        host_state_seq,
                    );
                    ever_sent_host_state = true;
                }
            }

            let cur_np_ver = telemetry.now_playing_version();
            if cur_np_ver != last_now_playing_version {
                last_now_playing_version = cur_np_ver;
                now_playing_seq = now_playing_seq.wrapping_add(1).max(1);
                if !cached_targets.is_empty() {
                    let np = telemetry.now_playing();
                    send_now_playing_packet(
                        &socket,
                        &cached_targets,
                        active_key_cache.as_ref(),
                        np.as_ref(),
                        now_playing_seq,
                    );
                    now_playing_repeat_at = Some(tick_now + Duration::from_millis(120));
                }
            } else if now_playing_repeat_at.is_some_and(|at| tick_now >= at) {
                now_playing_repeat_at = None;
                if !cached_targets.is_empty() && now_playing_seq > 0 {
                    let np = telemetry.now_playing();
                    send_now_playing_packet(
                        &socket,
                        &cached_targets,
                        active_key_cache.as_ref(),
                        np.as_ref(),
                        now_playing_seq,
                    );
                }
            }

            let current_clients_version = clients_version.load(Ordering::Acquire);
            if current_clients_version != clients_version_seen {
                prev_targets.clear();
                prev_targets.extend_from_slice(&cached_targets);
                let was_all_usb = cached_all_usb;
                let now_cv = Instant::now();
                let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                let raw_worst = Self::sync_targets_and_telemetry(
                    &map,
                    &telemetry,
                    &mut cached_targets,
                    &mut cached_all_usb,
                    &mut cached_clean_wired_targets,
                    &mut cached_adaptive_wireless_targets,
                    Some(now_cv),
                );
                client_rtt_us.retain(|addr, _| map.contains_key(addr));
                Self::recompute_max_client_rtt_us(&map, &client_rtt_us, &telemetry, now_cv);
                cached_all_cap_ext = batch_has_capability_ext(&map, &cached_targets);
                cached_clean_wired_cap_ext =
                    batch_has_capability_ext(&map, &cached_clean_wired_targets);
                cached_adaptive_wireless_cap_ext =
                    batch_has_capability_ext(&map, &cached_adaptive_wireless_targets);
                let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                    host_caps,
                    &map,
                    &cached_targets,
                    &cached_clean_wired_targets,
                    &cached_adaptive_wireless_targets,
                );
                cached_all_cipher_suite = all_cs;
                cached_clean_wired_cipher_suite = cw_cs;
                cached_adaptive_wireless_cipher_suite = aw_cs;
                if map.is_empty() {
                    loss_governor = LossGovernor::new(now_cv);
                    high_loss_gate = HighLossWindowGate::new();
                    bt_coex_10ms_gate.reset();
                    telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
                    reset_probe_gate(&mut probe_gate, "no_clients");
                } else if !was_all_usb && cached_all_usb {
                    reset_governors_on_all_usb_transition(
                        raw_worst,
                        now_cv,
                        &mut loss_governor,
                        &mut high_loss_gate,
                        &mut bt_coex_10ms_gate,
                        &mut probe_gate,
                        &telemetry,
                    );
                } else if cached_all_usb {
                    reset_probe_gate(&mut probe_gate, "all_usb");
                }
                if !cached_all_usb || cached_targets.is_empty() {
                    clean_link_promoter.update(
                        loss_governor.value,
                        loss_governor.value,
                        telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                        cached_all_usb,
                        !cached_targets.is_empty(),
                        tick_now,
                    );
                }
                drop(map);
                newly_active_targets.clear();
                for &addr in &cached_targets {
                    if !prev_targets.contains(&addr) {
                        newly_active_targets.push(addr);
                    }
                }
                if !newly_active_targets.is_empty() {
                    send_host_state_packet(
                        &socket,
                        &newly_active_targets,
                        active_key_cache.as_ref(),
                        last_broadcast_host_state.0,
                        last_broadcast_host_state.1,
                        last_broadcast_host_state.2,
                        host_state_seq,
                    );
                    ever_sent_host_state = true;
                }
                clients_version_seen = current_clients_version;
            }
            // Long-lived encrypted sessions rotate the 4-byte nonce salt so a
            // 32-bit salt cannot be reused into a two-time-pad. The salt travels
            // in each packet's AAD, so clients follow the rotation seamlessly.
            if active_key_cache.is_some()
                && last_salt_rotation.elapsed() >= SALT_ROTATION_INTERVAL
            {
                last_salt_rotation = Instant::now();
                let mut guard = session_key.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(key) = guard.as_mut() {
                    key.rotate_session_salt();
                    let cloned = key.clone();
                    if let Some(ref mut old_pair) = active_key_pair {
                        old_pair.zeroize();
                    }
                    active_key_pair = Some(SessionKeyPair::from_base(cloned.clone()));
                    active_key_cache = Some(cloned);
                }
                drop(guard);
                // Advance `key_version_seen` past our own salt-rotation bump
                // when no concurrent UI key swap intervened, so the next tick
                // does not needlessly clear `client_last_feedback_seq` and
                // reopen `ASULBYE1` replay. If a concurrent UI key swap bumped
                // `key_version` first, `prev != key_version_seen` so the next
                // tick still reloads the new key material and resets seqs.
                let prev_version = key_version.fetch_add(1, Ordering::AcqRel);
                if prev_version == key_version_seen {
                    key_version_seen = prev_version.wrapping_add(1);
                }
            }

            #[cfg(not(any(target_os = "android", target_os = "windows")))]
            if !use_test_tone && active_stream.is_none() {
                active_stream = spawn_loopback();
            } else if use_test_tone {
                // Keep the capture thread alive (avoiding dual-producer SPSC
                // UB on toggle) and silently drain incoming samples.
                let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                let mut dummy_rng = 1u32;
                while ring.available_samples() >= SUBFRAME_STEREO_SAMPLES {
                    ring.pop_exact_or_dither(&mut discard, &mut dummy_rng);
                }
            }

            // 1. Hot-Plug Audio Device Watchdog (Solves Issues #173, #122, #103)
            #[cfg(target_os = "windows")]
            if !use_test_tone && last_watchdog_check.elapsed() >= Duration::from_millis(500) {
                last_watchdog_check = Instant::now();
                let now_ms = start_instant.elapsed().as_millis() as u64;
                // Cheap generation read only: the actual cpal device query runs
                // on the non-RT `as-ultra-output-watch` thread.
                let generation = _output_monitor.generation();
                let device_changed = generation != bound_output_generation;
                let target_pid = app_routing::windows_target_capture_pid();
                let pid_changed = target_pid != bound_target_pid;
                // `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` is endpoint-independent,
                // so a default speaker change must NOT tear down an active
                // isolated-app capture stream.
                let endpoint_rebind_needed = device_changed && target_pid == 0;
                // Only rebind when the stream is missing, reported a device error,
                // the default output endpoint changed (in full-system mode), or
                // the isolated app changed.
                if active_stream.is_none()
                    || capture_stream_error.load(Ordering::Acquire)
                    || endpoint_rebind_needed
                    || pid_changed
                {
                    // Audio endpoint changed (HDMI monitor sleep / USB headset unplugged) -> Seamless Rebind!
                    // Drop the previous stream BEFORE creating a new SPSC
                    // producer so two backends never share the audio device.
                    drop(active_stream.take());
                    capture_stream_error.store(false, Ordering::Release);
                    let mut effective_pid = target_pid;
                    active_stream = if target_pid != 0 {
                        match app_routing::spawn_windows_process_loopback(
                            target_pid,
                            Arc::clone(&ring),
                            Arc::clone(&capture_wakeup),
                            Arc::clone(&capture_heartbeat_ms),
                            Arc::clone(&capture_stream_error),
                            Arc::clone(&running),
                            start_instant,
                        ) {
                            Ok(proc_stream) => {
                                telemetry
                                    .capture_endpoint_missing
                                    .store(false, Ordering::Relaxed);
                                Some(HostCaptureStream::WindowsProcess(proc_stream))
                            }
                            Err(err) => {
                                // Never silently fall back to full system audio
                                // while leaving `WINDOWS_TARGET_CAPTURE_PID` set
                                // (privacy leak): clear target PID and publish
                                // the error so the GUI immediately shows it.
                                app_routing::clear_windows_target_capture_pid();
                                app_routing::set_windows_app_isolation_error(Some(format!(
                                    "App isolation (PID {target_pid}) failed: {err} — fell back to Full System Audio"
                                )));
                                effective_pid = 0;
                                spawn_loopback()
                            }
                        }
                    } else {
                        spawn_loopback()
                    };
                    if active_stream.is_some() {
                        if device_changed {
                            bound_output_name = _output_monitor.current_endpoint_name();
                        }
                        bound_output_generation = generation;
                        bound_target_pid = effective_pid;
                        capture_heartbeat_ms.store(now_ms, Ordering::Relaxed);
                        let rebinds =
                            telemetry.hotplug_rebinds.fetch_add(1, Ordering::Relaxed) + 1;
                        audioshare_protocol::diagnostics::info(
                            "host-capture",
                            format!(
                                "hotplug rebind #{}: endpoint={:?} generation={} pid={}",
                                rebinds, bound_output_name, generation, effective_pid
                            ),
                        );
                    }
                }
            } else if use_test_tone && active_stream.is_some() {
                active_stream = None;
            }

            // Capture-callback gap tracking. The heartbeat advances on every
            // delivered subframe; a long gap means the OS audio stack stalled.
            // Test tone has no capture callbacks, and a rebind starts a fresh
            // producer, so both reset the anchor rather than reporting a
            // meaningless spike.
            let observed_rebinds = telemetry.hotplug_rebinds.load(Ordering::Relaxed);
            let rebind = observed_rebinds != last_observed_rebinds;
            if use_test_tone || rebind || telemetry.dtx_silent_mode.load(Ordering::Relaxed) {
                last_observed_cb_ms = 0;
                // DTX silence re-anchors only the callback epoch. The warmup
                // epoch survives so resumed audio measures gaps immediately.
                if use_test_tone || rebind {
                    capture_warmup_since = tick_now;
                }
                last_observed_rebinds = observed_rebinds;
            } else {
                let cb_ms = capture_heartbeat_ms.load(Ordering::Relaxed);
                if cb_ms > last_observed_cb_ms {
                    if last_observed_cb_ms > 0
                        && capture_warmup_since.elapsed() >= Duration::from_millis(500)
                    {
                        let gap = cb_ms - last_observed_cb_ms;
                        telemetry.capture_cb_max_gap_ms.fetch_max(
                            gap.min(u16::MAX as u64) as u16,
                            Ordering::Relaxed,
                        );
                        if gap > 20 {
                            telemetry
                                .capture_cb_gaps_over_20ms
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    last_observed_cb_ms = cb_ms;
                }
            }

            // 2. Process incoming Client HELLO or ClientFeedbackPacket (Dynamic Link Governor & BT Sync)
            let mut ctrl_packets_processed = 0usize;
            while ctrl_packets_processed < MAX_CTRL_PACKETS_PER_TICK {
                let Ok((len, src_addr)) = socket.recv_from(&mut ctrl_buf) else {
                    break;
                };
                ctrl_packets_processed += 1;
                if len >= 8 && &ctrl_buf[..8] == CONTROL_MAGIC_HELLO {
                    // A bare HELLO carries no PIN/MAC. When the host has a
                    // session key, only authenticated feedback may register a
                    // client; otherwise any LAN host could add itself to the
                    // stream target list without knowing the PIN.
                    if active_key_cache.is_some() {
                        // A bare HELLO is unauthenticated: when a PIN is set it
                        // can only be a duplicate/late join or a LAN probe.
                        Self::note_rejected_handshake(
                            &telemetry,
                            "bare HELLO while a PIN is set",
                        );
                        continue;
                    }
                    // Acquire `clients` BEFORE `kicked_clients` (matching
                    // `kick_client` lock order) so an unencrypted HELLO cannot
                    // slip in between `kick_client` removing the peer and
                    // inserting its cooldown entry.
                    let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                    {
                        let kicked = kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
                        if kicked
                            .get(&src_addr.ip())
                            .map(|until| *until > Instant::now())
                            .unwrap_or(false)
                        {
                            continue;
                        }
                    }
                    let preserved_bt_delay_ms = if src_addr.ip().is_loopback() {
                        0
                    } else {
                        map.iter()
                            .filter(|(addr, _)| {
                                addr.ip() == src_addr.ip() && addr.port() != src_addr.port()
                            })
                            .map(|(_, c)| c.bluetooth_delay_ms)
                            .max()
                            .unwrap_or(0)
                    };
                    let evicted_stale = Self::evict_same_ip_stale_ports(&mut map, src_addr);
                    for stale in &evicted_stale {
                        client_last_feedback_seq.remove(stale);
                        client_rtt_us.remove(stale);
                        client_seen_cap_salts.remove(stale);
                    }
                    if !Self::can_admit_client(&map, src_addr) {
                        // At capacity: drop the new join rather than evicting
                        // an existing client mid-stream.
                        continue;
                    }
                    let post_count = map.len() + usize::from(!map.contains_key(&src_addr));
                    for stale in evicted_stale {
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "replaced stale port {} with {} (total {})",
                                stale, src_addr, post_count
                            ),
                        );
                    }
                    let newly_joined = !map.contains_key(&src_addr);
                    let had_other_active = newly_joined
                        && map.values().any(|c| !c.muted && c.addr != src_addr);
                    // Only query OS interfaces when inserting a genuinely new
                    // client (never on every 500 ms heartbeat in the RT loop!).
                    let is_usb = if newly_joined {
                        is_usb_subnet_ip(src_addr.ip())
                    } else {
                        false
                    };
                    {
                        let now = Instant::now();
                        let entry = map.entry(src_addr).or_insert(ConnectedClient {
                            addr: src_addr,
                            last_seen: now,
                            is_usb,
                            muted: false,
                            fec_rate_permille: 0,
                            true_loss_permille: 0,
                            late_drop_permille: 0,
                            jitter_p95_us: 0,
                            owd_gradient_ms_x10: 0,
                            bluetooth_delay_ms: preserved_bt_delay_ms,
                            hardware_delay_ms: 0,
                            client_volume: 100,
                            gaming_lock: false,
                            feedback_window: FeedbackReplayWindow::default(),
                            consecutive_send_errors: 0,
                            negotiated_caps: 0,
                        });
                        if newly_joined
                            || now.saturating_duration_since(entry.last_seen)
                                >= Duration::from_secs(3)
                        {
                            client_rtt_us.remove(&src_addr);
                        }
                        Self::refresh_client_on_hello(entry, now);
                        Self::recompute_max_client_rtt_us(&map, &client_rtt_us, &telemetry, now);
                    }
                    telemetry
                        .active_clients_count
                        .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);
                    Self::sync_targets_and_telemetry(
                        &map,
                        &telemetry,
                        &mut cached_targets,
                        &mut cached_all_usb,
                        &mut cached_clean_wired_targets,
                        &mut cached_adaptive_wireless_targets,
                        None,
                    );
                    cached_all_cap_ext = batch_has_capability_ext(&map, &cached_targets);
                    cached_clean_wired_cap_ext =
                        batch_has_capability_ext(&map, &cached_clean_wired_targets);
                    cached_adaptive_wireless_cap_ext =
                        batch_has_capability_ext(&map, &cached_adaptive_wireless_targets);
                    let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                        host_caps,
                        &map,
                        &cached_targets,
                        &cached_clean_wired_targets,
                        &cached_adaptive_wireless_targets,
                    );
                    cached_all_cipher_suite = all_cs;
                    cached_clean_wired_cipher_suite = cw_cs;
                    cached_adaptive_wireless_cipher_suite = aw_cs;
                    if !cached_all_usb {
                        clean_link_promoter.update(
                            loss_governor.value,
                            loss_governor.value,
                            telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                            cached_all_usb,
                            !cached_targets.is_empty(),
                            tick_now,
                        );
                    }
                    drop(map);
                    if newly_joined {
                        if had_other_active {
                            join_override_grace.insert(
                                src_addr.ip(),
                                Instant::now() + JOIN_PROFILE_OVERRIDE_GRACE,
                            );
                        }
                        send_host_state_packet(
                            &socket,
                            &[src_addr],
                            active_key_cache.as_ref(),
                            telemetry.stream_preset.load(Ordering::Relaxed),
                            telemetry.quality_profile.load(Ordering::Relaxed),
                            telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            host_state_seq,
                        );
                        ever_sent_host_state = true;
                        if let Some(np) = telemetry.now_playing() {
                            if now_playing_seq == 0 {
                                now_playing_seq = 1;
                            }
                            send_now_playing_packet(
                                &socket,
                                &[src_addr],
                                active_key_cache.as_ref(),
                                Some(&np),
                                now_playing_seq,
                            );
                        }
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "join {} usb={} (total {})",
                                src_addr,
                                is_usb,
                                telemetry.active_clients_count.load(Ordering::Relaxed)
                            ),
                        );
                    }
                } else if len >= 8 && &ctrl_buf[..8] == CONTROL_FEEDBACK_MAGIC {
                    // Feedback carries remote-control commands (quality profile,
                    // codec backend, media transport) and group-sync delays.
                    // When a PIN is configured, require the keyed MAC over the
                    // complete body before acting on any of it. Unencrypted LAN
                    // and party mode have no key and stay backward compatible.
                    let active_key = active_key_cache.as_ref();
                    let Some(fb) = ClientFeedbackPacket::decode_verified(
                        &ctrl_buf[..len],
                        active_key,
                    ) else {
                        // A wrong PIN / forged AEAD tag must not register a
                        // client or issue any remote-control command.
                        Self::note_rejected_handshake(&telemetry, "invalid feedback MAC");
                        continue;
                    };
                    // Atomically verify admission, check the replay window, and
                    // insert/update the client under one lock so neither an
                    // unadmitted peer at MAX_CONNECTED_CLIENTS nor a kicked/muted
                    // peer can bypass replay tracking or issue global commands.
                    let preset_update = StreamPreset::from_requested_mode(fb.requested_mode);
                    let usb_cache = UsbSubnetCache::global();
                    usb_cache.maybe_trigger_background_refresh();
                    let current_usb_gen = usb_cache.generation();
                    let usb_gen_changed = current_usb_gen != usb_cache_generation;
                    let mut newly_joined = false;
                    let mut newly_joined_usb = false;
                    let allow_remote_commands: bool;
                    let prev_entry_gaming_lock: bool;
                    let cmd_now: Instant;
                    let remote_profile_cmd_allowed: bool;
                    {
                        let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = map.get_mut(&src_addr) {
                            if !entry.feedback_window.check_and_accept(
                                active_key.is_some(),
                                fb.feedback_seq,
                            ) {
                                continue;
                            }
                            let seq_slot =
                                client_last_feedback_seq.entry(src_addr).or_insert(0);
                            if *seq_slot == 0
                                || (fb.feedback_seq.wrapping_sub(*seq_slot) as i32) > 0
                            {
                                *seq_slot = fb.feedback_seq;
                            }
                            let fb_now = Instant::now();
                            if fb_now.saturating_duration_since(entry.last_seen)
                                >= Duration::from_secs(3)
                            {
                                client_rtt_us.remove(&src_addr);
                            }
                            entry.last_seen = fb_now;
                            entry.consecutive_send_errors = 0;
                            entry.fec_rate_permille = fb.fec_rate_permille;
                            entry.true_loss_permille = fb.true_loss_permille;
                            entry.late_drop_permille = fb.late_drop_permille;
                            entry.jitter_p95_us = fb.jitter_p95_us;
                            entry.owd_gradient_ms_x10 = fb.owd_gradient_ms_x10;
                            entry.bluetooth_delay_ms = fb.bluetooth_delay_ms;
                            entry.hardware_delay_ms = fb.hardware_delay_ms;
                            entry.client_volume = fb.client_volume;
                            prev_entry_gaming_lock = entry.gaming_lock;
                            allow_remote_commands = !entry.muted;
                        } else {
                            // Reject continuing heartbeats (`feedback_seq > 8`)
                            // from recently kicked IPs during their 15 s
                            // cooldown so clicking Kick actually keeps an
                            // active client out instead of auto-rejoining in
                            // 500 ms. A deliberate fresh reconnect starts a new
                            // `ClientEngine` at `feedback_seq == 1` (and retries
                            // every 150 ms); accepting `seq <= 8` prevents one
                            // lost UDP handshake packet on Wi-Fi from locking out
                            // a valid reconnect behind the 15 s kick cooldown.
                            // Validate feedback_seq BEFORE touching
                            // `kicked_clients` or evicting any stale port so an
                            // invalid/zero-seq packet under PIN encryption
                            // cannot clear the kick cooldown or evict a client.
                            let mut accepted_window = FeedbackReplayWindow::default();
                            if !accepted_window.check_and_accept(
                                active_key.is_some(),
                                fb.feedback_seq,
                            ) {
                                continue;
                            }
                            if fb.feedback_seq == 0 || fb.feedback_seq > 8 {
                                let kicked =
                                    kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
                                if kicked
                                    .get(&src_addr.ip())
                                    .map(|until| *until > Instant::now())
                                    .unwrap_or(false)
                                {
                                    continue;
                                }
                            }
                            let evicted_stale = Self::evict_same_ip_stale_ports(&mut map, src_addr);
                            for stale in &evicted_stale {
                                client_last_feedback_seq.remove(stale);
                                client_rtt_us.remove(stale);
                                client_seen_cap_salts.remove(stale);
                            }
                            if !Self::can_admit_client(&map, src_addr) {
                                // At capacity: feedback from an unknown peer must not
                                // grow the map, clear kick cooldowns, or execute remote commands.
                                continue;
                            }
                            let post_count = map.len() + usize::from(!map.contains_key(&src_addr));
                            for stale in evicted_stale {
                                audioshare_protocol::diagnostics::info(
                                    "host-clients",
                                    format!(
                                        "replaced stale port {} with {} (total {})",
                                        stale, src_addr, post_count
                                    ),
                                );
                            }
                            if (1..=8).contains(&fb.feedback_seq) {
                                let mut kicked =
                                    kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
                                kicked.remove(&src_addr.ip());
                            }
                            let is_usb = is_usb_subnet_ip(src_addr.ip());
                            let had_other_active =
                                map.values().any(|c| !c.muted && c.addr != src_addr);
                            newly_joined = true;
                            newly_joined_usb = is_usb;
                            allow_remote_commands = true;
                            prev_entry_gaming_lock = false;
                            if had_other_active {
                                join_override_grace.insert(
                                    src_addr.ip(),
                                    Instant::now() + JOIN_PROFILE_OVERRIDE_GRACE,
                                );
                            }
                            map.insert(
                                src_addr,
                                ConnectedClient {
                                    addr: src_addr,
                                    last_seen: Instant::now(),
                                    is_usb,
                                    muted: false,
                                    fec_rate_permille: fb.fec_rate_permille,
                                    true_loss_permille: fb.true_loss_permille,
                                    late_drop_permille: fb.late_drop_permille,
                                    jitter_p95_us: fb.jitter_p95_us,
                                    owd_gradient_ms_x10: fb.owd_gradient_ms_x10,
                                    bluetooth_delay_ms: fb.bluetooth_delay_ms,
                                    hardware_delay_ms: fb.hardware_delay_ms,
                                    client_volume: fb.client_volume,
                                    gaming_lock: false,
                                    feedback_window: accepted_window,
                                    consecutive_send_errors: 0,
                                    negotiated_caps: 0,
                                },
                            );
                            client_rtt_us.remove(&src_addr);
                            client_last_feedback_seq.insert(src_addr, fb.feedback_seq);
                        }

                        if fb.echo_tx_timestamp_us != 0
                            && !telemetry.dtx_silent_mode.load(Ordering::Relaxed)
                        {
                            let now_tx_us = start_instant.elapsed().as_micros() as u32;
                            let raw_rtt_us = now_tx_us.wrapping_sub(fb.echo_tx_timestamp_us);
                            let pkt_us = telemetry.tx_packet_interval_us.load(Ordering::Relaxed);
                            let rtt_slot = client_rtt_us.entry(src_addr).or_insert(0);
                            *rtt_slot = update_client_rtt_ema_us(*rtt_slot, raw_rtt_us, pkt_us);
                        }
                        Self::recompute_max_client_rtt_us(
                            &map,
                            &client_rtt_us,
                            &telemetry,
                            Instant::now(),
                        );

                        // Gate per-peer `gaming_lock` mutations on the same
                        // muted / join_override_grace / `feedback_seq > 2` guards
                        // as remote profile commands so muted peers, newcomers
                        // under grace, and connect-time `40`/`41` packets never
                        // flip session-wide `client_gaming_lock`.
                        cmd_now = Instant::now();
                        remote_profile_cmd_allowed = allow_remote_commands
                            && should_apply_remote_profile_cmd(
                                join_override_grace.get(&src_addr.ip()).copied(),
                                cmd_now,
                            );
                        if remote_profile_cmd_allowed {
                            let qp_exiting_gaming = if (1..=5).contains(&fb.requested_mode) {
                                let qp = QualityProfile::from_u8(fb.requested_mode - 1);
                                let prev_preset = StreamPreset::from_u8(
                                    telemetry.stream_preset.load(Ordering::Relaxed),
                                );
                                let derived_preset = stream_preset_for_quality_profile(
                                    qp,
                                    telemetry.host_gaming_lock.load(Ordering::Relaxed),
                                );
                                prev_preset == StreamPreset::Gaming
                                    && derived_preset != StreamPreset::Gaming
                            } else {
                                false
                            };
                            let peer_gaming_lock_update = if let Some(preset) = preset_update {
                                Some(preset.enables_gaming_lock())
                            } else if qp_exiting_gaming {
                                Some(false)
                            } else if (fb.requested_mode == 40 || fb.requested_mode == 41)
                                && !newly_joined
                                && fb.feedback_seq > 2
                                && should_apply_legacy_gaming_lock_to_host_state(
                                    legacy_gaming_lock_suppress_until,
                                    cmd_now,
                                    prev_entry_gaming_lock,
                                    fb.requested_mode == 41,
                                )
                            {
                                Some(fb.requested_mode == 41)
                            } else {
                                None
                            };
                            if let Some(gaming_lock) = peer_gaming_lock_update {
                                if !gaming_lock && (preset_update.is_some() || qp_exiting_gaming) {
                                    for client in map.values_mut() {
                                        client.gaming_lock = false;
                                    }
                                } else if let Some(entry) = map.get_mut(&src_addr) {
                                    entry.gaming_lock = gaming_lock;
                                }
                            }
                        }

                        if usb_gen_changed {
                            usb_cache_generation = current_usb_gen;
                            for client in map.values_mut() {
                                client.is_usb = is_usb_subnet_ip(client.addr.ip());
                            }
                        }

                        telemetry
                            .active_clients_count
                            .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);

                        // Fast attack / paced release. A borderline link
                        // that alternates between 5% and 0% loss must not
                        // recreate the Opus encoder every 500 ms. Muted
                        // clients do not receive audio, so they cannot drive
                        // the governor.
                        let now_fb = Instant::now();
                        let was_all_usb = cached_all_usb;
                        let raw_worst = Self::sync_targets_and_telemetry(
                            &map,
                            &telemetry,
                            &mut cached_targets,
                            &mut cached_all_usb,
                            &mut cached_clean_wired_targets,
                            &mut cached_adaptive_wireless_targets,
                            Some(now_fb),
                        );
                        if !was_all_usb && cached_all_usb {
                            reset_governors_on_all_usb_transition(
                                raw_worst,
                                now_fb,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &telemetry,
                            );
                        }
                        cached_all_cap_ext = batch_has_capability_ext(&map, &cached_targets);
                        cached_clean_wired_cap_ext =
                            batch_has_capability_ext(&map, &cached_clean_wired_targets);
                        cached_adaptive_wireless_cap_ext =
                            batch_has_capability_ext(&map, &cached_adaptive_wireless_targets);
                        let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                            host_caps,
                            &map,
                            &cached_targets,
                            &cached_clean_wired_targets,
                            &cached_adaptive_wireless_targets,
                        );
                        cached_all_cipher_suite = all_cs;
                        cached_clean_wired_cipher_suite = cw_cs;
                        cached_adaptive_wireless_cipher_suite = aw_cs;
                        let fb_profile = QualityProfile::from_u8(
                            telemetry.quality_profile.load(Ordering::Relaxed),
                        );
                        let all_clients_muted = cached_targets.is_empty()
                            && telemetry.active_clients_count.load(Ordering::Relaxed) > 0;
                        if !was_dtx_active && !all_clients_muted {
                            let max_jitter_p95_us =
                                telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed);
                            update_smart_auto_governor_with_jitter(
                                raw_worst,
                                max_jitter_p95_us,
                                fb_profile,
                                cached_all_usb,
                                &mut loss_governor,
                                &mut probe_gate,
                                now_fb,
                            );
                            if fb_profile == QualityProfile::SmartAuto {
                                // Raw report drives the consecutive-window counter;
                                // the paced estimate keeps it armed through the hold.
                                // Only non-USB links feed p95 jitter so USB/ADB stalls
                                // can never arm `jitter_armed`, while severe USB loss
                                // still escalates to sf=4 when un-locked.
                                let eff_jitter_p95_us = if cached_all_usb {
                                    0
                                } else {
                                    max_jitter_p95_us
                                };
                                high_loss_gate.observe_with_jitter(
                                    raw_worst,
                                    loss_governor.value,
                                    eff_jitter_p95_us,
                                    now_fb,
                                );
                            }
                        }
                        clean_link_promoter.update(
                            raw_worst,
                            loss_governor.value,
                            telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                            cached_all_usb,
                            !cached_targets.is_empty(),
                            now_fb,
                        );
                    }

                    if allow_remote_commands {
                        // Compressed-codec backend selection from the phone UI:
                        // 21 selects bundled Opus RLD. Legacy command 20 (pure-
                        // Rust VBR) is deliberately ignored so an older client
                        // cannot flip the host back to VBR; the failure-driven
                        // VBR fallback in the TX loop stays fully intact.
                        if fb.requested_mode == 21 {
                            telemetry.prefer_opus.store(true, Ordering::Relaxed);
                        }

                        // Execute remote Bluetooth earbud media command (Play/Pause/Next/Prev) if present.
                        if (10..20).contains(&fb.requested_mode) {
                            let cmd = match fb.requested_mode {
                                10 => bt_optimization::RemoteMediaCommand::PlayPause,
                                11 => bt_optimization::RemoteMediaCommand::NextTrack,
                                12 => bt_optimization::RemoteMediaCommand::PrevTrack,
                                _ => bt_optimization::RemoteMediaCommand::None,
                            };
                            bt_optimization::execute_remote_media_command(cmd);
                        }

                        // Remote StreamPreset (42..=44), legacy quality-mode (1..=5),
                        // and bitrate (30..=34) selection.
                        if remote_profile_cmd_allowed {
                            let host_state_before = (
                                telemetry.stream_preset.load(Ordering::Relaxed),
                                telemetry.quality_profile.load(Ordering::Relaxed),
                                telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            );
                            if let Some(preset) = preset_update {
                                telemetry
                                    .stream_preset
                                    .store(preset.as_u8(), Ordering::Relaxed);
                                telemetry
                                    .host_gaming_lock
                                    .store(preset.enables_gaming_lock(), Ordering::Relaxed);
                                if !preset.enables_gaming_lock() {
                                    telemetry.client_gaming_lock.store(false, Ordering::Relaxed);
                                }
                                telemetry.quality_profile.store(
                                    preset.default_quality_profile() as u8,
                                    Ordering::Relaxed,
                                );
                            } else if (1..=5).contains(&fb.requested_mode) {
                                let qp = QualityProfile::from_u8(fb.requested_mode - 1);
                                let prev_preset = StreamPreset::from_u8(
                                    telemetry.stream_preset.load(Ordering::Relaxed),
                                );
                                telemetry
                                    .quality_profile
                                    .store(qp as u8, Ordering::Relaxed);
                                let derived_preset = stream_preset_for_quality_profile(
                                    qp,
                                    telemetry.host_gaming_lock.load(Ordering::Relaxed),
                                );
                                telemetry
                                    .stream_preset
                                    .store(derived_preset.as_u8(), Ordering::Relaxed);
                                if prev_preset == StreamPreset::Gaming
                                    && derived_preset != StreamPreset::Gaming
                                {
                                    telemetry.host_gaming_lock.store(false, Ordering::Relaxed);
                                    telemetry.client_gaming_lock.store(false, Ordering::Relaxed);
                                }
                            } else if fb.requested_mode == 40
                                && !newly_joined
                                && fb.feedback_seq > 2
                            {
                                if should_apply_legacy_gaming_lock_to_host_state(
                                    legacy_gaming_lock_suppress_until,
                                    cmd_now,
                                    prev_entry_gaming_lock,
                                    false,
                                ) {
                                    telemetry.host_gaming_lock.store(false, Ordering::Relaxed);
                                    if StreamPreset::from_u8(
                                        telemetry.stream_preset.load(Ordering::Relaxed),
                                    ) == StreamPreset::Gaming
                                    {
                                        telemetry
                                            .stream_preset
                                            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
                                    }
                                }
                            } else if fb.requested_mode == 41
                                && !newly_joined
                                && fb.feedback_seq > 2
                            {
                                if should_apply_legacy_gaming_lock_to_host_state(
                                    legacy_gaming_lock_suppress_until,
                                    cmd_now,
                                    prev_entry_gaming_lock,
                                    true,
                                ) {
                                    telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
                                }
                            } else {
                                let kbps = match fb.requested_mode {
                                    30 => Some(96u16),
                                    31 => Some(160),
                                    32 => Some(256),
                                    33 => Some(320),
                                    34 => Some(510),
                                    _ => None,
                                };
                                if let Some(kbps) = kbps {
                                    telemetry.target_bitrate_kbps.store(kbps, Ordering::Relaxed);
                                }
                            }
                            let host_state_after = (
                                telemetry.stream_preset.load(Ordering::Relaxed),
                                telemetry.quality_profile.load(Ordering::Relaxed),
                                telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            );
                            if host_state_after != host_state_before {
                                legacy_gaming_lock_suppress_until =
                                    Some(cmd_now + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW);
                            }
                        }
                    }

                    if newly_joined || fb.feedback_seq <= 2 {
                        send_host_state_packet(
                            &socket,
                            &[src_addr],
                            active_key_cache.as_ref(),
                            telemetry.stream_preset.load(Ordering::Relaxed),
                            telemetry.quality_profile.load(Ordering::Relaxed),
                            telemetry.host_gaming_lock.load(Ordering::Relaxed),
                            host_state_seq,
                        );
                        ever_sent_host_state = true;
                    }
                    if newly_joined {
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "join {} usb={} (total {})",
                                src_addr,
                                newly_joined_usb,
                                telemetry.active_clients_count.load(Ordering::Relaxed)
                            ),
                        );
                    }
                } else if len >= 8 && &ctrl_buf[..8] == CONTROL_MAGIC_CAPABILITY {
                    // Honor the kick cooldown so a recently kicked IP cannot
                    // probe capabilities or refresh its entry.
                    {
                        let kicked = kicked_clients.lock().unwrap_or_else(|e| e.into_inner());
                        if kicked
                            .get(&src_addr.ip())
                            .map(|until| *until > Instant::now())
                            .unwrap_or(false)
                        {
                            continue;
                        }
                    }
                    let active_key = active_key_cache.as_ref();
                    let negotiated = {
                        let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                        match apply_capability_probe_with_replay_guard(
                            &ctrl_buf[..len],
                            src_addr,
                            active_key,
                            &mut map,
                            &mut client_seen_cap_salts,
                        )
                        {
                            Ok(Some(caps)) => {
                                cached_all_cap_ext =
                                    batch_has_capability_ext(&map, &cached_targets);
                                cached_clean_wired_cap_ext =
                                    batch_has_capability_ext(&map, &cached_clean_wired_targets);
                                cached_adaptive_wireless_cap_ext = batch_has_capability_ext(
                                    &map,
                                    &cached_adaptive_wireless_targets,
                                );
                                let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                                    host_caps,
                                    &map,
                                    &cached_targets,
                                    &cached_clean_wired_targets,
                                    &cached_adaptive_wireless_targets,
                                );
                                cached_all_cipher_suite = all_cs;
                                cached_clean_wired_cipher_suite = cw_cs;
                                cached_adaptive_wireless_cipher_suite = aw_cs;
                                Some(caps)
                            }
                            Ok(None) => None,
                            Err(reason) => {
                                drop(map);
                                Self::note_rejected_handshake(&telemetry, reason);
                                continue;
                            }
                        }
                    };
                    if let Some(caps) = negotiated {
                        let mut probe_salt = [0u8; 16];
                        if len >= 32 {
                            probe_salt.copy_from_slice(&ctrl_buf[16..32]);
                        }
                        send_capability_ack(&socket, src_addr, active_key, caps, probe_salt);
                    }
                } else if len >= 8 && &ctrl_buf[..8] == CONTROL_MAGIC_BYE {
                    let mut map = clients.lock().unwrap_or_else(|e| e.into_inner());
                    let last_feedback_seq = if map.contains_key(&src_addr) {
                        Some(client_last_feedback_seq.get(&src_addr).copied().unwrap_or(0))
                    } else {
                        None
                    };
                    if !bye_packet_authorized_with_replay_guard(
                        src_addr,
                        &ctrl_buf[..len],
                        active_key_cache.as_ref(),
                        last_feedback_seq,
                        &mut consumed_byes,
                    ) {
                        drop(map);
                        Self::note_rejected_handshake(
                            &telemetry,
                            "unauthenticated non-loopback BYE while PIN encryption active",
                        );
                        continue;
                    }
                    if map.remove(&src_addr).is_some() {
                        client_last_feedback_seq.remove(&src_addr);
                        client_rtt_us.remove(&src_addr);
                        client_seen_cap_salts.remove(&src_addr);
                        let now_bye = Instant::now();
                        Self::recompute_max_client_rtt_us(
                            &map,
                            &client_rtt_us,
                            &telemetry,
                            now_bye,
                        );
                        telemetry
                            .active_clients_count
                            .store(map.len().min(u8::MAX as usize) as u8, Ordering::Relaxed);
                        let was_all_usb = cached_all_usb;
                        let raw_worst = Self::sync_targets_and_telemetry(
                            &map,
                            &telemetry,
                            &mut cached_targets,
                            &mut cached_all_usb,
                            &mut cached_clean_wired_targets,
                            &mut cached_adaptive_wireless_targets,
                            Some(now_bye),
                        );
                        cached_all_cap_ext = batch_has_capability_ext(&map, &cached_targets);
                        cached_clean_wired_cap_ext =
                            batch_has_capability_ext(&map, &cached_clean_wired_targets);
                        cached_adaptive_wireless_cap_ext =
                            batch_has_capability_ext(&map, &cached_adaptive_wireless_targets);
                        let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                            host_caps,
                            &map,
                            &cached_targets,
                            &cached_clean_wired_targets,
                            &cached_adaptive_wireless_targets,
                        );
                        cached_all_cipher_suite = all_cs;
                        cached_clean_wired_cipher_suite = cw_cs;
                        cached_adaptive_wireless_cipher_suite = aw_cs;
                        if map.is_empty() {
                            loss_governor = LossGovernor::new(now_bye);
                            high_loss_gate = HighLossWindowGate::new();
                            bt_coex_10ms_gate.reset();
                            telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
                            reset_probe_gate(&mut probe_gate, "no_clients");
                            clean_link_promoter.update(0, 0, false, false, false, tick_now);
                        } else if !was_all_usb && cached_all_usb {
                            reset_governors_on_all_usb_transition(
                                raw_worst,
                                now_bye,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &telemetry,
                            );
                        } else if cached_all_usb {
                            reset_probe_gate(&mut probe_gate, "all_usb");
                        }
                    }
                } else if is_legacy_v2_feedback(&ctrl_buf[..len])
                    || is_legacy_v2_packet(&ctrl_buf[..len])
                {
                    // Legacy v2 (0xA4 / ASULCTR2) peer tried to talk to a wire v3 host.
                    telemetry
                        .legacy_v2_mismatch_packets
                        .fetch_add(1, Ordering::Relaxed);
                    Self::note_rejected_handshake(&telemetry, "legacy v2 protocol mismatch");
                } else if len >= 8 && &ctrl_buf[..8] == b"ASULCTRL" {
                    // Legacy v1 (0.2.x) client tried to join a v3 host. Count
                    // the rejection so operators can spot version mismatches.
                    Self::note_rejected_handshake(&telemetry, "legacy v1 handshake");
                }
            }

            // 2b. Expire clients that stopped sending HELLO/feedback, and refresh lock-free cached_targets
            if last_client_sweep.elapsed() >= Duration::from_secs(1) {
                last_client_sweep = Instant::now();
                join_override_grace.retain(|_, until| *until > last_client_sweep);
                if let Some(mut map) = try_lock_recover(&clients) {
                    let before = map.len();
                    map.retain(|_, client| client.last_seen.elapsed() < Duration::from_secs(10));
                    client_last_feedback_seq.retain(|addr, _| map.contains_key(addr));
                    client_rtt_us.retain(|addr, _| map.contains_key(addr));
                    Self::recompute_max_client_rtt_us(
                        &map,
                        &client_rtt_us,
                        &telemetry,
                        last_client_sweep,
                    );
                    client_seen_cap_salts.retain(|addr, _| map.contains_key(addr));
                    if map.len() != before {
                        let expired = before - map.len();
                        let remaining = map.len();
                        telemetry
                            .active_clients_count
                            .store(remaining.min(u8::MAX as usize) as u8, Ordering::Relaxed);
                        audioshare_protocol::diagnostics::info(
                            "host-clients",
                            format!(
                                "expired {} idle client(s) (remaining {})",
                                expired, remaining
                            ),
                        );
                    }
                    let was_all_usb = cached_all_usb;
                    let now_sweep = Instant::now();
                    let raw_worst = Self::sync_targets_and_telemetry(
                        &map,
                        &telemetry,
                        &mut cached_targets,
                        &mut cached_all_usb,
                        &mut cached_clean_wired_targets,
                        &mut cached_adaptive_wireless_targets,
                        Some(now_sweep),
                    );
                    cached_all_cap_ext = batch_has_capability_ext(&map, &cached_targets);
                    cached_clean_wired_cap_ext =
                        batch_has_capability_ext(&map, &cached_clean_wired_targets);
                    cached_adaptive_wireless_cap_ext =
                        batch_has_capability_ext(&map, &cached_adaptive_wireless_targets);
                    let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                        host_caps,
                        &map,
                        &cached_targets,
                        &cached_clean_wired_targets,
                        &cached_adaptive_wireless_targets,
                    );
                    cached_all_cipher_suite = all_cs;
                    cached_clean_wired_cipher_suite = cw_cs;
                    cached_adaptive_wireless_cipher_suite = aw_cs;
                    let raw_worst_for_promo = if map.is_empty() {
                        // Reset the loss governor once all clients have left so
                        // a new clean session never inherits a stale 12-90 s hold.
                        loss_governor = LossGovernor::new(now_sweep);
                        high_loss_gate = HighLossWindowGate::new();
                        bt_coex_10ms_gate.reset();
                        telemetry.bt_10ms_gate_active.store(false, Ordering::Relaxed);
                        reset_probe_gate(&mut probe_gate, "no_clients");
                        0
                    } else {
                        if !was_all_usb && cached_all_usb {
                            reset_governors_on_all_usb_transition(
                                raw_worst,
                                now_sweep,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &telemetry,
                            );
                        }
                        // Only include clients with fresh feedback (< 3 s) so a
                        // crashed/disconnecting lossy peer cannot re-arm a 90 s
                        // hold for 9 seconds while waiting for the 10 s expiry.
                        let sweep_profile = QualityProfile::from_u8(
                            telemetry.quality_profile.load(Ordering::Relaxed),
                        );
                        let all_clients_muted = cached_targets.is_empty()
                            && telemetry.active_clients_count.load(Ordering::Relaxed) > 0;
                        if !was_dtx_active && !all_clients_muted {
                            let max_jitter_p95_us =
                                telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed);
                            update_smart_auto_governor_with_jitter(
                                raw_worst,
                                max_jitter_p95_us,
                                sweep_profile,
                                cached_all_usb,
                                &mut loss_governor,
                                &mut probe_gate,
                                now_sweep,
                            );
                        }
                        high_loss_gate.sync_governor(loss_governor.value);
                        raw_worst
                    };
                    clean_link_promoter.update(
                        raw_worst_for_promo,
                        loss_governor.value,
                        telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0,
                        cached_all_usb,
                        !cached_targets.is_empty(),
                        now_sweep,
                    );
                }
            }

            // 2c. Evaluate the user-selected quality profile (re-evaluated every
            // packet so a UI change takes effect immediately, and so the
            // Smart Auto governor can adapt framing without restarting TX).
            let profile =
                QualityProfile::from_u8(telemetry.quality_profile.load(Ordering::Relaxed));
            if profile != last_profile
                || profile != QualityProfile::SmartAuto
                || cached_all_usb
            {
                let reason = if cached_all_usb {
                    "all_usb"
                } else {
                    "profile_change"
                };
                reset_probe_gate(&mut probe_gate, reason);
                if profile != QualityProfile::SmartAuto {
                    high_loss_gate = HighLossWindowGate::new();
                }
                last_profile = profile;
            }
            let selected_kbps = telemetry
                .target_bitrate_kbps
                .load(Ordering::Relaxed)
                .clamp(64, 510);
            // Framing/profile/bitrate decisions are factored into
            // `select_tx_profile` so the BT/gaming-lock guardrails are shared
            // with unit tests. Tier selection uses the governor's paced
            // estimate, not the raw last report, so a post-hold release walks
            // through Tier 1 instead of jumping straight from Tier 2 back to
            // lossless.
            let raw_gaming_lock = effective_raw_gaming_lock(
                telemetry.client_gaming_lock.load(Ordering::Relaxed),
                telemetry.host_gaming_lock.load(Ordering::Relaxed),
            );
            let bt_active = telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) > 0;
            let any_wifi = telemetry.any_wifi_client.load(Ordering::Relaxed);
            let worst_loss_permille = loss_governor.value;
            let all_clients_muted = cached_targets.is_empty()
                && telemetry.active_clients_count.load(Ordering::Relaxed) > 0;
            let bt_coex_10ms_active = if profile == QualityProfile::SmartAuto && any_wifi {
                bt_coex_10ms_gate.update_with_dtx(
                    bt_active,
                    worst_loss_permille,
                    was_dtx_active,
                    tick_now,
                )
            } else if profile == QualityProfile::SmartAuto && all_clients_muted {
                // Keep 10 ms BT coex gate state frozen while all connected
                // clients are muted (mirrors DTX silence; unmuting resumes smoothly).
                bt_coex_10ms_gate.armed
            } else {
                bt_coex_10ms_gate.reset();
                false
            };
            telemetry
                .bt_10ms_gate_active
                .store(bt_coex_10ms_active, Ordering::Relaxed);
            (dynamic_codec_mode, subframes_per_pkt, tx_bitrate_kbps) = select_tx_profile(
                profile,
                telemetry.configured_subframes_per_packet.load(Ordering::Relaxed),
                selected_kbps,
                worst_loss_permille,
                raw_gaming_lock,
                bt_active,
                any_wifi,
                cached_all_usb,
            );
            // Hold BT 2.4 GHz coex 10 ms (`sf=4`) framing across the Schmitt-trigger
            // deadband (`[10‰, 20‰)`) and 15 s minimum hold so loss oscillating
            // around 20‰ never ping-pongs `2 sf <-> 4 sf`.
            if bt_coex_10ms_active && subframes_per_pkt < 4 {
                dynamic_codec_mode = CodecMode::CompressedLowDelay;
                subframes_per_pkt = 4;
                tx_bitrate_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
            }
            // Sustained high-jitter low-loss Wi-Fi escalation: step Smart Auto
            // (from either StudioLosslessLpc or Opus sf=2) to Opus sf=4 (10 ms / 100 pps)
            // while `high_loss_gate.is_jitter_armed()` is active on non-USB,
            // non-gaming-locked Wi-Fi.
            let jitter_forced_lossless_exit = profile == QualityProfile::SmartAuto
                && !cached_all_usb
                && any_wifi
                && !(raw_gaming_lock && !bt_active)
                && !bt_active
                && high_loss_gate.is_jitter_armed()
                && subframes_per_pkt < 4;
            if profile == QualityProfile::SmartAuto
                && !cached_all_usb
                && any_wifi
                && !(raw_gaming_lock && !bt_active)
                && high_loss_gate.is_jitter_armed()
                && subframes_per_pkt < 4
            {
                dynamic_codec_mode = CodecMode::CompressedLowDelay;
                subframes_per_pkt = 4;
                tx_bitrate_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
            }
            // Hysteresis lives in session state, not in the pure 8-arg
            // `select_tx_profile` helper used by unit tests: a single lossy
            // feedback window must not jump Smart Auto from 5 ms to 10 ms.
            if profile == QualityProfile::SmartAuto
                && subframes_per_pkt == 4
                && !bt_coex_10ms_active
                && !high_loss_gate.allows_four_subframes()
            {
                subframes_per_pkt = 2;
                // Keep a 2-sf stream on the 2-sf intra-Opus rung (up to 224k,
                // ~148 B RED) instead of stranding it at the 4-sf floor.
                tx_bitrate_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
            }
            // Publish the bitrate actually driving the TX codec on every tick.
            // Diagnostics reports this instead of the raw UI selection.
            telemetry
                .effective_bitrate_kbps
                .store(tx_bitrate_kbps, Ordering::Relaxed);
            let use_pcm24 = should_use_pcm24(
                profile,
                dynamic_codec_mode,
                cached_all_usb,
                clean_link_promoter.is_master_24bit(),
            );
            // Compressed-codec backend selection. Opus is opt-in and only
            // replaces the payload of compressed profiles; lossless and
            // 24-bit modes are untouched. If encoder creation fails we stay
            // on the pure-Rust VBR path instead of dropping audio. Smart Auto
            // also keeps the encoder warm during Tier 0 so the first
            // compressed packet contains live lookahead audio rather than a
            // silent pre-roll; other lossless profiles still drop it.
            let prefer_opus = telemetry.prefer_opus.load(Ordering::Relaxed);
            let has_targets = !cached_targets.is_empty();
            if !prefer_opus {
                // A disabled backend must not pin a stale creation failure:
                // re-enabling Opus has to be allowed to try again.
                opus_retry.clear();
            }
            // A genuine failure used to latch Opus off for the whole session.
            // Now a single recreate is permitted once the 2 s backoff expires;
            // the slot is consumed only when the allocation below actually runs.
            let opus_retry_ok = !opus_retry.is_failed() || opus_retry.retry_due(tick_now);
            // Publish the *intended* codec mode here so the UI and the next
            // client see the right mode even during silence. The actual
            // OpusStreamEncoder allocation and all primary/FEC encoding are
            // deferred until after DTX silence is evaluated below; otherwise
            // Smart DTX allocated and discarded an encoder at 200 Hz for the
            // whole duration of PC silence.
            if prefer_opus
                && dynamic_codec_mode == CodecMode::CompressedLowDelay
                && opus_retry_ok
            {
                dynamic_codec_mode = CodecMode::OpusRld;
            }

            packet_interval = Duration::from_micros((2500 * subframes_per_pkt) as u64);
            telemetry
                .active_codec_mode
                .store(dynamic_codec_mode as u8, Ordering::Relaxed);
            telemetry
                .tx_subframes_per_packet
                .store(subframes_per_pkt as u8, Ordering::Relaxed);
            telemetry
                .tx_packet_interval_us
                .store((2500 * subframes_per_pkt) as u32, Ordering::Relaxed);
            // Codec/framing/intra-Opus-bitrate changes are rare and interesting;
            // the 200 Hz steady state must never touch the diagnostics ring.
            let codec_mode_byte = dynamic_codec_mode as u8;
            let subframes_byte = subframes_per_pkt as u8;
            let is_compressed_mode = matches!(
                dynamic_codec_mode,
                CodecMode::OpusRld | CodecMode::CompressedLowDelay
            );
            if codec_mode_byte != last_logged_codec_mode
                || subframes_byte != last_logged_subframes
                || (is_compressed_mode && tx_bitrate_kbps != last_logged_bitrate_kbps)
            {
                audioshare_protocol::diagnostics::info(
                    "host-tx",
                    format!(
                        "codec={} subframes={} interval_us={} bitrate={}kbps profile={:?}",
                        audioshare_protocol::latency::codec_mode_name(codec_mode_byte),
                        subframes_per_pkt,
                        2500 * subframes_per_pkt,
                        tx_bitrate_kbps,
                        profile,
                    ),
                );
                last_logged_codec_mode = codec_mode_byte;
                last_logged_subframes = subframes_byte;
                last_logged_bitrate_kbps = tx_bitrate_kbps;
            }

            // Wait until soundcard pushes a full packet of samples into `ring`,
            // or fall back to silence synthesis only if capture endpoint is truly idle >80ms.
            let needed_samples = subframes_per_pkt * SUBFRAME_STEREO_SAMPLES;
            if !use_test_tone {
                // Snapshot the wakeup sequence BEFORE reading the ring. A
                // producer that pushes between this load and the availability
                // check bumps the sequence, so `wait_bounded` sees the change
                // and returns immediately instead of losing the wakeup.
                let seen = capture_wakeup.current_seq();
                let avail = ring.available_samples();
                // Allow up to 24 subframes (60ms = 5760 samples) so normal 10-22ms OS callbacks
                // on Windows WASAPI and Linux PipeWire are NEVER discarded mid-callback!
                if avail > SUBFRAME_STEREO_SAMPLES * 24 {
                    telemetry
                        .capture_ring_overflows
                        .fetch_add(1, Ordering::Relaxed);
                    let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let mut dummy_rng = 1u32;
                    while ring.available_samples() > needed_samples + SUBFRAME_STEREO_SAMPLES * 4 {
                        ring.pop_exact_or_dither(&mut discard, &mut dummy_rng);
                    }
                    // Reset predictive FEC / LPC-RED / Opus state across the dropped gap
                    // and fade in the first kept subframe without advancing `seq`.
                    reset_capture_overflow_history(
                        &mut fec_hist_len,
                        &mut lpc_red_hist_len,
                        &mut opus_red,
                        &mut has_prev_subframe,
                        &mut prev_f32_subframe,
                    );
                    opus_encoder = None;
                    opus_last_active_at = None;
                    apply_overflow_fade_in = true;
                } else if avail < needed_samples {
                    let now_ms = start_instant.elapsed().as_millis() as u64;
                    let last_cb = capture_heartbeat_ms.load(Ordering::Relaxed);
                    // Linux PipeWire delivers 2.5-5 ms chunks; fall back to silence
                    // after 40 ms on track-change/suspend pauses instead of starving
                    // the client for 80 ms. Windows keeps 80 ms for 10-22 ms WASAPI.
                    let elapsed_cb = now_ms.saturating_sub(last_cb);
                    if elapsed_cb <= capture_idle_ms {
                        let rem_ms = capture_idle_ms.saturating_sub(elapsed_cb).clamp(1, 5);
                        capture_wakeup.wait_bounded(seen, Duration::from_millis(rem_ms));
                        continue;
                    }
                } else if !cached_all_usb {
                    // Pace a multi-packet OS callback BEFORE popping and
                    // sending. This check must compare against the previous
                    // packet: running it after the send (and before updating
                    // `last_tx_instant`) let every packet produced by one
                    // 10-20 ms callback leave in a 20 us microburst, then
                    // slept only after the ring was empty. Pure USB sessions
                    // skip this anti-burst sleep: a wired tether has no 802.11
                    // TX queue to overflow, so draining a callback burst at
                    // full speed only lowers latency.
                    let remaining_subframes = avail / SUBFRAME_STEREO_SAMPLES;
                    let min_gap = Duration::from_micros(capture_min_gap_us_for_mode(
                        subframes_per_pkt,
                        remaining_subframes,
                        raw_gaming_lock && !bt_active,
                    ));
                    let since_tx = last_tx_instant.elapsed();
                    if since_tx < min_gap {
                        std::thread::sleep(min_gap - since_tx);
                    }
                }
            }

            // Capture backlog at send time (0 in synthetic test-tone mode).
            let captured_subframes = ring.available_samples() / SUBFRAME_STEREO_SAMPLES;
            let raw_cap_us = (captured_subframes as u32).saturating_mul(2500);
            telemetry
                .capture_buffer_us
                .store(raw_cap_us, Ordering::Relaxed);
            capture_buf_ema_us = update_capture_buffer_ema_us(capture_buf_ema_us, raw_cap_us);
            telemetry
                .capture_buffer_ema_us
                .store(capture_buf_ema_us, Ordering::Relaxed);

            // 3. Collect Subframes
            let mut primary_cursor = 0usize;
            // Byte range of each length-prefixed subframe inside
            // `primary_bundle`, used by the MTU split fallback.
            let mut subframe_ranges = [(0usize, 0usize); 4];
            // FEC ADPCM copy of each subframe encoded in this packet. The
            // per-subframe split path uses [i-1] and [i-2] as its N-1/N-2.
            // Both f32 capture and i16 noise-shaped forms are collected for the
            // whole packet BEFORE the codec is chosen. A mid-packet Opus failure
            // can then rebuild every subframe as VBR instead of emitting a
            // mixed [Opus, VBR] datagram.
            let base_seq = seq;
            // The FEC snapshot and the Opus encoder allocation are taken after
            // DTX silence is evaluated (below), so a silent packet never builds
            // codec state nor discards FEC history.
            let mut packet_is_silent = true;
            let mut first_active_sub_idx: Option<usize> = None;
            let mut packet_max_vu_pct: u8 = 0;
            let mut packet_max_rms_f32: f32 = 0.0;

            for (sub_idx, f32_subframe) in f32_subframes
                .iter_mut()
                .take(subframes_per_pkt)
                .enumerate()
            {
                let mut dummy_rng = 1u32;

                if use_test_tone {
                    for i in 0..SUBFRAME_FRAMES {
                        let l = (tone_phase * 2.0 * std::f32::consts::PI * 440.0).sin() * 0.25;
                        let r = (tone_phase * 2.0 * std::f32::consts::PI * 554.37).sin() * 0.25;
                        f32_subframe[i * 2] = l;
                        f32_subframe[i * 2 + 1] = r;
                        tone_phase += 1.0 / (SAMPLE_RATE as f32);
                        if tone_phase >= 1.0 {
                            tone_phase -= 1.0;
                        }
                    }
                } else if !ring.pop_exact_or_dither(f32_subframe, &mut dummy_rng) {
                    f32_subframe.fill(0.0);
                }

                if apply_overflow_fade_in && sub_idx == 0 {
                    apply_raised_cosine_fade_in(f32_subframe, 32);
                    apply_overflow_fade_in = false;
                }

                // Inject 2.5ms Acoustic Latency Sonar Chirp if requested by user
                if telemetry.trigger_sonar_ping.swap(false, Ordering::Relaxed) {
                    audioshare_protocol::sync_and_eq::LatencySonar::inject_chirp(f32_subframe);
                    let now_us = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_micros() as u64;
                    telemetry
                        .sonar_tx_timestamp_us
                        .store(now_us, Ordering::Relaxed);
                }

                // Compute VU peak and DTX activity directly from `f32_subframe` so
                // OpusRld / 24-bit Master / DTX / idle paths skip redundant
                // 16-bit noise-shaped quantization.
                let mut peak_f32 = 0.0f32;
                let mut sum_sq_f32 = 0.0f32;
                for &s in f32_subframe.iter() {
                    if s.is_finite() {
                        let a = s.abs();
                        peak_f32 = peak_f32.max(a);
                        sum_sq_f32 += a * a;
                    }
                }
                peak_f32 = peak_f32.min(1.0);
                let rms_f32 = if !f32_subframe.is_empty() {
                    (sum_sq_f32 / f32_subframe.len() as f32).sqrt().min(1.0)
                } else {
                    0.0
                };
                packet_max_rms_f32 = packet_max_rms_f32.max(rms_f32);
                let vu_pct = (peak_f32.sqrt() * 100.0).min(100.0) as u8;
                packet_max_vu_pct = packet_max_vu_pct.max(vu_pct);

                // Studio Master 24-bit preserves -100 dBFS reverb tails
                // (`1.0e-5`); 16-bit / compressed paths use `-88.0 dBFS`
                // (`4.0e-5`) so quiet fades and acoustic tails are not chopped.
                let active_audio = is_subframe_audio_active(peak_f32, use_pcm24);
                if active_audio {
                    if first_active_sub_idx.is_none() {
                        first_active_sub_idx = Some(sub_idx);
                    }
                    packet_is_silent = false;
                    silent_subframes = 0;
                } else {
                    silent_subframes = silent_subframes.saturating_add(1);
                }

                // Zero-overhead tap for browser WebAudio party listeners: runs
                // before the `!has_targets` guard so browser listeners work even
                // with 0 UDP clients connected. Single relaxed atomic load when off.
                if web_listener.has_clients() {
                    web_listener.push_f32_subframe_with_volume(
                        f32_subframe,
                        telemetry.host_volume.load(Ordering::Relaxed),
                    );
                }

                seq = seq.wrapping_add(1);
            }
            telemetry
                .host_vu_peak_pct
                .store(packet_max_vu_pct, Ordering::Relaxed);
            virtual_mic::set_pc_loopback_rms(packet_max_rms_f32);

            // Evaluate DTX immediately after the collection loop finalized
            // `packet_is_silent` / `silent_subframes`. This MUST precede any
            // codec allocation or encoding: the old order allocated a fresh
            // OpusStreamEncoder, encoded the silent packet, then discarded the
            // encoder in the DTX branch below -- 200 allocations/sec of silence.
            let is_dtx_active = telemetry.enable_smart_dtx.load(Ordering::Relaxed)
                && packet_is_silent
                && silent_subframes > SMART_DTX_SILENT_SUBFRAMES;
            telemetry
                .dtx_silent_mode
                .store(is_dtx_active, Ordering::Relaxed);
            if was_dtx_active && !is_dtx_active {
                let fade_idx = first_active_sub_idx.unwrap_or(0);
                apply_raised_cosine_fade_in(&mut f32_subframes[fade_idx], 32);
            }

            // No receivers or Smart DTX silence: no codec state is needed.
            // VU/codec telemetry was published above and the DTX heartbeat and
            // packet pacer below keep running, but nothing is allocated here.
            if !has_targets || is_dtx_active {
                opus_encoder = None;
                opus_last_active_at = None;
                fec_hist_len = 0;
                lpc_red_hist_len = 0;
                has_prev_subframe = false;
                prev_f32_subframe.fill(0.0);
                // DTX silence entry (and zero-client standby) invalidates the
                // Opus RED ring: receivers reset their sequencer on the silence
                // heartbeat, so old blobs must never be replayed afterwards.
                opus_red.clear();
            }
            if !prefer_opus {
                opus_encoder = None;
                opus_last_active_at = None;
            }

            // Lazily allocate the Opus encoder only for a real, audible packet
            // with at least one receiver. Both zero-client standby and DTX
            // silence leave it None, so neither can trigger the old 200 Hz
            // alloc/drop cycle. When switching into Opus mid-stream, prime the
            // new encoder's 2.5 ms lookahead with the previous live subframe so
            // the first transmitted Opus frame does not drop to digital silence.
            if has_targets
                && !is_dtx_active
                && dynamic_codec_mode == CodecMode::OpusRld
                && opus_encoder.is_none()
                && opus_retry_ok
            {
                // Consume the single retry slot this backoff window grants.
                // After a fresh failure a new 2 s window starts, so a broken
                // encoder cannot be recreated on every 2.5 ms TX tick.
                opus_retry.take_retry(tick_now);
                #[cfg(test)]
                telemetry
                    .opus_encoder_allocs
                    .fetch_add(1, Ordering::Relaxed);
                let desired_complexity = recommended_context_opus_complexity(
                    OpusComplexity::try_from_u8(opus_complexity.load(Ordering::Acquire)),
                    cached_targets.len(),
                );
                opus_encoder =
                    OpusStreamEncoder::new_with_complexity(tx_bitrate_kbps, desired_complexity);
                applied_opus_complexity = desired_complexity;
                if opus_encoder.is_none() {
                    opus_retry.note_failure(tick_now);
                    opus_last_active_at = None;
                } else if has_prev_subframe {
                    warm_opus_lookahead(&mut opus_encoder, &prev_f32_subframe, tx_bitrate_kbps);
                }
            }
            if dynamic_codec_mode == CodecMode::OpusRld && opus_retry.is_failed() {
                // OpusStreamEncoder::new failed for a real audible packet:
                // fall back to the pure-Rust VBR path until the bounded retry
                // succeeds. Standby/silence never attempts allocation and keeps
                // publishing the intended mode.
                dynamic_codec_mode = CodecMode::CompressedLowDelay;
            }

            // Clients unconditionally ignore ADPCM FEC on Opus packets (the
            // 0 ms ADPCM backup jumps phase against the 2.5 ms Opus lookahead;
            // Opus heals gaps with phase-aligned CELT PLC). Encoding and
            // sending it wasted 248 B/packet ~= 397 kbps at 200 pps.
            let suppress_adpcm_fec = dynamic_codec_mode != CodecMode::CompressedLowDelay;
            let use_lpc_red_fec = should_use_lpc_red_fec(dynamic_codec_mode, cached_all_usb);
            if suppress_adpcm_fec {
                fec_hist_len = 0;
            }
            if !use_lpc_red_fec {
                lpc_red_hist_len = 0;
            }
            let prev_fec_head = fec_head;
            let prev_hist_len = if suppress_adpcm_fec {
                0
            } else {
                fec_hist_len
            };
            let send_n1 = prev_hist_len >= 1;
            let send_n2 = prev_hist_len >= 2;
            let prev_lpc_head = lpc_red_head;
            let prev_lpc_len = if use_lpc_red_fec { lpc_red_hist_len } else { 0 };
            let mut opus_entry_count = 0usize;

            // Encode only when at least one receiver is connected and the
            // packet is not being suppressed by Smart DTX. With zero targets
            // or during silence the collected samples still drive VU/DTX
            // telemetry and the pacing loop, but no codec state or datagram is
            // produced (the old code allocated a fresh OpusStreamEncoder on
            // every 2.5 ms idle or silent tick).
            if has_targets && !is_dtx_active {
                if dynamic_codec_mode == CodecMode::OpusRld {
                    if let Some(encoder) = opus_encoder.as_mut() {
                        let desired_complexity = recommended_context_opus_complexity(
                            OpusComplexity::try_from_u8(opus_complexity.load(Ordering::Acquire)),
                            cached_targets.len(),
                        );
                        if desired_complexity != applied_opus_complexity {
                            encoder.set_complexity_tier(desired_complexity);
                            applied_opus_complexity = desired_complexity;
                        }
                    }
                    let mut opus_ok = true;
                    if let Some(frame_size) = opus_frame_size_for_subframes(subframes_per_pkt) {
                        let opus_in: &[f32] = if subframes_per_pkt == 1 {
                            &f32_subframes[0][..]
                        } else {
                            for (sub_idx, sf) in
                                f32_subframes.iter().enumerate().take(subframes_per_pkt)
                            {
                                let dst_start = sub_idx * SUBFRAME_STEREO_SAMPLES;
                                opus_frame_f32[dst_start..dst_start + SUBFRAME_STEREO_SAMPLES]
                                    .copy_from_slice(sf);
                            }
                            &opus_frame_f32[..frame_size.stereo_samples()]
                        };
                        let opus_len = opus_encoder.as_mut().and_then(|encoder| {
                            encoder.encode_frame_f32(
                                opus_in,
                                frame_size,
                                tx_bitrate_kbps,
                                &mut primary_bundle[primary_cursor + 2..],
                            )
                        });
                        match opus_len {
                            Some(len) => {
                                let len_be = (len as u16).to_be_bytes();
                                primary_bundle[primary_cursor] = len_be[0];
                                primary_bundle[primary_cursor + 1] = len_be[1];
                                primary_cursor += 2 + len;
                                subframe_ranges[0] = (0, primary_cursor);
                                opus_entry_count = 1;
                            }
                            None => {
                                opus_encoder = None;
                                opus_retry.note_failure(tick_now);
                                dynamic_codec_mode = CodecMode::CompressedLowDelay;
                                primary_cursor = 0;
                                opus_ok = false;
                            }
                        }
                    } else {
                        for sub_idx in 0..subframes_per_pkt {
                            let entry_start = primary_cursor;
                            let opus_len = opus_encoder.as_mut().and_then(|encoder| {
                                encoder.encode_subframe_f32_for_bundle(
                                    &f32_subframes[sub_idx],
                                    tx_bitrate_kbps,
                                    subframes_per_pkt as u8,
                                    &mut primary_bundle[primary_cursor + 2..],
                                )
                            });
                            match opus_len {
                                Some(len) => {
                                    let len_be = (len as u16).to_be_bytes();
                                    primary_bundle[primary_cursor] = len_be[0];
                                    primary_bundle[primary_cursor + 1] = len_be[1];
                                    primary_cursor += 2 + len;
                                    subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                                }
                                None => {
                                    // One failed subframe invalidates the whole
                                    // packet: earlier subframes are Opus-tagged.
                                    // Drop the encoder, rewind the cursor and let
                                    // the loop below rebuild EVERY subframe as VBR.
                                    opus_encoder = None;
                                    // One transient encode error no longer latches
                                    // Opus off forever; retry once per backoff.
                                    opus_retry.note_failure(tick_now);
                                    dynamic_codec_mode = CodecMode::CompressedLowDelay;
                                    primary_cursor = 0;
                                    opus_ok = false;
                                    break;
                                }
                            }
                        }
                        if opus_ok {
                            opus_entry_count = subframes_per_pkt;
                        }
                    }
                    if opus_ok {
                        fec_hist_len = 0;
                        lpc_red_hist_len = 0;
                        opus_last_active_at = Some(tick_now);
                    }
                }

                if dynamic_codec_mode != CodecMode::OpusRld {
                    // VBR / 24-bit / lossless, or a full VBR rebuild after an
                    // Opus failure. `primary_cursor` is 0 on the rebuild path,
                    // so no stale Opus bytes can survive in the datagram.
                    for sub_idx in 0..subframes_per_pkt {
                        if use_pcm24 {
                            // 24-bit Master encodes from `f32_subframes`; fast-round
                            // only when Wi-Fi side-FEC backup is active (skipped on pure USB)
                            // without touching `noise_shaper` state.
                            if use_lpc_red_fec {
                                for (dst, &s) in i16_subframes[sub_idx]
                                    .iter_mut()
                                    .zip(f32_subframes[sub_idx].iter())
                                {
                                    *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                                }
                            }
                        } else {
                            noise_shaper.quantize_stereo_subframe(
                                &f32_subframes[sub_idx],
                                &mut i16_subframes[sub_idx],
                            );
                        }

                        let entry_start = primary_cursor;
                        let payload_start = primary_cursor + 2;
                        if dynamic_codec_mode == CodecMode::CompressedLowDelay {
                            encode_fec_subframe(&i16_subframes[sub_idx], &mut packet_fec[sub_idx]);

                            let enc_out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
                                (&mut primary_bundle
                                    [payload_start..payload_start + MAX_LOSSLESS_SUBFRAME_BYTES])
                                    .try_into()
                                    .unwrap();
                            let enc_len = encode_vbr_subframe(
                                &i16_subframes[sub_idx],
                                tx_bitrate_kbps,
                                enc_out,
                            );
                            let len_be = (enc_len as u16).to_be_bytes();
                            primary_bundle[primary_cursor] = len_be[0];
                            primary_bundle[primary_cursor + 1] = len_be[1];
                            primary_cursor = payload_start + enc_len;
                        } else if use_pcm24 {
                            // Keep SmartAuto's warm Opus lookahead primed while
                            // inside the 15 s cooldown window so a sudden Wi-Fi
                            // fade never drops to silence on entry into Opus.
                            if profile == QualityProfile::SmartAuto
                                && prefer_opus
                                && !cached_all_usb
                            {
                                warm_opus_lookahead(
                                    &mut opus_encoder,
                                    &f32_subframes[sub_idx],
                                    tx_bitrate_kbps,
                                );
                            }
                            // Encode from the original f32 samples (not the i16
                            // noise-shaper output) so the lower 8 bits carry
                            // genuine 24-bit resolution when available.
                            let enc_out: &mut [u8; MAX_LOSSLESS_PCM24_BYTES] =
                                (&mut primary_bundle
                                    [payload_start..payload_start + MAX_LOSSLESS_PCM24_BYTES])
                                    .try_into()
                                    .unwrap();
                            let enc_len = encode_lossless_pcm24_subframe(
                                &f32_subframes[sub_idx],
                                enc_out,
                            );
                            let len_be = (enc_len as u16).to_be_bytes();
                            primary_bundle[primary_cursor] = len_be[0];
                            primary_bundle[primary_cursor + 1] = len_be[1];
                            primary_cursor = payload_start + enc_len;

                            if use_lpc_red_fec {
                                let red_len = encode_lossless_side_fec(
                                    &i16_subframes[sub_idx],
                                    None,
                                    LPC_RED_SLOT_BUDGET_BYTES,
                                    &mut packet_lpc_red[sub_idx],
                                );
                                packet_lpc_red_lens[sub_idx] = red_len;
                            }
                        } else {
                            // Tier 0 of Smart Auto is lossless; keep Opus primed
                            // only during the 15 s cooldown after active Opus use.
                            if profile == QualityProfile::SmartAuto
                                && prefer_opus
                                && !cached_all_usb
                            {
                                warm_opus_lookahead(
                                    &mut opus_encoder,
                                    &f32_subframes[sub_idx],
                                    tx_bitrate_kbps,
                                );
                            }
                            let enc_out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
                                (&mut primary_bundle
                                    [payload_start..payload_start + MAX_LOSSLESS_SUBFRAME_BYTES])
                                    .try_into()
                                    .unwrap();
                            let enc_len =
                                encode_lossless_subframe(&i16_subframes[sub_idx], enc_out);
                            let len_be = (enc_len as u16).to_be_bytes();
                            primary_bundle[primary_cursor] = len_be[0];
                            primary_bundle[primary_cursor + 1] = len_be[1];
                            primary_cursor = payload_start + enc_len;

                            if use_lpc_red_fec {
                                let red_len = encode_lossless_side_fec(
                                    &i16_subframes[sub_idx],
                                    Some(&primary_bundle[payload_start..payload_start + enc_len]),
                                    LPC_RED_SLOT_BUDGET_BYTES,
                                    &mut packet_lpc_red[sub_idx],
                                );
                                packet_lpc_red_lens[sub_idx] = red_len;
                            }
                        }
                        subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                    }
                    // Leaving Opus for any non-SmartAuto-Tier0 profile (e.g.
                    // manual StudioLossless / 24-bit / VBR): drop the stale
                    // Opus encoder immediately. For SmartAuto Tier 0, cool down
                    // and drop the idle warm encoder after 15 s of spotless lossless.
                    let keep_warm_for_smart_auto = profile == QualityProfile::SmartAuto
                        && dynamic_codec_mode == CodecMode::StudioLosslessLpc
                        && prefer_opus
                        && !cached_all_usb
                        && opus_last_active_at
                            .map(|t| tick_now.saturating_duration_since(t) < OPUS_WARM_IDLE_COOLDOWN)
                            .unwrap_or(false);
                    if !keep_warm_for_smart_auto {
                        opus_encoder = None;
                        opus_last_active_at = None;
                    }
                }
                prev_f32_subframe = f32_subframes[subframes_per_pkt - 1];
                has_prev_subframe = true;
            } else if profile != QualityProfile::SmartAuto {
                // Leaving compressed/SmartAuto: drop the codec state so a
                // later compressed period starts clean.
                opus_encoder = None;
                opus_last_active_at = None;
            }

            // If an Opus encode failed mid-packet we fell back to VBR above;
            // publish the mode that matches the payload actually built.
            telemetry
                .active_codec_mode
                .store(dynamic_codec_mode as u8, Ordering::Relaxed);
            if profile == QualityProfile::SmartAuto && !cached_all_usb {
                let has_connected_clients =
                    has_targets || telemetry.active_clients_count.load(Ordering::Relaxed) > 0;
                if has_connected_clients {
                    if !has_targets || is_dtx_active {
                        probe_gate.observe_dtx_silence(tick_now);
                    } else if probe_gate.observe_tx_mode_with_jitter(
                        dynamic_codec_mode,
                        worst_loss_permille,
                        jitter_forced_lossless_exit,
                        tick_now,
                    ) {
                        audioshare_protocol::diagnostics::info(
                            "host-tx",
                            format!(
                                "lossless_lockout=engaged duration_s={} fast_collapses={} worst_loss_permille={}",
                                SMART_AUTO_LOSSLESS_LOCKOUT.as_secs(),
                                probe_gate.fast_collapses,
                                worst_loss_permille,
                            ),
                        );
                    }
                }
            }

            // Opus RED [P-1]/[P-2] is attached only while the *effective wire*
            // mode is OpusRld and at least one unmuted client is on Wi-Fi.
            // `cached_all_usb` is derived from the live client map (no new
            // telemetry field): wired USB has no 802.11 loss to heal. Clearing
            // the ring whenever this gate is off also implements "reset on
            // switching away from OpusRld" — a later return ramps up from an
            // empty ring instead of replaying blobs from a stale session.
            let opus_red_active = dynamic_codec_mode == CodecMode::OpusRld && !cached_all_usb;
            if !opus_red_active {
                opus_red.clear();
            }

            let tx_timestamp_us = start_instant.elapsed().as_micros() as u32;
            let active_key = active_key_cache.as_ref();

            // `is_dtx_active` was evaluated right after subframe collection,
            // before any encoder allocation or encoding work.
            let mut sent_any = false;
            let mut primary_sent_any = false;
            let mut tx_packet_started_at: Option<Instant> = None;
            if is_dtx_active {
                // Receivers drop their Opus decoder and sequencer state on
                // SilenceHeartbeat; reset the sender's codec/FEC history to match.
                opus_encoder = None;
                opus_last_active_at = None;
                fec_hist_len = 0;
                lpc_red_hist_len = 0;
                let heartbeat_now = Instant::now();
                // Force an immediate SilenceHeartbeat on DTX entry plus one
                // confirmation heartbeat on the next tick so a single dropped
                // Wi-Fi packet never leaves the client burning 200 ms of PLC.
                let entering_dtx = !was_dtx_active;
                let send_dtx = entering_dtx
                    || dtx_entry_confirm_pending
                    || dtx_heartbeat_due(last_dtx_heartbeat, heartbeat_now);
                if send_dtx {
                    dtx_entry_confirm_pending = entering_dtx;
                    last_dtx_heartbeat = heartbeat_now;
                    tx_packet_started_at = Some(Instant::now());
                    let hdr = WireHeader {
                        mode: CodecMode::SilenceHeartbeat,
                        subframe_count: subframes_per_pkt as u8,
                        encrypted: active_key.is_some(),
                        sequence: base_seq,
                        tx_timestamp_us,
                        primary_len: 0,
                        fec_n1_len: 0,
                        fec_n2_len: 0,
                        host_volume: telemetry.host_volume.load(Ordering::Relaxed),
                        // Broadcast max group delay (in 2ms units) when Multi-Device Acoustic Sync is enabled,
                        // or 0 when Independent Lowest-Latency Mode is selected!
                        stream_id: if should_broadcast_group_sync(
                            telemetry.enable_group_sync.load(Ordering::Relaxed),
                            cached_targets.len(),
                        )
                        {
                            let total_sync_ms = telemetry
                                .max_client_downstream_delay_ms
                                .load(Ordering::Relaxed)
                                .saturating_add(
                                    telemetry.manual_group_sync_trim_ms.load(Ordering::Relaxed),
                                );
                            (total_sync_ms / 2).min(255) as u8
                        } else {
                            0
                        },
                        header_crc16: 0,
                    };
                    let dtx_key = active_key_pair
                        .as_ref()
                        .map(|p| p.for_suite(cached_all_cipher_suite));
                    sent_any = pack_and_send(
                        &socket,
                        &mut datagram,
                        hdr,
                        cached_all_cap_ext,
                        &[],
                        &[],
                        &[],
                        dtx_key,
                        &cached_targets,
                        &telemetry,
                        any_peer_has_send_errors,
                        &mut send_outcomes,
                    );
                    if let Some((all_ce, cw_ce, aw_ce)) = reconcile_peer_send_outcomes(
                        &send_outcomes,
                        &clients,
                        &telemetry,
                        &mut cached_targets,
                        &mut cached_all_usb,
                        &mut cached_clean_wired_targets,
                        &mut cached_adaptive_wireless_targets,
                        &mut loss_governor,
                        &mut high_loss_gate,
                        &mut bt_coex_10ms_gate,
                        &mut probe_gate,
                        &mut any_peer_has_send_errors,
                    ) {
                        cached_all_cap_ext = all_ce;
                        cached_clean_wired_cap_ext = cw_ce;
                        cached_adaptive_wireless_cap_ext = aw_ce;
                        let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                        let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                            host_caps,
                            &map,
                            &cached_targets,
                            &cached_clean_wired_targets,
                            &cached_adaptive_wireless_targets,
                        );
                        cached_all_cipher_suite = all_cs;
                        cached_clean_wired_cipher_suite = cw_cs;
                        cached_adaptive_wireless_cipher_suite = aw_cs;
                    }
                }
                telemetry
                    .dual_tier_fanout_active
                    .store(false, Ordering::Relaxed);
                was_dtx_active = true;
            } else if has_targets {
                was_dtx_active = false;
                dtx_entry_confirm_pending = false;
                // Anchor pacing to the START of packet transmission (before
                // any `SplitPerSubframe` 1 ms inter-split sleep) so 24-bit
                // Wi-Fi splitting never adds >5 ms per 5 ms audio cycle.
                tx_packet_started_at = Some(Instant::now());
                let hdr = WireHeader {
                    mode: dynamic_codec_mode,
                    subframe_count: subframes_per_pkt as u8,
                    encrypted: active_key.is_some(),
                    sequence: base_seq,
                    tx_timestamp_us,
                    primary_len: 0,
                    fec_n1_len: 0,
                    fec_n2_len: 0,
                    host_volume: telemetry.host_volume.load(Ordering::Relaxed),
                    // Broadcast max group delay (in 2ms units) when Multi-Device Acoustic Sync is enabled,
                    // or 0 when Independent Lowest-Latency Mode is selected!
                    stream_id: if should_broadcast_group_sync(
                        telemetry.enable_group_sync.load(Ordering::Relaxed),
                        cached_targets.len(),
                    )
                    {
                        let total_sync_ms = telemetry
                            .max_client_downstream_delay_ms
                            .load(Ordering::Relaxed)
                            .saturating_add(
                                telemetry.manual_group_sync_trim_ms.load(Ordering::Relaxed),
                            );
                        (total_sync_ms / 2).min(255) as u8
                    } else {
                        0
                    },
                    header_crc16: 0,
                };
                // Pack paired 4-subframe ADPCM FEC ([N-1,N-3] + [N-2,N-4]) on
                // 4-sf framing AND opportunistically on 2-sf framing whenever
                // the full 496-byte pair fits inside the safe UDP MTU (e.g.
                // LPC-compressed 16-bit Lossless and Adaptive VBR), unless a
                // fast Lossless->Opus collapse suppressed opportunistic pair_fec.
                // Disable 4-frame pair_fec for 24-bit PCM so bundles stay under
                // 1380 B whenever possible.
                let pair_fec = dynamic_codec_mode == CodecMode::CompressedLowDelay
                    && !use_pcm24
                    && !probe_gate.should_suppress_pair_fec()
                    && (subframes_per_pkt == 4
                        || (subframes_per_pkt >= 2
                            && datagram_fits(
                                primary_cursor,
                                active_key.is_some(),
                                ADPCM_FEC_BYTES * 4,
                            )));
                // OpusRld on Wi-Fi attaches exact prior Opus packets (`TAG_OPUS_RED`
                // with u16 lengths); StudioLosslessLpc attaches stateless Hybrid
                // Exact-LPC / 9-bit LPC-RED (`TAG_LPC_RED`); VBR fallback retains
                // ADPCM FEC; OpusRld on pure USB leaves both slots empty.
                let (full_n1, full_n2): (&[u8], &[u8]) = if opus_red_active {
                    let (red_d1, red_d2) = opus_red_strides_for_link_with_bt(
                        loss_governor.value,
                        subframes_per_pkt,
                        telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed),
                        telemetry
                            .max_client_owd_gradient_ms_x10
                            .load(Ordering::Relaxed),
                        bt_active,
                    );
                    opus_red.fec_slices_with_strides(red_d1, red_d2)
                } else if use_lpc_red_fec {
                    let lpc_i0 = prev_lpc_head & 3;
                    let lpc_i1 = (prev_lpc_head + 1) & 3;
                    let n1 = if prev_lpc_len >= 1 {
                        &lpc_red_hist[lpc_i0][..lpc_red_hist_lens[lpc_i0]]
                    } else {
                        &[]
                    };
                    let n2 = if prev_lpc_len >= 2 {
                        &lpc_red_hist[lpc_i1][..lpc_red_hist_lens[lpc_i1]]
                    } else {
                        &[]
                    };
                    (n1, n2)
                } else if suppress_adpcm_fec {
                    (&[], &[])
                } else {
                    let (n1_len, n2_len) = pack_fec_history_ring(
                        pair_fec,
                        &fec_hist,
                        prev_fec_head,
                        prev_hist_len,
                        &mut fec_pair_1,
                        &mut fec_pair_2,
                    );
                    (&fec_pair_1[..n1_len], &fec_pair_2[..n2_len])
                };
                let mut plan = plan_datagram_with_fec(
                    primary_cursor,
                    active_key.is_some(),
                    full_n1.len(),
                    full_n2.len(),
                );
                // A single native 5 ms / 10 ms Opus frame cannot be split across
                // subframes; if primary + RED ever exceeded MTU, drop RED while
                // strictly enforcing `<= MAX_SAFE_UDP_PAYLOAD`.
                if dynamic_codec_mode == CodecMode::OpusRld
                    && opus_entry_count == 1
                    && plan == DatagramPlan::SplitPerSubframe
                {
                    plan = DatagramPlan::Single {
                        n1: false,
                        n2: false,
                    };
                }
                let fanout_plan = plan_dual_tier_fanout(
                    profile,
                    dynamic_codec_mode,
                    cached_clean_wired_targets.len(),
                    cached_adaptive_wireless_targets.len(),
                );
                let dual_tier_active = matches!(fanout_plan, DualTierFanoutPlan::DualTier { .. });
                telemetry
                    .dual_tier_fanout_active
                    .store(dual_tier_active, Ordering::Relaxed);
                if dual_tier_active != last_logged_dual_tier {
                    audioshare_protocol::diagnostics::info(
                        "host-tx",
                        format!(
                            "dual_tier_fanout={} clean_wired={} adaptive_wireless={} wireless_codec={:?}",
                            dual_tier_active,
                            cached_clean_wired_targets.len(),
                            cached_adaptive_wireless_targets.len(),
                            dynamic_codec_mode,
                        ),
                    );
                    last_logged_dual_tier = dual_tier_active;
                }
                let (primary_targets, primary_cap_ext, primary_cipher_suite): (
                    &[SocketAddr],
                    bool,
                    CipherSuite,
                ) = if dual_tier_active {
                    (
                        &cached_adaptive_wireless_targets,
                        cached_adaptive_wireless_cap_ext,
                        cached_adaptive_wireless_cipher_suite,
                    )
                } else {
                    (&cached_targets, cached_all_cap_ext, cached_all_cipher_suite)
                };

                match plan {
                    DatagramPlan::Single { n1, n2 } => {
                        let f1_slice = if n1 { full_n1 } else { &[] };
                        let f2_slice = if n2 { full_n2 } else { &[] };
                        let primary_key = active_key_pair
                            .as_ref()
                            .map(|p| p.for_suite(primary_cipher_suite));
                        let explicit_depth = bundle_depth.load(Ordering::Acquire);
                        let cinema_active = cinema_sync_active.load(Ordering::Relaxed);
                        let worst_loss_permille = telemetry
                            .max_client_true_loss_permille
                            .load(Ordering::Relaxed);
                        let bundle_loss_tripped = bundle_loss_gate.update(worst_loss_permille);
                        let primary_payload_to_send: &[u8] = if !bundle_loss_tripped
                            && (explicit_depth > 1 || cinema_active || bt_active)
                        {
                            let eff_depth = {
                                let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                                let all_bt = all_targets_bt_a2dp(&map, primary_targets);
                                let target_depth = apply_bundle_loss_gate(
                                    recommended_context_bundle_depth(
                                        explicit_depth,
                                        cinema_active,
                                        all_bt,
                                    ),
                                    bundle_loss_tripped,
                                );
                                effective_batch_bundle_depth(
                                    target_depth,
                                    host_caps,
                                    &map,
                                    primary_targets,
                                )
                            };
                            select_primary_bundle_payload(
                                &primary_bundle[..primary_cursor],
                                &subframe_ranges[..subframes_per_pkt],
                                eff_depth,
                                primary_key.is_some(),
                                f1_slice.len().saturating_add(f2_slice.len()),
                                &mut wire_bundle_buf,
                            )
                        } else {
                            &primary_bundle[..primary_cursor]
                        };
                        sent_any = pack_and_send(
                            &socket,
                            &mut datagram,
                            hdr,
                            primary_cap_ext,
                            primary_payload_to_send,
                            f1_slice,
                            f2_slice,
                            primary_key,
                            primary_targets,
                            &telemetry,
                            any_peer_has_send_errors,
                            &mut send_outcomes,
                        );
                        if let Some((all_ce, cw_ce, aw_ce)) = reconcile_peer_send_outcomes(
                            &send_outcomes,
                            &clients,
                            &telemetry,
                            &mut cached_targets,
                            &mut cached_all_usb,
                            &mut cached_clean_wired_targets,
                            &mut cached_adaptive_wireless_targets,
                            &mut loss_governor,
                            &mut high_loss_gate,
                            &mut bt_coex_10ms_gate,
                            &mut probe_gate,
                            &mut any_peer_has_send_errors,
                        ) {
                            cached_all_cap_ext = all_ce;
                            cached_clean_wired_cap_ext = cw_ce;
                            cached_adaptive_wireless_cap_ext = aw_ce;
                            let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                            let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                                host_caps,
                                &map,
                                &cached_targets,
                                &cached_clean_wired_targets,
                                &cached_adaptive_wireless_targets,
                            );
                            cached_all_cipher_suite = all_cs;
                            cached_clean_wired_cipher_suite = cw_cs;
                            cached_adaptive_wireless_cipher_suite = aw_cs;
                        }
                    }
                    DatagramPlan::SplitPerSubframe => {
                        // Two incompressible 24-bit or 16-bit subframes can exceed
                        // the MTU with FEC attached. Keep the audio by sending one
                        // subframe per datagram, with the FEC history re-based to
                        // each new packet sequence and bounded to <= 1380 B.
                        for (split_idx, &(start, end)) in
                            subframe_ranges.iter().take(subframes_per_pkt).enumerate()
                        {
                            let mut split_hdr = hdr;
                            split_hdr.subframe_count = 1;
                            split_hdr.sequence = base_seq.wrapping_add(split_idx as u16);
                            // Split datagrams are sent back-to-back (~20 us apart).
                            // Stamping them +2500 us injected 2.5 ms of fake RFC
                            // 3550 jitter; stamp the actual send wall clock.
                            split_hdr.tx_timestamp_us = start_instant.elapsed().as_micros() as u32;

                            let (cand_n1, cand_n2): (&[u8], &[u8]) = if use_lpc_red_fec {
                                let lpc_i0 = prev_lpc_head & 3;
                                let lpc_i1 = (prev_lpc_head + 1) & 3;
                                let n1 = if split_idx == 0 {
                                    if prev_lpc_len >= 1 {
                                        &lpc_red_hist[lpc_i0][..lpc_red_hist_lens[lpc_i0]]
                                    } else {
                                        &[]
                                    }
                                } else {
                                    &packet_lpc_red[split_idx - 1]
                                        [..packet_lpc_red_lens[split_idx - 1]]
                                };
                                let n2 = if split_idx == 0 {
                                    if prev_lpc_len >= 2 {
                                        &lpc_red_hist[lpc_i1][..lpc_red_hist_lens[lpc_i1]]
                                    } else {
                                        &[]
                                    }
                                } else if split_idx == 1 {
                                    if prev_lpc_len >= 1 {
                                        &lpc_red_hist[lpc_i0][..lpc_red_hist_lens[lpc_i0]]
                                    } else {
                                        &[]
                                    }
                                } else {
                                    &packet_lpc_red[split_idx - 2]
                                        [..packet_lpc_red_lens[split_idx - 2]]
                                };
                                (n1, n2)
                            } else if suppress_adpcm_fec {
                                (&[], &[])
                            } else {
                                let fec_i0 = prev_fec_head & 3;
                                let fec_i1 = (prev_fec_head + 1) & 3;
                                let fec = split_packet_fec(
                                    split_idx,
                                    send_n1,
                                    send_n2,
                                    &fec_hist[fec_i0],
                                    &fec_hist[fec_i1],
                                    &packet_fec,
                                );
                                (
                                    if fec.want_n1 { fec.n1 } else { &[] },
                                    if fec.want_n2 { fec.n2 } else { &[] },
                                )
                            };
                            let (n1, n2) = match plan_datagram_with_fec(
                                end - start,
                                active_key.is_some(),
                                cand_n1.len(),
                                cand_n2.len(),
                            ) {
                                DatagramPlan::Single { n1, n2 } => (n1, n2),
                                DatagramPlan::SplitPerSubframe => (false, false),
                            };
                            let f1_slice = if n1 { cand_n1 } else { &[] };
                            let f2_slice = if n2 { cand_n2 } else { &[] };
                            let (split_targets, split_cap_ext, split_cipher_suite): (
                                &[SocketAddr],
                                bool,
                                CipherSuite,
                            ) = if dual_tier_active {
                                (
                                    &cached_adaptive_wireless_targets,
                                    cached_adaptive_wireless_cap_ext,
                                    cached_adaptive_wireless_cipher_suite,
                                )
                            } else {
                                (&cached_targets, cached_all_cap_ext, cached_all_cipher_suite)
                            };
                            if split_targets.is_empty() {
                                break;
                            }
                            let split_key = active_key_pair
                                .as_ref()
                                .map(|p| p.for_suite(split_cipher_suite));
                            sent_any |= pack_and_send(
                                &socket,
                                &mut datagram,
                                split_hdr,
                                split_cap_ext,
                                &primary_bundle[start..end],
                                f1_slice,
                                f2_slice,
                                split_key,
                                split_targets,
                                &telemetry,
                                any_peer_has_send_errors,
                                &mut send_outcomes,
                            );
                            if let Some((all_ce, cw_ce, aw_ce)) = reconcile_peer_send_outcomes(
                                &send_outcomes,
                                &clients,
                                &telemetry,
                                &mut cached_targets,
                                &mut cached_all_usb,
                                &mut cached_clean_wired_targets,
                                &mut cached_adaptive_wireless_targets,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &mut any_peer_has_send_errors,
                            ) {
                                cached_all_cap_ext = all_ce;
                                cached_clean_wired_cap_ext = cw_ce;
                                cached_adaptive_wireless_cap_ext = aw_ce;
                                let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                                let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                                    host_caps,
                                    &map,
                                    &cached_targets,
                                    &cached_clean_wired_targets,
                                    &cached_adaptive_wireless_targets,
                                );
                                cached_all_cipher_suite = all_cs;
                                cached_clean_wired_cipher_suite = cw_cs;
                                cached_adaptive_wireless_cipher_suite = aw_cs;
                            }
                            let active_split_empty = if dual_tier_active {
                                cached_adaptive_wireless_targets.is_empty()
                            } else {
                                cached_targets.is_empty()
                            };
                            if active_split_empty {
                                break;
                            }
                        }
                    }
                }

                primary_sent_any = sent_any;

                // Secondary CleanWired lossless fanout when mixed USB + congested Wi-Fi
                // peers are active under SmartAuto. Skipped completely on the single-tier
                // fast path (zero extra encode or allocation overhead).
                if let DualTierFanoutPlan::DualTier {
                    clean_wired_codec,
                    clean_wired_timestamp_offset_us,
                    ..
                } = fanout_plan
                {
                    let mut clean_cursor = 0usize;
                    for sub_idx in 0..subframes_per_pkt {
                        dual_lossless_noise_shaper.quantize_stereo_subframe(
                            &f32_subframes[sub_idx],
                            &mut i16_subframes[sub_idx],
                        );
                        let entry_start = clean_cursor;
                        let payload_start = clean_cursor + 2;
                        let enc_out: &mut [u8; MAX_LOSSLESS_SUBFRAME_BYTES] =
                            (&mut dual_lossless_bundle
                                [payload_start..payload_start + MAX_LOSSLESS_SUBFRAME_BYTES])
                                .try_into()
                                .unwrap();
                        let enc_len =
                            encode_lossless_subframe(&i16_subframes[sub_idx], enc_out);
                        let len_be = (enc_len as u16).to_be_bytes();
                        dual_lossless_bundle[clean_cursor] = len_be[0];
                        dual_lossless_bundle[clean_cursor + 1] = len_be[1];
                        clean_cursor = payload_start + enc_len;
                        dual_lossless_ranges[sub_idx] = (entry_start, clean_cursor);
                    }
                    let mut clean_hdr = hdr;
                    clean_hdr.mode = clean_wired_codec;
                    clean_hdr.tx_timestamp_us = dual_tier_secondary_timestamp_us(
                        tx_timestamp_us,
                        clean_wired_timestamp_offset_us,
                    );
                    let mut clean_sent = false;
                    let clean_plan = if clean_wired_should_split_per_subframe(subframes_per_pkt) {
                        DatagramPlan::SplitPerSubframe
                    } else {
                        plan_datagram_with_fec(clean_cursor, active_key.is_some(), 0, 0)
                    };
                    match clean_plan {
                        DatagramPlan::Single { .. } => {
                            let clean_key = active_key_pair
                                .as_ref()
                                .map(|p| p.for_suite(cached_clean_wired_cipher_suite));
                            clean_sent = pack_and_send(
                                &socket,
                                &mut datagram,
                                clean_hdr,
                                cached_clean_wired_cap_ext,
                                &dual_lossless_bundle[..clean_cursor],
                                &[],
                                &[],
                                clean_key,
                                &cached_clean_wired_targets,
                                &telemetry,
                                any_peer_has_send_errors,
                                &mut send_outcomes,
                            );
                            if let Some((all_ce, cw_ce, aw_ce)) = reconcile_peer_send_outcomes(
                                &send_outcomes,
                                &clients,
                                &telemetry,
                                &mut cached_targets,
                                &mut cached_all_usb,
                                &mut cached_clean_wired_targets,
                                &mut cached_adaptive_wireless_targets,
                                &mut loss_governor,
                                &mut high_loss_gate,
                                &mut bt_coex_10ms_gate,
                                &mut probe_gate,
                                &mut any_peer_has_send_errors,
                            ) {
                                cached_all_cap_ext = all_ce;
                                cached_clean_wired_cap_ext = cw_ce;
                                cached_adaptive_wireless_cap_ext = aw_ce;
                                let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                                let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                                    host_caps,
                                    &map,
                                    &cached_targets,
                                    &cached_clean_wired_targets,
                                    &cached_adaptive_wireless_targets,
                                );
                                cached_all_cipher_suite = all_cs;
                                cached_clean_wired_cipher_suite = cw_cs;
                                cached_adaptive_wireless_cipher_suite = aw_cs;
                            }
                        }
                        DatagramPlan::SplitPerSubframe => {
                            for (split_idx, &(start, end)) in dual_lossless_ranges
                                .iter()
                                .take(subframes_per_pkt)
                                .enumerate()
                            {
                                if cached_clean_wired_targets.is_empty() {
                                    break;
                                }
                                let mut split_hdr = clean_hdr;
                                split_hdr.subframe_count = 1;
                                split_hdr.sequence = base_seq.wrapping_add(split_idx as u16);
                                split_hdr.tx_timestamp_us = dual_tier_secondary_timestamp_us(
                                    tx_timestamp_us,
                                    clean_wired_timestamp_offset_us + split_idx as u32,
                                );
                                let clean_key = active_key_pair
                                    .as_ref()
                                    .map(|p| p.for_suite(cached_clean_wired_cipher_suite));
                                clean_sent |= pack_and_send(
                                    &socket,
                                    &mut datagram,
                                    split_hdr,
                                    cached_clean_wired_cap_ext,
                                    &dual_lossless_bundle[start..end],
                                    &[],
                                    &[],
                                    clean_key,
                                    &cached_clean_wired_targets,
                                    &telemetry,
                                    any_peer_has_send_errors,
                                    &mut send_outcomes,
                                );
                                if let Some((all_ce, cw_ce, aw_ce)) = reconcile_peer_send_outcomes(
                                    &send_outcomes,
                                    &clients,
                                    &telemetry,
                                    &mut cached_targets,
                                    &mut cached_all_usb,
                                    &mut cached_clean_wired_targets,
                                    &mut cached_adaptive_wireless_targets,
                                    &mut loss_governor,
                                    &mut high_loss_gate,
                                    &mut bt_coex_10ms_gate,
                                    &mut probe_gate,
                                    &mut any_peer_has_send_errors,
                                ) {
                                    cached_all_cap_ext = all_ce;
                                    cached_clean_wired_cap_ext = cw_ce;
                                    cached_adaptive_wireless_cap_ext = aw_ce;
                                    let map = clients.lock().unwrap_or_else(|e| e.into_inner());
                                    let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
                                        host_caps,
                                        &map,
                                        &cached_targets,
                                        &cached_clean_wired_targets,
                                        &cached_adaptive_wireless_targets,
                                    );
                                    cached_all_cipher_suite = all_cs;
                                    cached_clean_wired_cipher_suite = cw_cs;
                                    cached_adaptive_wireless_cipher_suite = aw_cs;
                                }
                                if cached_clean_wired_targets.is_empty() {
                                    break;
                                }
                            }
                        }
                    }
                    if clean_sent {
                        sent_any = true;
                        telemetry
                            .dual_tier_fanout_packets
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                // Advance the 4-slot circular FEC rings after sending so all
                // `prev_fec_head` / `prev_lpc_head` lookbacks (up to N-4) remain
                // untouched during both `Single` and `SplitPerSubframe` packing.
                if dynamic_codec_mode == CodecMode::CompressedLowDelay {
                    for fec_frame in packet_fec.iter().take(subframes_per_pkt) {
                        fec_head = fec_head.wrapping_sub(1) & 3;
                        fec_hist[fec_head] = *fec_frame;
                        fec_hist_len = (fec_hist_len + 1).min(fec_hist.len());
                    }
                } else if use_lpc_red_fec {
                    for sub_idx in 0..subframes_per_pkt {
                        lpc_red_head = lpc_red_head.wrapping_sub(1) & 3;
                        let red_len = packet_lpc_red_lens[sub_idx];
                        lpc_red_hist[lpc_red_head][..red_len]
                            .copy_from_slice(&packet_lpc_red[sub_idx][..red_len]);
                        lpc_red_hist_lens[lpc_red_head] = red_len;
                        lpc_red_hist_len = (lpc_red_hist_len + 1).min(lpc_red_hist.len());
                    }
                }
            } else {
                telemetry
                    .dual_tier_fanout_active
                    .store(false, Ordering::Relaxed);
                was_dtx_active = false;
                dtx_entry_confirm_pending = false;
            }

            // Store the just-sent packet P as the new [P-1] for the next OpusRld
            // datagram: shift prev1 -> prev2, then pack P into prev1. The blob
            // carries (base_seq, subframe_count) so the receiver can place
            // recovered subframes at exact sequence numbers across framing
            // transitions. A >255 B bitrate spike is skipped for that packet.
            if opus_red_active && has_targets && !is_dtx_active && primary_sent_any {
                // The Opus payloads live in `primary_bundle`, each preceded by
                // a 2-byte big-endian length. Rebuild exact slices from the
                // recorded ranges (no allocation on the RT TX path).
                let n = opus_entry_count.min(4);
                let mut cur_opus_slices: [&[u8]; 4] = [&[]; 4];
                let mut ranges_ok = n > 0;
                for sub_idx in 0..n {
                    let (start, end) = subframe_ranges[sub_idx];
                    if start + 2 <= end && end <= primary_cursor {
                        cur_opus_slices[sub_idx] = &primary_bundle[start + 2..end];
                    } else {
                        ranges_ok = false;
                        break;
                    }
                }
                if ranges_ok {
                    // [P-1] becomes [P-2]; P becomes the new [P-1].
                    opus_red.push_packet(base_seq, &cur_opus_slices[..n]);
                } else {
                    // Defensive: no usable Opus payloads -> drop both slots.
                    opus_red.clear();
                }
            }

            // Capture-Clock-Master Packet Pacer:
            //
            // The capture endpoint (PipeWire/WASAPI/AAudio) is already a
            // real-time clock: it delivers samples at exactly the playback
            // rate. Waiting for a full packet at the top of the loop and then
            // also sleeping until an independent `next_tick` deadline double-
            // paces the loop and starves the socket between callbacks.
            //
            // When capture is live, send as soon as a full packet is ready.
            // Only enforce a small anti-burst gap while a backlog remains,
            // because OS callbacks may hand us 10-20ms of audio at once.
            // The original isochronous pacer is retained for the synthetic
            // test tone (no capture clock) and for a stalled capture endpoint,
            // where silence must still be synthesized at real-time cadence.
            let capture_active = !use_test_tone
                && (start_instant.elapsed().as_millis() as u64)
                    .saturating_sub(capture_heartbeat_ms.load(Ordering::Relaxed))
                    <= capture_idle_ms;
            if capture_active {
                if sent_any {
                    last_tx_instant = tx_packet_started_at.unwrap_or_else(Instant::now);
                }
                // Keep the isochronous deadline anchored so a later capture
                // stall does not trigger a catch-up burst.
                next_tick = last_tx_instant + packet_interval;
            } else {
                let step_interval =
                    if !use_test_tone && ring.available_samples() > needed_samples * 3 {
                        Duration::from_micros(((2300 * subframes_per_pkt) as u64).max(1000))
                    } else {
                        packet_interval
                    };
                let now = Instant::now();
                if next_tick > now {
                    std::thread::sleep(next_tick - now);
                    next_tick += step_interval;
                } else if now.duration_since(next_tick) > packet_interval * 4 {
                    next_tick = now + step_interval;
                } else {
                    next_tick += step_interval;
                }
                if sent_any {
                    last_tx_instant = tx_packet_started_at.unwrap_or_else(Instant::now);
                }
            }
        }
    }
}


impl Drop for HostEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Public re-exports and thin wrappers over production TX state machines for
/// deterministic simulation and regression testing in `audioshare-sim-tests`.
#[cfg(feature = "sim-internals")]
pub mod sim_internals {
    use std::time::{Duration, Instant};

    pub use audioshare_protocol::lpc_lossless::{
        decode_lpc_red_to_f32, encode_fec_subframe, encode_lossless_pcm24_subframe,
        encode_lossless_subframe, encode_lpc_red_subframe, encode_vbr_subframe, QualityProfile,
        ADPCM_FEC_BYTES, MAX_LOSSLESS_PCM24_BYTES, MAX_LOSSLESS_SUBFRAME_BYTES, MAX_LPC_RED_BYTES,
        TAG_LPC_RED,
    };
    pub use audioshare_protocol::opus_codec::{
        pack_opus_red_blob, unpack_opus_red_blob, OpusFrameSize, OpusRedHistory, OpusStreamEncoder,
        OpusStreamEncoder as OpusRldEncoder, MAX_OPUS_NATIVE_FRAME_BYTES, MAX_OPUS_PACKET_BYTES,
        MAX_OPUS_RED_BYTES, MAX_OPUS_SUBFRAME_BYTES, TAG_OPUS_RED, TAG_OPUS_RLD,
    };
    pub use audioshare_protocol::sync_and_eq::NoiseShapedQuantizer;
    pub use audioshare_protocol::wire::CodecMode;

    /// Smart Auto enters compressed Opus above this governed loss permille.
    pub const SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE: u16 =
        super::SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE;
    /// Smart Auto escalates from 2 sf to 4 sf stability framing above this loss.
    pub const SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE: u16 =
        super::SMART_AUTO_HIGH_LOSS_THRESHOLD_PERMILLE;
    /// Floor bitrate (kbps) for Smart Auto Opus framing.
    pub const SMART_AUTO_OPUS_FLOOR_KBPS: u16 = super::SMART_AUTO_OPUS_FLOOR_KBPS;
    /// Loss threshold (permille) above which 24-bit Master steps down to 16-bit.
    pub const SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE: u16 =
        super::SMART_AUTO_MASTER_DEMOTE_LOSS_PERMILLE;
    /// Historical Wi-Fi 24-bit promote window (seconds). In production Wi-Fi
    /// auto-promotion is blocked (`SMART_AUTO_24B_BLOCK_DEFAULT == true`), while
    /// pure USB links (`all_usb == true`) promote immediately (`0 s`).
    pub const SMART_AUTO_MASTER_PROMOTE_SECS: u64 = 0;
    /// Wi-Fi automatic 24-bit Master promotion is blocked by default in SmartAuto.
    pub const SMART_AUTO_24B_BLOCK_DEFAULT: bool = true;
    /// Clean dwell (seconds) in `<= 120‰` Opus before probing back to Lossless
    /// (doubled to 30 s progressive backoff once `fast_collapses >= 1`).
    pub const SMART_AUTO_LOSSLESS_DWELL_SECS: u64 = super::SMART_AUTO_PROBE_DWELL.as_secs();
    /// Fast collapse threshold (seconds) out of Lossless into Opus.
    pub const SMART_AUTO_FAST_COLLAPSE_WINDOW_SECS: u64 =
        super::SMART_AUTO_FAST_COLLAPSE_WINDOW.as_secs();
    /// Consecutive `< 25 s` collapses with `> 45‰` loss required to engage Lossless lockout.
    pub const SMART_AUTO_LOCKOUT_COLLAPSE_COUNT: u8 = super::SMART_AUTO_LOCKOUT_COLLAPSE_COUNT;
    /// Duration (seconds) of the Lossless lockout after repeated fast collapses.
    pub const SMART_AUTO_LOSSLESS_LOCKOUT_SECS: u64 = super::SMART_AUTO_LOSSLESS_LOCKOUT.as_secs();
    /// Clean Lossless duration (seconds) required to clear collapse suppression.
    pub const SMART_AUTO_COLLAPSE_RESET_AFTER_SECS: u64 =
        super::SMART_AUTO_COLLAPSE_RESET_AFTER.as_secs();
    /// Release floor (permille) held while SmartAuto dwell or lockout is active.
    pub const SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE: u16 =
        super::SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE;
    /// Base loss hold duration (seconds).
    pub const SMART_AUTO_LOSS_HOLD_SECS: u64 = super::SMART_AUTO_LOSS_HOLD.as_secs();
    /// Maximum escalated loss hold duration (seconds).
    pub const SMART_AUTO_MAX_HOLD_SECS: u64 = super::SMART_AUTO_MAX_HOLD_SECS;
    /// Silent subframe count before Smart DTX activates.
    pub const SMART_DTX_SILENT_SUBFRAMES: u32 = super::SMART_DTX_SILENT_SUBFRAMES;
    /// Interval between DTX SilenceHeartbeat packets.
    pub const DTX_HEARTBEAT_INTERVAL: Duration = super::DTX_HEARTBEAT_INTERVAL;
    /// Cooldown for keeping the Tier-0 Opus lookahead encoder warm.
    pub const OPUS_WARM_IDLE_COOLDOWN: Duration = super::OPUS_WARM_IDLE_COOLDOWN;

    /// Fast-attack / paced-release loss governor for Smart Auto.
    #[derive(Debug)]
    pub struct LossGovernor(super::LossGovernor);

    impl LossGovernor {
        pub fn new(now: Instant) -> Self {
            Self(super::LossGovernor::new(now))
        }

        pub fn update(&mut self, raw: u16, now: Instant) -> u16 {
            self.0.update(raw, now)
        }

        pub fn update_with_floor(&mut self, raw: u16, release_floor: u16, now: Instant) -> u16 {
            self.0.update_with_floor(raw, release_floor, now)
        }

        #[inline]
        pub fn value(&self) -> u16 {
            self.0.value
        }

        #[inline]
        pub fn hold_until(&self) -> Instant {
            self.0.hold_until
        }

        #[inline]
        pub fn last_release_at(&self) -> Option<Instant> {
            self.0.last_release_at
        }

        #[inline]
        pub fn hold_secs(&self) -> u64 {
            self.0.hold_secs
        }
    }

    /// Probes back from Opus into 16-bit `StudioLosslessLpc` in Smart Auto on Wi-Fi.
    #[derive(Debug)]
    pub struct SmartAutoProbeGate(super::SmartAutoProbeGate);

    impl Default for SmartAutoProbeGate {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SmartAutoProbeGate {
        pub fn new() -> Self {
            Self(super::SmartAutoProbeGate::new())
        }

        pub fn reset(&mut self) -> bool {
            self.0.reset()
        }

        pub fn release_floor(
            &mut self,
            raw_loss_permille: u16,
            governor: &LossGovernor,
            now: Instant,
        ) -> (u16, bool) {
            self.0.release_floor(raw_loss_permille, &governor.0, now)
        }

        pub fn sync_dwell(&mut self, raw_loss_permille: u16, governor: &LossGovernor, now: Instant) {
            self.0.sync_dwell(raw_loss_permille, &governor.0, now);
        }

        pub fn observe_dtx_silence(&mut self, now: Instant) {
            self.0.observe_dtx_silence(now);
        }

        pub fn observe_tx_mode(
            &mut self,
            codec_mode: CodecMode,
            worst_loss_permille: u16,
            now: Instant,
        ) -> bool {
            self.0.observe_tx_mode(codec_mode, worst_loss_permille, now)
        }

        pub fn observe_tx_mode_with_jitter(
            &mut self,
            codec_mode: CodecMode,
            worst_loss_permille: u16,
            jitter_forced_lossless_exit: bool,
            now: Instant,
        ) -> bool {
            self.0.observe_tx_mode_with_jitter(
                codec_mode,
                worst_loss_permille,
                jitter_forced_lossless_exit,
                now,
            )
        }

        #[inline]
        pub fn should_suppress_pair_fec(&self) -> bool {
            self.0.should_suppress_pair_fec()
        }

        #[inline]
        pub fn fast_collapses(&self) -> u8 {
            self.0.fast_collapses
        }

        #[inline]
        pub fn lockout_until(&self) -> Option<Instant> {
            self.0.lockout_until
        }

        #[inline]
        pub fn dwell_since(&self) -> Option<Instant> {
            self.0.dwell_since
        }

        #[inline]
        pub fn was_lossless(&self) -> bool {
            self.0.was_lossless
        }
    }

    /// Controls automatic 24-bit Master promotion (pure USB only; blocked on Wi-Fi).
    #[derive(Debug)]
    pub struct CleanLinkPromoter(super::CleanLinkPromoter);

    impl Default for CleanLinkPromoter {
        fn default() -> Self {
            Self::new()
        }
    }

    impl CleanLinkPromoter {
        pub fn new() -> Self {
            Self(super::CleanLinkPromoter::new())
        }

        pub fn update(
            &mut self,
            raw_loss_permille: u16,
            governed_loss_permille: u16,
            bt_active: bool,
            all_usb: bool,
            has_clients: bool,
            now: Instant,
        ) -> bool {
            self.0.update(
                raw_loss_permille,
                governed_loss_permille,
                bt_active,
                all_usb,
                has_clients,
                now,
            )
        }

        #[inline]
        pub fn is_master_24bit(&self) -> bool {
            self.0.is_master_24bit()
        }
    }

    /// Consecutive-high-loss-window gate for Smart Auto's `2 sf -> 4 sf` escalation.
    #[derive(Debug)]
    pub struct HighLossWindowGate(super::HighLossWindowGate);

    impl Default for HighLossWindowGate {
        fn default() -> Self {
            Self::new()
        }
    }

    impl HighLossWindowGate {
        pub fn new() -> Self {
            Self(super::HighLossWindowGate::new())
        }

        pub fn observe(
            &mut self,
            raw_loss_permille: u16,
            governed_loss_permille: u16,
            now: Instant,
        ) -> bool {
            self.0.observe(raw_loss_permille, governed_loss_permille, now)
        }

        pub fn observe_with_jitter(
            &mut self,
            raw_loss_permille: u16,
            governed_loss_permille: u16,
            jitter_p95_us: u16,
            now: Instant,
        ) -> bool {
            self.0.observe_with_jitter(
                raw_loss_permille,
                governed_loss_permille,
                jitter_p95_us,
                now,
            )
        }

        pub fn sync_governor(&mut self, governed_loss_permille: u16) {
            self.0.sync_governor(governed_loss_permille);
        }

        #[inline]
        pub fn allows_four_subframes(&self) -> bool {
            self.0.allows_four_subframes()
        }

        #[inline]
        pub fn is_jitter_armed(&self) -> bool {
            self.0.is_jitter_armed()
        }
    }

    #[derive(Debug, Default)]
    pub struct BtCoex10msGate(super::BtCoex10msGate);

    impl BtCoex10msGate {
        pub fn new() -> Self {
            Self(super::BtCoex10msGate::new())
        }

        pub fn reset(&mut self) {
            self.0.reset();
        }

        pub fn update(&mut self, bt_active: bool, worst_loss_permille: u16, now: Instant) -> bool {
            self.0.update(bt_active, worst_loss_permille, now)
        }

        pub fn update_with_dtx(
            &mut self,
            bt_active: bool,
            worst_loss_permille: u16,
            dtx_active: bool,
            now: Instant,
        ) -> bool {
            self.0
                .update_with_dtx(bt_active, worst_loss_permille, dtx_active, now)
        }
    }

    /// Datagram layout decision for one encoded packet.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DatagramPlan {
        Single { n1: bool, n2: bool },
        SplitPerSubframe,
    }

    impl From<super::DatagramPlan> for DatagramPlan {
        fn from(plan: super::DatagramPlan) -> Self {
            match plan {
                super::DatagramPlan::Single { n1, n2 } => Self::Single { n1, n2 },
                super::DatagramPlan::SplitPerSubframe => Self::SplitPerSubframe,
            }
        }
    }

    /// FEC slices for one datagram of a split primary bundle.
    #[derive(Debug, Clone, Copy)]
    pub struct SplitFec<'a> {
        pub want_n1: bool,
        pub n1: &'a [u8],
        pub want_n2: bool,
        pub n2: &'a [u8],
    }

    /// Update `LossGovernor` and `SmartAutoProbeGate` together using production rules.
    pub fn update_smart_auto_governor(
        raw_worst: u16,
        profile: QualityProfile,
        all_usb: bool,
        loss_governor: &mut LossGovernor,
        probe_gate: &mut SmartAutoProbeGate,
        now: Instant,
    ) {
        super::update_smart_auto_governor(
            raw_worst,
            profile,
            all_usb,
            &mut loss_governor.0,
            &mut probe_gate.0,
            now,
        );
    }

    /// Update `LossGovernor` and `SmartAutoProbeGate` together with active client p95 jitter.
    pub fn update_smart_auto_governor_with_jitter(
        raw_worst: u16,
        jitter_p95_us: u16,
        profile: QualityProfile,
        all_usb: bool,
        loss_governor: &mut LossGovernor,
        probe_gate: &mut SmartAutoProbeGate,
        now: Instant,
    ) {
        super::update_smart_auto_governor_with_jitter(
            raw_worst,
            jitter_p95_us,
            profile,
            all_usb,
            &mut loss_governor.0,
            &mut probe_gate.0,
            now,
        );
    }

    #[inline]
    pub fn opus_red_strides_for_loss(
        worst_loss_permille: u16,
        subframes_per_pkt: usize,
    ) -> (usize, usize) {
        super::opus_red_strides_for_loss(worst_loss_permille, subframes_per_pkt)
    }

    pub const BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE: u16 =
        super::BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE;

    pub fn opus_red_strides_for_link_with_bt(
        worst_loss_permille: u16,
        subframes_per_pkt: usize,
        jitter_p95_us: u16,
        owd_gradient_ms_x10: i16,
        bt_active: bool,
    ) -> (usize, usize) {
        super::opus_red_strides_for_link_with_bt(
            worst_loss_permille,
            subframes_per_pkt,
            jitter_p95_us,
            owd_gradient_ms_x10,
            bt_active,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn select_tx_profile(
        profile: QualityProfile,
        configured_subframes: u8,
        selected_kbps: u16,
        worst_loss_permille: u16,
        raw_gaming_lock: bool,
        bt_active: bool,
        any_wifi_client: bool,
        all_clients_usb: bool,
    ) -> (CodecMode, usize, u16) {
        super::select_tx_profile(
            profile,
            configured_subframes,
            selected_kbps,
            worst_loss_permille,
            raw_gaming_lock,
            bt_active,
            any_wifi_client,
            all_clients_usb,
        )
    }

    #[inline]
    pub fn stability_bitrate_kbps(selected_kbps: u16, worst_loss_permille: u16) -> u16 {
        super::stability_bitrate_kbps(selected_kbps, worst_loss_permille)
    }

    #[inline]
    pub fn datagram_fits(primary_len: usize, encrypted: bool, fec_bytes: usize) -> bool {
        super::datagram_fits(primary_len, encrypted, fec_bytes)
    }

    #[inline]
    pub fn plan_datagram_with_fec(
        primary_len: usize,
        encrypted: bool,
        n1_len: usize,
        n2_len: usize,
    ) -> DatagramPlan {
        super::plan_datagram_with_fec(primary_len, encrypted, n1_len, n2_len).into()
    }

    #[inline]
    pub fn plan_datagram(
        primary_len: usize,
        encrypted: bool,
        want_n1: bool,
        want_n2: bool,
    ) -> DatagramPlan {
        super::plan_datagram(primary_len, encrypted, want_n1, want_n2).into()
    }

    #[inline]
    pub fn pack_fec_history(
        pair_fec: bool,
        hist: &[[u8; ADPCM_FEC_BYTES]; 4],
        hist_len: usize,
        pair_1: &mut [u8; ADPCM_FEC_BYTES * 2],
        pair_2: &mut [u8; ADPCM_FEC_BYTES * 2],
    ) -> (usize, usize) {
        super::pack_fec_history(pair_fec, hist, hist_len, pair_1, pair_2)
    }

    #[inline]
    pub fn split_packet_fec<'a>(
        split_idx: usize,
        send_n1: bool,
        send_n2: bool,
        prev_n1: &'a [u8],
        prev_n2: &'a [u8],
        packet_fec: &'a [[u8; ADPCM_FEC_BYTES]; 4],
    ) -> SplitFec<'a> {
        let fec = super::split_packet_fec(split_idx, send_n1, send_n2, prev_n1, prev_n2, packet_fec);
        SplitFec {
            want_n1: fec.want_n1,
            n1: fec.n1,
            want_n2: fec.want_n2,
            n2: fec.n2,
        }
    }

    #[inline]
    pub fn warm_opus_lookahead(
        encoder: &mut Option<OpusStreamEncoder>,
        pcm_stereo_f32: &[f32; audioshare_protocol::SUBFRAME_STEREO_SAMPLES],
        kbps: u16,
    ) {
        super::warm_opus_lookahead(encoder, pcm_stereo_f32, kbps);
    }

    #[inline]
    pub fn is_subframe_audio_active(peak_f32: f32, use_pcm24: bool) -> bool {
        super::is_subframe_audio_active(peak_f32, use_pcm24)
    }

    #[inline]
    pub fn dtx_heartbeat_due(last: Instant, now: Instant) -> bool {
        super::dtx_heartbeat_due(last, now)
    }
}


#[cfg(kani)]
mod kani_n3_context_power {
    use super::*;

    #[kani::proof]
    fn prove_recommended_context_bundle_depth_bounds_and_precedence() {
        let explicit_depth: u8 = kani::any();
        let cinema_sync_active: bool = kani::any();
        let all_peers_bt_a2dp: bool = kani::any();

        let out =
            recommended_context_bundle_depth(explicit_depth, cinema_sync_active, all_peers_bt_a2dp);

        // Output is always a valid BundleMode depth (1, 2, or 4).
        assert!(out == 1 || out == 2 || out == 4);

        // Explicit caller override (> 1) always takes precedence (clamped to 2 | 4).
        if explicit_depth > 1 {
            assert_eq!(out, BundleMode::clamp_u8(explicit_depth).as_u8());
            assert!(out == 2 || out == 4);
        } else if cinema_sync_active {
            assert_eq!(out, 4);
        } else if all_peers_bt_a2dp {
            assert_eq!(out, 2);
        } else {
            assert_eq!(out, 1);
        }
    }

    #[kani::proof]
    fn prove_recommended_context_opus_complexity_and_legacy_gate() {
        let raw_override: u8 = kani::any();
        let active_peer_count: usize = kani::any();
        let parsed = OpusComplexity::try_from_u8(raw_override);

        let out = recommended_context_opus_complexity(parsed, active_peer_count);

        match parsed {
            Some(tier) => assert_eq!(out, tier),
            None if active_peer_count >= 3 => assert_eq!(out, OpusComplexity::LowPower),
            None => assert_eq!(out, OpusComplexity::Balanced),
        }

        // Legacy-safety invariant: if target does not support CAP_SUBFRAME_BUNDLE,
        // negotiate_subframe_bundle(host_caps, peer_caps) returns false for any host_caps.
        let host_caps: u32 = kani::any();
        let peer_caps: u32 = kani::any();
        kani::assume(peer_caps & audioshare_protocol::wire::CAP_SUBFRAME_BUNDLE == 0);
        assert!(!negotiate_subframe_bundle(host_caps, peer_caps));
    }

    #[kani::proof]
    fn prove_bundle_loss_gate_hysteresis_and_depth_cap() {
        let prev_tripped: bool = kani::any();
        let loss_permille: u16 = kani::any();
        let next_loss_permille: u16 = kani::any();
        let explicit_depth: u8 = kani::any();
        let cinema_sync_active: bool = kani::any();
        let all_peers_bt_a2dp: bool = kani::any();

        let next_tripped = bundle_loss_gate_step(prev_tripped, loss_permille);

        // Thresholds and hysteresis band.
        if loss_permille >= BUNDLE_LOSS_DISABLE_PERMILLE {
            assert!(next_tripped);
        } else if loss_permille <= BUNDLE_LOSS_REENABLE_PERMILLE {
            assert!(!next_tripped);
        } else {
            // Strictly inside 16..=44: holds previous state (no oscillation).
            assert_eq!(next_tripped, prev_tripped);
        }

        // Monotonicity at thresholds across a second step inside the hysteresis band.
        if next_loss_permille > BUNDLE_LOSS_REENABLE_PERMILLE
            && next_loss_permille < BUNDLE_LOSS_DISABLE_PERMILLE
        {
            assert_eq!(
                bundle_loss_gate_step(next_tripped, next_loss_permille),
                next_tripped
            );
        }

        // Depth capping invariant: tripped => depth == 1; untripped => unchanged.
        let target_depth =
            recommended_context_bundle_depth(explicit_depth, cinema_sync_active, all_peers_bt_a2dp);
        let gated_depth = apply_bundle_loss_gate(target_depth, next_tripped);
        if next_tripped {
            assert_eq!(gated_depth, 1);
        } else {
            assert_eq!(gated_depth, target_depth);
            assert!(gated_depth == 1 || gated_depth == 2 || gated_depth == 4);
        }
    }
}

/// Returns true when a loopback-capture error indicates that the OS has no
/// active playback/capture endpoint (for example, a Windows PC with no
/// headphones, speakers, or HDMI audio monitor connected).
pub(crate) fn is_missing_capture_endpoint_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("no windows audio output endpoint")
        || lower.contains("no linux audio capture endpoint")
}

#[cfg(test)]
mod tests;
