//! Host configuration, atomic telemetry counters, and network interface discovery.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicI16, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::wire::StreamPreset;

use crate::{discovery_and_os, media_metadata, DEFAULT_PORT, MANUAL_LIPSYNC_TRIM_MAX_MS, MANUAL_LIPSYNC_TRIM_MIN_MS};

#[derive(Debug, Clone)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub ip: IpAddr,
    pub is_usb_tethering: bool,
}

fn is_bt_token(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("bt") {
        if rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        if let Some(pan_rest) = rest.strip_prefix("pan") {
            return pan_rest.is_empty() || pan_rest.bytes().all(|b| b.is_ascii_digit());
        }
    }
    false
}

fn is_non_usb_wireless_or_cellular_lower(lower: &str) -> bool {
    if lower.contains("wi-fi")
        || lower.contains("wifi")
        || lower.contains("wireless")
        || lower.contains("802.11")
        || lower.contains("wlan")
        || lower.contains("bluetooth")
        || lower.contains("wwan")
        || lower.contains("modem")
        || lower.contains("bnep")
        || lower.contains("mbim")
        || lower.contains("qmi")
        || lower.contains("rmnet")
    {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "lte" | "5g" | "4g" | "3g") || is_bt_token(tok))
}

fn matches_usb_interface_token_lower(lower: &str) -> bool {
    lower.contains("rndis")
        || lower.contains("remote ndis")
        || lower.contains("usb")
        || lower.contains("ncm")
        || lower.contains("android")
        || lower.contains("gadget")
        || lower.contains("cdc")
        || lower.starts_with("enx")
        || (lower.starts_with("enp") && lower.contains('u'))
}

/// True when either the interface friendly name or its hardware description
/// matches a USB tethering identifier (`rndis`, `remote ndis`, `usb`, `ncm`,
/// `android`, `gadget`, `cdc`, `enx*`, or `enp*u*`), excluding wireless/Wi-Fi,
/// Bluetooth, and cellular adapters (`wi-fi`, `wifi`, `wireless`, `802.11`,
/// `wlan`, `bluetooth`, `wwan`, `modem`, `bnep`, `mbim`, `qmi`, `rmnet`, or
/// tokens `lte`, `5g`, `4g`, `3g`, `bt*`).
pub(crate) fn is_usb_interface_name_or_desc(name: &str, description: Option<&str>) -> bool {
    let name_lower = name.to_ascii_lowercase();
    if is_non_usb_wireless_or_cellular_lower(&name_lower) {
        return false;
    }
    let desc_lower = description.map(str::to_ascii_lowercase);
    if desc_lower
        .as_deref()
        .is_some_and(is_non_usb_wireless_or_cellular_lower)
    {
        return false;
    }
    matches_usb_interface_token_lower(&name_lower)
        || desc_lower
            .as_deref()
            .is_some_and(matches_usb_interface_token_lower)
}

/// True for kernel gadget names (`usb0`, `rndis0`, `ncm0`), Windows-style
/// descriptions, and systemd predictable names for USB tethering NICs:
/// `enx<mac>` (CDC-ECM) and `enp<bus>s<slot>f<func>u<port>` (RNDIS/NCM).
pub(crate) fn is_usb_interface_name(name: &str) -> bool {
    is_usb_interface_name_or_desc(name, None)
}

/// Classifies an IPv4 host interface as USB tethering using its name,
/// optional hardware description (from Windows `GetAdaptersAddresses`), or
/// Android's legacy `192.168.42.*` RNDIS subnet.
///
/// If either `name` or `description` matches a non-USB wireless/BT/cellular
/// exclusion token, this immediately returns `false` even if the other field
/// contains a USB token or the address is in `192.168.42.*`.
///
/// Windows Wi-Fi Direct SoftAP (`192.168.137.*`) is deliberately NOT treated
/// as wired USB so wireless hotspot clients retain full FEC/RED and pacing.
pub(crate) fn is_usb_interface_candidate(
    name: &str,
    description: Option<&str>,
    ipv4: std::net::Ipv4Addr,
) -> bool {
    let name_lower = name.to_ascii_lowercase();
    if is_non_usb_wireless_or_cellular_lower(&name_lower) {
        return false;
    }
    let desc_lower = description.map(str::to_ascii_lowercase);
    if desc_lower
        .as_deref()
        .is_some_and(is_non_usb_wireless_or_cellular_lower)
    {
        return false;
    }
    matches_usb_interface_token_lower(&name_lower)
        || desc_lower
            .as_deref()
            .is_some_and(matches_usb_interface_token_lower)
        || ipv4.octets()[..3] == [192, 168, 42]
}

/// Maps each UP adapter's IPv4 address to its hardware `Description` string.
///
/// On Windows, `if_addrs::get_if_addrs()` exposes the generic `FriendlyName`
/// (e.g. `"Ethernet 2"`), hiding `"Remote NDIS based Internet Sharing Device"`
/// when Android 11+ assigns a randomized tethering subnet (e.g. `10.198.39.*`).
#[cfg(target_os = "windows")]
fn windows_adapter_descriptions_by_ipv4() -> std::collections::HashMap<std::net::Ipv4Addr, String> {
    use std::collections::HashMap;
    use std::net::Ipv4Addr;
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const MAX_ATTEMPTS: usize = 3;
    const MAX_DESC_UTF16_UNITS: usize = 1024;
    const FLAGS: u32 =
        GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;

    let mut descriptions = HashMap::new();
    let mut buf_len: u32 = 16 * 1024;
    let mut buffer: Vec<u64> = Vec::new();

    for _ in 0..MAX_ATTEMPTS {
        let u64_len = (buf_len as usize).div_ceil(std::mem::size_of::<u64>());
        buffer.resize(u64_len.max(1), 0);
        buf_len = (buffer.len() * std::mem::size_of::<u64>()) as u32;

        // SAFETY: `buffer` is 8-byte aligned via `Vec<u64>` and sized to `buf_len` bytes.
        let status = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                FLAGS,
                std::ptr::null(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buf_len,
            )
        };

        if status == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if status != ERROR_SUCCESS {
            return descriptions;
        }

        // SAFETY: `GetAdaptersAddresses` returned `ERROR_SUCCESS` and initialized the linked list
        // inside `buffer` for the lifetime of this function.
        let mut adapter = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !adapter.is_null() {
            let entry = unsafe { &*adapter };
            if entry.OperStatus == IfOperStatusUp && !entry.Description.is_null() {
                let mut len = 0usize;
                while len < MAX_DESC_UTF16_UNITS
                    && unsafe { *entry.Description.add(len) } != 0
                {
                    len += 1;
                }
                if len > 0 {
                    let slice = unsafe { std::slice::from_raw_parts(entry.Description, len) };
                    let desc = String::from_utf16_lossy(slice);
                    let mut unicast = entry.FirstUnicastAddress;
                    while !unicast.is_null() {
                        let ua = unsafe { &*unicast };
                        let sa = ua.Address.lpSockaddr;
                        if !sa.is_null()
                            && ua.Address.iSockaddrLength >= std::mem::size_of::<SOCKADDR_IN>() as i32
                            && unsafe { (*sa).sa_family } == AF_INET
                        {
                            let sin = unsafe { &*sa.cast::<SOCKADDR_IN>() };
                            let b = unsafe { sin.sin_addr.S_un.S_un_b };
                            let ip = Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4);
                            descriptions.insert(ip, desc.clone());
                        }
                        unicast = ua.Next;
                    }
                }
            }
            adapter = entry.Next;
        }
        break;
    }

    descriptions
}

pub fn list_valid_host_interfaces() -> Vec<NetworkInterfaceInfo> {
    let mut valid = Vec::new();
    #[cfg(target_os = "windows")]
    let windows_descriptions = windows_adapter_descriptions_by_ipv4();
    if let Ok(addrs) = if_addrs::get_if_addrs() {
        for iface in addrs {
            if iface.is_loopback() {
                continue;
            }
            let ip = iface.ip();
            let IpAddr::V4(v4) = ip else {
                continue;
            };
            if v4.is_link_local() || v4.is_unspecified() {
                continue;
            }
            if discovery_and_os::is_virtual_interface_name(&iface.name) {
                continue;
            }

            #[cfg(target_os = "windows")]
            let description = windows_descriptions.get(&v4).map(String::as_str);
            #[cfg(not(target_os = "windows"))]
            let description = None;

            // Do NOT hardcode 192.168.137.* as USB: on Windows 10/11 that is
            // Microsoft's Wi-Fi Direct SoftAP / Mobile Hotspot subnet (802.11),
            // so treating it as wired USB disabled Opus RED, pacing, and the
            // BT+Wi-Fi guardrail. Real USB RNDIS/NCM adapters are caught by
            // `is_usb_interface_name_or_desc` or Android's legacy 192.168.42.* subnet.
            let is_usb = is_usb_interface_candidate(&iface.name, description, v4);

            valid.push(NetworkInterfaceInfo {
                name: iface.name,
                ip,
                is_usb_tethering: is_usb,
            });
        }
    }
    valid.sort_by_key(|i| !i.is_usb_tethering);
    valid
}

pub(crate) const USB_SUBNET_CACHE_TTL: Duration = Duration::from_secs(5);

pub(crate) struct UsbSubnetCache {
    pub(crate) prefixes: Arc<Mutex<Vec<[u8; 3]>>>,
    pub(crate) last_refresh_trigger: Mutex<Option<Instant>>,
    pub(crate) refresh_tx: std::sync::mpsc::SyncSender<()>,
    pub(crate) generation: Arc<AtomicU64>,
}

pub(crate) fn collect_usb_subnet_prefixes() -> Vec<[u8; 3]> {
    list_valid_host_interfaces()
        .into_iter()
        .filter(|iface| iface.is_usb_tethering)
        .filter_map(|iface| match iface.ip {
            IpAddr::V4(local) => {
                let l = local.octets();
                Some([l[0], l[1], l[2]])
            }
            IpAddr::V6(_) => None,
        })
        .collect()
}

impl UsbSubnetCache {
    pub(crate) fn global() -> &'static Self {
        static CACHE: OnceLock<UsbSubnetCache> = OnceLock::new();
        CACHE.get_or_init(|| {
            let prefixes = Arc::new(Mutex::new(collect_usb_subnet_prefixes()));
            let worker_prefixes = Arc::clone(&prefixes);
            let generation = Arc::new(AtomicU64::new(1));
            let worker_generation = Arc::clone(&generation);
            let (refresh_tx, refresh_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let _ = std::thread::Builder::new()
                .name("as-ultra-usb-ifcache".into())
                .spawn(move || {
                    while refresh_rx.recv().is_ok() {
                        let fresh = collect_usb_subnet_prefixes();
                        *worker_prefixes.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
                        worker_generation.fetch_add(1, Ordering::Release);
                    }
                });
            Self {
                prefixes,
                last_refresh_trigger: Mutex::new(Some(Instant::now())),
                refresh_tx,
                generation,
            }
        })
    }

    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn maybe_trigger_background_refresh(&self) {
        let should_refresh = {
            let mut last = self
                .last_refresh_trigger
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let due = last
                .is_none_or(|prev| now.saturating_duration_since(prev) >= USB_SUBNET_CACHE_TTL);
            if due {
                *last = Some(now);
            }
            due
        };
        if should_refresh {
            let _ = self.refresh_tx.try_send(());
        }
    }

    pub(crate) fn refresh_sync(&self) {
        let fresh = collect_usb_subnet_prefixes();
        *self.prefixes.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
        *self
            .last_refresh_trigger
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn contains_prefix(&self, prefix: [u8; 3]) -> bool {
        self.maybe_trigger_background_refresh();
        self.prefixes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&prefix)
    }
}

/// Distinguishes the host's wired USB transport paths while keeping
/// [`is_usb_subnet_ip`] and `ConnectedClient::is_usb` 100% backward-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsbTransportKind {
    /// Non-USB wireless / LAN / WAN transport.
    #[default]
    None,
    /// Loopback TCP tunnel relayed over `adb reverse` (`127.0.0.1` / `::1`).
    AdbTunnel,
    /// Direct UDP over a USB tethering network interface (`rndis`, `ncm`,
    /// `usb0`, `enx*`, `enp*u*`, or Android's legacy `192.168.42.*` subnet).
    TetherUdp,
}

/// Pure boolean classifier backing [`classify_usb_transport`], factored out so
/// Kani can exhaustively prove the exact bijection with `is_usb`.
#[inline]
pub const fn classify_usb_transport_from_flags(
    is_loopback: bool,
    is_usb_tether_subnet: bool,
) -> UsbTransportKind {
    if is_loopback {
        UsbTransportKind::AdbTunnel
    } else if is_usb_tether_subnet {
        UsbTransportKind::TetherUdp
    } else {
        UsbTransportKind::None
    }
}

/// Classifies a peer IP into [`UsbTransportKind`] without allocating.
///
/// Loopback addresses map to [`UsbTransportKind::AdbTunnel`]. Non-loopback
/// IPv4 addresses matching Android's legacy RNDIS subnet (`192.168.42.*`) or
/// a cached local USB-tethering interface `/24` map to
/// [`UsbTransportKind::TetherUdp`]. All other addresses map to
/// [`UsbTransportKind::None`].
pub fn classify_usb_transport(addr_ip: IpAddr) -> UsbTransportKind {
    let is_loopback = addr_ip.is_loopback();
    let is_usb_tether_subnet = if is_loopback {
        false
    } else if let IpAddr::V4(target) = addr_ip {
        let t = target.octets();
        (t[0] == 192 && t[1] == 168 && t[2] == 42)
            || UsbSubnetCache::global().contains_prefix([t[0], t[1], t[2]])
    } else {
        false
    };
    classify_usb_transport_from_flags(is_loopback, is_usb_tether_subnet)
}

/// Returns `true` for loopback, the legacy Android RNDIS subnet (`192.168.42.*`),
/// or any IPv4 address in the same `/24` as a cached local USB-tethering interface.
///
/// Android 11+ randomizes the RNDIS subnet for each tethering session, so a
/// fixed `192.168.42.x` prefix check is not sufficient. Interface enumeration
/// is refreshed off the hot path at most once every 5 seconds on a persistent
/// background worker so client joins on `realtime_tx_loop` never stall UDP TX
/// on `if_addrs::get_if_addrs()`. Windows Wi-Fi Direct SoftAP (`192.168.137.x`)
/// is deliberately NOT hardcoded here so wireless hotspot clients keep full
/// Wi-Fi FEC/RED and pacing protections.
pub fn is_usb_subnet_ip(addr_ip: IpAddr) -> bool {
    classify_usb_transport(addr_ip) != UsbTransportKind::None
}

#[cfg(kani)]
mod kani_w9_usb_transport {
    use super::*;

    #[kani::proof]
    fn prove_classify_usb_transport_from_flags() {
        let is_loopback: bool = kani::any();
        let is_usb_tether_subnet: bool = kani::any();

        let kind = classify_usb_transport_from_flags(is_loopback, is_usb_tether_subnet);
        let is_usb = kind != UsbTransportKind::None;

        // Exact consistency with legacy `is_usb` boolean.
        assert_eq!(is_usb, is_loopback || is_usb_tether_subnet);

        // Exact bijection over the three transport classes with loopback precedence.
        match (is_loopback, is_usb_tether_subnet) {
            (true, _) => assert_eq!(kind, UsbTransportKind::AdbTunnel),
            (false, true) => assert_eq!(kind, UsbTransportKind::TetherUdp),
            (false, false) => assert_eq!(kind, UsbTransportKind::None),
        }
    }
}


#[derive(Debug, Clone, Copy)]
pub struct HostConfig {
    pub bind_port: u16,
    pub subframes_per_packet: u8,
    pub use_test_tone: bool,
    pub enable_smart_dtx: bool,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_port: DEFAULT_PORT,
            subframes_per_packet: 2,
            use_test_tone: false,
            enable_smart_dtx: true,
        }
    }
}


pub struct HostTelemetry {
    pub packets_sent: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub dtx_silent_mode: AtomicBool,
    pub enable_smart_dtx: AtomicBool,
    pub use_test_tone: AtomicBool,
    pub configured_subframes_per_packet: AtomicU8,
    pub active_codec_mode: AtomicU8,
    pub quality_profile: AtomicU8,
    /// Active high-level [`StreamPreset`] (`0` = Balanced, `1` = Gaming, `2` = Audiophile)
    /// synchronized bidirectionally between host UI and connected receivers via `ASULHST3`.
    pub stream_preset: AtomicU8,
    /// Host-side 5 ms gaming hard-lock state paired with `stream_preset` for `ASULHST3` sync.
    pub host_gaming_lock: AtomicBool,
    /// Opt-in compressed-codec backend switch. `false` (default) keeps the
    /// pure-Rust VBR codec; `true` routes compressed profiles through the
    /// bundled pure-Rust Opus encoder. Lossless profiles ignore this flag.
    pub prefer_opus: AtomicBool,
    /// True while any connected client has engaged 5 ms Gaming Hard-Lock.
    /// The governor then drops to 1-subframe (2.5 ms) framing for normal
    /// profiles (2 subframes for lossy 2.4 GHz stability profiles).
    pub client_gaming_lock: AtomicBool,
    /// True while at least one unmuted connected client is on Wi-Fi (!is_usb).
    pub any_wifi_client: AtomicBool,
    /// True while every unmuted connected client is on a USB-tethered subnet.
    /// Wired USB has no 802.11 contention, so the TX loop can select 1-subframe
    /// (2.5 ms) framing and skip the `capture_min_gap_us` anti-burst sleep.
    pub all_clients_usb: AtomicBool,
    pub enable_group_sync: AtomicBool,
    pub manual_group_sync_trim_ms: AtomicU16,
    /// User-configurable manual video lip-sync trim in milliseconds, clamped to
    /// `-200..=400` ms and folded into [`Self::video_lipsync_offset_ms`].
    pub manual_lipsync_trim_ms: AtomicI16,
    /// Hysteresis latch for non-BT high-latency auto lip-sync (>=120 ms on, <=95 ms off).
    pub(crate) non_bt_lipsync_engaged: AtomicBool,
    /// Raw user/UI bitrate selection. Diagnostics reports the effective rate
    /// below instead, since profile/loss decisions can clamp or floor it.
    pub target_bitrate_kbps: AtomicU16,
    /// Effective TX bitrate chosen by `select_tx_profile` on the latest tick.
    pub effective_bitrate_kbps: AtomicU16,
    pub host_volume: AtomicU8,
    /// Opt-in flag controlling whether Windows OS endpoint volume/mute is
    /// mirrored into [`Self::host_volume`] when Virtual Speaker is active.
    /// Defaults to `false`.
    pub volume_mirror_enabled: AtomicBool,
    /// Set when mirroring or Virtual Speaker transitions off so the next
    /// Windows volume poll forces a resync even if re-enabled within the 500 ms sleep.
    pub(crate) volume_mirror_resync_needed: AtomicBool,
    /// Whether Virtual Speaker routing is currently active on this host.
    /// Used alongside [`Self::volume_mirror_enabled`] to gate Windows OS
    /// volume mirroring.
    pub virtual_speaker_active: AtomicBool,
    /// True when loopback capture cannot open an active OS playback/capture
    /// endpoint (e.g. a Windows PC with no speakers, headphones, or HDMI
    /// audio monitor connected). Cleared automatically once capture binds.
    pub capture_endpoint_missing: AtomicBool,
    /// True when the OS default playback endpoint is currently muted.
    /// Some Realtek/OEM Windows drivers mute WASAPI loopback together with
    /// the master speaker endpoint.
    pub os_output_muted: AtomicBool,
    /// Primary LAN NIC MAC address (`AA:BB:CC:DD:EE:FF`) detected for
    /// Wake-on-LAN advertisement and QR/GUI display, if available.
    pub(crate) host_mac_address: Mutex<Option<String>>,
    /// Optional sanitized "Now Playing" text metadata (SMTC/MPRIS2)
    /// advertised in discovery beacons when present.
    pub(crate) now_playing: Mutex<Option<media_metadata::NowPlayingMetadata>>,
    pub(crate) now_playing_version: AtomicU64,
    pub host_vu_peak_pct: AtomicU8,
    pub active_clients_count: AtomicU8,
    /// Max genuine Bluetooth A2DP delay (for the BT banner and video lip-sync).
    pub max_client_bt_delay_ms: AtomicU16,
    /// Max fixed downstream delay (BT or measured DAC) for multi-device sync.
    pub max_client_downstream_delay_ms: AtomicU16,
    /// Worst active unmuted client's non-Bluetooth downstream delay (ms),
    /// computed per client so mixed BT + non-BT sessions never mask scan-shield.
    pub max_client_non_bt_downstream_delay_ms: AtomicU16,
    /// Signed consecutive-tick hysteresis streak for `max_client_downstream_delay_ms`.
    pub max_client_downstream_hyst_streak: AtomicI8,
    pub hotplug_rebinds: AtomicU16,
    pub trigger_sonar_ping: AtomicBool,
    pub sonar_tx_timestamp_us: AtomicU64,
    /// Actual subframes bundled into each outgoing packet after the quality
    /// governor runs.
    pub tx_subframes_per_packet: AtomicU8,
    /// Actual sender pacing/bundling interval in microseconds.
    pub tx_packet_interval_us: AtomicU32,
    /// Captured audio waiting in the host ring at send time, in microseconds.
    pub capture_buffer_us: AtomicU32,
    /// Smoothed EMA of `capture_buffer_us` for jitter-free lip-sync reporting.
    pub capture_buffer_ema_us: AtomicU32,
    /// Worst active unmuted client smoothed RTT in microseconds measured from
    /// echoed `tx_timestamp_us` in `ClientFeedbackPacket` (`0` if unavailable).
    pub max_client_rtt_us: AtomicU32,
    /// Count of rejected client handshakes (bad PIN/tag or legacy 0.2.x magic).
    pub rejected_handshakes: AtomicU64,
    /// Max observed gap (ms) between consecutive capture callback heartbeats.
    /// A large value points at an OS audio-stack stall (BT route change, device
    /// sleep, a wedged loopback capture) rather than a network problem.
    pub capture_cb_max_gap_ms: AtomicU16,
    /// Count of capture-callback gaps strictly exceeding 20 ms after the
    /// initial 500 ms stream warmup (or post-rebind warmup).
    pub capture_cb_gaps_over_20ms: AtomicU64,
    /// Count of >60 ms capture-ring overflow trims where excess buffered audio
    /// was discarded to bound end-to-end latency.
    pub capture_ring_overflows: AtomicU64,
    /// Failed `send_to` calls on the real-time TX socket. The socket is
    /// non-blocking, so without this counter a saturated link drops silently.
    pub tx_send_errors: AtomicU64,
    /// Worst fresh (< 3 s since `last_seen`) active client `true_loss_permille` from `ASULCTR3` feedback.
    pub max_client_true_loss_permille: AtomicU16,
    /// Worst fresh (< 3 s since `last_seen`) active client `late_drop_permille` from `ASULCTR3` feedback.
    pub max_client_late_drop_permille: AtomicU16,
    /// Worst fresh (< 3 s since `last_seen`) active client `jitter_p95_us` from `ASULCTR3` feedback.
    pub max_client_jitter_p95_us: AtomicU16,
    /// Highest fresh (< 3 s since `last_seen`) active client `owd_gradient_ms_x10` from `ASULCTR3` feedback.
    pub max_client_owd_gradient_ms_x10: AtomicI16,
    /// Count of rejected legacy protocol v2 (`0xA4` / `ASULCTR2`) packets so
    /// Desktop GUI can render a v2/v3 version-mismatch banner.
    pub legacy_v2_mismatch_packets: AtomicU64,
    /// Whether the Bluetooth 2.4 GHz coex 10 ms (`sf=4`) hysteresis gate is active.
    pub bt_10ms_gate_active: AtomicBool,
    /// Count of TX ticks emitted via dual-tier per-transport fanout
    /// (Lossless to clean wired/USB peers + adaptive compressed to wireless peers).
    pub dual_tier_fanout_packets: AtomicU64,
    /// Whether dual-tier per-transport TX fanout is currently active.
    pub dual_tier_fanout_active: AtomicBool,
    /// Test-only instrumentation: Opus encoders created by this host's TX loop.
    /// Used by the zero-client idle-allocation regression test.
    #[cfg(test)]
    pub opus_encoder_allocs: AtomicU64,
}

impl Default for HostTelemetry {
    fn default() -> Self {
        Self {
            packets_sent: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            dtx_silent_mode: AtomicBool::new(false),
            enable_smart_dtx: AtomicBool::new(false),
            use_test_tone: AtomicBool::new(false),
            configured_subframes_per_packet: AtomicU8::new(1),
            active_codec_mode: AtomicU8::new(0),
            quality_profile: AtomicU8::new(QualityProfile::SmartAuto as u8),
            stream_preset: AtomicU8::new(StreamPreset::Balanced.as_u8()),
            host_gaming_lock: AtomicBool::new(false),
            prefer_opus: AtomicBool::new(true),
            client_gaming_lock: AtomicBool::new(false),
            any_wifi_client: AtomicBool::new(false),
            all_clients_usb: AtomicBool::new(false),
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
            host_mac_address: Mutex::new(None),
            now_playing: Mutex::new(None),
            now_playing_version: AtomicU64::new(0),
            host_vu_peak_pct: AtomicU8::new(0),
            active_clients_count: AtomicU8::new(0),
            max_client_bt_delay_ms: AtomicU16::new(0),
            max_client_downstream_delay_ms: AtomicU16::new(0),
            max_client_non_bt_downstream_delay_ms: AtomicU16::new(0),
            max_client_downstream_hyst_streak: AtomicI8::new(0),
            hotplug_rebinds: AtomicU16::new(0),
            trigger_sonar_ping: AtomicBool::new(false),
            sonar_tx_timestamp_us: AtomicU64::new(0),
            tx_subframes_per_packet: AtomicU8::new(1),
            tx_packet_interval_us: AtomicU32::new(2500),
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
        }
    }
}

impl HostTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable or disable opt-in Windows OS master volume mirroring into
    /// [`Self::host_volume`].
    ///
    /// Disabling volume mirroring immediately restores [`Self::host_volume`]
    /// to unity (`100` / `1.0` / `0 dB`) when mirroring was previously enabled
    /// so the stream is never left stuck attenuated or muted.
    pub fn set_volume_mirror_enabled(&self, enabled: bool) {
        let was_enabled = self.volume_mirror_enabled.swap(enabled, Ordering::SeqCst);
        if was_enabled && !enabled && self.is_virtual_speaker_active() {
            self.host_volume
                .store(discovery_and_os::UNITY_HOST_VOLUME, Ordering::Relaxed);
            self.volume_mirror_resync_needed
                .store(true, Ordering::Release);
        }
    }

    /// Returns whether opt-in Windows OS master volume mirroring is enabled.
    pub fn is_volume_mirror_enabled(&self) -> bool {
        self.volume_mirror_enabled.load(Ordering::SeqCst)
    }

    /// Record whether Virtual Speaker routing is currently active on this host.
    ///
    /// Deactivating Virtual Speaker while volume mirroring is opted in
    /// immediately restores [`Self::host_volume`] to unity (`100` / `0 dB`).
    pub fn set_virtual_speaker_active(&self, active: bool) {
        let was_active = self.virtual_speaker_active.swap(active, Ordering::SeqCst);
        if was_active && !active && self.is_volume_mirror_enabled() {
            self.host_volume
                .store(discovery_and_os::UNITY_HOST_VOLUME, Ordering::Relaxed);
            self.volume_mirror_resync_needed
                .store(true, Ordering::Release);
        }
    }

    /// Returns whether Virtual Speaker routing is currently marked active.
    pub fn is_virtual_speaker_active(&self) -> bool {
        self.virtual_speaker_active.load(Ordering::SeqCst)
    }

    /// Return the detected primary LAN MAC address (`AA:BB:CC:DD:EE:FF`) for
    /// Wake-on-LAN advertisement and QR/GUI display, if available.
    pub fn host_mac_address(&self) -> Option<String> {
        self.host_mac_address
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Override or refresh the cached host MAC address after validating and
    /// normalizing it to uppercase `AA:BB:CC:DD:EE:FF`.
    pub fn set_host_mac_address(&self, mac: Option<&str>) {
        let normalized = mac.and_then(discovery_and_os::parse_and_validate_mac);
        *self
            .host_mac_address
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = normalized;
    }

    /// Return the current sanitized "Now Playing" text metadata, if any.
    pub fn now_playing(&self) -> Option<media_metadata::NowPlayingMetadata> {
        self.now_playing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Lock-free monotonic version counter bumped whenever `now_playing` changes.
    #[inline]
    pub fn now_playing_version(&self) -> u64 {
        self.now_playing_version.load(Ordering::Acquire)
    }

    /// Update or clear the cached "Now Playing" text metadata, sanitizing
    /// fields and dropping empty entries. Bumps `now_playing_version` only when
    /// the sanitized value actually changed so the control plane broadcasts
    /// `ASULMET1` strictly on edge transitions.
    pub fn set_now_playing(&self, metadata: Option<media_metadata::NowPlayingMetadata>) {
        let sanitized = metadata
            .map(|m| media_metadata::NowPlayingMetadata::sanitized(&m.title, &m.artist, m.is_playing))
            .filter(|m| !m.is_empty());
        let mut guard = self.now_playing.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != sanitized {
            *guard = sanitized;
            self.now_playing_version.fetch_add(1, Ordering::Release);
        }
    }

    /// Pasteable one-line snapshot of the sender side for diagnostics reports.
    /// All loads are relaxed: this is an observational read, never a control
    /// input, and the counters are monotonic or sampled gauges.
    pub fn diagnostics_summary(&self) -> String {
        let profile = QualityProfile::from_u8(self.quality_profile.load(Ordering::Relaxed));
        let codec = audioshare_protocol::latency::codec_mode_name(
            self.active_codec_mode.load(Ordering::Relaxed),
        );
        let packets = self.packets_sent.load(Ordering::Relaxed);
        let bytes = self.bytes_sent.load(Ordering::Relaxed);
        format!(
            "Host: profile={:?} codec={} opus={} bitrate={}kbps \
             pkt_interval={:.2}ms subframes={} dtx={} smart_dtx={} \
             packets_sent={} bytes_sent={} send_err={} \
             cap_buf={:.2}ms cap_max_gap={}ms cap_gaps_gt20ms={} cap_overflows={} rebinds={} rej_hs={} true_loss={}pm late_drop={}pm jitter_p95={}us owd_grad={} v2_mismatch={} bt_10ms_gate={}",
            profile,
            codec,
            self.prefer_opus.load(Ordering::Relaxed),
            // Report the bitrate actually used by the TX loop, not the raw
            // UI selection (which can be clamped/floored by the profile).
            self.effective_bitrate_kbps.load(Ordering::Relaxed),
            self.tx_packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0,
            self.tx_subframes_per_packet.load(Ordering::Relaxed),
            self.dtx_silent_mode.load(Ordering::Relaxed),
            self.enable_smart_dtx.load(Ordering::Relaxed),
            packets,
            bytes,
            self.tx_send_errors.load(Ordering::Relaxed),
            self.capture_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0,
            self.capture_cb_max_gap_ms.load(Ordering::Relaxed),
            self.capture_cb_gaps_over_20ms.load(Ordering::Relaxed),
            self.capture_ring_overflows.load(Ordering::Relaxed),
            self.hotplug_rebinds.load(Ordering::Relaxed),
            self.rejected_handshakes.load(Ordering::Relaxed),
            self.max_client_true_loss_permille.load(Ordering::Relaxed),
            self.max_client_late_drop_permille.load(Ordering::Relaxed),
            self.max_client_jitter_p95_us.load(Ordering::Relaxed),
            self.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
            self.legacy_v2_mismatch_packets.load(Ordering::Relaxed),
            self.bt_10ms_gate_active.load(Ordering::Relaxed),
        )
    }

    /// Store a manual video lip-sync trim offset, clamped to
    /// [`MANUAL_LIPSYNC_TRIM_MIN_MS`]..=[`MANUAL_LIPSYNC_TRIM_MAX_MS`].
    pub fn set_manual_lipsync_trim_ms(&self, trim_ms: i16) {
        self.manual_lipsync_trim_ms.store(
            trim_ms.clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS),
            Ordering::Relaxed,
        );
    }

    /// Update `max_client_downstream_delay_ms` through the Group Sync
    /// hysteresis filter without heap allocations.
    #[inline]
    pub fn update_max_client_downstream_delay_ms(&self, raw_max: u16) {
        let published = self.max_client_downstream_delay_ms.load(Ordering::Relaxed);
        let streak = self
            .max_client_downstream_hyst_streak
            .load(Ordering::Relaxed);
        let (next_published, next_streak) =
            crate::control_plane::step_group_delay_hysteresis(published, raw_max, streak);
        self.max_client_downstream_delay_ms
            .store(next_published, Ordering::Relaxed);
        self.max_client_downstream_hyst_streak
            .store(next_streak, Ordering::Relaxed);
    }

    /// Total estimated one-way audio delay (ms) reported to Linux
    /// PipeWire/PulseAudio for browser/player video lip-sync.
    ///
    /// - When a Bluetooth client is connected (`bt > 0`), reports the full
    ///   capture-to-ear estimate plus any clamped manual trim.
    /// - Without Bluetooth, auto-engages at `>= 120 ms` downstream delay
    ///   (e.g. `ScanShield` / heavy Wi-Fi congestion), stays engaged until
    ///   `<= 95 ms` to prevent `0 <-> 125 ms` flapping, and quantizes the base
    ///   offset to 25 ms steps to avoid player A/V stutter during buffer ramps.
    ///   A positive manual trim is always honored even without BT.
    pub fn video_lipsync_offset_ms(&self) -> u16 {
        const NON_BT_LIPSYNC_ENGAGE_MS: u16 = 120;
        const NON_BT_LIPSYNC_DISENGAGE_MS: u16 = 95;
        const NON_BT_LIPSYNC_STEP_MS: u16 = 25;

        let bt = self.max_client_bt_delay_ms.load(Ordering::Relaxed);
        let raw_downstream = self.max_client_downstream_delay_ms.load(Ordering::Relaxed);
        let trim_ms = self
            .manual_lipsync_trim_ms
            .load(Ordering::Relaxed)
            .clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS);

        if bt == 0 {
            let mut engaged = self.non_bt_lipsync_engaged.load(Ordering::Relaxed);
            if !engaged && raw_downstream >= NON_BT_LIPSYNC_ENGAGE_MS {
                engaged = true;
                self.non_bt_lipsync_engaged.store(true, Ordering::Relaxed);
            } else if engaged && raw_downstream <= NON_BT_LIPSYNC_DISENGAGE_MS {
                engaged = false;
                self.non_bt_lipsync_engaged.store(false, Ordering::Relaxed);
            }
            if !engaged {
                return i32::from(trim_ms).clamp(0, i32::from(u16::MAX)) as u16;
            }
        } else {
            self.non_bt_lipsync_engaged.store(false, Ordering::Relaxed);
        }

        let downstream = raw_downstream.max(bt);
        let packet_ms = (self.tx_packet_interval_us.load(Ordering::Relaxed) / 1000) as u16;
        // Include Linux PipeWire/WASAPI capture buffering and Opus RLD encoder
        // lookahead so the host's ProcessLatency offset covers the full
        // capture-to-ear pipeline.
        let cap_ms = ((self.capture_buffer_us.load(Ordering::Relaxed) / 1000) as u16).min(30);
        let codec_ms = if self.active_codec_mode.load(Ordering::Relaxed)
            == audioshare_protocol::wire::CodecMode::OpusRld as u8
        {
            3
        } else {
            0
        };
        // `downstream` already includes BT delay (when active) + excess FIFO
        // above the 10 ms base floor. Add the base floor, framing, capture
        // backlog, and codec lookahead.
        let mut base_ms = downstream
            .saturating_add(10)
            .saturating_add(packet_ms)
            .saturating_add(cap_ms)
            .saturating_add(codec_ms);
        if bt == 0 {
            base_ms = (base_ms / NON_BT_LIPSYNC_STEP_MS) * NON_BT_LIPSYNC_STEP_MS;
        }
        (i32::from(base_ms) + i32::from(trim_ms)).clamp(0, i32::from(u16::MAX)) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn windows_generic_name_with_usb_description_on_randomized_subnet_is_detected() {
        let randomized_ip = Ipv4Addr::new(10, 198, 39, 215);
        for desc in [
            "Remote NDIS based Internet Sharing Device",
            "Remote NDIS Compatible Device",
            "Android USB Ethernet/RNDIS",
            "Linux USB Ethernet/RNDIS Gadget",
            "CDC Ethernet Control Model",
            "USB NCM Network Adapter",
            "RNDIS/Ethernet Gadget #2",
        ] {
            assert!(
                is_usb_interface_name_or_desc("Ethernet 2", Some(desc)),
                "Ethernet 2 with description '{desc}' should classify as USB"
            );
            assert!(
                is_usb_interface_candidate("Ethernet 2", Some(desc), randomized_ip),
                "Ethernet 2 ({randomized_ip}) with description '{desc}' should classify as USB"
            );
        }
    }

    #[test]
    fn generic_name_with_non_usb_description_is_rejected() {
        let randomized_ip = Ipv4Addr::new(10, 198, 39, 215);
        let softap_ip = Ipv4Addr::new(192, 168, 137, 1);
        for desc in [
            "Realtek PCIe GbE Family Controller",
            "Intel(R) Wi-Fi 6E AX211 160MHz",
            "Microsoft Wi-Fi Direct Virtual Adapter",
        ] {
            assert!(
                !is_usb_interface_name_or_desc("Ethernet 2", Some(desc)),
                "Ethernet 2 with description '{desc}' must not classify as USB"
            );
            assert!(
                !is_usb_interface_candidate("Ethernet 2", Some(desc), randomized_ip),
                "Ethernet 2 ({randomized_ip}) with description '{desc}' must not classify as USB"
            );
            assert!(
                !is_usb_interface_candidate("Ethernet 2", Some(desc), softap_ip),
                "SoftAP {softap_ip} with description '{desc}' must not classify as USB"
            );
        }
        assert!(
            !is_usb_interface_candidate("Ethernet 2", None, randomized_ip),
            "Ethernet 2 without description on randomized subnet must not classify as USB"
        );
        assert!(
            !is_usb_interface_candidate("Local Area Connection* 10", None, softap_ip),
            "Windows Wi-Fi Direct SoftAP 192.168.137.1 must not classify as USB"
        );
    }

    #[test]
    fn legacy_subnet_and_linux_predictable_usb_names_are_detected() {
        assert!(is_usb_interface_candidate(
            "Ethernet 2",
            None,
            Ipv4Addr::new(192, 168, 42, 7)
        ));
        for name in ["usb0", "rndis0", "ncm0", "enx001122334455", "enp0s20f0u1", "android0"] {
            assert!(
                is_usb_interface_name_or_desc(name, None),
                "name '{name}' should classify as USB"
            );
        }
        for name in ["eth0", "wlp2s0", "wlo1", "enp3s0", "lo", "docker0"] {
            assert!(
                !is_usb_interface_name_or_desc(name, None),
                "name '{name}' must not classify as USB"
            );
        }
    }

    #[test]
    fn usb_wifi_dongles_are_rejected() {
        let randomized_ip = Ipv4Addr::new(10, 198, 39, 215);
        for desc in [
            "Realtek 8812BU Wireless LAN 802.11ac USB NIC",
            "TP-Link Wireless USB Adapter",
            "Broadcom 802.11ac USB Wi-Fi Adapter",
            "MediaTek WiFi 6 USB Dongle",
            "D-Link DWA-171 WLAN USB Adapter",
        ] {
            assert!(
                !is_usb_interface_name_or_desc("Wi-Fi 2", Some(desc)),
                "USB Wi-Fi description '{desc}' must not classify as USB tethering"
            );
            assert!(
                !is_usb_interface_name_or_desc("Ethernet 3", Some(desc)),
                "Ethernet 3 with USB Wi-Fi description '{desc}' must not classify as USB tethering"
            );
            assert!(
                !is_usb_interface_candidate("Ethernet 3", Some(desc), randomized_ip),
                "Ethernet 3 ({randomized_ip}) with USB Wi-Fi description '{desc}' must not classify as USB tethering"
            );
        }
    }

    #[test]
    fn wireless_bt_and_cellular_exclusions_override_usb_tokens_and_subnet() {
        let randomized_ip = Ipv4Addr::new(10, 198, 39, 215);
        let legacy_usb_ip = Ipv4Addr::new(192, 168, 42, 7);

        let mixed_cases = [
            ("usb0", Some("USB Wireless LAN Adapter")),
            ("enx001122334455", Some("Bluetooth PAN")),
            ("usb0", Some("USB BT PAN")),
            ("Ethernet 3", Some("USB WWAN LTE Modem")),
            ("Ethernet 3", Some("USB 5G Modem")),
            ("rndis0", Some("Cellular LTE Adapter")),
            ("bt-pan", None),
            ("bt0", None),
            ("btpan0", None),
            ("bnep0", None),
            ("Ethernet 3", Some("USB LTE Modem")),
            ("enp0s20f0u1", Some("Qualcomm Snapdragon 5G Modem")),
            ("wlan0", Some("Remote NDIS Compatible Device")),
            ("Ethernet 4", Some("Generic Mobile Broadband MBIM USB Adapter")),
            ("usb0", Some("Qualcomm QMI USB Network Adapter")),
            ("rmnet0", Some("Android USB Network")),
            ("Ethernet 5", Some("USB 4G Dongle")),
            ("Ethernet 6", Some("3G USB Stick")),
        ];

        for (name, desc) in mixed_cases {
            assert!(
                !is_usb_interface_name_or_desc(name, desc),
                "name='{name}' desc={desc:?} must not classify as USB tethering"
            );
            assert!(
                !is_usb_interface_candidate(name, desc, randomized_ip),
                "name='{name}' desc={desc:?} ip={randomized_ip} must not classify as USB tethering"
            );
            assert!(
                !is_usb_interface_candidate(name, desc, legacy_usb_ip),
                "name='{name}' desc={desc:?} ip={legacy_usb_ip} must not classify as USB tethering"
            );
        }

        // Token-aware `bt`, `lte`, and `5g` must not reject valid USB Ethernet adapters.
        for (name, desc) in [
            ("usb0", Some("Subtle USB RNDIS Adapter")),
            ("enx001122334455", Some("Android Debt-Free USB Tether")),
            ("Ethernet 2", Some("Realtek USB GbE Family Controller")),
            ("Ethernet 3", Some("USB 2.5GbE Ethernet")),
            ("Ethernet 4", Some("USB 5GbE Ethernet Adapter")),
            ("Ethernet 5", Some("USB 4GbE Ethernet Adapter")),
            ("Ethernet 6", Some("USB 3GbE Network Adapter")),
        ] {
            assert!(
                is_usb_interface_name_or_desc(name, desc),
                "name='{name}' desc={desc:?} should classify as USB tethering"
            );
            assert!(
                is_usb_interface_candidate(name, desc, randomized_ip),
                "name='{name}' desc={desc:?} ip={randomized_ip} should classify as USB tethering"
            );
        }
    }
}

