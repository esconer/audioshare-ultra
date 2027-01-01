use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::io::BufRead;
use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::process::Child;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(target_os = "windows")]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::media_metadata::NowPlayingMetadata;
use crate::HostTelemetry;

pub const DISCOVERY_PORT: u16 = 65531;
/// Link-local multicast group used alongside subnet broadcast. Some mesh
/// Wi-Fi nodes drop directed/limited broadcasts but still forward multicast.
pub const DISCOVERY_MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 77);
const BEACON_PREFIX: &str = "ASULTRA_BEACON|";
/// Bound the scanner's host map so a spoofed/stale beacon flood cannot grow it
/// without limit. The oldest entry is evicted when a new host pushes past it.
const MAX_DISCOVERED_HOSTS: usize = 64;
/// Refresh cached broadcast targets at most once every 5 s instead of walking
/// the OS interface table on every 250 ms beacon tick.
const BEACON_IFACE_REFRESH: Duration = Duration::from_secs(5);
/// Hard UTF-8 byte ceiling for UDP discovery beacons so every v1.2 beacon fits
/// cleanly inside v1.1.1's 256-byte `DiscoveryScanner` receive buffer (preventing
/// Windows `WSAEMSGSIZE` drops and POSIX mid-codepoint UTF-8 truncation).
pub(crate) const MAX_BEACON_PAYLOAD_BYTES: usize = 255;
/// Fallback host label used when a caller supplies an empty or control/delimiter-only label.
const DEFAULT_BEACON_HOST_LABEL: &str = "AudioShare-Host";
/// Maximum UTF-8 bytes permitted for `host_label` so `base + |mac=...` always
/// fits within `MAX_BEACON_PAYLOAD_BYTES` (45 B fixed overhead + 210 B = 255 B).
const MAX_BEACON_HOST_LABEL_BYTES: usize = 210;
/// Low-frequency cadence for refreshing OS "Now Playing" metadata on the
/// background `DiscoveryBeacon` thread (never on the real-time audio thread).
const BEACON_NOW_PLAYING_REFRESH: Duration = Duration::from_secs(2);
/// Ports advertised by a discovery beacon. Port 0 is not connectable, so a
/// malformed or truncated beacon must not add a host at `IP:0`.
fn beacon_port(raw: &str) -> u16 {
    raw.parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .unwrap_or(crate::DEFAULT_PORT)
}

/// Validate and normalize a 6-octet IEEE 802 MAC address into uppercase
/// `AA:BB:CC:DD:EE:FF` form.
///
/// Accepts `:` or `-` as a consistent separator (with optional surrounding
/// whitespace) and rejects all-zeros (`00:00:00:00:00:00`), broadcast
/// (`FF:FF:FF:FF:FF:FF`), multicast (LSB of first octet set), and malformed
/// inputs.
pub fn parse_and_validate_mac(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let sep = if trimmed.contains(':') && !trimmed.contains('-') {
        ':'
    } else if trimmed.contains('-') && !trimmed.contains(':') {
        '-'
    } else {
        return None;
    };

    let mut octets = [0u8; 6];
    let mut count = 0usize;
    for part in trimmed.split(sep) {
        if count >= 6 || part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        octets[count] = u8::from_str_radix(part, 16).ok()?;
        count += 1;
    }
    if count != 6 {
        return None;
    }

    // Reject all-zeros, broadcast (FF:FF:FF:FF:FF:FF), and any multicast MAC
    // (I/G bit 0 of the first octet set).
    if octets == [0u8; 6] || octets == [0xFFu8; 6] || (octets[0] & 0x01) != 0 {
        return None;
    }

    Some(format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        octets[0], octets[1], octets[2], octets[3], octets[4], octets[5]
    ))
}

/// Parse `getmac /fo csv /nh` stdout on Windows and return the first valid
/// connected unicast MAC address.
#[allow(dead_code)]
fn parse_windows_getmac_csv(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split(',');
        let raw_mac = fields.next()?.trim().trim_matches('"');
        let transport = fields.next().unwrap_or("").trim().trim_matches('"');
        let transport_lower = transport.to_ascii_lowercase();
        // Windows `getmac /fo csv /nh` localizes "Media disconnected" across OS
        // languages ("Medien getrennt", "Média déconnecté", etc.), whereas active
        // TCP/IP-bound adapters always carry the locale-independent NT device
        // prefix `\Device\Tcpip_...`.
        if !transport_lower.starts_with("\\device\\tcpip_")
            || raw_mac.eq_ignore_ascii_case("n/a")
        {
            continue;
        }
        if let Some(valid) = parse_and_validate_mac(raw_mac) {
            return Some(valid);
        }
    }
    None
}

/// Split a single RFC-4180 quoted CSV row emitted by Windows `getmac /v /fo csv /nh`.
#[allow(dead_code)]
fn parse_windows_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                fields.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    fields.push(cur.trim().to_string());
    fields
}

#[allow(dead_code)]
const WINDOWS_EXCLUDED_ADAPTER_TOKENS: &[&str] = &[
    "vethernet",
    "wsl",
    "hyper-v",
    "vmware",
    "virtualbox",
    "tap",
    "wireguard",
    "tailscale",
    "zerotier",
    "bluetooth",
    "rndis",
    "remote ndis",
    "loopback",
    "tunnel",
    "wan miniport",
];

#[allow(dead_code)]
fn is_windows_excluded_adapter(conn_lower: &str, adapter_lower: &str) -> bool {
    WINDOWS_EXCLUDED_ADAPTER_TOKENS
        .iter()
        .any(|tok| conn_lower.contains(tok) || adapter_lower.contains(tok))
}

#[allow(dead_code)]
fn is_windows_preferred_lan_adapter(conn_lower: &str, adapter_lower: &str) -> bool {
    const PREFERRED: &[&str] = &[
        "ethernet",
        "wi-fi",
        "wifi",
        "wlan",
        "wireless",
        "802.11",
        "gbe",
        "gigabit",
        "pcie",
    ];
    PREFERRED
        .iter()
        .any(|tok| conn_lower.contains(tok) || adapter_lower.contains(tok))
}

/// Parse `getmac /v /fo csv /nh` stdout on Windows (`Connection Name`,
/// `Network Adapter`, `Physical Address`, `Transport Name`), excluding
/// virtual/VPN/USB adapters and preferring active physical Ethernet/Wi-Fi
/// adapters bound to `\Device\Tcpip_`.
#[allow(dead_code)]
fn parse_windows_getmac_verbose_csv(output: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = parse_windows_csv_row(trimmed);
        if fields.len() < 4 {
            continue;
        }
        let conn_lower = fields[0].to_ascii_lowercase();
        let adapter_lower = fields[1].to_ascii_lowercase();
        let raw_mac = fields[2].as_str();
        let transport_lower = fields[3].to_ascii_lowercase();
        if !transport_lower.starts_with("\\device\\tcpip_")
            || raw_mac.eq_ignore_ascii_case("n/a")
        {
            continue;
        }
        if is_windows_excluded_adapter(&conn_lower, &adapter_lower) {
            continue;
        }
        let Some(valid) = parse_and_validate_mac(raw_mac) else {
            continue;
        };
        if is_windows_preferred_lan_adapter(&conn_lower, &adapter_lower) {
            return Some(valid);
        }
        if fallback.is_none() {
            fallback = Some(valid);
        }
    }
    fallback
}

/// Detect the host's primary active LAN NIC MAC address (`AA:BB:CC:DD:EE:FF`)
/// for Wake-on-LAN advertisement.
///
/// Prefers real (non-loopback, non-virtual, non-USB) private IPv4 LAN
/// interfaces and gracefully returns `None` when unavailable.
pub fn detect_primary_mac_address() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let ifaces = if_addrs::get_if_addrs().ok()?;
        let mut ipv4_candidates: Vec<(bool, bool, String)> = Vec::new();
        let mut fallback_names: Vec<String> = Vec::new();

        for iface in ifaces {
            if iface.is_loopback()
                || iface.name == "lo"
                || is_virtual_interface_name(&iface.name)
            {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = iface.addr {
                if !v4.ip.is_link_local() && !v4.ip.is_unspecified() {
                    let is_usb = crate::is_usb_interface_name(&iface.name);
                    let is_private = v4.ip.is_private();
                    ipv4_candidates.push((is_usb, !is_private, iface.name.clone()));
                }
            }
            if !fallback_names.contains(&iface.name) {
                fallback_names.push(iface.name);
            }
        }

        // Prefer non-USB, private RFC 1918 LAN interfaces, deterministic by name.
        ipv4_candidates.sort();
        let mut seen: HashSet<String> = HashSet::new();
        for (_, _, name) in ipv4_candidates {
            if !seen.insert(name.clone()) {
                continue;
            }
            let sysfs_path = format!("/sys/class/net/{}/address", name);
            if let Ok(raw) = std::fs::read_to_string(sysfs_path) {
                if let Some(mac) = parse_and_validate_mac(&raw) {
                    return Some(mac);
                }
            }
        }

        fallback_names.sort();
        for name in fallback_names {
            if !seen.insert(name.clone()) {
                continue;
            }
            let sysfs_path = format!("/sys/class/net/{}/address", name);
            if let Ok(raw) = std::fs::read_to_string(sysfs_path) {
                if let Some(mac) = parse_and_validate_mac(&raw) {
                    return Some(mac);
                }
            }
        }

        None
    }

    #[cfg(target_os = "windows")]
    {
        let output = silent_command("getmac")
            .args(["/v", "/fo", "csv", "/nh"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_windows_getmac_verbose_csv(&String::from_utf8_lossy(&output.stdout))
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// Truncate a UTF-8 string to at most `max_bytes` bytes on a clean Unicode
/// scalar value boundary, trimming any trailing whitespace left by the cut.
fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].trim_end()
}

/// Sanitize a discovery beacon `host_label` by stripping the `|` field
/// delimiter and control characters (`\r`, `\n`, `\0`, etc.), trimming
/// whitespace, bounding its UTF-8 byte length, and falling back to
/// [`DEFAULT_BEACON_HOST_LABEL`] if empty.
fn sanitize_beacon_host_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && c != '|')
        .collect();
    let bounded = truncate_utf8_bytes(cleaned.trim(), MAX_BEACON_HOST_LABEL_BYTES);
    if bounded.is_empty() {
        DEFAULT_BEACON_HOST_LABEL.to_string()
    } else {
        bounded.to_string()
    }
}

/// Build a discovery beacon payload. The trailing `enc` field is backward
/// compatible: legacy clients still read the first two fields and ignore it.
fn beacon_payload(host_label: &str, stream_port: u16, encrypted: bool) -> String {
    let safe_label = sanitize_beacon_host_label(host_label);
    format!(
        "{}{}|{}|{}",
        BEACON_PREFIX,
        safe_label,
        stream_port,
        u8::from(encrypted)
    )
}

/// Build a discovery beacon payload with an optional trailing Wake-on-LAN MAC
/// attribute (`|mac=AA:BB:CC:DD:EE:FF`).
///
/// Backward-compatible with v1.1.x clients, which only read the first three
/// `|`-delimited fields (`hostname|port|enc`) and ignore trailing attributes.
fn beacon_payload_with_mac(
    host_label: &str,
    stream_port: u16,
    encrypted: bool,
    mac: Option<&str>,
) -> String {
    let base = beacon_payload(host_label, stream_port, encrypted);
    match mac.and_then(parse_and_validate_mac) {
        Some(valid_mac) => format!("{}|mac={}", base, valid_mac),
        None => base,
    }
}

/// Build a discovery beacon payload with optional trailing Wake-on-LAN MAC
/// (`|mac=...`), preserving the legacy function signature while deliberately
/// omitting all plaintext Now-Playing (`np_*`) fields.
///
/// Connected clients receive Now-Playing updates exclusively over unicast
/// encrypted `ASULMET1` packets. Enforces a hard `<= 255` UTF-8 byte cap.
pub fn beacon_payload_with_metadata(
    host_label: &str,
    stream_port: u16,
    encrypted: bool,
    mac: Option<&str>,
    _now_playing: Option<&NowPlayingMetadata>,
) -> String {
    // Plaintext Now-Playing metadata is intentionally omitted from LAN
    // discovery beacons to prevent passive LAN sniffing and broadcast bloat.
    // Connected clients receive track updates over encrypted unicast ASULMET1.
    let payload = beacon_payload_with_mac(host_label, stream_port, encrypted, mac);
    debug_assert!(payload.len() <= MAX_BEACON_PAYLOAD_BYTES);
    payload
}

/// Parse the `[hostname]|[port]|[enc][|mac=AA:BB:CC:DD:EE:FF]` body of a
/// discovery beacon.
fn parse_beacon_fields_with_mac(rest: &str) -> Option<(&str, u16, bool, Option<String>)> {
    let mut parts = rest.split('|');
    let hostname = parts.next()?;
    let port = beacon_port(parts.next()?);
    let encrypted = parts.next() == Some("1");
    let mut mac = None;
    for extra in parts {
        if let Some(raw_mac) = extra.strip_prefix("mac=") {
            if let Some(valid) = parse_and_validate_mac(raw_mac) {
                mac = Some(valid);
                break;
            }
        }
    }
    Some((hostname, port, encrypted, mac))
}

/// Parse the `[hostname]|[port]|[enc]` body of a discovery beacon.
#[allow(dead_code)]
fn parse_beacon_fields(rest: &str) -> Option<(&str, u16, bool)> {
    parse_beacon_fields_with_mac(rest).map(|(hostname, port, encrypted, _)| (hostname, port, encrypted))
}

/// Parsed fields from a discovery beacon body:
/// `(hostname, stream_port, encrypted, optional_mac, optional_now_playing)`.
pub type ParsedBeaconFields<'a> = (&'a str, u16, bool, Option<String>, Option<NowPlayingMetadata>);

/// Parse a discovery beacon body including optional MAC and text-only
/// "Now Playing" metadata attributes.
pub fn parse_beacon_fields_with_metadata(rest: &str) -> Option<ParsedBeaconFields<'_>> {
    let (hostname, port, encrypted, mac) = parse_beacon_fields_with_mac(rest)?;
    // Plaintext np_* beacon fields are ignored; metadata arrives via authenticated ASULMET1.
    let now_playing: Option<NowPlayingMetadata> = None;
    Some((hostname, port, encrypted, mac, now_playing))
}

/// Docker/WSL/VMware/VirtualBox, VPN/tunnel, and bridge interfaces are not real
/// LAN segments. Broadcasting discovery beacons on them leaks traffic into
/// virtual/VPN subnets and makes phones advertise phantom or unreachable hosts.
pub(crate) fn is_virtual_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("docker")
        || lower.contains("wsl")
        || lower.contains("vethernet")
        || lower.starts_with("veth")
        || lower.contains("vmware")
        || lower.contains("vmnet")
        || lower.contains("vbox")
        || lower.contains("virtualbox")
        || lower.contains("virbr")
        || lower.contains("br-")
        || lower.contains("tailscale")
        || lower.contains("wireguard")
        || lower.starts_with("wg")
        || lower.contains("wintun")
        || lower.contains("openvpn")
        || lower.contains("zerotier")
        || lower.starts_with("zt")
        || lower.contains("nordlynx")
        || lower.contains("cloudflare")
        || lower.contains("warp")
        || lower.contains("hamachi")
        || lower.contains("radmin")
        || lower.contains("bluetooth")
        || lower.contains("npcap")
        || lower.starts_with("tun")
        || lower.starts_with("tap")
        || lower.starts_with("utun")
        || lower.contains("mullvad")
        || lower.contains("proton")
        || lower.contains("podman")
        || lower.starts_with("lxdbr")
        || lower.starts_with("incusbr")
        || lower.starts_with("awdl")
        || lower.starts_with("llw")
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[inline]
pub(crate) fn silent_command(program: &str) -> Command {
    let cmd = Command::new(program);
    #[cfg(target_os = "windows")]
    {
        let mut cmd = cmd;
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd
    }
}

#[cfg(target_os = "linux")]
#[inline]
pub(crate) fn pactl_command() -> Command {
    let mut cmd = Command::new("pactl");
    cmd.env("LC_ALL", "C").env("LANG", "C");
    cmd
}

/// Run `pactl <args>` with a bounded timeout and optional cancellation flag so a
/// wedged PipeWire/PulseAudio daemon can never hang `Drop` or UI shutdown threads.
#[cfg(target_os = "linux")]
pub(crate) fn pactl_output_with_timeout(
    args: &[&str],
    timeout: Duration,
    running: Option<&AtomicBool>,
) -> Option<std::process::Output> {
    use std::io::Read;
    const MAX_PACTL_STDOUT_BYTES: u64 = 4 * 1024 * 1024;
    let mut child = pactl_command()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout concurrently on a helper thread so large outputs (e.g.
    // `pactl list sink-inputs`) can never fill the OS pipe buffer and deadlock
    // before `try_wait()` observes exit.
    let stdout_pipe = child.stdout.take();
    let reader_handle = stdout_pipe.map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(MAX_PACTL_STDOUT_BYTES).read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let stdout = reader_handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default();
            return Some(std::process::Output {
                status,
                stdout,
                stderr: Vec::new(),
            });
        }
        if running.map(|r| !r.load(Ordering::Relaxed)).unwrap_or(false)
            || Instant::now() >= deadline
        {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = reader_handle {
                let _ = h.join();
            }
            return None;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(target_os = "linux")]
const PACTL_DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(target_os = "linux")]
pub(crate) fn pactl_stdout(args: &[&str]) -> Option<String> {
    let o = pactl_output_with_timeout(args, PACTL_DEFAULT_TIMEOUT, None)?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

#[cfg(target_os = "linux")]
pub(crate) fn pactl_stdout_trimmed(args: &[&str]) -> Option<String> {
    let s = pactl_stdout(args)?;
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(target_os = "linux")]
pub(crate) fn pactl_run(args: &[&str]) -> bool {
    pactl_output_with_timeout(args, PACTL_DEFAULT_TIMEOUT, None)
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
pub(crate) fn load_audioshare_null_sink_module() -> Option<String> {
    pactl_stdout_trimmed(&[
        "load-module",
        "module-null-sink",
        "sink_name=AudioShare_Ultra",
        "sink_properties=device.description=AudioShare_Wireless_Speaker",
    ])
}

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct WindowsGuid {
    pub(crate) data1: u32,
    pub(crate) data2: u16,
    pub(crate) data3: u16,
    pub(crate) data4: [u8; 8],
}

#[derive(Debug, Clone)]
pub struct DiscoveredHost {
    pub hostname: String,
    pub addr: SocketAddr,
    pub is_usb: bool,
    /// Whether the advertising host requires a PIN (from the `enc` beacon bit).
    pub encrypted: bool,
    pub last_seen: Instant,
}

pub struct DiscoveryBeacon {
    running: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DiscoveryBeacon {
    pub fn start(stream_port: u16, host_label: String) -> Self {
        Self::start_with_encryption_flag(stream_port, host_label, Arc::new(AtomicBool::new(false)))
    }

    /// Advertise whether this host has a PIN configured (and its primary LAN
    /// MAC address for Wake-on-LAN, when detected) so the phone can hide the
    /// PIN box for open hosts and store WoL metadata automatically.
    pub fn start_with_encryption_flag(
        stream_port: u16,
        host_label: String,
        encrypted: Arc<AtomicBool>,
    ) -> Self {
        Self::start_with_encryption_and_mac(
            stream_port,
            host_label,
            encrypted,
            detect_primary_mac_address(),
        )
    }

    /// Start a discovery beacon bound to [`HostTelemetry`] so optional
    /// Wake-on-LAN MAC and text-only "Now Playing" metadata are advertised
    /// automatically in a backward-compatible way.
    pub fn start_with_telemetry(
        stream_port: u16,
        host_label: String,
        encrypted: Arc<AtomicBool>,
        telemetry: Arc<HostTelemetry>,
    ) -> Self {
        let host_mac = telemetry
            .host_mac_address()
            .or_else(detect_primary_mac_address);
        Self::start_inner(stream_port, host_label, encrypted, host_mac, Some(telemetry))
    }

    /// Start a discovery beacon with an explicit optional Wake-on-LAN MAC
    /// address (validated and normalized before transmission).
    pub fn start_with_encryption_and_mac(
        stream_port: u16,
        host_label: String,
        encrypted: Arc<AtomicBool>,
        host_mac: Option<String>,
    ) -> Self {
        Self::start_inner(stream_port, host_label, encrypted, host_mac, None)
    }

    fn start_inner(
        stream_port: u16,
        host_label: String,
        encrypted: Arc<AtomicBool>,
        host_mac: Option<String>,
        telemetry: Option<Arc<HostTelemetry>>,
    ) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let run_clone = Arc::clone(&running);
        let fallback_mac = host_mac.as_deref().and_then(parse_and_validate_mac);

        let handle = std::thread::Builder::new()
            .name("as-ultra-beacon".into())
            .spawn(move || {
                let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
                    return;
                };
                let _ = sock.set_broadcast(true);
                // Link-local scope: never leak discovery beacons past the LAN.
                let _ = sock.set_multicast_ttl_v4(1);
                // Interface enumeration is comparatively expensive. Cache the
                // per-interface (local_ip, broadcast_addr) pairs and refresh only every 5 s.
                let mut iface_targets: Vec<(Ipv4Addr, SocketAddr)> = Vec::new();
                let mut last_iface_scan: Option<Instant> = None;
                let mut last_np_poll: Option<Instant> = None;
                let mut last_polled_np: Option<NowPlayingMetadata> = None;
                let mut last_encrypted: Option<bool> = None;
                let mut last_mac: Option<String> = None;
                let mut last_now_playing: Option<NowPlayingMetadata> = None;
                let mut cached_payload = String::new();
                while run_clone.load(Ordering::Relaxed) {
                    if let Some(ref t) = telemetry {
                        refresh_beacon_now_playing_if_due(
                            t,
                            &mut last_np_poll,
                            &mut last_polled_np,
                            Instant::now(),
                            crate::media_metadata::read_current_now_playing,
                        );
                    }
                    let enc = encrypted.load(Ordering::Relaxed);
                    let current_mac =
                        effective_beacon_mac(telemetry.as_deref(), fallback_mac.as_deref());
                    let current_np = telemetry.as_ref().and_then(|t| t.now_playing());
                    if last_encrypted != Some(enc)
                        || last_mac != current_mac
                        || last_now_playing != current_np
                    {
                        cached_payload = beacon_payload_with_metadata(
                            &host_label,
                            stream_port,
                            enc,
                            current_mac.as_deref(),
                            current_np.as_ref(),
                        );
                        last_encrypted = Some(enc);
                        last_mac = current_mac;
                        last_now_playing = current_np;
                    }
                    let payload = cached_payload.as_str();
                    let _ = sock.send_to(
                        payload.as_bytes(),
                        SocketAddr::from(([255, 255, 255, 255], DISCOVERY_PORT)),
                    );
                    let mcast_dest = SocketAddr::from((DISCOVERY_MULTICAST_GROUP, DISCOVERY_PORT));
                    let _ = sock.send_to(payload.as_bytes(), mcast_dest);

                    if last_iface_scan
                        .map(|t| t.elapsed() >= BEACON_IFACE_REFRESH)
                        .unwrap_or(true)
                    {
                        last_iface_scan = Some(Instant::now());
                        iface_targets.clear();
                        // Use the OS-reported broadcast address (correct for
                        // /16, /23, point-to-point and USB tethering links)
                        // instead of assuming /24. Fall back to the legacy
                        // x.y.z.255 form. Virtual NICs (Docker/WSL/VMware/
                        // VBox/virbr/br-) are skipped: they are not real LANs.
                        if let Ok(ifaces) = if_addrs::get_if_addrs() {
                            for iface in ifaces {
                                if iface.is_loopback() || is_virtual_interface_name(&iface.name) {
                                    continue;
                                }
                                if let if_addrs::IfAddr::V4(v4) = iface.addr {
                                    if v4.ip.is_link_local() || v4.ip.is_unspecified() {
                                        continue;
                                    }
                                    let bcast = v4.broadcast.unwrap_or_else(|| {
                                        let o = v4.ip.octets();
                                        Ipv4Addr::new(o[0], o[1], o[2], 255)
                                    });
                                    iface_targets
                                        .push((v4.ip, SocketAddr::from((bcast, DISCOVERY_PORT))));
                                }
                            }
                        }
                    }
                    let sock_ref = socket2::SockRef::from(&sock);
                    for &(local_ip, bcast_target) in &iface_targets {
                        let _ = sock.send_to(payload.as_bytes(), bcast_target);
                        // Also emit the link-local multicast beacon explicitly out
                        // of each physical NIC so multi-homed hosts (Ethernet +
                        // Wi-Fi / Hotspot / USB RNDIS) discover cleanly even when
                        // the default route points at Ethernet.
                        if sock_ref.set_multicast_if_v4(&local_ip).is_ok() {
                            let _ = sock.send_to(payload.as_bytes(), mcast_dest);
                        }
                    }
                    let _ = sock_ref.set_multicast_if_v4(&Ipv4Addr::UNSPECIFIED);
                    for _ in 0..10 {
                        if !run_clone.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            })
            .ok();

        Self { running, handle }
    }
}

/// Resolve the MAC address to advertise on the current beacon broadcast tick.
/// Re-reads [`HostTelemetry::host_mac_address`] on every tick so runtime
/// `set_host_mac_address(...)` updates take effect live, falling back to the
/// startup-detected MAC when `telemetry` has no explicit MAC set.
fn effective_beacon_mac(
    telemetry: Option<&HostTelemetry>,
    fallback_mac: Option<&str>,
) -> Option<String> {
    telemetry
        .and_then(HostTelemetry::host_mac_address)
        .or_else(|| fallback_mac.map(str::to_string))
}

/// Poll OS "Now Playing" metadata at most once per [`BEACON_NOW_PLAYING_REFRESH`]
/// on the background beacon thread and push changes into [`HostTelemetry`].
///
/// Only writes to `telemetry` when the polled OS metadata actually transitions
/// (e.g. `None -> Some`, `Some(A) -> Some(B)`, or `Some(B) -> None`), so an
/// inactive OS media reader returning `None` never clobbers manually injected
/// `telemetry.set_now_playing(...)` values.
fn refresh_beacon_now_playing_if_due<F>(
    telemetry: &HostTelemetry,
    last_poll: &mut Option<Instant>,
    last_polled_np: &mut Option<NowPlayingMetadata>,
    now: Instant,
    poll_now_playing: F,
) where
    F: FnOnce() -> Option<NowPlayingMetadata>,
{
    let due = last_poll
        .map(|at| now.saturating_duration_since(at) >= BEACON_NOW_PLAYING_REFRESH)
        .unwrap_or(true);
    if !due {
        return;
    }
    *last_poll = Some(now);
    let polled = poll_now_playing();
    if polled != *last_polled_np {
        telemetry.set_now_playing(polled.clone());
        *last_polled_np = polled;
    }
}

impl Drop for DiscoveryBeacon {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct DiscoveryScanner {
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    hosts: Arc<Mutex<HashMap<SocketAddr, DiscoveredHost>>>,
    host_macs: Arc<Mutex<HashMap<SocketAddr, String>>>,
    host_now_playing: Arc<Mutex<HashMap<SocketAddr, NowPlayingMetadata>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DiscoveryScanner {
    pub fn start() -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let paused = Arc::new(AtomicBool::new(false));
        let hosts = Arc::new(Mutex::new(HashMap::<SocketAddr, DiscoveredHost>::new()));
        let host_macs = Arc::new(Mutex::new(HashMap::<SocketAddr, String>::new()));
        let host_now_playing = Arc::new(Mutex::new(HashMap::<SocketAddr, NowPlayingMetadata>::new()));
        let run_clone = Arc::clone(&running);
        let paused_clone = Arc::clone(&paused);
        let hosts_clone = Arc::clone(&hosts);
        let host_macs_clone = Arc::clone(&host_macs);
        let host_now_playing_clone = Arc::clone(&host_now_playing);

        let handle = std::thread::Builder::new()
            .name("as-ultra-scanner".into())
            .spawn(move || {
                let Ok(raw_sock) = socket2::Socket::new(
                    socket2::Domain::IPV4,
                    socket2::Type::DGRAM,
                    Some(socket2::Protocol::UDP),
                ) else {
                    return;
                };
                let _ = raw_sock.set_reuse_address(true);
                #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
                let _ = raw_sock.set_reuse_port(true);
                let bind_addr = SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT));
                if raw_sock.bind(&bind_addr.into()).is_err() {
                    return;
                }
                let sock: UdpSocket = raw_sock.into();
                // Join the link-local multicast group on the default route and
                // on every valid LAN interface (mesh nodes/APs may only forward
                // multicast on a specific interface).
                let _ = sock.join_multicast_v4(&DISCOVERY_MULTICAST_GROUP, &Ipv4Addr::UNSPECIFIED);
                let mut joined_mcast_ips: HashSet<Ipv4Addr> = HashSet::new();
                for iface in crate::list_valid_host_interfaces() {
                    if let IpAddr::V4(ip) = iface.ip {
                        if !joined_mcast_ips.contains(&ip)
                            && sock.join_multicast_v4(&DISCOVERY_MULTICAST_GROUP, &ip).is_ok()
                        {
                            joined_mcast_ips.insert(ip);
                        }
                    }
                }
                let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
                let mut buf = [0u8; 1024];
                let mut last_mcast_refresh = Instant::now();
                let mut last_prune = Instant::now();

                while run_clone.load(Ordering::Relaxed) {
                    // While paused (e.g. the app is in the background or a
                    // network switch is in progress) check FIRST and skip all
                    // work — including the 2 s multicast refresh — sleeping
                    // 250 ms instead of waking every 50 ms. The socket stays
                    // bound; datagrams queue in the kernel and are processed
                    // as soon as scanning resumes.
                    if paused_clone.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(250));
                        continue;
                    }
                    if last_mcast_refresh.elapsed() >= Duration::from_secs(2) {
                        last_mcast_refresh = Instant::now();
                        let current_ips: HashSet<Ipv4Addr> = crate::list_valid_host_interfaces()
                            .into_iter()
                            .filter_map(|iface| match iface.ip {
                                IpAddr::V4(ip) => Some(ip),
                                IpAddr::V6(_) => None,
                            })
                            .collect();
                        let departed: Vec<Ipv4Addr> = joined_mcast_ips
                            .difference(&current_ips)
                            .copied()
                            .collect();
                        for ip in departed {
                            let _ = sock.leave_multicast_v4(&DISCOVERY_MULTICAST_GROUP, &ip);
                            joined_mcast_ips.remove(&ip);
                        }
                        for ip in current_ips {
                            if !joined_mcast_ips.contains(&ip)
                                && sock.join_multicast_v4(&DISCOVERY_MULTICAST_GROUP, &ip).is_ok()
                            {
                                joined_mcast_ips.insert(ip);
                            }
                        }
                    }
                    let mut pruned_in_insert = false;
                    if let Ok((len, src)) = sock.recv_from(&mut buf) {
                        // The thread may have been blocked inside recv_from when
                        // a pause was requested, so re-check before processing.
                        if paused_clone.load(Ordering::Relaxed) {
                            continue;
                        }
                        if let Ok(msg) = std::str::from_utf8(&buf[..len]) {
                            if let Some(rest) = msg.strip_prefix(BEACON_PREFIX) {
                                if let Some((hostname, port, encrypted, mac, now_playing)) =
                                    parse_beacon_fields_with_metadata(rest)
                                {
                                    let host_addr = SocketAddr::new(src.ip(), port);
                                    let is_usb = crate::is_usb_subnet_ip(src.ip());

                                    let mut hosts = hosts_clone.lock().unwrap_or_else(|e| e.into_inner());
                                    let mut macs = host_macs_clone.lock().unwrap_or_else(|e| e.into_inner());
                                    let mut np_map = host_now_playing_clone
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    // Bound the map against beacon floods /
                                    // stale entries: evict the least recently
                                    // seen host before adding a new one.
                                    if !hosts.contains_key(&host_addr)
                                        && hosts.len() >= MAX_DISCOVERED_HOSTS
                                    {
                                        if let Some(oldest) = hosts
                                            .iter()
                                            .min_by_key(|(_, v)| v.last_seen)
                                            .map(|(addr, _)| *addr)
                                        {
                                            hosts.remove(&oldest);
                                            macs.remove(&oldest);
                                            np_map.remove(&oldest);
                                        }
                                    }
                                    hosts.insert(
                                        host_addr,
                                        DiscoveredHost {
                                            hostname: sanitize_beacon_host_label(hostname),
                                            addr: host_addr,
                                            is_usb,
                                            encrypted,
                                            last_seen: Instant::now(),
                                        },
                                    );
                                    match mac {
                                        Some(valid_mac) => {
                                            macs.insert(host_addr, valid_mac);
                                        }
                                        None => {
                                            macs.remove(&host_addr);
                                        }
                                    }
                                    match now_playing {
                                        Some(meta) => {
                                            np_map.insert(host_addr, meta);
                                        }
                                        None => {
                                            np_map.remove(&host_addr);
                                        }
                                    }
                                    if last_prune.elapsed() >= Duration::from_secs(1) {
                                        hosts.retain(|_, v| {
                                            v.last_seen.elapsed() < Duration::from_secs(4)
                                        });
                                        macs.retain(|addr, _| hosts.contains_key(addr));
                                        np_map.retain(|addr, _| hosts.contains_key(addr));
                                        last_prune = Instant::now();
                                        pruned_in_insert = true;
                                    }
                                }
                            }
                        }
                    }
                    if !pruned_in_insert && last_prune.elapsed() >= Duration::from_secs(1) {
                        let mut hosts = hosts_clone.lock().unwrap_or_else(|e| e.into_inner());
                        hosts.retain(|_, v| v.last_seen.elapsed() < Duration::from_secs(4));
                        host_macs_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .retain(|addr, _| hosts.contains_key(addr));
                        host_now_playing_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .retain(|addr, _| hosts.contains_key(addr));
                        last_prune = Instant::now();
                    }
                }
            })
            .ok();

        Self {
            running,
            paused,
            hosts,
            host_macs,
            host_now_playing,
            handle,
        }
    }

    /// Pause or resume UDP beacon reception. While paused the scanner keeps
    /// its socket bound but does not drain or register any beacons; queued
    /// datagrams are processed after `set_paused(false)`.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn discovered_hosts(&self) -> Vec<DiscoveredHost> {
        let mut list: Vec<DiscoveredHost> = self
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|v| v.last_seen.elapsed() < Duration::from_secs(4))
            .cloned()
            .collect();
        list.sort_by_key(|h| (!h.is_usb, h.hostname.to_ascii_lowercase(), h.addr));
        list
    }

    /// Return the validated Wake-on-LAN MAC address (`AA:BB:CC:DD:EE:FF`)
    /// advertised by a recently discovered host, if present.
    pub fn discovered_host_mac(&self, addr: SocketAddr) -> Option<String> {
        let is_fresh = self
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&addr)
            .map(|h| h.last_seen.elapsed() < Duration::from_secs(4))
            .unwrap_or(false);
        if !is_fresh {
            return None;
        }
        self.host_macs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&addr)
            .cloned()
    }

    /// Return the sanitized text-only "Now Playing" metadata advertised by a
    /// recently discovered host, if present.
    pub fn discovered_host_now_playing(&self, addr: SocketAddr) -> Option<NowPlayingMetadata> {
        let is_fresh = self
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&addr)
            .map(|h| h.last_seen.elapsed() < Duration::from_secs(4))
            .unwrap_or(false);
        if !is_fresh {
            return None;
        }
        self.host_now_playing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&addr)
            .cloned()
    }
}

impl Drop for DiscoveryScanner {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Serial numbers that still need `adb reverse` on this poll.
///
/// A newly attached device is always armed immediately, even while another
/// device is streaming, so multi-phone setups keep working. The periodic
/// re-arm is only allowed when no ADB TCP session is active: running
/// `adb reverse` every 10 s during playback injects control traffic into the
/// same USB/ADB link that carries the audio tunnel.
fn adb_reverse_targets<'a>(
    serials: &'a [String],
    armed: &HashSet<String>,
    periodic: bool,
) -> Vec<&'a str> {
    serials
        .iter()
        .filter(|serial| periodic || !armed.contains(serial.as_str()))
        .map(String::as_str)
        .collect()
}

/// Plan which attached ADB serials need `adb reverse` on this poll.
///
/// Unplugged serials are pruned from `armed` so re-plugging a second phone
/// while another is actively streaming re-arms it immediately. Periodic
/// re-arming is suppressed whenever `active_sessions > 0` so live USB/ADB
/// audio tunnels are never disrupted, while newly attached serials are always
/// returned for immediate arming.
fn plan_adb_poll_targets<'a>(
    serials: &'a [String],
    armed: &mut HashSet<String>,
    active_sessions: usize,
    periodic_due: bool,
) -> Vec<&'a str> {
    armed.retain(|s| serials.iter().any(|cur| cur == s));
    let periodic = active_sessions == 0 && periodic_due;
    adb_reverse_targets(serials, armed, periodic)
}

/// Number of 50 ms sleep ticks between `adb devices` polls: 2 s when idle,
/// stretched to 4 s while an ADB session is actively streaming to keep
/// discovery gentle without starving newly plugged-in phones.
#[inline]
const fn adb_poll_interval_ticks(active_sessions: usize) -> usize {
    if active_sessions > 0 { 80 } else { 40 }
}

/// Run an `adb` CLI command with periodic `running` checks so `Drop` can kill
/// a slow/cold-starting `adb` child and join within ~25 ms.
fn run_adb_interruptible(
    args: &[&str],
    running: &AtomicBool,
    timeout: Duration,
    capture_stdout: bool,
) -> Option<std::process::Output> {
    if !running.load(Ordering::Relaxed) {
        return None;
    }
    let mut child = silent_command("adb")
        .args(args)
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        if !running.load(Ordering::Relaxed) || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

type AdbSessionHandles = Arc<Mutex<Vec<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>>>;

pub struct AdbUsbWatcher {
    running: Arc<AtomicBool>,
    pub usb_device_connected: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    tcp_bridge_handle: Option<std::thread::JoinHandle<()>>,
    session_handles: AdbSessionHandles,
}

impl AdbUsbWatcher {
    pub fn start(port: u16) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let usb_device_connected = Arc::new(AtomicBool::new(false));
        let run_clone = Arc::clone(&running);
        let usb_clone = Arc::clone(&usb_device_connected);
        let bridge_run = Arc::clone(&running);
        // Shared across every accepted ADB reverse session so a flood of
        // connects cannot spawn unbounded reader/writer thread pairs.
        let active_sessions = Arc::new(AtomicUsize::new(0));
        let watcher_sessions = Arc::clone(&active_sessions);
        let session_handles: AdbSessionHandles = Arc::new(Mutex::new(Vec::new()));
        let bridge_session_handles = Arc::clone(&session_handles);

        let handle = std::thread::Builder::new()
            .name("as-ultra-adb-watcher".into())
            .spawn(move || {
                let mut last_reverse: Option<Instant> = None;
                // Serials whose reverse tunnel was armed since they attached.
                // Cleared when `adb devices` goes empty (unplug/daemon restart)
                // so a reattached device is armed immediately.
                let mut armed_serials: HashSet<String> = HashSet::new();
                while run_clone.load(Ordering::Relaxed) {
                    // Enumerate all attached ADB devices in the "device" state so
                    // `adb reverse` still succeeds when multiple phones or an
                    // emulator + phone are connected simultaneously (bare
                    // `adb get-state` / `adb reverse` fails with "more than one
                    // device/emulator"). Keep polling gently even while a session
                    // is active so a 2nd newly plugged-in phone is still armed.
                    let serials: Vec<String> = run_adb_interruptible(
                        &["devices"],
                        &run_clone,
                        Duration::from_secs(3),
                        true,
                    )
                    .filter(|o| o.status.success())
                    .map(|o| {
                        String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .skip(1)
                            .filter_map(|line| {
                                let mut parts = line.split_whitespace();
                                let serial = parts.next()?;
                                let state = parts.next()?;
                                if state == "device" && !serial.is_empty() {
                                    Some(serial.to_string())
                                } else {
                                    None
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                    let has_device = !serials.is_empty();

                    usb_clone.store(has_device, Ordering::Relaxed);

                    // `adb reverse` is not durable across a USB cable yank or
                    // an ADB daemon restart: the tunnel silently disappears
                    // while `adb devices` still reports a device. Re-arm newly
                    // attached serials immediately (even during active streaming)
                    // and only run periodic re-arming when no session is active.
                    if has_device {
                        let active = watcher_sessions.load(Ordering::Acquire);
                        let periodic_due = last_reverse
                            .map(|t| t.elapsed() >= Duration::from_secs(10))
                            .unwrap_or(true);
                        let targets = plan_adb_poll_targets(
                            &serials,
                            &mut armed_serials,
                            active,
                            periodic_due,
                        );
                        if !targets.is_empty() {
                            let port_spec = format!("tcp:{}", port);
                            let mut any_armed = false;
                            for serial in targets {
                                if !run_clone.load(Ordering::Relaxed) {
                                    break;
                                }
                                // If a session became active mid-loop, skip periodic
                                // re-arms of already-armed serials, but still arm
                                // newly attached un-armed serials.
                                if watcher_sessions.load(Ordering::Acquire) > 0
                                    && armed_serials.contains(serial)
                                {
                                    continue;
                                }
                                let armed_ok = run_adb_interruptible(
                                    &["-s", serial, "reverse", &port_spec, &port_spec],
                                    &run_clone,
                                    Duration::from_secs(3),
                                    false,
                                )
                                .map(|o| o.status.success())
                                .unwrap_or(false);
                                if armed_ok {
                                    armed_serials.insert(serial.to_string());
                                    any_armed = true;
                                }
                            }
                            if any_armed {
                                last_reverse = Some(Instant::now());
                            }
                        }
                    } else {
                        armed_serials.clear();
                        last_reverse = None;
                    }
                    // Poll `run_clone` every 50 ms instead of blocking in an
                    // uninterruptible sleep so `AdbUsbWatcher::drop()` returns
                    // immediately without freezing the desktop GUI.
                    let sleep_ticks =
                        adb_poll_interval_ticks(watcher_sessions.load(Ordering::Acquire));
                    for _ in 0..sleep_ticks {
                        if !run_clone.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            })
            .ok();

        // Loopback-only TCP_NODELAY bridge for `adb reverse tcp:P tcp:P`.
        // Bind synchronously: the GUI may create this watcher and immediately
        // connect a client, so a listener bound inside the spawned thread
        // would race that first connect. ADB tunnels TCP streams but has no
        // UDP forwarding; this adapts loopback TCP to the host's UDP listener.
        let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok();
        let tcp_bridge_handle = tcp_listener.and_then(|listener| {
            std::thread::Builder::new()
            .name("as-ultra-adb-tcp-bridge".into())
            .spawn(move || {
                let _ = listener.set_nonblocking(true);
                while bridge_run.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => spawn_host_adb_tcp_session(
                            stream,
                            port,
                            Arc::clone(&bridge_run),
                            Arc::clone(&active_sessions),
                            Arc::clone(&bridge_session_handles),
                        ),
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            })
            .ok()
        });

        Self {
            running,
            usb_device_connected,
            handle,
            tcp_bridge_handle,
            session_handles,
        }
    }
}

/// Maximum number of simultaneous `adb reverse` TCP sessions bridged by one
/// `AdbUsbWatcher`. Each session owns two worker threads, so capping sessions
/// also bounds the thread/channel fan-out from a buggy or hostile peer.
const MAX_ADB_TCP_SESSIONS: usize = 8;

/// Overall deadline for a single framed read (length prefix or packet body).
/// The socket's 200 ms read timeout still unblocks the worker sooner on
/// shutdown; this is only a safety net against a stalled peer.
const ADB_TCP_READ_DEADLINE: Duration = Duration::from_secs(2);
const ADB_TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// Bounded outbound ADB audio queue ceiling in 2.5 ms subframes (~35 ms).
/// When USB stalls briefly, whole oldest UDP datagrams are shed before
/// starting a TCP frame write rather than aborting or accumulating bufferbloat.
const ADB_OUT_MAX_QUEUED_SUBFRAMES: usize = 14;
const ADB_OUT_QUEUE_CAP: usize = 32;

/// One reserved slot in the shared session counter. Cloned into both worker
/// threads so the slot is released only when the last clone drops — i.e. after
/// *both* threads have exited. RAII also covers every early-return / spawn-
/// failure path, so the counter can never leak a slot.
struct AdbSessionSlot(Arc<AtomicUsize>);

impl Drop for AdbSessionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Read a 2-byte big-endian frame length prefix with a bounded idle deadline
/// (`ADB_TCP_IDLE_TIMEOUT`) when `filled == 0` so silent/stalled peers cannot
/// pin an [`AdbSessionSlot`] indefinitely. Once the first byte of a frame
/// arrives (`filled == 1`), enforces `ADB_TCP_READ_DEADLINE` so a half-open
/// stalled peer times out promptly.
fn read_frame_len_interruptible<T: Read>(
    reader: &mut T,
    alive: &AtomicBool,
    running: &AtomicBool,
) -> std::io::Result<u16> {
    read_frame_len_interruptible_with_idle(reader, alive, running, ADB_TCP_IDLE_TIMEOUT)
}

fn read_frame_len_interruptible_with_idle<T: Read>(
    reader: &mut T,
    alive: &AtomicBool,
    running: &AtomicBool,
    idle_timeout: Duration,
) -> std::io::Result<u16> {
    let mut len_buf = [0u8; 2];
    let mut filled = 0usize;
    let idle_deadline = Instant::now() + idle_timeout;
    let mut partial_deadline: Option<Instant> = None;
    while filled < 2 {
        if !alive.load(Ordering::Relaxed) || !running.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ADB TCP session stopping",
            ));
        }
        if let Some(dl) = partial_deadline {
            if Instant::now() >= dl {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "ADB TCP length prefix read deadline exceeded",
                ));
            }
        } else if Instant::now() >= idle_deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "ADB TCP idle read deadline exceeded",
            ));
        }
        match reader.read(&mut len_buf[filled..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "ADB TCP peer closed connection",
                ));
            }
            Ok(n) => {
                filled += n;
                if filled == 1 && partial_deadline.is_none() {
                    partial_deadline = Some(Instant::now() + ADB_TCP_READ_DEADLINE);
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(u16::from_be_bytes(len_buf))
}

/// Read exactly `buf.len()` bytes, preserving partial progress across
/// `WouldBlock` / `TimedOut` / `Interrupted` instead of restarting
/// at offset 0 and corrupting the wire framing. The deadline is rechecked on
/// every retry so a peer that trickles bytes cannot pin a worker forever.
fn read_exact_interruptible<T: Read>(
    reader: &mut T,
    buf: &mut [u8],
    deadline: Instant,
    alive: &AtomicBool,
    running: &AtomicBool,
) -> std::io::Result<()> {
    let mut filled = 0usize;
    while filled < buf.len() {
        if !alive.load(Ordering::Relaxed) || !running.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ADB TCP bridge stopped",
            ));
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "ADB TCP framing read deadline exceeded",
            ));
        }
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "ADB TCP peer closed mid-frame",
                ));
            }
            Ok(n) => filled += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write a complete framed packet to the ADB TCP stream, retrying `Interrupted`
/// while failing cleanly on `TimedOut` / `WriteZero` / peer close.
fn write_all_interruptible<W: Write>(
    writer: &mut W,
    buf: &[u8],
    alive: &AtomicBool,
    running: &AtomicBool,
) -> std::io::Result<()> {
    let mut written = 0usize;
    while written < buf.len() {
        if !alive.load(Ordering::Relaxed) || !running.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ADB TCP session stopping",
            ));
        }
        match writer.write(&buf[written..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "ADB TCP write returned 0 bytes",
                ));
            }
            Ok(n) => written += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Non-blocking UDP receive on a blocking `UdpSocket` without mutating
/// `O_NONBLOCK`/`FIONBIO`. Returns `WouldBlock` when no datagram is queued.
#[inline]
fn udp_recv_nonblocking(socket: &UdpSocket, buf: &mut [u8]) -> std::io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let rc = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if rc >= 0 {
            Ok(rc as usize)
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "ws2_32")]
        extern "system" {
            fn ioctlsocket(s: usize, cmd: i32, argp: *mut u32) -> i32;
        }
        const FIONREAD: i32 = 0x4004_667F;
        let mut avail: u32 = 0;
        let rc = unsafe { ioctlsocket(socket.as_raw_socket() as usize, FIONREAD, &mut avail) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if avail == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        }
        socket.recv(buf)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (socket, buf);
        Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
    }
}

#[inline]
fn adb_payload_subframes(payload: &[u8]) -> usize {
    if payload.len() >= 2 && payload[0] == audioshare_protocol::wire::WIRE_MAGIC {
        ((payload[1] >> 3) & 0x07).clamp(1, 4) as usize
    } else {
        1
    }
}

/// Stamp the 2-byte big-endian length prefix in-place ahead of a UDP payload
/// already received into `&mut direct_buf[2..2 + payload_len]`.
/// Returns `Some((framed_len, subframes))`, or `None` if `payload_len` is out of range.
#[inline]
fn stamp_adb_frame_prefix(
    direct_buf: &mut [u8; 2 + crate::MAX_SAFE_UDP_PAYLOAD],
    payload_len: usize,
) -> Option<(usize, usize)> {
    if payload_len == 0 || payload_len > crate::MAX_SAFE_UDP_PAYLOAD {
        return None;
    }
    let subframes = adb_payload_subframes(&direct_buf[2..2 + payload_len]);
    direct_buf[0..2].copy_from_slice(&(payload_len as u16).to_be_bytes());
    Some((2 + payload_len, subframes))
}

#[derive(Clone)]
struct AdbQueuedFrame {
    subframes: usize,
    write_offset: usize,
    framed: Vec<u8>,
}

impl AdbQueuedFrame {
    #[cfg_attr(not(test), allow(dead_code))]
    fn from_udp_payload(payload: &[u8]) -> Option<Self> {
        Self::from_udp_payload_reusing(payload, None)
    }

    fn from_udp_payload_reusing(payload: &[u8], reuse: Option<Vec<u8>>) -> Option<Self> {
        let len = payload.len();
        if len == 0 || len > crate::MAX_SAFE_UDP_PAYLOAD {
            return None;
        }
        let subframes = adb_payload_subframes(payload);
        let mut framed = reuse.unwrap_or_else(|| Vec::with_capacity(2 + len));
        framed.clear();
        framed.extend_from_slice(&(len as u16).to_be_bytes());
        framed.extend_from_slice(payload);
        Some(Self {
            subframes,
            write_offset: 0,
            framed,
        })
    }

    fn from_framed_slice_reusing(
        framed_slice: &[u8],
        subframes: usize,
        write_offset: usize,
        reuse: Option<Vec<u8>>,
    ) -> Self {
        let mut framed = reuse.unwrap_or_else(|| Vec::with_capacity(framed_slice.len()));
        framed.clear();
        framed.extend_from_slice(framed_slice);
        Self {
            subframes,
            write_offset,
            framed,
        }
    }
}

#[inline]
fn recycle_adb_buf(free_bufs: &mut Vec<Vec<u8>>, mut buf: Vec<u8>) {
    if free_bufs.len() < ADB_OUT_QUEUE_CAP {
        buf.clear();
        free_bufs.push(buf);
    }
}

/// Pop the oldest *unsent* frame (`write_offset == 0`) so a partially-written
/// head frame already on the TCP wire is never dropped mid-frame.
#[inline]
fn pop_oldest_sheddable_adb_frame(
    queue: &mut VecDeque<AdbQueuedFrame>,
) -> Option<AdbQueuedFrame> {
    if queue.front().is_some_and(|f| f.write_offset > 0) {
        if queue.len() > 1 {
            queue.remove(1)
        } else {
            None
        }
    } else {
        queue.pop_front()
    }
}

/// Push one datagram into the bounded outbound ADB queue and shed the oldest
/// whole unsent datagrams whenever queued audio exceeds `max_subframes`.
#[cfg_attr(not(test), allow(dead_code))]
fn push_and_shed_adb_frame(
    queue: &mut VecDeque<AdbQueuedFrame>,
    queued_subframes: &mut usize,
    frame: AdbQueuedFrame,
    max_subframes: usize,
    max_cap: usize,
) -> usize {
    push_and_shed_adb_frame_reusing(queue, queued_subframes, frame, max_subframes, max_cap, None)
}

fn push_and_shed_adb_frame_reusing(
    queue: &mut VecDeque<AdbQueuedFrame>,
    queued_subframes: &mut usize,
    frame: AdbQueuedFrame,
    max_subframes: usize,
    max_cap: usize,
    mut free_bufs: Option<&mut Vec<Vec<u8>>>,
) -> usize {
    let mut dropped = 0usize;
    while queue.len() >= max_cap {
        if let Some(old) = pop_oldest_sheddable_adb_frame(queue) {
            *queued_subframes = queued_subframes.saturating_sub(old.subframes);
            if let Some(pool) = free_bufs.as_deref_mut() {
                recycle_adb_buf(pool, old.framed);
            }
            dropped += 1;
        } else {
            break;
        }
    }
    *queued_subframes += frame.subframes;
    queue.push_back(frame);
    let min_keep = if queue.front().is_some_and(|f| f.write_offset > 0) {
        2
    } else {
        1
    };
    while *queued_subframes > max_subframes && queue.len() > min_keep {
        if let Some(old) = pop_oldest_sheddable_adb_frame(queue) {
            *queued_subframes = queued_subframes.saturating_sub(old.subframes);
            if let Some(pool) = free_bufs.as_deref_mut() {
                recycle_adb_buf(pool, old.framed);
            }
            dropped += 1;
        } else {
            break;
        }
    }
    dropped
}

#[derive(Debug, PartialEq, Eq)]
enum DirectWriteOutcome {
    Complete,
    Queued,
    Partial(usize),
}

/// Attempt a zero-copy direct write of an already-framed packet (`[u16_be len][payload]`)
/// when the outbound queue is empty. Falls back to `queue` only on `WouldBlock` or
/// a partial write (`0 < n < framed.len()`).
#[allow(clippy::too_many_arguments)]
fn try_write_adb_frame_direct<W: Write>(
    writer: &mut W,
    framed: &[u8],
    subframes: usize,
    queue: &mut VecDeque<AdbQueuedFrame>,
    queued_subframes: &mut usize,
    free_bufs: &mut Vec<Vec<u8>>,
    alive: &AtomicBool,
    running: &AtomicBool,
) -> std::io::Result<DirectWriteOutcome> {
    loop {
        if !alive.load(Ordering::Relaxed) || !running.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ADB TCP session stopping",
            ));
        }
        match writer.write(framed) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "ADB TCP write returned 0 bytes",
                ));
            }
            Ok(n) if n >= framed.len() => return Ok(DirectWriteOutcome::Complete),
            Ok(n) => {
                let frame = AdbQueuedFrame::from_framed_slice_reusing(
                    framed,
                    subframes,
                    n,
                    free_bufs.pop(),
                );
                *queued_subframes += frame.subframes;
                queue.push_back(frame);
                return Ok(DirectWriteOutcome::Partial(n));
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let frame = AdbQueuedFrame::from_framed_slice_reusing(
                    framed,
                    subframes,
                    0,
                    free_bufs.pop(),
                );
                push_and_shed_adb_frame_reusing(
                    queue,
                    queued_subframes,
                    frame,
                    ADB_OUT_MAX_QUEUED_SUBFRAMES,
                    ADB_OUT_QUEUE_CAP,
                    Some(free_bufs),
                );
                return Ok(DirectWriteOutcome::Queued);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Best-effort Linux `TCP_QUICKACK` opt-in to eliminate 40 ms delayed-ACK
/// stalls on small `ASULCTR3` control frames over `adb reverse`.
#[cfg(target_os = "linux")]
#[inline]
fn enable_tcp_quickack(stream: &TcpStream) {
    use std::os::unix::io::AsRawFd;
    let quickack: libc::c_int = 1;
    // SAFETY: `stream.as_raw_fd()` is a live socket owned by `&TcpStream`, and
    // `quickack` is a valid stack `c_int` matching `size_of_val(&quickack)`.
    let _ = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_QUICKACK,
            &quickack as *const _ as *const libc::c_void,
            std::mem::size_of_val(&quickack) as libc::socklen_t,
        )
    };
}

/// Bridge one `adb reverse` TCP connection to the local UDP `HostEngine`
/// using `[u16_be len][datagram]` framing.
fn spawn_host_adb_tcp_session(
    stream: TcpStream,
    host_udp_port: u16,
    host_running: Arc<AtomicBool>,
    active_sessions: Arc<AtomicUsize>,
    session_handles: AdbSessionHandles,
) {
    // Reserve a session slot with a CAS loop. At the cap, drop the accepted
    // stream and return without spawning anything.
    let mut observed = active_sessions.load(Ordering::Relaxed);
    loop {
        if observed >= MAX_ADB_TCP_SESSIONS {
            return;
        }
        match active_sessions.compare_exchange_weak(
            observed,
            observed + 1,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(actual) => observed = actual,
        }
    }
    let slot = Arc::new(AdbSessionSlot(Arc::clone(&active_sessions)));

    // CRITICAL (Windows Winsock2): `accept()` inherits `FIONBIO` non-blocking
    // mode from `TcpListener::set_nonblocking(true)`. Leaving the accepted
    // stream non-blocking makes `SO_RCVTIMEO`/`SO_SNDTIMEO` ignored, causing
    // `read_frame_len_interruptible` to spin at 100% CPU on `WouldBlock` and
    // `tcp_writer.write_all` to disconnect immediately on transient send
    // backpressure (`WSAEWOULDBLOCK`). Explicitly restore blocking mode!
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    #[cfg(target_os = "linux")]
    enable_tcp_quickack(&stream);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    {
        let tcp_ref = socket2::SockRef::from(&stream);
        let _ = tcp_ref.set_send_buffer_size(32_768);
        let _ = tcp_ref.set_recv_buffer_size(32_768);
    }
    let Ok(mut tcp_writer) = stream.try_clone() else {
        return;
    };
    // Dedicated clone for the reader thread: whichever thread exits first
    // shuts the socket down and unblocks the other immediately.
    let Ok(tcp_writer_for_reader) = tcp_writer.try_clone() else {
        return;
    };
    let Ok(udp_rx) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else {
        return;
    };
    crate::disable_windows_udp_connreset(&udp_rx);
    if udp_rx.connect((Ipv4Addr::LOCALHOST, host_udp_port)).is_err() {
        return;
    }
    // Keep loopback relay socket buffers tight (48 KB RX / 32 KB TX) so an
    // ADB/USB stall cannot buffer hundreds of milliseconds inside the kernel.
    {
        let udp_ref = socket2::SockRef::from(&udp_rx);
        let _ = udp_ref.set_recv_buffer_size(49_152);
        let _ = udp_ref.set_send_buffer_size(32_768);
    }
    let _ = udp_rx.set_read_timeout(Some(Duration::from_millis(200)));
    let Ok(udp_tx) = udp_rx.try_clone() else {
        return;
    };
    let Ok(udp_bye) = udp_rx.try_clone() else {
        return;
    };
    let alive = Arc::new(AtomicBool::new(true));
    let bye_sent = Arc::new(AtomicBool::new(false));

    let alive_in = Arc::clone(&alive);
    let run_in = Arc::clone(&host_running);
    let slot_in = Arc::clone(&slot);
    let bye_in = Arc::clone(&bye_sent);
    let mut tcp_reader = BufReader::with_capacity(8192, stream);
    let in_handle = std::thread::Builder::new()
        .name("as-ultra-adb-in".into())
        .spawn(move || {
            let _rt_guard = crate::RealtimeThreadGuard::enter();
            let mut pkt = [0u8; crate::MAX_SAFE_UDP_PAYLOAD];
            while alive_in.load(Ordering::Relaxed) && run_in.load(Ordering::Relaxed) {
                let Ok(raw_len) =
                    read_frame_len_interruptible(&mut tcp_reader, &alive_in, &run_in)
                else {
                    break;
                };
                let len = raw_len as usize;
                if len == 0 || len > pkt.len() {
                    break;
                }
                if read_exact_interruptible(
                    &mut tcp_reader,
                    &mut pkt[..len],
                    Instant::now() + ADB_TCP_READ_DEADLINE,
                    &alive_in,
                    &run_in,
                )
                .is_err()
                {
                    break;
                }
                let _ = udp_tx.send(&pkt[..len]);
                #[cfg(target_os = "linux")]
                enable_tcp_quickack(tcp_reader.get_ref());
            }
            alive_in.store(false, Ordering::Release);
            if !bye_in.swap(true, Ordering::AcqRel) {
                let _ = udp_tx.send(crate::CONTROL_MAGIC_BYE);
            }
            let _ = tcp_writer_for_reader.shutdown(std::net::Shutdown::Both);
            drop(slot_in);
        });

    let alive_out = Arc::clone(&alive);
    let run_out = Arc::clone(&host_running);
    let slot_out = Arc::clone(&slot);
    let bye_out = Arc::clone(&bye_sent);
    let out_handle = std::thread::Builder::new()
        .name("as-ultra-adb-out".into())
        .spawn(move || {
            let _rt_guard = crate::RealtimeThreadGuard::enter();
            let mut direct_buf = [0u8; 2 + crate::MAX_SAFE_UDP_PAYLOAD];
            let mut queue: VecDeque<AdbQueuedFrame> = VecDeque::with_capacity(ADB_OUT_QUEUE_CAP);
            let mut free_bufs: Vec<Vec<u8>> = Vec::with_capacity(ADB_OUT_QUEUE_CAP);
            let mut queued_subframes: usize = 0;

            while alive_out.load(Ordering::Relaxed) && run_out.load(Ordering::Relaxed) {
                if queue.is_empty() {
                    let len = match udp_rx.recv(&mut direct_buf[2..]) {
                        Ok(len) => len,
                        Err(ref e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::TimedOut
                                || e.kind() == std::io::ErrorKind::Interrupted
                                || e.kind() == std::io::ErrorKind::ConnectionReset =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    };
                    let Some((framed_len, subframes)) =
                        stamp_adb_frame_prefix(&mut direct_buf, len)
                    else {
                        continue;
                    };
                    match try_write_adb_frame_direct(
                        &mut tcp_writer,
                        &direct_buf[..framed_len],
                        subframes,
                        &mut queue,
                        &mut queued_subframes,
                        &mut free_bufs,
                        &alive_out,
                        &run_out,
                    ) {
                        Ok(DirectWriteOutcome::Complete) => continue,
                        Ok(DirectWriteOutcome::Queued | DirectWriteOutcome::Partial(_)) => {}
                        Err(_) => break,
                    }
                }

                // Drain any additional buffered UDP datagrams and shed oldest
                // whole unsent datagrams above ~35 ms before flushing the queued head.
                for _ in 0..64 {
                    match udp_recv_nonblocking(&udp_rx, &mut direct_buf[2..]) {
                        Ok(len) => {
                            if let Some(frame) = AdbQueuedFrame::from_udp_payload_reusing(
                                &direct_buf[2..2 + len],
                                free_bufs.pop(),
                            ) {
                                push_and_shed_adb_frame_reusing(
                                    &mut queue,
                                    &mut queued_subframes,
                                    frame,
                                    ADB_OUT_MAX_QUEUED_SUBFRAMES,
                                    ADB_OUT_QUEUE_CAP,
                                    Some(&mut free_bufs),
                                );
                            }
                        }
                        Err(ref e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::Interrupted
                                || e.kind() == std::io::ErrorKind::ConnectionReset =>
                        {
                            break;
                        }
                        Err(_) => break,
                    }
                }

                if let Some(front) = queue.pop_front() {
                    queued_subframes = queued_subframes.saturating_sub(front.subframes);
                    let res = write_all_interruptible(
                        &mut tcp_writer,
                        &front.framed[front.write_offset..],
                        &alive_out,
                        &run_out,
                    );
                    recycle_adb_buf(&mut free_bufs, front.framed);
                    if res.is_err() {
                        break;
                    }
                }
            }
            alive_out.store(false, Ordering::Release);
            if !bye_out.swap(true, Ordering::AcqRel) {
                let _ = udp_bye.send(crate::CONTROL_MAGIC_BYE);
            }
            let _ = tcp_writer.shutdown(std::net::Shutdown::Both);
            drop(slot_out);
        });
    let mut handles = session_handles.lock().unwrap_or_else(|e| e.into_inner());
    handles.retain(|(_, h)| !h.is_finished());
    if let Ok(h) = in_handle {
        handles.push((Arc::clone(&alive), h));
    }
    if let Ok(h) = out_handle {
        handles.push((Arc::clone(&alive), h));
    }
}

impl Drop for AdbUsbWatcher {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.tcp_bridge_handle.take() {
            let _ = h.join();
        }
        let pending: Vec<(Arc<AtomicBool>, std::thread::JoinHandle<()>)> = {
            let mut handles = self
                .session_handles
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *handles)
        };
        for (alive, _) in &pending {
            alive.store(false, Ordering::Release);
        }
        for (_, h) in pending {
            let _ = h.join();
        }
    }
}

/// Dedicated NetworkManager connection profile name used on Linux so
/// `stop_direct_hotspot()` tears down our hotspot cleanly without touching
/// unrelated system profiles.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const LINUX_HOTSPOT_CON_NAME: &str = "AudioShare-Ultra-Hotspot";

/// Validate Linux `nmcli` hotspot credentials before invoking `nmcli`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn validate_linux_hotspot_credentials(ssid: &str, password: &str) -> Result<(), String> {
    let trimmed = ssid.trim();
    if trimmed.is_empty() {
        return Err("Hotspot SSID cannot be empty".into());
    }
    if ssid.starts_with('-') || trimmed.starts_with('-') {
        return Err("Hotspot SSID cannot start with '-'".into());
    }
    if password.starts_with('-') {
        return Err("Hotspot password cannot start with '-'".into());
    }
    if password.len() < 8 {
        return Err("Hotspot password must be at least 8 characters".into());
    }
    Ok(())
}

/// Validate Windows Wi-Fi Direct SoftAP credentials before stopping any active
/// hotspot or spawning PowerShell.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn validate_windows_softap_credentials(ssid: &str, password: &str) -> Result<(), String> {
    if ssid.trim().is_empty() {
        return Err("Wi-Fi Direct SoftAP SSID cannot be empty".into());
    }
    if password.len() < 8 {
        return Err("Wi-Fi Direct SoftAP password must be at least 8 characters".into());
    }
    Ok(())
}

/// Build the Windows WinRT Wi-Fi Direct SoftAP holder script with a parent-PID
/// watchdog so the hidden PowerShell process exits automatically if the host
/// process crashes or is killed.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_windows_softap_script(ssid: &str, password: &str, parent_pid: u32) -> String {
    let safe_ssid = escape_powershell_single_quoted(ssid);
    let safe_pass = escape_powershell_single_quoted(password);
    format!(
        "$ErrorActionPreference = 'Stop';          $pub = [Windows.Devices.WiFiDirect.WiFiDirectAdvertisementPublisher,Windows.Devices.WiFiDirect,ContentType=WindowsRuntime]::new();          $pub.Advertisement.ListenStateDiscoverability = [Windows.Devices.WiFiDirect.WiFiDirectAdvertisementListenStateDiscoverability]::Intensive;          $pub.Advertisement.IsAutonomousGroupOwnerEnabled = $true;          $legacy = $pub.Advertisement.LegacySettings;          $legacy.IsEnabled = $true;          $legacy.Ssid = '{}';          $cred = [Windows.Security.Credentials.PasswordCredential,Windows.Security.Credentials,ContentType=WindowsRuntime]::new();          $cred.Password = '{}';          $legacy.Passphrase = $cred;          $pub.Start();          for ($i = 0; $i -lt 40; $i++) {{              $st = $pub.Status.ToString();              if ($st -eq 'Started') {{ [Console]::Out.WriteLine('ASULTRA_SOFTAP_READY'); [Console]::Out.Flush(); break }}              if ($st -eq 'Aborted' -or $st -eq 'Stopped') {{ [Console]::Out.WriteLine(\"ASULTRA_SOFTAP_FAILED:$st\"); [Console]::Out.Flush(); exit 1 }}              Start-Sleep -Milliseconds 100          }};          if ($pub.Status.ToString() -ne 'Started') {{ [Console]::Out.WriteLine('ASULTRA_SOFTAP_FAILED:Timeout'); [Console]::Out.Flush(); exit 1 }};          while (Get-Process -Id {} -ErrorAction SilentlyContinue) {{ Start-Sleep -Seconds 5 }}",
        safe_ssid, safe_pass, parent_pid
    )
}

/// 1-Hop Wi-Fi Direct / SoftAP Hotspot Controller (Bypasses congested or AP-isolated routers)
pub struct DirectHotspotController;

#[cfg(target_os = "windows")]
fn windows_hotspot_holder() -> &'static Mutex<Option<Child>> {
    static HOLDER: OnceLock<Mutex<Option<Child>>> = OnceLock::new();
    HOLDER.get_or_init(|| Mutex::new(None))
}

#[cfg(target_os = "windows")]
static WINDOWS_HOTSPOT_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "windows")]
fn stop_windows_hotspot_and_bump_gen() -> u64 {
    let (gen, prev_child) = {
        let mut holder = windows_hotspot_holder()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let gen = WINDOWS_HOTSPOT_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        (gen, holder.take())
    };
    if let Some(mut child) = prev_child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = silent_command("netsh")
        .args(["wlan", "stop", "hostednetwork"])
        .output();
    gen
}

impl DirectHotspotController {
    pub fn start_direct_5ghz_hotspot(ssid: &str, password: &str) -> Result<String, String> {
        #[cfg(target_os = "linux")]
        {
            validate_linux_hotspot_credentials(ssid, password)?;
            let output = Command::new("nmcli")
                .args([
                    "device",
                    "wifi",
                    "hotspot",
                    "con-name",
                    LINUX_HOTSPOT_CON_NAME,
                    "ssid",
                    ssid,
                    "password",
                    password,
                    "band",
                    "a",
                ])
                .output()
                .map_err(|e| format!("Failed to invoke nmcli: {}", e))?;

            if output.status.success() {
                Ok(format!(
                    "1-Hop 5GHz Direct Link '{}' Active (IP: 10.42.0.1)",
                    ssid
                ))
            } else {
                Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
            }
        }

        #[cfg(target_os = "windows")]
        {
            validate_windows_softap_credentials(ssid, password)?;
            let my_gen = stop_windows_hotspot_and_bump_gen();
            // Modern Windows 10/11 Wi-Fi Direct Legacy SoftAP (works without
            // an internet connection and on WDI Wi-Fi 6/6E/7 drivers where
            // `netsh wlan start hostednetwork` was removed). The SoftAP stays
            // active for the lifetime of this hidden holder process (and exits
            // within 5 s if our parent PID terminates unexpectedly).
            let script = build_windows_softap_script(ssid, password, std::process::id());
            let encoded = encode_powershell_utf16le_base64(&script);
            let mut child = silent_command("powershell")
                .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to launch WinRT SoftAP host: {}", e))?;
            // `$pub.Start()` is asynchronous. Take stdout BEFORE storing the
            // child in `windows_hotspot_holder()` so if the user quits during
            // the 8 s startup wait, `stop_direct_hotspot()` kills the hidden
            // PowerShell process instead of leaking it permanently.
            let stdout = child.stdout.take();
            let child_pid = child.id();
            {
                let mut holder = windows_hotspot_holder()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if WINDOWS_HOTSPOT_GEN.load(std::sync::atomic::Ordering::Acquire) != my_gen {
                    drop(holder);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "Wi-Fi Direct SoftAP '{}' startup was cancelled",
                        ssid
                    ));
                }
                if let Some(mut prev) = holder.take() {
                    let _ = prev.kill();
                    let _ = prev.wait();
                }
                *holder = Some(child);
            }
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
            let _ = std::thread::Builder::new()
                .name("as-ultra-softap-ready".into())
                .spawn(move || {
                    if let Some(pipe) = stdout {
                        let mut reader = std::io::BufReader::new(pipe);
                        let mut line = String::new();
                        loop {
                            line.clear();
                            match reader.read_line(&mut line) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    if line.contains("ASULTRA_SOFTAP_READY") {
                                        let _ = ready_tx.send(true);
                                        return;
                                    }
                                    if line.contains("ASULTRA_SOFTAP_FAILED") {
                                        let _ = ready_tx.send(false);
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    let _ = ready_tx.send(false);
                });
            match ready_rx.recv_timeout(Duration::from_secs(8)) {
                Ok(true) => {}
                _ => {
                    let mut holder = windows_hotspot_holder()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if holder.as_ref().map(|c| c.id()) == Some(child_pid) {
                        if let Some(mut c) = holder.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                    }
                    return Err(format!(
                        "Wi-Fi Direct SoftAP '{}' could not start (check Wi-Fi adapter is enabled)",
                        ssid
                    ));
                }
            }
            Ok(format!(
                "1-Hop Direct Link '{}' Active (IP: 192.168.137.1)",
                ssid
            ))
        }

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = (ssid, password);
            Err("Unsupported OS for Direct Hotspot".into())
        }
    }

    pub fn stop_direct_hotspot() {
        #[cfg(target_os = "linux")]
        {
            let _ = Command::new("nmcli")
                .args(["connection", "down", LINUX_HOTSPOT_CON_NAME])
                .output();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = stop_windows_hotspot_and_bump_gen();
        }
    }
}

/// Pure-Rust RFC 4648 Base64 encoder for PowerShell `-EncodedCommand` (UTF-16LE),
/// avoiding nested-quote escaping failures on paths containing spaces.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn encode_powershell_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3F) as usize] as char } else { '=' });
    }
    out
}

/// Normalize a Windows executable path for firewall rule matching by mapping
/// verbatim UNC prefixes (`\\?\UNC\` / `\\?\unc\`) to `\\`, stripping any
/// remaining `\\?\` prefix, normalizing `/` to `\`, and trimming whitespace.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn normalize_windows_exe_path(raw: &str) -> String {
    let normalized = raw.trim().replace('/', r"\");
    if normalized
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        format!(r"\\{}", &normalized[8..])
    } else if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        normalized
    }
}

/// Escape a string for safe embedding inside a PowerShell single-quoted literal.
/// PowerShell treats ASCII `'` plus Unicode single-quote delimiters
/// (`\u{2018}`, `\u{2019}`, `\u{201A}`, `\u{201B}`) as string terminators;
/// doubling all five prevents quote breakout in embedded literals.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn escape_powershell_single_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => {
                out.push(ch);
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Sanitize a Windows path for embedding inside a double-quoted argument in a
/// `.cmd` batch script: strips `"`, CR, LF, and NUL (all illegal in Windows
/// paths) and doubles `%` so `cmd.exe` does not expand environment variables.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn sanitize_windows_cmd_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' | '\r' | '\n' | '\0' => {}
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out
}

/// Resolve a tool inside `%SystemRoot%\System32\<rel_path>` on Windows so
/// firewall operations do not fail if `PATH` is truncated or overridden.
#[cfg(target_os = "windows")]
fn windows_system32_tool(rel_path: &str, fallback: &str) -> String {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let p = std::path::PathBuf::from(root)
            .join("System32")
            .join(rel_path);
        if p.exists() {
            return p.to_string_lossy().into_owned();
        }
    }
    fallback.to_string()
}

/// Build the PowerShell probe script that verifies:
/// 1. The `NetSecurity` CIM/WMI provider is operational (otherwise emits
///    `PS_ERR` so callers fall through to `netsh` instead of treating a
///    swallowed error as "blocked"),
/// 2. Either the inbound `AudioShare_Ultra_UDP` Allow rule OR an inbound
///    per-executable Allow rule for `current_exe()` (e.g., created via Windows
///    Security Alert with Public + Private checked) is enabled and covers
///    `Any` or `Public` profiles, AND
/// 3. No enabled inbound `Block` rule exists for the current executable
///    (Windows Firewall always evaluates explicit per-executable Block rules
///    before port Allow rules).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_windows_firewall_probe_script(exe_path: &str) -> String {
    let norm = normalize_windows_exe_path(exe_path);
    let mut script = String::from(
        "try {\n\
         Get-NetFirewallProfile -ErrorAction Stop | Out-Null\n\
         $udpOk = [bool](Get-NetFirewallRule -DisplayName 'AudioShare_Ultra_UDP' -ErrorAction SilentlyContinue | \
         Where-Object { $_.Direction.ToString() -eq 'Inbound' -and $_.Enabled.ToString() -eq 'True' -and $_.Action.ToString() -eq 'Allow' -and ($_.Profile.ToString() -match 'Any|Public') } | \
         Select-Object -First 1)\n\
         $exeBlocked = $false\n\
         $exeAllowed = $false\n",
    );
    if !norm.is_empty() {
        let escaped = escape_powershell_single_quoted(&norm);
        script.push_str(&format!(
            "$exe = '{escaped}'\n\
             $exeRules = @(Get-NetFirewallApplicationFilter -ErrorAction Stop | \
             Where-Object {{ -not [string]::IsNullOrEmpty($_.Program) -and ([Environment]::ExpandEnvironmentVariables($_.Program).Replace('/', '\\') -ieq $exe) }} | \
             Get-NetFirewallRule -ErrorAction SilentlyContinue | \
             Where-Object {{ $_.Direction.ToString() -eq 'Inbound' -and $_.Enabled.ToString() -eq 'True' }})\n\
             $exeBlocked = [bool]($exeRules | Where-Object {{ $_.Action.ToString() -eq 'Block' }} | Select-Object -First 1)\n\
             $exeAllowed = [bool]($exeRules | Where-Object {{ $_.Action.ToString() -eq 'Allow' -and ($_.Profile.ToString() -match 'Any|Public') }} | Select-Object -First 1)\n"
        ));
    }
    script.push_str(
        "if (($udpOk -or $exeAllowed) -and -not $exeBlocked) { 'OK' } else { 'BLOCKED' }\n\
         } catch { 'PS_ERR' }\n",
    );
    script
}

/// Parse the structured stdout emitted by `build_windows_firewall_probe_script`:
/// - `Some(true)`  -> probe confirmed firewall is open (`OK`)
/// - `Some(false)` -> probe confirmed firewall is blocked (`BLOCKED`)
/// - `None`        -> PowerShell / `NetSecurity` CIM errored (`PS_ERR` or empty),
///   so the caller must fall back to `netsh`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_windows_firewall_probe_stdout(stdout: &str) -> Option<bool> {
    match stdout.trim() {
        "OK" => Some(true),
        "BLOCKED" => Some(false),
        _ => None,
    }
}

/// Parse `netsh advfirewall firewall show rule name=AudioShare_Ultra_UDP`
/// output as a locale-tolerant fallback when PowerShell `NetSecurity` fails.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_netsh_udp_rule_output(stdout: &str) -> bool {
    let out = stdout.to_ascii_lowercase();
    let explicitly_disabled = out.lines().any(|l| {
        let trimmed = l.trim();
        trimmed.starts_with("enabled:") && trimmed.ends_with("no")
    });
    let explicitly_block = out.lines().any(|l| {
        let trimmed = l.trim();
        trimmed.starts_with("action:") && trimmed.contains("block")
    });
    !explicitly_disabled && !explicitly_block && out.contains("65530")
}

/// Format `cmd.exe` parameters to execute a `.cmd` script safely even when
/// `%TEMP%` (e.g., a Windows username) contains spaces or shell metacharacters
/// like `&`, `^`, `(`, or `)`. Under `cmd.exe /c` quoting rules, wrapping the
/// quoted path in an outer pair of quotes (`""...""`) ensures `cmd.exe` strips
/// only the outer pair and preserves the inner quotes around the path.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn format_windows_cmd_exec_params(script_path: &str) -> String {
    let cleaned: String = script_path
        .chars()
        .filter(|&c| !matches!(c, '"' | '\r' | '\n' | '\0'))
        .collect();
    format!("/d /c \"\"{cleaned}\"\"")
}

/// Build the native Windows `.cmd` batch script executed elevated via
/// `ShellExecuteExW("runas", ...)` (no PowerShell, no `-EncodedCommand`, and
/// no `NetSecurity` WMI/CIM dependency, avoiding Windows 10/11 AV/AMSI false
/// positives and old Win 10 CIM failures):
/// 1. Switches console codepage to UTF-8 (`chcp 65001`) for Unicode paths,
/// 2. Removes stale `AudioShare_Ultra_UDP` / `AudioShare_Ultra_App` rules,
/// 3. Purges ALL inbound rules (including Windows Security Alert auto-generated
///    `Block` rules) bound to `current_exe()` via native `netsh.exe`,
/// 4. Adds inbound `Allow` rules for `current_exe()` and UDP `65530-65532`
///    across `profile=any` (Private + Public/Hotspot + Domain), and
/// 5. Propagates the final `netsh.exe` exit code via `exit /b %ERRORLEVEL%`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_windows_firewall_open_cmd(exe_path: &str) -> String {
    let norm = normalize_windows_exe_path(exe_path);
    let mut script = String::from(
        "@echo off\r\n\
         chcp 65001 >nul 2>&1\r\n\
         \"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall delete rule name=\"AudioShare_Ultra_UDP\" >nul 2>&1\r\n\
         \"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall delete rule name=\"AudioShare_Ultra_App\" >nul 2>&1\r\n",
    );
    if !norm.is_empty() {
        let safe_exe = sanitize_windows_cmd_double_quoted(&norm);
        script.push_str(&format!(
            "\"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall delete rule name=all dir=in program=\"{safe_exe}\" >nul 2>&1\r\n\
             \"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall add rule name=\"AudioShare_Ultra_App\" dir=in action=allow program=\"{safe_exe}\" profile=any >nul 2>&1\r\n"
        ));
    }
    script.push_str(
        "\"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall add rule name=\"AudioShare_Ultra_UDP\" dir=in action=allow protocol=UDP localport=65530-65532 profile=any >nul 2>&1\r\n\
         exit /b %ERRORLEVEL%\r\n",
    );
    script
}

/// Outcome of an elevated Windows UAC command executed via `ShellExecuteExW`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsElevationOutcome {
    /// Elevated process ran to completion with the given Win32 exit code.
    Exited(u32),
    /// User cancelled the UAC prompt (`ERROR_CANCELLED = 1223`).
    Cancelled,
    /// `ShellExecuteExW` or process wait failed with a Win32 error code.
    LaunchFailed(u32),
}

/// Format the user-facing status message and `firewall_ok` flag from the
/// elevation outcome and post-elevation verification probe.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn classify_windows_firewall_result(
    outcome: WindowsElevationOutcome,
    configured_after: bool,
) -> (String, bool) {
    if configured_after {
        return (
            "Windows Firewall opened (Private + Public/Hotspot UDP 65530-65532)!".into(),
            true,
        );
    }
    match outcome {
        WindowsElevationOutcome::Cancelled => (
            "UAC prompt was cancelled — click Allow on UAC or allow UDP 65530-65532 (Private + Public) in Windows Firewall.".into(),
            false,
        ),
        WindowsElevationOutcome::Exited(0) => (
            "Firewall command ran, but rule verification failed — check if Windows Defender Firewall service is running or if a third-party firewall is active.".into(),
            false,
        ),
        WindowsElevationOutcome::Exited(code) => (
            format!(
                "Windows Firewall rejected the rule update (exit code {code}) — check Windows Defender Firewall service, Group Policy, or third-party firewall."
            ),
            false,
        ),
        WindowsElevationOutcome::LaunchFailed(err) => (
            format!(
                "Could not launch elevated firewall helper (Windows error {err}) — allow UDP 65530-65532 (Private + Public) manually in Windows Firewall."
            ),
            false,
        ),
    }
}

/// Execute `cmd.exe /d /c "<script_path>"` elevated via Win32 `ShellExecuteExW`
/// (`"runas"`, `SW_HIDE`, `SEE_MASK_NOCLOSEPROCESS`) and return the real child
/// exit code or UAC cancellation status without spawning PowerShell.
#[cfg(target_os = "windows")]
fn run_elevated_windows_cmd(script_path: &std::path::Path) -> WindowsElevationOutcome {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_HIDE: i32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const ERROR_CANCELLED: u32 = 1223;

    #[repr(C)]
    #[allow(non_snake_case)]
    struct SHELLEXECUTEINFOW {
        cbSize: u32,
        fMask: u32,
        hwnd: *mut std::ffi::c_void,
        lpVerb: *const u16,
        lpFile: *const u16,
        lpParameters: *const u16,
        lpDirectory: *const u16,
        nShow: i32,
        hInstApp: *mut std::ffi::c_void,
        lpIDList: *mut std::ffi::c_void,
        lpClass: *const u16,
        hkeyClass: *mut std::ffi::c_void,
        dwHotKey: u32,
        hIconOrMonitor: *mut std::ffi::c_void,
        hProcess: *mut std::ffi::c_void,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteExW(pExecInfo: *mut SHELLEXECUTEINFOW) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn WaitForSingleObject(hHandle: *mut std::ffi::c_void, dwMilliseconds: u32) -> u32;
        fn GetExitCodeProcess(hProcess: *mut std::ffi::c_void, lpExitCode: *mut u32) -> i32;
        fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
        fn GetLastError() -> u32;
    }

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    let verb = to_wide_null(OsStr::new("runas"));
    let cmd_exe = windows_system32_tool("cmd.exe", "cmd.exe");
    let file = to_wide_null(OsStr::new(&cmd_exe));
    let params_str = format_windows_cmd_exec_params(&script_path.to_string_lossy());
    let params = to_wide_null(OsStr::new(&params_str));

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: ptr::null_mut(),
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: params.as_ptr(),
        lpDirectory: ptr::null(),
        nShow: SW_HIDE,
        hInstApp: ptr::null_mut(),
        lpIDList: ptr::null_mut(),
        lpClass: ptr::null(),
        hkeyClass: ptr::null_mut(),
        dwHotKey: 0,
        hIconOrMonitor: ptr::null_mut(),
        hProcess: ptr::null_mut(),
    };

    // SAFETY: All wide string pointers remain live for the duration of
    // `ShellExecuteExW`, and `cbSize` matches `SHELLEXECUTEINFOW`.
    let ok = unsafe { ShellExecuteExW(&mut sei) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return if err == ERROR_CANCELLED {
            WindowsElevationOutcome::Cancelled
        } else {
            WindowsElevationOutcome::LaunchFailed(err)
        };
    }

    if sei.hProcess.is_null() {
        return WindowsElevationOutcome::Exited(0);
    }

    // SAFETY: `sei.hProcess` is a valid process handle returned by
    // `ShellExecuteExW` with `SEE_MASK_NOCLOSEPROCESS`; we wait and close it.
    let mut exit_code: u32 = 1;
    unsafe {
        WaitForSingleObject(sei.hProcess, INFINITE);
        let _ = GetExitCodeProcess(sei.hProcess, &mut exit_code);
        CloseHandle(sei.hProcess);
    }
    WindowsElevationOutcome::Exited(exit_code)
}

/// Returns `true` if Windows Defender Firewall has the inbound
/// `AudioShare_Ultra_UDP` allow rule (or an enabled inbound `Any|Public` allow
/// rule for `current_exe()`) AND no enabled inbound `Block` rule on the current
/// executable (does not require Administrator rights).
/// Always returns `true` on non-Windows platforms.
pub fn is_windows_firewall_configured() -> bool {
    #[cfg(target_os = "windows")]
    {
        let exe_path = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let probe_script = build_windows_firewall_probe_script(&exe_path);
        let encoded = encode_powershell_utf16le_base64(&probe_script);
        let ps_exe = windows_system32_tool(
            r"WindowsPowerShell\v1.0\powershell.exe",
            "powershell",
        );
        // Prefer structured PowerShell NetSecurity properties (`Enabled == True`,
        // `Action == Allow`) because `netsh advfirewall` localizes field names
        // and values on non-English Windows installs. Only short-circuit when
        // PowerShell returns an explicit `OK` or `BLOCKED` verdict; if
        // `NetSecurity`/CIM fails (`PS_ERR` or empty stdout), fall through to
        // `netsh`.
        if let Ok(o) = silent_command(&ps_exe)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-EncodedCommand",
                &encoded,
            ])
            .output()
        {
            if o.status.success() {
                if let Some(verdict) =
                    parse_windows_firewall_probe_stdout(&String::from_utf8_lossy(&o.stdout))
                {
                    return verdict;
                }
            }
        }
        let netsh_exe = windows_system32_tool("netsh.exe", "netsh");
        silent_command(&netsh_exe)
            .args([
                "advfirewall",
                "firewall",
                "show",
                "rule",
                "name=AudioShare_Ultra_UDP",
            ])
            .output()
            .map(|o| {
                o.status.success()
                    && parse_netsh_udp_rule_output(&String::from_utf8_lossy(&o.stdout))
            })
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

#[cfg(target_os = "linux")]
const LINUX_NO_ACTIVE_FIREWALL_EXIT_CODE: i32 = 42;

#[cfg(target_os = "linux")]
fn classify_linux_firewall_exit_status(code: Option<i32>) -> (String, bool) {
    match code {
        Some(0) => (
            "Firewall ports 65530-65532/UDP opened successfully!".into(),
            true,
        ),
        Some(LINUX_NO_ACTIVE_FIREWALL_EXIT_CODE) => (
            "No active firewall detected; no rule required.".into(),
            true,
        ),
        Some(126) => ("Firewall authorization cancelled by user.".into(), false),
        Some(127) => (
            "pkexec unavailable; configure UDP ports 65530-65532 manually.".into(),
            false,
        ),
        Some(c) => (
            format!("Firewall configuration failed (exit code {}).", c),
            false,
        ),
        None => (
            "Firewall configuration terminated unexpectedly.".into(),
            false,
        ),
    }
}

#[cfg(any(target_os = "linux", test))]
fn build_linux_firewall_open_cmd() -> &'static str {
    "if command -v ufw >/dev/null 2>&1 && LC_ALL=C LANG=C ufw status | grep -qi 'Status: active'; then ufw allow 65530:65532/udp; elif command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then firewall-cmd --add-port=65530-65532/udp && firewall-cmd --runtime-to-permanent; else exit 42; fi"
}

/// Opens UDP ports 65530..65532 in Linux (ufw / firewalld) or Windows Defender
/// Firewall and returns `(status_message, firewall_configured)` so callers can
/// reuse the post-UAC verification result without running the probe twice.
pub fn open_os_firewall_ports_with_status() -> (String, bool) {
    #[cfg(target_os = "linux")]
    {
        let cmd = build_linux_firewall_open_cmd();
        match Command::new("pkexec")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .args(["sh", "-c", cmd])
            .status()
        {
            Ok(s) => classify_linux_firewall_exit_status(s.code()),
            Err(e) => (format!("Failed to launch pkexec: {}", e), false),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let exe_path = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let script = build_windows_firewall_open_cmd(&exe_path);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp_path = std::env::temp_dir().join(format!(
            "audioshare_fw_{}_{}.cmd",
            std::process::id(),
            nonce
        ));
        let write_res = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, script.as_bytes()));
        if let Err(e) = write_res {
            return (
                format!(
                    "Could not prepare firewall helper script ({e}) — allow UDP 65530-65532 (Private + Public) manually in Windows Firewall."
                ),
                false,
            );
        }
        let outcome = run_elevated_windows_cmd(&temp_path);
        let _ = std::fs::remove_file(&temp_path);
        let configured_after = match outcome {
            WindowsElevationOutcome::Cancelled | WindowsElevationOutcome::LaunchFailed(_) => false,
            WindowsElevationOutcome::Exited(_) => is_windows_firewall_configured(),
        };
        classify_windows_firewall_result(outcome, configured_after)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        ("Unsupported OS".into(), true)
    }
}

/// Opens UDP ports 65530..65532 in Linux (ufw / firewalld) or Windows Defender Firewall
pub fn open_os_firewall_ports() -> String {
    open_os_firewall_ports_with_status().0
}

/// Escapes an argument placed inside double quotes in a Linux XDG Desktop Entry `Exec=` value.
/// Strips line breaks and NUL bytes to prevent entry/key injection, doubles `%` to prevent field
/// code expansion, and applies two-level escaping per XDG Desktop Entry Spec 1.5:
/// Pass 1 (`string` key unescaping, e.g. `g_key_file_get_string`): `\\` -> `\`.
/// Pass 2 (`Exec=` quoted-arg unescaping): `\\` -> `\`, `\"` -> `"`, `` \` `` -> `` ` ``, `\$` -> `$`.
#[cfg(any(target_os = "linux", test))]
fn escape_xdg_desktop_exec_arg(arg: &str) -> String {
    let mut escaped = String::with_capacity(arg.len());
    for ch in arg.chars() {
        match ch {
            '\r' | '\n' | '\0' => {}
            '\\' => escaped.push_str(r"\\\\"),
            '"' => escaped.push_str(r#"\\""#),
            '`' => escaped.push_str(r"\\`"),
            '$' => escaped.push_str(r"\\$"),
            '%' => escaped.push_str("%%"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Configures or removes OS Boot Auto-Start (Solves Issue #170 on Linux XDG & Windows Registry)
pub fn set_os_boot_autostart(enable: bool) -> String {
    let Ok(exe_path) = std::env::current_exe() else {
        return "Failed to resolve executable path".into();
    };
    let exe_str = exe_path.to_string_lossy();

    #[cfg(target_os = "linux")]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        let autostart_dir = std::path::Path::new(&home).join(".config/autostart");
        let desktop_file = autostart_dir.join("audioshare-ultra.desktop");
        if enable {
            let _ = std::fs::create_dir_all(&autostart_dir);
            let content = format!(
                "[Desktop Entry]\nType=Application\nName=AudioShare Ultra\nExec=\"{}\" --autostart\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
                escape_xdg_desktop_exec_arg(&exe_str)
            );
            match std::fs::write(&desktop_file, content) {
                Ok(_) => "Enabled Linux Boot Auto-Start (~/.config/autostart)".into(),
                Err(e) => format!("Auto-start error: {}", e),
            }
        } else {
            let _ = std::fs::remove_file(&desktop_file);
            "Disabled Linux Boot Auto-Start".into()
        }
    }

    #[cfg(target_os = "windows")]
    {
        if enable {
            match silent_command("reg")
                .args([
                    "add",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "AudioShareUltra",
                    "/t",
                    "REG_SZ",
                    "/d",
                    &format!("\"{}\" --autostart", exe_str),
                    "/f",
                ])
                .output()
            {
                Ok(o) if o.status.success() => "Enabled Windows Boot Auto-Start (HKCU Run)".into(),
                Ok(o) => format!(
                    "Failed to enable Boot Auto-Start: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                ),
                Err(e) => format!("Failed to enable Boot Auto-Start: {e}"),
            }
        } else {
            let _ = silent_command("reg")
                .args([
                    "delete",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "AudioShareUltra",
                    "/f",
                ])
                .output();
            "Disabled Windows Boot Auto-Start".into()
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (enable, &exe_str);
        "Unsupported OS for boot auto-start".into()
    }
}

/// Neutral digital unity gain (`100` = `1.0` / `0 dB`) for `HostTelemetry::host_volume`.
pub const UNITY_HOST_VOLUME: u8 = 100;

/// Gating policy for Windows OS master volume mirroring (`ISS-001` / B3).
///
/// Windows endpoint volume/mute is only mirrored into `HostTelemetry::host_volume`
/// when the user has explicitly opted in (`opt_in == true`) AND Virtual Speaker
/// routing is active (`virtual_speaker_active == true`). Otherwise the stream
/// stays at unity gain so physical-speaker loopback capture is never double-attenuated
/// or silently muted.
#[inline]
pub fn should_mirror_windows_volume(opt_in: bool, virtual_speaker_active: bool) -> bool {
    opt_in && virtual_speaker_active
}

/// Apply one Windows volume-mirror tick against `HostTelemetry`.
///
/// - When [`should_mirror_windows_volume`] is `false`, `read_os_volume` is not
///   invoked; if mirroring was previously active, `host_volume` is restored to
///   [`UNITY_HOST_VOLUME`] (`100` / `0 dB`) and `last_os_volume` is cleared so
///   disabling mirroring never leaves the stream stuck attenuated or muted.
/// - When `true`, `read_os_volume` is queried and `host_volume` is updated only
///   when the OS endpoint value actually changes.
#[allow(dead_code)]
pub(crate) fn apply_windows_volume_mirror_step<F>(
    telemetry: &HostTelemetry,
    was_mirroring: &mut bool,
    last_os_volume: &mut Option<u8>,
    read_os_volume: F,
) where
    F: FnOnce() -> Option<u8>,
{
    let should_mirror = should_mirror_windows_volume(
        telemetry.is_volume_mirror_enabled(),
        telemetry.is_virtual_speaker_active(),
    );
    if !should_mirror {
        if *was_mirroring {
            telemetry
                .host_volume
                .store(UNITY_HOST_VOLUME, Ordering::Relaxed);
            *last_os_volume = None;
            *was_mirroring = false;
        }
        return;
    }

    if telemetry
        .volume_mirror_resync_needed
        .swap(false, Ordering::AcqRel)
    {
        *last_os_volume = None;
    }
    *was_mirroring = true;
    let polled = read_os_volume();
    // Re-check immediately before storing: if mirroring or Virtual Speaker was
    // disabled while `read_os_volume()` was in flight, preserve unity volume
    // and never overwrite it with the stale OS reading.
    if !should_mirror_windows_volume(
        telemetry.is_volume_mirror_enabled(),
        telemetry.is_virtual_speaker_active(),
    ) {
        telemetry
            .host_volume
            .store(UNITY_HOST_VOLUME, Ordering::Relaxed);
        *last_os_volume = None;
        *was_mirroring = false;
        return;
    }
    if let Some(volume) = polled {
        let clamped = volume.min(UNITY_HOST_VOLUME);
        if *last_os_volume != Some(clamped) {
            telemetry.host_volume.store(clamped, Ordering::Relaxed);
            *last_os_volume = Some(clamped);
        }
    }
}

/// Polls the OS master output volume/mute on a dedicated thread and mirrors it
/// into `HostTelemetry::host_volume`. This lets physical PC keyboard media
/// keys propagate to connected phones without ever invoking `pactl` from the
/// real-time audio TX loop.
pub struct HostVolumeMonitor {
    running: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    subscribe_child: Arc<Mutex<Option<Child>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HostVolumeMonitor {
    pub fn start(telemetry: Arc<HostTelemetry>) -> Self {
        let running = Arc::new(AtomicBool::new(true));

        #[cfg(target_os = "windows")]
        {
            // On Windows, OS master volume mirroring is strictly opt-in AND
            // gated on Virtual Speaker being active (`should_mirror_windows_volume`),
            // restoring unity gain (`100`) immediately whenever mirroring turns off.
            // When mirroring is off, the thread still performs a lightweight ~1.5 s
            // endpoint-existence/mute health check without altering `host_volume`.
            let run_clone = Arc::clone(&running);
            let handle = std::thread::Builder::new()
                .name("as-ultra-volume-monitor".into())
                .spawn(move || {
                    run_windows_volume_monitor(&telemetry, &run_clone);
                })
                .ok();
            return Self { running, handle };
        }

        #[cfg(target_os = "linux")]
        {
            let run_clone = Arc::clone(&running);
            let subscribe_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
            let child_slot = Arc::clone(&subscribe_child);

            let handle = std::thread::Builder::new()
                .name("as-ultra-volume-monitor".into())
                .spawn(move || {
                    let mut last_os_volume: Option<u8> = None;
                    let sync_volume = || {
                        if let Some((volume_opt, muted)) = read_linux_master_volume_and_mute(&run_clone) {
                            telemetry.os_output_muted.store(muted, Ordering::Relaxed);
                            // Only overwrite the telemetry when the OS value
                            // itself changed. A GUI slider adjustment therefore
                            // persists until the user actually presses a system
                            // volume/mute key.
                            if let Some(volume) = volume_opt {
                                if last_os_volume != Some(volume) {
                                    telemetry.host_volume.store(volume, Ordering::Relaxed);
                                    last_os_volume = Some(volume);
                                }
                            }
                        }
                    };
                    run_linux_volume_subscribe_loop(
                        &run_clone,
                        &child_slot,
                        || {
                            pactl_command()
                                .arg("subscribe")
                                .stdin(Stdio::null())
                                .stdout(Stdio::piped())
                                .stderr(Stdio::null())
                                .spawn()
                        },
                        sync_volume,
                        Duration::from_millis(500),
                    );
                })
                .ok();

            Self {
                running,
                subscribe_child,
                handle,
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = telemetry;
            Self {
                running,
                handle: None,
            }
        }
    }
}

impl Drop for HostVolumeMonitor {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        #[cfg(target_os = "linux")]
        if let Some(mut child) = self
            .subscribe_child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Parse the first channel percentage from `pactl get-sink-volume` output.
#[cfg(target_os = "linux")]
fn parse_pactl_volume_percent(output: &str) -> Option<u8> {
    let pct_end = output.find('%')?;
    let number = output[..pct_end].split_whitespace().last()?;
    number.parse::<u32>().ok().map(|v| v.min(100) as u8)
}

/// Run the Linux `pactl subscribe` volume monitor loop, reconnecting after EOF
/// (e.g. `pipewire-pulse` / `pulseaudio` restart or suspend/resume) and falling
/// back to periodic polling when spawning `pactl subscribe` fails.
#[cfg(target_os = "linux")]
fn run_linux_volume_subscribe_loop<FSpawn, FSync>(
    running: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    mut spawn_subscribe: FSpawn,
    mut sync_volume: FSync,
    reconnect_backoff: Duration,
) where
    FSpawn: FnMut() -> std::io::Result<Child>,
    FSync: FnMut(),
{
    let sleep_interruptible = |dur: Duration| {
        let slice = Duration::from_millis(50);
        let mut remaining = dur;
        while !remaining.is_zero() && running.load(Ordering::Relaxed) {
            let step = remaining.min(slice);
            std::thread::sleep(step);
            remaining = remaining.saturating_sub(step);
        }
    };

    sync_volume();
    while running.load(Ordering::Relaxed) {
        match spawn_subscribe() {
            Ok(mut child) => {
                let stdout = child.stdout.take();
                {
                    let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
                    if !running.load(Ordering::Acquire) {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                    *guard = Some(child);
                }
                if let Some(pipe) = stdout {
                    let mut reader = BufReader::new(pipe);
                    let mut line = String::new();
                    while running.load(Ordering::Relaxed) {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if !running.load(Ordering::Relaxed) {
                                    break;
                                }
                                if crate::hal::classify_pactl_subscribe_event(&line) {
                                    sync_volume();
                                }
                            }
                        }
                    }
                }
                if let Some(mut c) = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                sleep_interruptible(reconnect_backoff);
                if running.load(Ordering::Relaxed) {
                    sync_volume();
                }
            }
            Err(_) => {
                sleep_interruptible(reconnect_backoff);
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                sync_volume();
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn read_linux_master_volume_and_mute(running: &AtomicBool) -> Option<(Option<u8>, bool)> {
    let mute = pactl_output_with_timeout(
        &["get-sink-mute", "@DEFAULT_SINK@"],
        Duration::from_millis(500),
        Some(running),
    )?;
    if !mute.status.success() {
        return None;
    }
    let muted = String::from_utf8_lossy(&mute.stdout)
        .to_ascii_lowercase()
        .contains("yes");
    if muted {
        return Some((Some(0), true));
    }

    let vol_opt = pactl_output_with_timeout(
        &["get-sink-volume", "@DEFAULT_SINK@"],
        Duration::from_millis(500),
        Some(running),
    )
    .filter(|v| v.status.success())
    .and_then(|v| parse_pactl_volume_percent(&String::from_utf8_lossy(&v.stdout)));
    Some((vol_opt, false))
}

/// Zero-dependency Windows CoreAudio COM monitor for master speaker volume.
///
/// Volume mirroring is opt-in and gated on [`should_mirror_windows_volume`]:
/// whenever mirroring is disabled or Virtual Speaker deactivates,
/// `telemetry.host_volume` is restored to [`UNITY_HOST_VOLUME`] (`100` / `0 dB`).
/// On health-only ticks (~1.5 s when mirroring is off), COM polls only endpoint
/// availability (`E_NOTFOUND`) and mute state without reading volume scalar.
#[cfg(target_os = "windows")]
fn run_windows_volume_monitor(telemetry: &HostTelemetry, running: &AtomicBool) {
    use core::ffi::c_void;

    type Guid = WindowsGuid;

    #[repr(C)]
    struct IMMDeviceEnumeratorVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut IMMDeviceEnumerator) -> u32,
        enum_audio_endpoints: usize,
        get_default_audio_endpoint: unsafe extern "system" fn(
            *mut IMMDeviceEnumerator,
            u32,
            u32,
            *mut *mut IMMDevice,
        ) -> i32,
    }
    #[repr(C)]
    struct IMMDeviceEnumerator {
        lp_vtbl: *const IMMDeviceEnumeratorVtbl,
    }

    #[repr(C)]
    struct IMMDeviceVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut IMMDevice) -> u32,
        activate: unsafe extern "system" fn(
            *mut IMMDevice,
            *const Guid,
            u32,
            *const c_void,
            *mut *mut IAudioEndpointVolume,
        ) -> i32,
    }
    #[repr(C)]
    struct IMMDevice {
        lp_vtbl: *const IMMDeviceVtbl,
    }

    #[repr(C)]
    struct IAudioEndpointVolumeVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut IAudioEndpointVolume) -> u32,
        register_control_change_notify: usize,
        unregister_control_change_notify: usize,
        get_channel_count: usize,
        set_master_volume_level: usize,
        set_master_volume_level_scalar: usize,
        get_master_volume_level: usize,
        get_master_volume_level_scalar:
            unsafe extern "system" fn(*mut IAudioEndpointVolume, *mut f32) -> i32,
        set_channel_volume_level: usize,
        set_channel_volume_level_scalar: usize,
        get_channel_volume_level: usize,
        get_channel_volume_level_scalar: usize,
        set_mute: usize,
        get_mute: unsafe extern "system" fn(*mut IAudioEndpointVolume, *mut i32) -> i32,
    }
    #[repr(C)]
    struct IAudioEndpointVolume {
        lp_vtbl: *const IAudioEndpointVolumeVtbl,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    // Balance every successful CoInitializeEx, including S_FALSE when COM
    // was already initialized on this thread, on all early-return paths.
    struct ComInit(bool);
    impl ComInit {
        fn new() -> Self {
            Self(unsafe { CoInitializeEx(core::ptr::null_mut(), 0) >= 0 })
        }
    }
    impl Drop for ComInit {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE_0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA956_64D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_ENDPOINT_VOLUME: Guid = Guid {
        data1: 0x5CDF_2C82,
        data2: 0x841E,
        data3: 0x4546,
        data4: [0x97, 0x22, 0x0C, 0xF7, 0x40, 0x78, 0x22, 0x9A],
    };

    let sleep_interruptible = |dur: Duration| {
        let slice = Duration::from_millis(50);
        let mut remaining = dur;
        while !remaining.is_zero() && running.load(Ordering::Relaxed) {
            let step = remaining.min(slice);
            std::thread::sleep(step);
            remaining = remaining.saturating_sub(step);
        }
    };

    unsafe {
        let mut com_init: Option<ComInit> = None;
        let mut enumerator: *mut IMMDeviceEnumerator = core::ptr::null_mut();
        let mut was_mirroring = false;
        let mut last_os_volume: Option<u8> = None;
        let mut health_poll_tick: u32 = 0;

        const E_NOTFOUND: i32 = 0x8007_0490_u32 as i32;
        let poll_endpoint = |com_init: &mut Option<ComInit>,
                             enumerator: &mut *mut IMMDeviceEnumerator,
                             read_volume: bool| {
            if com_init.is_none() {
                *com_init = Some(ComInit::new());
            }
            if enumerator.is_null() {
                if CoCreateInstance(
                    &CLSID_MMDEVICE_ENUMERATOR,
                    core::ptr::null_mut(),
                    1, // CLSCTX_INPROC_SERVER
                    &IID_IMMDEVICE_ENUMERATOR,
                    enumerator as *mut _ as *mut *mut c_void,
                ) < 0
                    || enumerator.is_null()
                {
                    *enumerator = core::ptr::null_mut();
                    return None;
                }
            }

            let mut device: *mut IMMDevice = core::ptr::null_mut();
            let hr_dev = ((*(*(*enumerator)).lp_vtbl).get_default_audio_endpoint)(
                *enumerator,
                0, // eRender
                0, // eConsole
                &mut device,
            );
            if hr_dev < 0 || device.is_null() {
                if hr_dev == E_NOTFOUND && crate::app_routing::windows_target_capture_pid() == 0 {
                    telemetry
                        .capture_endpoint_missing
                        .store(true, Ordering::Relaxed);
                    telemetry.os_output_muted.store(false, Ordering::Relaxed);
                }
                return None;
            }
            telemetry
                .capture_endpoint_missing
                .store(false, Ordering::Relaxed);
            let mut ep_vol: *mut IAudioEndpointVolume = core::ptr::null_mut();
            let hr_act = ((*(*device).lp_vtbl).activate)(
                device,
                &IID_IAUDIO_ENDPOINT_VOLUME,
                1,
                core::ptr::null(),
                &mut ep_vol,
            );
            ((*(*device).lp_vtbl).release)(device);
            if hr_act < 0 || ep_vol.is_null() {
                return None;
            }
            let mut muted: i32 = 0;
            let ok_mute = ((*(*ep_vol).lp_vtbl).get_mute)(ep_vol, &mut muted) >= 0;
            let mut scalar: f32 = 1.0;
            let ok_vol = if read_volume {
                ((*(*ep_vol).lp_vtbl).get_master_volume_level_scalar)(ep_vol, &mut scalar) >= 0
            } else {
                false
            };
            ((*(*ep_vol).lp_vtbl).release)(ep_vol);
            if ok_mute {
                telemetry
                    .os_output_muted
                    .store(muted != 0, Ordering::Relaxed);
            }
            if !read_volume {
                return None;
            }
            if ok_mute && muted != 0 {
                Some(0u8)
            } else if ok_vol && scalar.is_finite() {
                Some((scalar.clamp(0.0, 1.0) * 100.0).round() as u8)
            } else {
                None
            }
        };

        while running.load(Ordering::Relaxed) {
            let mut polled_this_tick = false;
            apply_windows_volume_mirror_step(
                telemetry,
                &mut was_mirroring,
                &mut last_os_volume,
                || {
                    polled_this_tick = true;
                    poll_endpoint(&mut com_init, &mut enumerator, true)
                },
            );
            // Even when opt-in volume mirroring is OFF, poll endpoint existence
            // and master mute every ~1.5 s so the GUI can warn about unplugged
            // speakers or a muted Windows master endpoint without modifying
            // `telemetry.host_volume`.
            if !polled_this_tick && health_poll_tick.is_multiple_of(3) {
                let _ = poll_endpoint(&mut com_init, &mut enumerator, false);
            }
            health_poll_tick = health_poll_tick.wrapping_add(1);
            sleep_interruptible(Duration::from_millis(500));
        }

        if was_mirroring {
            telemetry
                .host_volume
                .store(UNITY_HOST_VOLUME, Ordering::Relaxed);
        }
        if !enumerator.is_null() {
            ((*(*enumerator).lp_vtbl).release)(enumerator);
        }
        drop(com_init);
    }
}

/// RAII guard for low-latency Wi-Fi radio mode.
///
/// On Windows, keeps an open `WlanOpenHandle` with
/// `wlan_intf_opcode_media_streaming_mode = 1` so `Wlansvc` suppresses
/// 60-second background Wi-Fi channel scans for the lifetime of the guard.
/// On Linux, disables Wi-Fi power save across all `wl*` interfaces.
pub struct RadioLowLatencyGuard {
    #[cfg(target_os = "windows")]
    _wlan_streaming_guard: Option<WindowsWlanMediaStreamingGuard>,
}

impl RadioLowLatencyGuard {
    pub fn acquire() -> Self {
        #[cfg(target_os = "linux")]
        {
            disable_wifi_power_save();
            Self {}
        }
        #[cfg(target_os = "windows")]
        {
            Self {
                _wlan_streaming_guard: WindowsWlanMediaStreamingGuard::acquire(),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Self {}
        }
    }
}

/// Virtual Speaker & OS Wi-Fi Scan Suppressor Guard.
///
/// `acquire()` loads/registers the virtual endpoint but leaves the user's
/// current routing untouched. The desktop GUI calls `activate()` once at
/// least one phone is connected and `deactivate()` when the last phone leaves,
/// so the physical speakers are only replaced while audio is being streamed.
pub struct VirtualSpeakerAndRadioGuard {
    /// The virtual endpoint is available and may be activated.
    enabled: bool,
    /// The virtual endpoint is currently the default routing target.
    active: bool,
    #[cfg(target_os = "linux")]
    pactl_module_id: Option<String>,
    #[cfg(target_os = "linux")]
    prev_default_sink: Option<String>,
    #[cfg(target_os = "linux")]
    prev_default_source: Option<String>,
    /// Tracks the last failed `activate()` attempt on Linux so a broken
    /// `pactl` invocation never spawns synchronous subprocesses every UI frame.
    #[cfg(target_os = "linux")]
    last_activate_attempt: Option<Instant>,
    #[cfg(target_os = "windows")]
    prev_default_sink_id: Option<Vec<u16>>,
    #[cfg(target_os = "windows")]
    virtual_sink_id: Option<Vec<u16>>,
    /// Keeps the OS Wi-Fi low-latency mode active for the lifetime of the guard
    /// (unchanged when toggling virtual speaker in place).
    _radio_guard: RadioLowLatencyGuard,
}

#[cfg(target_os = "linux")]
const VIRTUAL_SPEAKER_ACTIVATE_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

#[cfg(target_os = "linux")]
fn should_skip_activate_retry(
    last_attempt: Option<Instant>,
    now: Instant,
    cooldown: Duration,
) -> bool {
    last_attempt.is_some_and(|t| now.saturating_duration_since(t) < cooldown)
}

#[cfg(target_os = "linux")]
fn pactl_get_default(kind: &str) -> Option<String> {
    let arg = format!("get-default-{}", kind);
    pactl_stdout_trimmed(&[arg.as_str()])
}

#[cfg(target_os = "linux")]
fn pactl_set_default(kind: &str, value: &str) -> bool {
    let arg = format!("set-default-{}", kind);
    pactl_run(&[arg.as_str(), value])
}

/// True when a PulseAudio sink with this exact name is already registered.
#[cfg(target_os = "linux")]
pub(crate) fn pactl_sink_exists(name: &str) -> bool {
    let Ok(output) = pactl_command()
        .args(["list", "short", "sinks"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// Linux names wireless NICs `wl*` (e.g. `wlan0`, `wlp2s0`, `wlo1`).
#[cfg(target_os = "linux")]
fn is_wireless_interface_name(name: &str) -> bool {
    name.starts_with("wl")
}

/// Enumerate every wireless interface from sysfs, including interfaces that
/// are currently down and therefore absent from `list_valid_host_interfaces`.
#[cfg(target_os = "linux")]
fn wireless_interface_names() -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_wireless_interface_name(&name) && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    if names.is_empty() {
        // Fallback for containers/chroots without sysfs.
        names.push("wlan0".into());
    }
    names
}

#[cfg(target_os = "linux")]
fn disable_wifi_power_save() {
    for iface in wireless_interface_names() {
        let _ = Command::new("iw")
            .args(["dev", &iface, "set", "power_save", "off"])
            .output();
    }
}

#[cfg(target_os = "linux")]
fn should_restore_default_source_on_deactivate(
    preserve_source: bool,
    has_isolated_apps: bool,
) -> bool {
    !preserve_source && !has_isolated_apps
}

impl VirtualSpeakerAndRadioGuard {
    /// Register the virtual endpoint (if enabled) without changing the user's
    /// current default sink/source. Call `activate()` when a client connects.
    pub fn acquire(enable_virtual_speaker: bool) -> Self {
        #[cfg(target_os = "linux")]
        {
            let prev_default_sink =
                pactl_get_default("sink").filter(|s| s != "AudioShare_Ultra");
            let prev_default_source =
                pactl_get_default("source").filter(|s| s != "AudioShare_Ultra.monitor");
            let mut pactl_module_id = None;
            let sink_ready = if enable_virtual_speaker {
                if pactl_sink_exists("AudioShare_Ultra") {
                    // Reuse an existing sink. If per-app routing created it in
                    // this process, adopt ownership so Drop unloads it cleanly
                    // without leaving a zombie null-sink behind.
                    pactl_module_id = crate::app_routing::take_created_sink_module_id();
                    true
                } else {
                    pactl_module_id = load_audioshare_null_sink_module();
                    pactl_module_id.is_some()
                }
            } else {
                false
            };
            let _radio_guard = RadioLowLatencyGuard::acquire();

            Self {
                enabled: sink_ready,
                active: false,
                pactl_module_id,
                prev_default_sink,
                prev_default_source,
                last_activate_attempt: None,
                _radio_guard,
            }
        }

        #[cfg(target_os = "windows")]
        {
            // Keep the WlanOpenHandle alive until Drop so Windows actually
            // suppresses 60-second background Wi-Fi channel scans.
            let _radio_guard = RadioLowLatencyGuard::acquire();
            let virtual_sink_id = if enable_virtual_speaker {
                crate::app_routing::windows_endpoint_switch::find_virtual_playback_id()
            } else {
                None
            };
            let prev_default_sink_id = if virtual_sink_id.is_some() {
                crate::app_routing::windows_endpoint_switch::default_playback_id()
                    .filter(|id| Some(id) != virtual_sink_id.as_ref())
            } else {
                None
            };
            Self {
                enabled: virtual_sink_id.is_some(),
                active: false,
                prev_default_sink_id,
                virtual_sink_id,
                _radio_guard,
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = enable_virtual_speaker;
            Self {
                enabled: false,
                active: false,
                _radio_guard: RadioLowLatencyGuard::acquire(),
            }
        }
    }

    /// Returns `true` if a virtual playback endpoint was found/created and can
    /// be switched to while clients are connected.
    pub fn is_virtual_speaker_available(&self) -> bool {
        self.enabled
    }

    /// Returns `true` when the virtual playback endpoint is actively routed as
    /// the current default output.
    pub fn is_virtual_speaker_active(&self) -> bool {
        self.active
    }

    /// Route the default output into the virtual speaker and capture its
    /// monitor. Idempotent; safe to call from the GUI update loop.
    pub fn activate(&mut self) {
        if !self.enabled || self.active {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            let now = Instant::now();
            if should_skip_activate_retry(
                self.last_activate_attempt,
                now,
                VIRTUAL_SPEAKER_ACTIVATE_RETRY_COOLDOWN,
            ) {
                return;
            }
            self.last_activate_attempt = Some(now);
            // Re-snapshot the user's current default sink/source right before
            // switching so plugging in headphones between Start and client
            // connect restores the headphones on disconnect rather than stale speakers.
            if let Some(sink) = pactl_get_default("sink").filter(|s| s != "AudioShare_Ultra") {
                self.prev_default_sink = Some(sink);
            }
            if let Some(source) =
                pactl_get_default("source").filter(|s| s != "AudioShare_Ultra.monitor")
            {
                self.prev_default_source = Some(source);
            }
            if pactl_set_default("sink", "AudioShare_Ultra") {
                if pactl_set_default("source", "AudioShare_Ultra.monitor") {
                    self.active = true;
                    self.last_activate_attempt = None;
                } else if let Some(ref sink) = self.prev_default_sink {
                    let _ = pactl_set_default("sink", sink);
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(ref id) = self.virtual_sink_id {
                // Re-snapshot the user's current default playback device right
                // before switching (if it's not already the virtual cable), so
                // plugging in headphones between Start and client connect
                // restores the headphones on disconnect rather than stale speakers.
                if let Some(cur) = crate::app_routing::windows_endpoint_switch::default_playback_id()
                    .filter(|cur| cur != id)
                {
                    self.prev_default_sink_id = Some(cur);
                }
                crate::app_routing::windows_endpoint_switch::set_default_endpoint(id);
            }
            self.active = true;
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            self.active = true;
        }
    }

    /// Restore the physical default sink/source. Idempotent.
    ///
    /// On Linux, if per-app isolation currently owns `AudioShare_Ultra.monitor`,
    /// `@DEFAULT_SOURCE@` is preserved so deactivating Virtual Speaker never
    /// flips capture to the inverse set of apps.
    pub fn deactivate(&mut self) {
        self.deactivate_inner(false);
    }

    /// Restore the physical default playback sink while preserving
    /// `@DEFAULT_SOURCE@` for Linux per-app isolation. Call before (or when
    /// handing off to) `route_single_app_to_audioshare` so non-isolated apps
    /// return to physical speakers without clobbering `AudioShare_Ultra.monitor`.
    pub fn deactivate_for_app_isolation(&mut self) {
        self.deactivate_inner(true);
    }

    fn deactivate_inner(&mut self, preserve_source: bool) {
        #[cfg(target_os = "linux")]
        {
            self.last_activate_attempt = None;
        }
        if !self.active {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(ref sink) = self.prev_default_sink {
                pactl_set_default("sink", sink);
            }
            let restore_source = should_restore_default_source_on_deactivate(
                preserve_source,
                crate::app_routing::has_isolated_linux_apps(),
            );
            if restore_source {
                if let Some(ref source) = self.prev_default_source {
                    pactl_set_default("source", source);
                }
            } else if let Some(ref source) = self.prev_default_source {
                crate::app_routing::seed_prev_default_source_if_empty(source);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = preserve_source;
            if let Some(ref id) = self.prev_default_sink_id {
                crate::app_routing::windows_endpoint_switch::set_default_endpoint(id);
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = preserve_source;
        }
        self.active = false;
    }

    /// Enable or disable the virtual speaker endpoint in place without
    /// dropping the guard or reopening the Windows `WlanOpenHandle` mid-stream.
    pub fn set_virtual_speaker_enabled(&mut self, enable: bool) {
        if enable {
            if self.enabled {
                return;
            }
            #[cfg(target_os = "linux")]
            {
                if self.prev_default_sink.is_none() {
                    self.prev_default_sink =
                        pactl_get_default("sink").filter(|s| s != "AudioShare_Ultra");
                }
                if self.prev_default_source.is_none() {
                    self.prev_default_source =
                        pactl_get_default("source").filter(|s| s != "AudioShare_Ultra.monitor");
                }
                let sink_ready = if pactl_sink_exists("AudioShare_Ultra") {
                    if self.pactl_module_id.is_none() {
                        self.pactl_module_id = crate::app_routing::take_created_sink_module_id();
                    }
                    true
                } else {
                    self.pactl_module_id = load_audioshare_null_sink_module();
                    self.pactl_module_id.is_some()
                };
                self.enabled = sink_ready;
            }
            #[cfg(target_os = "windows")]
            {
                let virtual_sink_id =
                    crate::app_routing::windows_endpoint_switch::find_virtual_playback_id();
                let prev_default_sink_id = if virtual_sink_id.is_some() {
                    crate::app_routing::windows_endpoint_switch::default_playback_id()
                        .filter(|id| Some(id) != virtual_sink_id.as_ref())
                } else {
                    None
                };
                self.enabled = virtual_sink_id.is_some();
                self.virtual_sink_id = virtual_sink_id;
                self.prev_default_sink_id = prev_default_sink_id;
            }
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            {
                self.enabled = false;
            }
        } else {
            let detached = self.disable_virtual_speaker_deferred_unload();
            #[cfg(target_os = "linux")]
            if let Some(id) = detached {
                if crate::app_routing::has_isolated_linux_apps() {
                    crate::app_routing::restore_created_sink_module_id(id);
                } else {
                    Self::unload_detached_virtual_speaker_module(Some(id));
                }
            }
            #[cfg(not(target_os = "linux"))]
            Self::unload_detached_virtual_speaker_module(detached);
        }
    }

    /// Deactivate virtual speaker routing in place and detach any owned Linux
    /// `AudioShare_Ultra` null-sink module ID so the caller can unload it AFTER
    /// asynchronous per-app restoration finishes (preventing a UI-thread race
    /// that tears down `AudioShare_Ultra` while apps are being moved back).
    ///
    /// On Windows, this deactivates virtual speaker in place while keeping
    /// `wlan_streaming_guard` open, and always returns `None`.
    pub fn disable_virtual_speaker_deferred_unload(&mut self) -> Option<String> {
        self.deactivate();
        self.enabled = false;
        #[cfg(target_os = "linux")]
        {
            self.pactl_module_id.take()
        }
        #[cfg(target_os = "windows")]
        {
            self.virtual_sink_id = None;
            self.prev_default_sink_id = None;
            None
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            None
        }
    }

    /// Unload a detached Linux `module-null-sink` ID previously returned by
    /// [`Self::disable_virtual_speaker_deferred_unload`]. No-op on non-Linux.
    pub fn unload_detached_virtual_speaker_module(module_id: Option<String>) {
        #[cfg(target_os = "linux")]
        if let Some(id) = module_id {
            let _ = pactl_command().args(["unload-module", &id]).output();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = module_id;
    }

    /// Reclaim ownership of a detached Linux `module-null-sink` ID queued for
    /// deferred unload so a rapid Stop->Start or Virtual Speaker re-enable
    /// keeps the existing `AudioShare_Ultra` sink alive instead of letting a
    /// background restore worker unload it out from under the active host.
    /// No-op on non-Linux.
    pub fn reclaim_detached_virtual_speaker_module(&mut self, module_id: Option<String>) {
        #[cfg(target_os = "linux")]
        if let Some(id) = module_id {
            if self.pactl_module_id.is_none() {
                self.pactl_module_id = Some(id);
            } else if self.pactl_module_id.as_deref() != Some(id.as_str()) {
                // Guard already owns a distinct module ID; unload the superseded
                // detached module instead of leaking it.
                Self::unload_detached_virtual_speaker_module(Some(id));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = module_id;
    }
}

impl Drop for VirtualSpeakerAndRadioGuard {
    fn drop(&mut self) {
        self.deactivate();

        #[cfg(target_os = "linux")]
        if let Some(id) = self.pactl_module_id.take() {
            if crate::app_routing::has_isolated_linux_apps() {
                crate::app_routing::restore_created_sink_module_id(id);
            } else {
                let _ = pactl_command().args(["unload-module", &id]).output();
            }
        }

        // `_radio_guard` drops automatically right after `Drop::drop` returns.
    }
}

/// RAII guard that holds an open Win32 `wlanapi.dll` `WlanOpenHandle` with
/// `wlan_intf_opcode_media_streaming_mode = 1` for the lifetime of the stream.
/// Windows `Wlansvc` reference-counts media streaming mode per open client
/// handle and reverts it immediately when `WlanCloseHandle` is called.
#[cfg(target_os = "windows")]
struct WindowsWlanMediaStreamingGuard {
    hmod: usize,
    client_handle: usize,
}

#[cfg(target_os = "windows")]
impl WindowsWlanMediaStreamingGuard {
    fn acquire() -> Option<Self> {
        use crate::discovery_and_os::WindowsGuid as Guid;

        #[repr(C)]
        struct WlanInterfaceInfo {
            interface_guid: Guid,
            interface_description: [u16; 256],
            is_state: u32,
        }

        #[repr(C)]
        struct WlanInterfaceInfoList {
            number_of_items: u32,
            index: u32,
            interface_info: [WlanInterfaceInfo; 1],
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryA(name: *const u8) -> *mut core::ffi::c_void;
            fn GetProcAddress(
                module: *mut core::ffi::c_void,
                name: *const u8,
            ) -> *mut core::ffi::c_void;
            fn FreeLibrary(module: *mut core::ffi::c_void) -> i32;
        }

        type FnWlanOpenHandle = unsafe extern "system" fn(
            u32,
            *mut core::ffi::c_void,
            *mut u32,
            *mut *mut core::ffi::c_void,
        ) -> u32;
        type FnWlanEnumInterfaces = unsafe extern "system" fn(
            *mut core::ffi::c_void,
            *mut core::ffi::c_void,
            *mut *mut WlanInterfaceInfoList,
        ) -> u32;
        type FnWlanSetInterface = unsafe extern "system" fn(
            *mut core::ffi::c_void,
            *const Guid,
            u32,
            u32,
            *const core::ffi::c_void,
            *mut core::ffi::c_void,
        ) -> u32;
        type FnWlanFreeMemory = unsafe extern "system" fn(*mut core::ffi::c_void);
        type FnWlanCloseHandle =
            unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void) -> u32;

        unsafe {
            let hmod = LoadLibraryA(b"wlanapi.dll\0".as_ptr());
            if hmod.is_null() {
                return None;
            }
            let p_open = GetProcAddress(hmod, b"WlanOpenHandle\0".as_ptr());
            let p_enum = GetProcAddress(hmod, b"WlanEnumInterfaces\0".as_ptr());
            let p_set = GetProcAddress(hmod, b"WlanSetInterface\0".as_ptr());
            let p_free = GetProcAddress(hmod, b"WlanFreeMemory\0".as_ptr());
            let p_close = GetProcAddress(hmod, b"WlanCloseHandle\0".as_ptr());
            if p_open.is_null()
                || p_enum.is_null()
                || p_set.is_null()
                || p_free.is_null()
                || p_close.is_null()
            {
                FreeLibrary(hmod);
                return None;
            }
            let wlan_open: FnWlanOpenHandle = core::mem::transmute(p_open);
            let wlan_enum: FnWlanEnumInterfaces = core::mem::transmute(p_enum);
            let wlan_set: FnWlanSetInterface = core::mem::transmute(p_set);
            let wlan_free: FnWlanFreeMemory = core::mem::transmute(p_free);
            let wlan_close: FnWlanCloseHandle = core::mem::transmute(p_close);

            let mut negotiated_version = 0u32;
            let mut client_handle: *mut core::ffi::c_void = core::ptr::null_mut();
            if wlan_open(
                2,
                core::ptr::null_mut(),
                &mut negotiated_version,
                &mut client_handle,
            ) != 0
                || client_handle.is_null()
            {
                FreeLibrary(hmod);
                return None;
            }

            let mut list_ptr: *mut WlanInterfaceInfoList = core::ptr::null_mut();
            let mut enabled_any = false;
            if wlan_enum(client_handle, core::ptr::null_mut(), &mut list_ptr) == 0
                && !list_ptr.is_null()
            {
                let count = (*list_ptr).number_of_items as usize;
                let first_ptr = (*list_ptr).interface_info.as_ptr();
                let val_bool: i32 = 1;
                const OPCODE_MEDIA_STREAMING_MODE: u32 = 3;
                for i in 0..count {
                    let info = &*first_ptr.add(i);
                    if wlan_set(
                        client_handle,
                        &info.interface_guid,
                        OPCODE_MEDIA_STREAMING_MODE,
                        core::mem::size_of::<i32>() as u32,
                        &val_bool as *const _ as *const core::ffi::c_void,
                        core::ptr::null_mut(),
                    ) == 0
                    {
                        enabled_any = true;
                    }
                }
                wlan_free(list_ptr as *mut core::ffi::c_void);
            }
            if !enabled_any {
                let _ = wlan_close(client_handle, core::ptr::null_mut());
                FreeLibrary(hmod);
                return None;
            }
            Some(Self {
                hmod: hmod as usize,
                client_handle: client_handle as usize,
            })
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsWlanMediaStreamingGuard {
    fn drop(&mut self) {
        use crate::discovery_and_os::WindowsGuid as Guid;

        #[repr(C)]
        struct WlanInterfaceInfo {
            interface_guid: Guid,
            interface_description: [u16; 256],
            is_state: u32,
        }

        #[repr(C)]
        struct WlanInterfaceInfoList {
            number_of_items: u32,
            index: u32,
            interface_info: [WlanInterfaceInfo; 1],
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetProcAddress(
                module: *mut core::ffi::c_void,
                name: *const u8,
            ) -> *mut core::ffi::c_void;
            fn FreeLibrary(module: *mut core::ffi::c_void) -> i32;
        }

        type FnWlanEnumInterfaces = unsafe extern "system" fn(
            *mut core::ffi::c_void,
            *mut core::ffi::c_void,
            *mut *mut WlanInterfaceInfoList,
        ) -> u32;
        type FnWlanSetInterface = unsafe extern "system" fn(
            *mut core::ffi::c_void,
            *const Guid,
            u32,
            u32,
            *const core::ffi::c_void,
            *mut core::ffi::c_void,
        ) -> u32;
        type FnWlanFreeMemory = unsafe extern "system" fn(*mut core::ffi::c_void);
        type FnWlanCloseHandle =
            unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void) -> u32;

        unsafe {
            let hmod = self.hmod as *mut core::ffi::c_void;
            let client_handle = self.client_handle as *mut core::ffi::c_void;
            if hmod.is_null() {
                return;
            }
            if !client_handle.is_null() {
                let p_enum = GetProcAddress(hmod, b"WlanEnumInterfaces\0".as_ptr());
                let p_set = GetProcAddress(hmod, b"WlanSetInterface\0".as_ptr());
                let p_free = GetProcAddress(hmod, b"WlanFreeMemory\0".as_ptr());
                let p_close = GetProcAddress(hmod, b"WlanCloseHandle\0".as_ptr());
                if !p_enum.is_null() && !p_set.is_null() && !p_free.is_null() {
                    let wlan_enum: FnWlanEnumInterfaces = core::mem::transmute(p_enum);
                    let wlan_set: FnWlanSetInterface = core::mem::transmute(p_set);
                    let wlan_free: FnWlanFreeMemory = core::mem::transmute(p_free);
                    let mut list_ptr: *mut WlanInterfaceInfoList = core::ptr::null_mut();
                    if wlan_enum(client_handle, core::ptr::null_mut(), &mut list_ptr) == 0
                        && !list_ptr.is_null()
                    {
                        let count = (*list_ptr).number_of_items as usize;
                        let first_ptr = (*list_ptr).interface_info.as_ptr();
                        let val_bool: i32 = 0;
                        const OPCODE_MEDIA_STREAMING_MODE: u32 = 3;
                        for i in 0..count {
                            let info = &*first_ptr.add(i);
                            let _ = wlan_set(
                                client_handle,
                                &info.interface_guid,
                                OPCODE_MEDIA_STREAMING_MODE,
                                core::mem::size_of::<i32>() as u32,
                                &val_bool as *const _ as *const core::ffi::c_void,
                                core::ptr::null_mut(),
                            );
                        }
                        wlan_free(list_ptr as *mut core::ffi::c_void);
                    }
                }
                if !p_close.is_null() {
                    let wlan_close: FnWlanCloseHandle = core::mem::transmute(p_close);
                    let _ = wlan_close(client_handle, core::ptr::null_mut());
                }
            }
            FreeLibrary(hmod);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_adb_reverse_targets_arms_new_devices_while_streaming() {
        let serials = vec!["phone-a".to_string(), "phone-b".to_string()];
        let mut armed = HashSet::new();
        armed.insert("phone-a".to_string());

        // Periodic re-arm is suppressed while a tunnel is live, but a newly
        // attached phone must still be armed immediately.
        assert_eq!(
            adb_reverse_targets(&serials, &armed, false),
            vec!["phone-b"]
        );

        // With no active session, the periodic pass re-arms every device.
        assert_eq!(
            adb_reverse_targets(&serials, &armed, true),
            vec!["phone-a", "phone-b"]
        );

        // Already-armed devices are skipped when the periodic pass is off.
        assert!(adb_reverse_targets(&serials[..1], &armed, false).is_empty());
    }

    #[test]
    fn test_plan_adb_poll_targets_arms_second_phone_during_active_session_without_rearming_first() {
        let mut armed = HashSet::new();
        armed.insert("phone-a".to_string());

        // Phone A is actively streaming (active_sessions = 1) and periodic timer elapsed:
        // Phone A must NOT be re-armed, while newly plugged-in Phone B MUST be armed.
        let both = vec!["phone-a".to_string(), "phone-b".to_string()];
        let targets = plan_adb_poll_targets(&both, &mut armed, 1, true);
        assert_eq!(targets, vec!["phone-b"]);
        armed.insert("phone-b".to_string());

        // Once both are armed and streaming, neither is touched even when periodic_due is true.
        assert!(plan_adb_poll_targets(&both, &mut armed, 1, true).is_empty());

        // Unplugging Phone B prunes it from `armed`, so replugging it while Phone A streams
        // arms Phone B again immediately.
        let only_a = vec!["phone-a".to_string()];
        assert!(plan_adb_poll_targets(&only_a, &mut armed, 1, true).is_empty());
        assert!(!armed.contains("phone-b"));
        assert_eq!(plan_adb_poll_targets(&both, &mut armed, 1, false), vec!["phone-b"]);

        // When idle (active_sessions = 0) and periodic_due is true, all attached serials re-arm.
        armed.insert("phone-b".to_string());
        assert_eq!(
            plan_adb_poll_targets(&both, &mut armed, 0, true),
            vec!["phone-a", "phone-b"]
        );

        // Polling slows down gently while a session is active.
        assert_eq!(adb_poll_interval_ticks(0), 40);
        assert_eq!(adb_poll_interval_ticks(1), 80);
    }

    #[test]
    fn test_encode_powershell_utf16le_base64() {
        // Acceptance test (n1 item 2): "hi" -> UTF-16LE `68 00 69 00` -> base64.
        assert_eq!(encode_powershell_utf16le_base64("hi"), "aABpAA==");
        // Non-ASCII: "é" (U+00E9) -> UTF-16LE `E9 00` -> base64.
        assert_eq!(encode_powershell_utf16le_base64("é"), "6QA=");
    }

    #[test]
    fn test_normalize_windows_exe_path_handles_unc_verbatim_and_slashes() {
        assert_eq!(
            normalize_windows_exe_path(r"\\?\UNC\server\share\app.exe"),
            r"\\server\share\app.exe"
        );
        assert_eq!(
            normalize_windows_exe_path(r"  \\?\unc\filesrv\builds/audioshare-gui.exe  "),
            r"\\filesrv\builds\audioshare-gui.exe"
        );
        assert_eq!(
            normalize_windows_exe_path(r"\\?\C:\dir/app.exe"),
            r"C:\dir\app.exe"
        );
        assert_eq!(
            normalize_windows_exe_path(r"C:/Program Files/AudioShare/audioshare-gui.exe"),
            r"C:\Program Files\AudioShare\audioshare-gui.exe"
        );
        assert_eq!(
            normalize_windows_exe_path(r"  \\server\share\app.exe "),
            r"\\server\share\app.exe"
        );
    }

    #[test]
    fn test_windows_firewall_scripts_handle_per_exe_block_rules_and_quoting() {
        let exe = r"\\?\C:\Users\O'Brien\100% Audio & Share/audioshare-gui.exe";
        assert_eq!(
            normalize_windows_exe_path(exe),
            r"C:\Users\O'Brien\100% Audio & Share\audioshare-gui.exe"
        );

        let probe = build_windows_firewall_probe_script(exe);
        assert!(probe.contains("Get-NetFirewallProfile -ErrorAction Stop"));
        assert!(probe.contains("AudioShare_Ultra_UDP"));
        assert!(probe.contains("O''Brien"));
        assert!(!probe.contains(r"\\?\"));
        assert!(probe.contains("$_.Profile.ToString() -match 'Any|Public'"));
        assert!(probe.contains("-not [string]::IsNullOrEmpty($_.Program)"));
        assert!(probe.contains(r"[Environment]::ExpandEnvironmentVariables($_.Program).Replace('/', '\') -ieq $exe"));
        assert!(probe.contains("$_.Action.ToString() -eq 'Block'"));
        assert!(probe.contains("$exeAllowed"));
        assert!(probe.contains("if (($udpOk -or $exeAllowed) -and -not $exeBlocked) { 'OK' } else { 'BLOCKED' }"));
        assert!(probe.contains("catch { 'PS_ERR' }"));

        let open = build_windows_firewall_open_cmd(exe);
        assert!(open.contains("chcp 65001"));
        assert!(open.contains(r"%SystemRoot%\System32\netsh.exe"));
        assert!(open.contains(r"100%% Audio & Share\audioshare-gui.exe"));
        assert!(open.contains("delete rule name=all dir=in program="));
        assert!(open.contains("AudioShare_Ultra_App"));
        assert!(open.contains("AudioShare_Ultra_UDP"));
        assert!(open.contains("profile=any"));
        assert!(open.contains("exit /b %ERRORLEVEL%"));
        assert!(!open.contains("Remove-NetFirewallRule"));
        assert!(!open.contains("-EncodedCommand"));

        // Verify tri-state probe stdout parser falls through to netsh on PS_ERR / empty
        assert_eq!(parse_windows_firewall_probe_stdout("OK\r\n"), Some(true));
        assert_eq!(parse_windows_firewall_probe_stdout("BLOCKED\n"), Some(false));
        assert_eq!(parse_windows_firewall_probe_stdout("PS_ERR\r\n"), None);
        assert_eq!(parse_windows_firewall_probe_stdout(""), None);

        // Verify netsh fallback parser
        assert!(parse_netsh_udp_rule_output(
            "Rule Name: AudioShare_Ultra_UDP\nEnabled: Yes\nAction: Allow\nLocalPort: 65530-65532\n"
        ));
        assert!(!parse_netsh_udp_rule_output(
            "Rule Name: AudioShare_Ultra_UDP\nEnabled: No\nAction: Allow\nLocalPort: 65530-65532\n"
        ));
        assert!(!parse_netsh_udp_rule_output(
            "Rule Name: AudioShare_Ultra_UDP\nEnabled: Yes\nAction: Block\nLocalPort: 65530-65532\n"
        ));

        // Verify elevation outcome classification
        let (msg, ok) = classify_windows_firewall_result(WindowsElevationOutcome::Exited(0), true);
        assert!(ok);
        assert!(msg.contains("opened"));
        let (msg, ok) = classify_windows_firewall_result(WindowsElevationOutcome::Cancelled, false);
        assert!(!ok);
        assert!(msg.contains("cancelled"));
        let (msg, ok) = classify_windows_firewall_result(WindowsElevationOutcome::Exited(5), false);
        assert!(!ok);
        assert!(msg.contains("exit code 5"));
        let (msg, ok) = classify_windows_firewall_result(WindowsElevationOutcome::Exited(0), false);
        assert!(!ok);
        assert!(msg.contains("third-party firewall"));
        let (msg, ok) = classify_windows_firewall_result(WindowsElevationOutcome::LaunchFailed(2), false);
        assert!(!ok);
        assert!(msg.contains("Windows error 2"));

        // Verify cmd.exe /c double-outer-quote wrapping survives spaces & `&` in %TEMP%
        assert_eq!(
            format_windows_cmd_exec_params(r"C:\Users\A & B\AppData\Local\Temp\fw.cmd"),
            r#"/d /c ""C:\Users\A & B\AppData\Local\Temp\fw.cmd"""#
        );
    }

    #[test]
    fn test_windows_softap_credentials_validation() {
        assert!(validate_windows_softap_credentials("", "audioshare88").is_err());
        assert!(validate_windows_softap_credentials("   ", "audioshare88").is_err());
        assert!(validate_windows_softap_credentials("AudioShare_5G", "short").is_err());
        assert!(validate_windows_softap_credentials("AudioShare_5G", "1234567").is_err());
        assert!(validate_windows_softap_credentials("AudioShare_5G", "audioshare88").is_ok());
    }

    #[test]
    fn test_linux_hotspot_credentials_validation() {
        assert!(validate_linux_hotspot_credentials("", "audioshare88").is_err());
        assert!(validate_linux_hotspot_credentials("   ", "audioshare88").is_err());
        assert!(validate_linux_hotspot_credentials("-bad-flag", "audioshare88").is_err());
        assert!(validate_linux_hotspot_credentials("  -leading-dash", "audioshare88").is_err());
        assert!(validate_linux_hotspot_credentials("AudioShare_5G", "short").is_err());
        assert!(validate_linux_hotspot_credentials("AudioShare_5G", "1234567").is_err());
        assert!(validate_linux_hotspot_credentials("AudioShare_5G", "-leading-dash").is_err());
        assert!(validate_linux_hotspot_credentials("AudioShare_5G", "12345678").is_ok());
        assert!(validate_linux_hotspot_credentials("AudioShare-5G", "audioshare88").is_ok());
    }

    #[test]
    fn test_windows_softap_script_uses_parent_pid_watchdog() {
        let script = build_windows_softap_script("Audio'Share_5G", "pass'1234", 42424);
        assert!(
            script.contains("while (Get-Process -Id 42424 -ErrorAction SilentlyContinue) { Start-Sleep -Seconds 5 }"),
            "SoftAP script must watch parent PID instead of sleeping forever: {script}"
        );
        assert!(
            !script.contains("while ($true)"),
            "SoftAP script must not contain infinite while ($true) loop: {script}"
        );
        assert!(script.contains("$legacy.Ssid = 'Audio''Share_5G';"));
        assert!(script.contains("$cred.Password = 'pass''1234';"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_softap_start_rejects_invalid_credentials_without_powershell() {
        assert!(DirectHotspotController::start_direct_5ghz_hotspot("", "audioshare88").is_err());
        assert!(DirectHotspotController::start_direct_5ghz_hotspot("AudioShare_5G", "short").is_err());
    }

    #[test]
    fn test_virtual_interface_names_are_filtered() {
        for name in [
            "docker0",
            "veth1234",
            "vEthernet (WSL)",
            "vmnet1",
            "VMware Network Adapter VMnet8",
            "VirtualBox Host-Only Network",
            "virbr0",
            "br-abc123",
            "utun0",
            "mullvad0",
            "proton0",
            "podman0",
            "lxdbr0",
            "incusbr0",
            "awdl0",
            "llw0",
        ] {
            assert!(is_virtual_interface_name(name), "expected virtual: {name}");
        }
        for name in ["eth0", "wlan0", "enp3s0", "Wi-Fi", "lo"] {
            assert!(
                !is_virtual_interface_name(name),
                "expected physical: {name}"
            );
        }
    }

    #[test]
    fn test_discovery_beacon_rejects_port_zero() {
        assert_eq!(beacon_port("65530"), 65530);
        assert_eq!(beacon_port("0"), crate::DEFAULT_PORT);
        assert_eq!(beacon_port("garbage"), crate::DEFAULT_PORT);
        assert_eq!(beacon_port("65536"), crate::DEFAULT_PORT);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_pactl_volume_parser_handles_typical_output() {
        let typical = "Volume: front-left: 65536 / 100% / 0.00 dB,   \
                       front-right: 65536 / 100% / 0.00 dB\n        balance 0.00\n";
        assert_eq!(parse_pactl_volume_percent(typical), Some(100));

        let quiet = "Volume: front-left: 26214 /  40% / -23.88 dB,   \
                     front-right: 26214 /  40% / -23.88 dB\n";
        assert_eq!(parse_pactl_volume_percent(quiet), Some(40));
        assert_eq!(parse_pactl_volume_percent("garbage"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_wireless_interface_name_detection() {
        assert!(is_wireless_interface_name("wlan0"));
        assert!(is_wireless_interface_name("wlp2s0"));
        assert!(is_wireless_interface_name("wlo1"));
        assert!(!is_wireless_interface_name("eth0"));
        assert!(!is_wireless_interface_name("enx001122334455"));
        assert!(!is_wireless_interface_name("lo"));
    }

    #[test]
    fn test_multicast_discovery_group_is_link_local() {
        assert!(DISCOVERY_MULTICAST_GROUP.is_multicast());
        assert!(DISCOVERY_MULTICAST_GROUP.octets()[0] >= 224);
        assert!(DISCOVERY_MULTICAST_GROUP.octets()[0] <= 239);
    }

    #[test]
    fn test_beacon_encryption_flag_roundtrip_and_legacy_compat() {
        let payload = beacon_payload("Studio-PC", 65530, true);
        assert_eq!(payload, "ASULTRA_BEACON|Studio-PC|65530|1");
        let rest = payload.strip_prefix(BEACON_PREFIX).unwrap();
        assert_eq!(parse_beacon_fields(rest), Some(("Studio-PC", 65530, true)));

        // Legacy two-field payloads still parse and default to open.
        let legacy = "Studio-PC|65530";
        assert_eq!(parse_beacon_fields(legacy), Some(("Studio-PC", 65530, false)));
        let open = beacon_payload("Open-PC", 65530, false);
        assert_eq!(
            parse_beacon_fields(open.strip_prefix(BEACON_PREFIX).unwrap()),
            Some(("Open-PC", 65530, false))
        );
    }

    #[test]
    fn test_beacon_enc_flag_zero_vs_one_roundtrip() {
        // A `|1` beacon must advertise encryption; a `|0` beacon must not.
        let enc = format!("{}{}|{}|1", BEACON_PREFIX, "Encrypted-Host", 41001);
        let open = format!("{}{}|{}|0", BEACON_PREFIX, "Open-Host", 41002);
        assert_eq!(
            parse_beacon_fields(enc.strip_prefix(BEACON_PREFIX).unwrap()),
            Some(("Encrypted-Host", 41001, true))
        );
        assert_eq!(
            parse_beacon_fields(open.strip_prefix(BEACON_PREFIX).unwrap()),
            Some(("Open-Host", 41002, false))
        );

        // The exact strings a DiscoveryScanner feeds through parse_beacon_fields.
        let generated_enc = beacon_payload("Encrypted-Host", 41001, true);
        let generated_open = beacon_payload("Open-Host", 41002, false);
        assert_eq!(generated_enc, enc);
        assert_eq!(generated_open, open);
    }

    #[test]
    fn test_discovery_scanner_pause_resume() {
        let scanner = DiscoveryScanner::start();
        // Let the scanner thread bind the discovery socket before we send.
        std::thread::sleep(Duration::from_millis(150));

        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        sender.set_broadcast(true).unwrap();
        let beacon = beacon_payload("PauseResume-Test-Host", 41234, false);

        let dst = SocketAddr::from(([255, 255, 255, 255], DISCOVERY_PORT));
        let has_test_host = |scanner: &DiscoveryScanner| {
            scanner
                .discovered_hosts()
                .iter()
                .any(|h| h.hostname == "PauseResume-Test-Host")
        };

        // Pause first, then inject beacons (a real beacon repeats every 250 ms).
        // While paused, recv_from is skipped (and any in-flight receive is
        // discarded) so the host must never appear in discovered_hosts().
        scanner.set_paused(true);
        let paused_deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < paused_deadline {
            sender.send_to(beacon.as_bytes(), dst).unwrap();
            assert!(
                !has_test_host(&scanner),
                "host was discovered while the scanner was paused"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        // Resume: the scanner drains queued beacons and the host shows up.
        scanner.set_paused(false);
        let resume_deadline = Instant::now() + Duration::from_secs(2);
        let mut discovered = false;
        while Instant::now() < resume_deadline {
            sender.send_to(beacon.as_bytes(), dst).unwrap();
            if has_test_host(&scanner) {
                discovered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(discovered, "host was not discovered after the scanner resumed");
    }

    #[test]
    fn test_discovery_scanner_reuse_address() {
        let scanner1 = DiscoveryScanner::start();
        // Spawning a second scanner or socket with reuse_address should not crash or panic
        let raw_sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        );
        if let Ok(sock) = raw_sock {
            let _ = sock.set_reuse_address(true);
            #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
            let _ = sock.set_reuse_port(true);
            let bind_addr = SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT));
            let _ = sock.bind(&bind_addr.into());
        }
        drop(scanner1);
    }

    #[test]
    fn test_adb_queue_sheds_oldest_whole_datagrams() {
        let mut queue: VecDeque<AdbQueuedFrame> = VecDeque::with_capacity(ADB_OUT_QUEUE_CAP);
        let mut queued_subframes = 0usize;
        let mut total_dropped = 0usize;

        // Enqueue 10 2-subframe packets (20 subframes = 50 ms) with a 14-subframe ceiling.
        for seq in 0..10u8 {
            let mut pkt = vec![0u8; 32];
            pkt[0] = audioshare_protocol::wire::WIRE_MAGIC;
            pkt[1] = 2 << 3; // subframe_count = 2
            pkt[2] = seq;
            let frame = AdbQueuedFrame::from_udp_payload(&pkt).unwrap();
            total_dropped += push_and_shed_adb_frame(
                &mut queue,
                &mut queued_subframes,
                frame,
                ADB_OUT_MAX_QUEUED_SUBFRAMES,
                ADB_OUT_QUEUE_CAP,
            );
        }

        assert_eq!(total_dropped, 3, "oldest 3 packets (6 sf) must be shed");
        assert_eq!(queued_subframes, 14);
        assert_eq!(queue.len(), 7);
        // Verify newest 7 packets (seq 3..=9) remain intact with valid framing.
        for (idx, item) in queue.iter().enumerate() {
            let expected_seq = (idx + 3) as u8;
            let frame_len = u16::from_be_bytes([item.framed[0], item.framed[1]]) as usize;
            assert_eq!(frame_len, 32);
            assert_eq!(item.framed[4], expected_seq);
        }
    }

    #[test]
    fn test_adb_direct_write_fast_path_and_length_framing() {
        let mut direct_buf = [0xAAu8; 2 + crate::MAX_SAFE_UDP_PAYLOAD];
        let payload = [audioshare_protocol::wire::WIRE_MAGIC, 2 << 3, 0x11, 0x22, 0x33];
        direct_buf[2..2 + payload.len()].copy_from_slice(&payload);

        let (framed_len, subframes) =
            stamp_adb_frame_prefix(&mut direct_buf, payload.len()).expect("valid payload");
        assert_eq!(framed_len, 2 + payload.len());
        assert_eq!(subframes, 2);
        assert_eq!(&direct_buf[0..2], &(payload.len() as u16).to_be_bytes());
        assert_eq!(&direct_buf[2..framed_len], &payload);

        // Out-of-range lengths must be rejected cleanly.
        assert!(stamp_adb_frame_prefix(&mut direct_buf, 0).is_none());
        assert!(stamp_adb_frame_prefix(&mut direct_buf, crate::MAX_SAFE_UDP_PAYLOAD + 1).is_none());

        // Uncontested direct write must emit framed bytes and leave queue untouched.
        let mut wire = Vec::new();
        let mut queue = VecDeque::new();
        let mut queued_subframes = 0usize;
        let mut free_bufs = Vec::new();
        let alive = AtomicBool::new(true);
        let running = AtomicBool::new(true);

        let outcome = try_write_adb_frame_direct(
            &mut wire,
            &direct_buf[..framed_len],
            subframes,
            &mut queue,
            &mut queued_subframes,
            &mut free_bufs,
            &alive,
            &running,
        )
        .expect("direct write");

        assert_eq!(outcome, DirectWriteOutcome::Complete);
        assert!(queue.is_empty());
        assert_eq!(queued_subframes, 0);
        assert_eq!(wire, &direct_buf[..framed_len]);
    }

    #[test]
    fn test_adb_direct_write_partial_and_wouldblock_fallback_to_queue() {
        struct MockWriter {
            mode: &'static str,
            out: Vec<u8>,
        }
        impl Write for MockWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                match self.mode {
                    "wouldblock" => Err(std::io::Error::from(std::io::ErrorKind::WouldBlock)),
                    "partial3" => {
                        let n = buf.len().min(3);
                        self.out.extend_from_slice(&buf[..n]);
                        Ok(n)
                    }
                    _ => {
                        self.out.extend_from_slice(buf);
                        Ok(buf.len())
                    }
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let alive = AtomicBool::new(true);
        let running = AtomicBool::new(true);

        // 1) WouldBlock falls back to queue with write_offset == 0.
        let mut direct_buf = [0u8; 2 + crate::MAX_SAFE_UDP_PAYLOAD];
        let p1 = [audioshare_protocol::wire::WIRE_MAGIC, 1 << 3, 0xDE, 0xAD, 0xBE, 0xEF];
        direct_buf[2..2 + p1.len()].copy_from_slice(&p1);
        let (fl1, sf1) = stamp_adb_frame_prefix(&mut direct_buf, p1.len()).unwrap();

        let mut writer = MockWriter {
            mode: "wouldblock",
            out: Vec::new(),
        };
        let mut queue = VecDeque::new();
        let mut queued_subframes = 0usize;
        let mut free_bufs = Vec::new();

        let outcome = try_write_adb_frame_direct(
            &mut writer,
            &direct_buf[..fl1],
            sf1,
            &mut queue,
            &mut queued_subframes,
            &mut free_bufs,
            &alive,
            &running,
        )
        .expect("wouldblock fallback");
        assert_eq!(outcome, DirectWriteOutcome::Queued);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].write_offset, 0);
        assert_eq!(queue[0].framed, &direct_buf[..fl1]);
        assert!(writer.out.is_empty());

        // 2) Partial write queues remaining tail with write_offset == n, and shedding
        // must never evict the partially-written head frame.
        queue.clear();
        queued_subframes = 0;
        writer.mode = "partial3";

        let outcome = try_write_adb_frame_direct(
            &mut writer,
            &direct_buf[..fl1],
            sf1,
            &mut queue,
            &mut queued_subframes,
            &mut free_bufs,
            &alive,
            &running,
        )
        .expect("partial write fallback");
        assert_eq!(outcome, DirectWriteOutcome::Partial(3));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].write_offset, 3);
        assert_eq!(writer.out, &direct_buf[..3]);

        // Push extra frames exceeding max_subframes; head (write_offset=3) must stay intact.
        for seq in 0..10u8 {
            let pkt = [audioshare_protocol::wire::WIRE_MAGIC, 2 << 3, seq, 0x55];
            let frame = AdbQueuedFrame::from_udp_payload_reusing(&pkt, free_bufs.pop()).unwrap();
            push_and_shed_adb_frame_reusing(
                &mut queue,
                &mut queued_subframes,
                frame,
                4,
                ADB_OUT_QUEUE_CAP,
                Some(&mut free_bufs),
            );
        }
        assert_eq!(queue[0].write_offset, 3, "in-flight head frame must never be shed");
        assert_eq!(queue[0].framed, &direct_buf[..fl1]);

        // Flushing the head completes the exact wire frame with zero corruption.
        writer.mode = "full";
        let front = queue.pop_front().unwrap();
        write_all_interruptible(
            &mut writer,
            &front.framed[front.write_offset..],
            &alive,
            &running,
        )
        .expect("flush partial tail");
        assert_eq!(writer.out, &direct_buf[..fl1]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_bug01_deactivate_for_app_isolation_preserves_default_source() {
        assert!(should_restore_default_source_on_deactivate(false, false));
        assert!(!should_restore_default_source_on_deactivate(true, false));
        assert!(!should_restore_default_source_on_deactivate(false, true));
        assert!(!should_restore_default_source_on_deactivate(true, true));

        // Verify deactivate_for_app_isolation transitions active -> false
        // idempotently without panicking when pactl is absent.
        let mut guard = VirtualSpeakerAndRadioGuard {
            enabled: true,
            active: true,
            pactl_module_id: None,
            prev_default_sink: Some("alsa_output.test-speakers".into()),
            prev_default_source: Some("alsa_input.test-mic".into()),
            last_activate_attempt: None,
            _radio_guard: RadioLowLatencyGuard::acquire(),
        };
        guard.deactivate_for_app_isolation();
        assert!(!guard.active);
        // Second call is a clean idempotent no-op.
        guard.deactivate_for_app_isolation();
        assert!(!guard.active);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_gui_linux_01_virtual_speaker_active_and_retry_cooldown() {
        let base = Instant::now();
        let cooldown = VIRTUAL_SPEAKER_ACTIVATE_RETRY_COOLDOWN;
        // Never attempted -> must not skip.
        assert!(!should_skip_activate_retry(None, base, cooldown));
        // Attempted 100 ms ago -> must skip within 5 s cooldown.
        assert!(should_skip_activate_retry(
            Some(base),
            base + Duration::from_millis(100),
            cooldown
        ));
        // Exactly at cooldown boundary -> allow retry.
        assert!(!should_skip_activate_retry(
            Some(base),
            base + cooldown,
            cooldown
        ));

        let mut guard = VirtualSpeakerAndRadioGuard {
            enabled: true,
            active: false,
            pactl_module_id: None,
            prev_default_sink: Some("alsa_output.test-speakers".into()),
            prev_default_source: Some("alsa_input.test-mic".into()),
            last_activate_attempt: Some(Instant::now()),
            _radio_guard: RadioLowLatencyGuard::acquire(),
        };
        // Available does NOT imply active.
        assert!(guard.is_virtual_speaker_available());
        assert!(!guard.is_virtual_speaker_active());
        // deactivate() resets retry cooldown even when active is false.
        guard.deactivate();
        assert!(guard.last_activate_attempt.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_bug06_linux_volume_subscribe_reconnects_after_eof() {
        let running = Arc::new(AtomicBool::new(true));
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let spawn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sync_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let r = Arc::clone(&running);
        let cs = Arc::clone(&child_slot);
        let sc = Arc::clone(&spawn_count);
        let sy = Arc::clone(&sync_count);

        let handle = std::thread::spawn(move || {
            run_linux_volume_subscribe_loop(
                &r,
                &cs,
                || {
                    let n = sc.fetch_add(1, Ordering::SeqCst) + 1;
                    if n >= 3 {
                        r.store(false, Ordering::Release);
                    }
                    // Emit one sink change event and exit immediately (EOF),
                    // simulating a pipewire-pulse / pulseaudio daemon restart.
                    Command::new("sh")
                        .args(["-c", r#"printf '%s\n' "Event 'change' on sink #1""#])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                },
                || {
                    sy.fetch_add(1, Ordering::SeqCst);
                },
                Duration::from_millis(10),
            );
        });

        handle.join().expect("subscribe loop thread panicked");
        assert!(
            spawn_count.load(Ordering::SeqCst) >= 3,
            "HostVolumeMonitor must reconnect pactl subscribe after EOF (got {} spawns)",
            spawn_count.load(Ordering::SeqCst)
        );
        // Initial sync + at least one event/reconnect sync per spawn.
        assert!(
            sync_count.load(Ordering::SeqCst) >= 4,
            "Expected volume syncs across reconnects (got {})",
            sync_count.load(Ordering::SeqCst)
        );
    }
    #[test]
    fn test_parse_and_validate_mac_normalization_and_rejections() {
        // Valid colon and hyphen formats normalize to uppercase colon-separated.
        assert_eq!(
            parse_and_validate_mac("aa-bb-cc-dd-ee-ff"),
            Some("AA:BB:CC:DD:EE:FF".to_string())
        );
        assert_eq!(
            parse_and_validate_mac("  02:1a:2b:3c:4d:5e\n"),
            Some("02:1A:2B:3C:4D:5E".to_string())
        );
        assert_eq!(
            parse_and_validate_mac("FC:34:97:10:20:30"),
            Some("FC:34:97:10:20:30".to_string())
        );

        // Reject all-zeros, broadcast, and multicast (LSB of first octet = 1).
        assert_eq!(parse_and_validate_mac("00:00:00:00:00:00"), None);
        assert_eq!(parse_and_validate_mac("00-00-00-00-00-00"), None);
        assert_eq!(parse_and_validate_mac("ff:ff:ff:ff:ff:ff"), None);
        assert_eq!(parse_and_validate_mac("FF-FF-FF-FF-FF-FF"), None);
        assert_eq!(parse_and_validate_mac("01:00:5e:00:00:01"), None);
        assert_eq!(parse_and_validate_mac("33:33:00:00:00:01"), None);

        // Reject short, long, mixed-separator, and non-hex strings.
        assert_eq!(parse_and_validate_mac(""), None);
        assert_eq!(parse_and_validate_mac("AA:BB:CC:DD:EE"), None);
        assert_eq!(parse_and_validate_mac("AA:BB:CC:DD:EE:FF:00"), None);
        assert_eq!(parse_and_validate_mac("AA:BB-CC:DD:EE:FF"), None);
        assert_eq!(parse_and_validate_mac("AABBCCDDEEFF"), None);
        assert_eq!(parse_and_validate_mac("AA:B:CC:DD:EE:FF"), None);
        assert_eq!(parse_and_validate_mac("GG:BB:CC:DD:EE:FF"), None);
    }

    #[test]
    fn test_parse_windows_getmac_csv_skips_disconnected_and_na() {
        let sample = concat!(
            "\"00-00-00-00-00-00\",\"N/A\"\r\n",
            "\"10-20-30-40-50-60\",\"Media disconnected\"\r\n",
            "\"N/A\",\"Hardware not present\"\r\n",
            "\"d4-5d-64-aa-bb-cc\",\"\\Device\\Tcpip_{12345678-1234-1234-1234-1234567890AB}\"\r\n",
        );
        assert_eq!(
            parse_windows_getmac_csv(sample),
            Some("D4:5D:64:AA:BB:CC".to_string())
        );

        let none_connected = "\"10-20-30-40-50-60\",\"Media disconnected\"\r\n";
        assert_eq!(parse_windows_getmac_csv(none_connected), None);
    }

    #[test]
    fn test_beacon_mac_advertisement_is_backward_compatible() {
        let payload = beacon_payload_with_mac(
            "Studio-PC",
            65530,
            true,
            Some("d4-5d-64-11-22-33"),
        );
        assert_eq!(
            payload,
            "ASULTRA_BEACON|Studio-PC|65530|1|mac=D4:5D:64:11:22:33"
        );
        let rest = payload.strip_prefix(BEACON_PREFIX).unwrap();

        // v1.1.x legacy 3-field parser ignores the trailing |mac=... field cleanly.
        assert_eq!(parse_beacon_fields(rest), Some(("Studio-PC", 65530, true)));

        // v1.2 parser extracts both legacy fields and normalized MAC.
        assert_eq!(
            parse_beacon_fields_with_mac(rest),
            Some((
                "Studio-PC",
                65530,
                true,
                Some("D4:5D:64:11:22:33".to_string())
            ))
        );

        // Invalid or all-zero MACs are omitted rather than polluting the beacon.
        let omitted = beacon_payload_with_mac("Open-PC", 65530, false, Some("00:00:00:00:00:00"));
        assert_eq!(omitted, "ASULTRA_BEACON|Open-PC|65530|0");
        assert_eq!(
            parse_beacon_fields_with_mac(omitted.strip_prefix(BEACON_PREFIX).unwrap()),
            Some(("Open-PC", 65530, false, None))
        );
    }

    #[test]
    fn test_should_mirror_windows_volume_truth_table() {
        assert!(!should_mirror_windows_volume(false, false));
        assert!(!should_mirror_windows_volume(false, true));
        assert!(!should_mirror_windows_volume(true, false));
        assert!(should_mirror_windows_volume(true, true));
    }

    #[test]
    fn test_windows_volume_mirror_step_gates_and_restores_unity_on_disable() {
        let telemetry = HostTelemetry::new();
        assert!(!telemetry.is_volume_mirror_enabled());
        assert!(!telemetry.is_virtual_speaker_active());
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);

        let mut was_mirroring = false;
        let mut last_os_volume = None;
        let mut polls = 0usize;

        // Default off: never polls OS volume and keeps unity.
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(25)
        });
        assert_eq!(polls, 0);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);

        // Opted in, but Virtual Speaker inactive: still must not poll or attenuate.
        telemetry.set_volume_mirror_enabled(true);
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(25)
        });
        assert_eq!(polls, 0);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);

        // Opted in AND Virtual Speaker active: mirrors OS volume (including mute = 0).
        telemetry.set_virtual_speaker_active(true);
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(35)
        });
        assert_eq!(polls, 1);
        assert!(was_mirroring);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), 35);

        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(0)
        });
        assert_eq!(polls, 2);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), 0);

        // Disabling volume mirror via setter immediately restores unity (100 / 0 dB).
        telemetry.set_volume_mirror_enabled(false);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);

        // Monitor step clears internal mirroring state cleanly.
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(10)
        });
        assert_eq!(polls, 2);
        assert!(!was_mirroring);
        assert_eq!(last_os_volume, None);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);

        // Re-enable mirroring, attenuate via OS, then toggle raw atomic off without
        // going through setter: monitor step itself must still restore unity.
        telemetry.set_volume_mirror_enabled(true);
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(42)
        });
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), 42);
        telemetry.volume_mirror_enabled.store(false, Ordering::Release);
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            polls += 1;
            Some(42)
        });
        assert!(!was_mirroring);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);

        // Deactivating Virtual Speaker while opted-in also restores unity immediately.
        telemetry.set_volume_mirror_enabled(true);
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            Some(15)
        });
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), 15);
        telemetry.set_virtual_speaker_active(false);
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), UNITY_HOST_VOLUME);
    }

    #[test]
    fn test_host_telemetry_mac_address_accessor_validates_and_normalizes() {
        let telemetry = HostTelemetry::new();
        assert_eq!(telemetry.host_mac_address(), None);

        telemetry.set_host_mac_address(Some("aa-bb-cc-11-22-33"));
        assert_eq!(
            telemetry.host_mac_address(),
            Some("AA:BB:CC:11:22:33".to_string())
        );

        telemetry.set_host_mac_address(Some("ff:ff:ff:ff:ff:ff"));
        assert_eq!(telemetry.host_mac_address(), None);
    }

    #[test]
    fn test_beacon_now_playing_metadata_is_backward_compatible() {
        let meta = NowPlayingMetadata::sanitized(
            "Instant Crush | Live\n",
            "Daft Punk",
            true,
        );
        let payload = beacon_payload_with_metadata(
            "Studio-PC",
            65530,
            true,
            Some("d4-5d-64-11-22-33"),
            Some(&meta),
        );
        // Plaintext Now-Playing metadata must never be broadcast in LAN beacons.
        assert_eq!(
            payload,
            "ASULTRA_BEACON|Studio-PC|65530|1|mac=D4:5D:64:11:22:33"
        );
        assert!(!payload.contains("np_title="));
        assert!(!payload.contains("np_artist="));
        assert!(!payload.contains("np_state="));
        let rest = payload.strip_prefix(BEACON_PREFIX).unwrap();

        assert_eq!(parse_beacon_fields(rest), Some(("Studio-PC", 65530, true)));
        assert_eq!(
            parse_beacon_fields_with_mac(rest),
            Some((
                "Studio-PC",
                65530,
                true,
                Some("D4:5D:64:11:22:33".to_string())
            ))
        );
        assert_eq!(
            parse_beacon_fields_with_metadata(rest),
            Some((
                "Studio-PC",
                65530,
                true,
                Some("D4:5D:64:11:22:33".to_string()),
                None,
            ))
        );

        // When metadata is absent or blank, payload is byte-identical to legacy format.
        let without_np = beacon_payload_with_metadata("Open-PC", 65530, false, None, None);
        assert_eq!(without_np, "ASULTRA_BEACON|Open-PC|65530|0");
    }

    #[test]
    fn test_host_telemetry_now_playing_sanitizes_and_clears() {
        let telemetry = HostTelemetry::new();
        assert_eq!(telemetry.now_playing(), None);

        telemetry.set_now_playing(Some(NowPlayingMetadata {
            title: "Song | Name\r\n".to_string(),
            artist: "Artist\x00".to_string(),
            is_playing: true,
        }));
        assert_eq!(
            telemetry.now_playing(),
            Some(NowPlayingMetadata {
                title: "Song  Name".to_string(),
                artist: "Artist".to_string(),
                is_playing: true,
            })
        );

        // Empty/control-only metadata clears the slot to None.
        telemetry.set_now_playing(Some(NowPlayingMetadata {
            title: "|||".to_string(),
            artist: "\n\r".to_string(),
            is_playing: false,
        }));
        assert_eq!(telemetry.now_playing(), None);
    }

    #[test]
    fn test_bh_he_01_beacon_payload_capped_to_255_utf8_bytes_for_v111_compat() {
        // Pure-ASCII max-length title + artist + MAC must stay <= 255 bytes.
        let ascii_meta = NowPlayingMetadata::sanitized(&"A".repeat(80), &"B".repeat(80), true);
        let ascii_payload = beacon_payload_with_metadata(
            "Studio-Workstation-Main",
            65530,
            true,
            Some("AA:BB:CC:11:22:33"),
            Some(&ascii_meta),
        );
        assert!(
            ascii_payload.len() <= 255,
            "ASCII beacon exceeded 255 bytes: {} bytes",
            ascii_payload.len()
        );
        let mut v111_buf = [0u8; 256];
        v111_buf[..ascii_payload.len()].copy_from_slice(ascii_payload.as_bytes());
        let decoded = std::str::from_utf8(&v111_buf[..ascii_payload.len()]).unwrap();
        let rest = decoded.strip_prefix(BEACON_PREFIX).unwrap();
        assert_eq!(parse_beacon_fields(rest), Some(("Studio-Workstation-Main", 65530, true)));
        let (_, _, _, mac, np) = parse_beacon_fields_with_metadata(rest).unwrap();
        assert_eq!(mac, Some("AA:BB:CC:11:22:33".to_string()));
        assert_eq!(np, None);

        // Multi-byte UTF-8 (CJK + 4-byte emoji) must stay <= 255 bytes on clean char boundaries.
        let cjk_title = "夜に駆ける東京サウンドテスト🎵🎧".repeat(5);
        let cjk_artist = "アーティスト名🚀✨音楽テスト".repeat(5);
        let utf8_meta = NowPlayingMetadata::sanitized(&cjk_title, &cjk_artist, true);
        let utf8_payload = beacon_payload_with_metadata(
            "Studio-PC",
            65530,
            true,
            Some("D4:5D:64:AA:BB:CC"),
            Some(&utf8_meta),
        );
        assert!(
            utf8_payload.len() <= 255,
            "UTF-8 beacon exceeded 255 bytes: {} bytes",
            utf8_payload.len()
        );
        v111_buf[..utf8_payload.len()].copy_from_slice(utf8_payload.as_bytes());
        let decoded_utf8 = std::str::from_utf8(&v111_buf[..utf8_payload.len()]).unwrap();
        let rest_utf8 = decoded_utf8.strip_prefix(BEACON_PREFIX).unwrap();
        assert_eq!(parse_beacon_fields(rest_utf8), Some(("Studio-PC", 65530, true)));
        let (_, _, _, mac_utf8, np_utf8) = parse_beacon_fields_with_metadata(rest_utf8).unwrap();
        assert_eq!(mac_utf8, Some("D4:5D:64:AA:BB:CC".to_string()));
        assert_eq!(np_utf8, None);

        // When host_label + MAC leaves insufficient room for np_*, np_* must be omitted cleanly.
        let huge_label = "H".repeat(220);
        let tight_payload = beacon_payload_with_metadata(
            &huge_label,
            65530,
            true,
            Some("D4:5D:64:AA:BB:CC"),
            Some(&ascii_meta),
        );
        assert!(
            tight_payload.len() <= 255,
            "Tight beacon exceeded 255 bytes: {} bytes",
            tight_payload.len()
        );
        assert!(
            !tight_payload.contains("|np_state="),
            "Should omit np_* cleanly when base + MAC leaves insufficient room"
        );
    }

    #[test]
    fn test_bh_he_06_beacon_payload_sanitizes_host_label_delimiters_and_controls() {
        let payload = beacon_payload_with_metadata(
            "  Studio | Main\r\n\0  ",
            41234,
            true,
            Some("AA:BB:CC:11:22:33"),
            None,
        );
        let rest = payload.strip_prefix(BEACON_PREFIX).unwrap();
        let (host, port, encrypted, mac, np) = parse_beacon_fields_with_metadata(rest).unwrap();
        assert_eq!(host, "Studio  Main");
        assert_eq!(port, 41234);
        assert!(encrypted);
        assert_eq!(mac, Some("AA:BB:CC:11:22:33".to_string()));
        assert_eq!(np, None);

        // Delimiter/control-only label falls back to AudioShare-Host.
        let fallback = beacon_payload("|||\r\n\0", 65530, false);
        let (fb_host, fb_port, fb_enc) =
            parse_beacon_fields(fallback.strip_prefix(BEACON_PREFIX).unwrap()).unwrap();
        assert_eq!(fb_host, "AudioShare-Host");
        assert_eq!(fb_port, 65530);
        assert!(!fb_enc);
    }

    #[test]
    fn test_bh_he_04_parse_windows_getmac_csv_skips_non_english_disconnected_locales() {
        let localized = concat!(
            "\"Physical Address\",\"Transport Name\"\r\n",
            "\"10-20-30-40-50-60\",\"Medien getrennt\"\r\n",
            "\"12-22-32-42-52-62\",\"Média déconnecté\"\r\n",
            "\"14-24-34-44-54-64\",\"Medios desconectados\"\r\n",
            "\"16-26-36-46-56-66\",\"メディアは切断されています\"\r\n",
            "\"d4-5d-64-aa-bb-cc\",\"\\Device\\Tcpip_{12345678-1234-1234-1234-1234567890AB}\"\r\n",
        );
        assert_eq!(
            parse_windows_getmac_csv(localized),
            Some("D4:5D:64:AA:BB:CC".to_string())
        );

        let all_disconnected = concat!(
            "\"10-20-30-40-50-60\",\"Medien getrennt\"\r\n",
            "\"12-22-32-42-52-62\",\"Média déconnecté\"\r\n",
        );
        assert_eq!(parse_windows_getmac_csv(all_disconnected), None);
    }

    #[test]
    fn test_stab1_parse_windows_getmac_verbose_csv_excludes_virtual_vpn_usb_and_prefers_physical() {
        let sample = concat!(
            "\"vEthernet (WSL)\",\"Hyper-V Virtual Ethernet Adapter\",\"00-15-5D-11-22-33\",\"\\Device\\Tcpip_{11111111-1111-1111-1111-111111111111}\"\r\n",
            "\"VMware Network Adapter VMnet8\",\"VMware Virtual Ethernet Adapter\",\"00-50-56-AA-BB-CC\",\"\\Device\\Tcpip_{22222222-2222-2222-2222-222222222222}\"\r\n",
            "\"VirtualBox Host-Only Network\",\"VirtualBox Host-Only Ethernet Adapter\",\"0A-00-27-11-22-33\",\"\\Device\\Tcpip_{33333333-3333-3333-3333-333333333333}\"\r\n",
            "\"Tailscale\",\"WireGuard Tunnel\",\"02-00-4C-4F-4F-50\",\"\\Device\\Tcpip_{44444444-4444-4444-4444-444444444444}\"\r\n",
            "\"OpenVPN\",\"TAP-Windows Adapter V9\",\"00-FF-12-34-56-78\",\"\\Device\\Tcpip_{55555555-5555-5555-5555-555555555555}\"\r\n",
            "\"ZeroTier One\",\"ZeroTier Virtual Port\",\"12-34-56-78-9A-BC\",\"\\Device\\Tcpip_{66666666-6666-6666-6666-666666666666}\"\r\n",
            "\"Bluetooth Network Connection\",\"Bluetooth Device (Personal Area Network)\",\"B0-12-34-56-78-90\",\"\\Device\\Tcpip_{77777777-7777-7777-7777-777777777777}\"\r\n",
            "\"Ethernet 2\",\"Remote NDIS based Internet Sharing Device\",\"A2-BB-CC-DD-EE-FF\",\"\\Device\\Tcpip_{88888888-8888-8888-8888-888888888888}\"\r\n",
            "\"Loopback\",\"Microsoft KM-TEST Loopback Adapter\",\"02-00-4C-4F-4F-51\",\"\\Device\\Tcpip_{99999999-9999-9999-9999-999999999999}\"\r\n",
            "\"WAN\",\"WAN Miniport (IP)\",\"02-11-22-33-44-55\",\"\\Device\\Tcpip_{AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA}\"\r\n",
            "\"Ethernet\",\"Intel(R) Ethernet Connection (7) I219-V\",\"10-20-30-40-50-60\",\"Medien getrennt\"\r\n",
            "\"Wi-Fi\",\"Intel(R) Wi-Fi 6 AX201 160MHz, #2\",\"d4-5d-64-aa-bb-cc\",\"\\Device\\Tcpip_{BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB}\"\r\n",
        );
        assert_eq!(
            parse_windows_getmac_verbose_csv(sample),
            Some("D4:5D:64:AA:BB:CC".to_string())
        );

        // When only virtual/VPN/USB adapters are connected, return None.
        let only_virtual = concat!(
            "\"vEthernet (Default Switch)\",\"Hyper-V Virtual Ethernet Adapter\",\"00-15-5D-11-22-33\",\"\\Device\\Tcpip_{11111111-1111-1111-1111-111111111111}\"\r\n",
            "\"USB Tethering\",\"Remote NDIS Compatible Device\",\"A2-BB-CC-DD-EE-FF\",\"\\Device\\Tcpip_{22222222-2222-2222-2222-222222222222}\"\r\n",
            "\"Ethernet\",\"Realtek PCIe GbE Family Controller\",\"10-20-30-40-50-60\",\"Media disconnected\"\r\n",
        );
        assert_eq!(parse_windows_getmac_verbose_csv(only_virtual), None);

        // Prefers physical Ethernet/Wi-Fi over an unnamed non-excluded physical adapter.
        let prefer_lan = concat!(
            "\"Custom Link\",\"Generic NIC Adapter\",\"10-11-12-13-14-15\",\"\\Device\\Tcpip_{11111111-1111-1111-1111-111111111111}\"\r\n",
            "\"Ethernet\",\"Realtek PCIe GbE Family Controller\",\"A4-B1-C2-D3-E4-F5\",\"\\Device\\Tcpip_{22222222-2222-2222-2222-222222222222}\"\r\n",
        );
        assert_eq!(
            parse_windows_getmac_verbose_csv(prefer_lan),
            Some("A4:B1:C2:D3:E4:F5".to_string())
        );
    }

    #[test]
    fn test_bh_he_05_windows_volume_mirror_step_rechecks_after_read_os_volume_toctou() {
        let telemetry = HostTelemetry::new();
        telemetry.set_virtual_speaker_active(true);
        telemetry.set_volume_mirror_enabled(true);

        let mut was_mirroring = false;
        let mut last_os_volume = None;

        // Simulate user disabling volume mirroring while read_os_volume() is in flight.
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            telemetry.set_volume_mirror_enabled(false);
            Some(0)
        });
        assert_eq!(
            telemetry.host_volume.load(Ordering::Relaxed),
            UNITY_HOST_VOLUME,
            "Stale OS volume must not clobber restored unity volume after mirroring disable"
        );
        assert!(!was_mirroring);
        assert_eq!(last_os_volume, None);

        // Simulate Virtual Speaker deactivating while read_os_volume() is in flight.
        telemetry.set_volume_mirror_enabled(true);
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            telemetry.set_virtual_speaker_active(false);
            Some(12)
        });
        assert_eq!(
            telemetry.host_volume.load(Ordering::Relaxed),
            UNITY_HOST_VOLUME,
            "Stale OS volume must not clobber restored unity volume after Virtual Speaker disable"
        );
        assert!(!was_mirroring);
        assert_eq!(last_os_volume, None);
    }

    #[test]
    fn test_bh_he_07_effective_beacon_mac_tracks_live_telemetry_updates() {
        let telemetry = HostTelemetry::new();
        let fallback = Some("AA:BB:CC:00:00:01");

        // Before telemetry has a MAC, falls back to startup-detected MAC.
        assert_eq!(
            effective_beacon_mac(Some(&telemetry), fallback),
            Some("AA:BB:CC:00:00:01".to_string())
        );

        // Runtime update via HostTelemetry::set_host_mac_address takes effect immediately.
        telemetry.set_host_mac_address(Some("d4-5d-64-11-22-33"));
        assert_eq!(
            effective_beacon_mac(Some(&telemetry), fallback),
            Some("D4:5D:64:11:22:33".to_string())
        );

        // Subsequent update replaces the previous MAC on the next tick.
        telemetry.set_host_mac_address(Some("10:20:30:40:50:60"));
        assert_eq!(
            effective_beacon_mac(Some(&telemetry), fallback),
            Some("10:20:30:40:50:60".to_string())
        );

        // Clearing telemetry MAC falls back cleanly to the startup-detected MAC.
        telemetry.set_host_mac_address(None);
        assert_eq!(
            effective_beacon_mac(Some(&telemetry), fallback),
            Some("AA:BB:CC:00:00:01".to_string())
        );
    }

    #[test]
    fn test_bh_he_02_beacon_now_playing_refresh_cadence_and_non_clobber() {
        let telemetry = HostTelemetry::new();
        let mut last_poll: Option<Instant> = None;
        let mut last_polled_np: Option<NowPlayingMetadata> = None;
        let t0 = Instant::now();

        // Manually populated metadata must not be wiped when OS poller returns None.
        let manual = NowPlayingMetadata::sanitized("Manual Track", "Manual Artist", true);
        telemetry.set_now_playing(Some(manual.clone()));
        let mut poll_calls = 0usize;
        refresh_beacon_now_playing_if_due(&telemetry, &mut last_poll, &mut last_polled_np, t0, || {
            poll_calls += 1;
            None
        });
        assert_eq!(poll_calls, 1);
        assert_eq!(telemetry.now_playing(), Some(manual));

        // Within BEACON_NOW_PLAYING_REFRESH (< 2s), poller must not be invoked again.
        refresh_beacon_now_playing_if_due(
            &telemetry,
            &mut last_poll,
            &mut last_polled_np,
            t0 + Duration::from_secs(1),
            || {
                poll_calls += 1;
                Some(NowPlayingMetadata::sanitized("Ignored", "Early", true))
            },
        );
        assert_eq!(poll_calls, 1);

        // After >= 2s, live MPRIS2 metadata populates telemetry.
        let track_a = NowPlayingMetadata::sanitized("Instant Crush", "Daft Punk", true);
        refresh_beacon_now_playing_if_due(
            &telemetry,
            &mut last_poll,
            &mut last_polled_np,
            t0 + BEACON_NOW_PLAYING_REFRESH,
            || {
                poll_calls += 1;
                Some(track_a.clone())
            },
        );
        assert_eq!(poll_calls, 2);
        assert_eq!(telemetry.now_playing(), Some(track_a));

        // When playback stops (Some -> None), telemetry is cleared cleanly.
        refresh_beacon_now_playing_if_due(
            &telemetry,
            &mut last_poll,
            &mut last_polled_np,
            t0 + BEACON_NOW_PLAYING_REFRESH * 2,
            || {
                poll_calls += 1;
                None
            },
        );
        assert_eq!(poll_calls, 3);
        assert_eq!(telemetry.now_playing(), None);
    }

    #[test]
    fn test_p8_sec01_powershell_single_quote_escapes_unicode_quotes() {
        let input = "a'b\u{2018}c\u{2019}d\u{201A}e\u{201B}f";
        let escaped = escape_powershell_single_quoted(input);
        assert_eq!(
            escaped,
            "a''b\u{2018}\u{2018}c\u{2019}\u{2019}d\u{201A}\u{201A}e\u{201B}\u{201B}f"
        );
        let script = build_windows_softap_script("Net\u{2019};calc", "Pass\u{2018}1234", 999);
        assert!(script.contains("$legacy.Ssid = 'Net\u{2019}\u{2019};calc';"));
        assert!(script.contains("$cred.Password = 'Pass\u{2018}\u{2018}1234';"));
    }

    #[test]
    fn test_p8_sec02_discovery_scanner_sanitizes_rx_beacon_hostname() {
        let raw_hostname = "Evil\r\nHost\x1b[31m\0Name";
        let sanitized = sanitize_beacon_host_label(raw_hostname);
        assert!(!sanitized.chars().any(|c| c.is_control()));
        assert!(!sanitized.contains('\r'));
        assert!(!sanitized.contains('\n'));
        assert!(!sanitized.contains('\0'));
        assert_eq!(sanitized, "EvilHost[31mName");

        // Verify parse_beacon_fields_with_metadata + RX ingest sanitization end-to-end.
        let crafted = "Bad\r\n\x07Host|48200|1";
        let (parsed_host, port, encrypted, _mac, _np) =
            parse_beacon_fields_with_metadata(crafted).expect("crafted beacon should parse");
        assert_eq!(port, 48200);
        assert!(encrypted);
        let stored_hostname = sanitize_beacon_host_label(parsed_host);
        assert_eq!(stored_hostname, "BadHost");
    }

    #[test]
    fn test_p8_sec03_adb_tcp_idle_reader_times_out_and_releases_slot() {
        struct AlwaysWouldBlock;
        impl Read for AlwaysWouldBlock {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_millis(5));
                Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "idle",
                ))
            }
        }

        let active = Arc::new(AtomicUsize::new(1));
        let slot = AdbSessionSlot(Arc::clone(&active));
        assert_eq!(active.load(Ordering::Acquire), 1);

        let alive = AtomicBool::new(true);
        let running = AtomicBool::new(true);
        let mut reader = AlwaysWouldBlock;
        let started = Instant::now();
        let err = read_frame_len_interruptible_with_idle(
            &mut reader,
            &alive,
            &running,
            Duration::from_millis(60),
        )
        .expect_err("idle reader with filled == 0 must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "idle timeout should fire promptly"
        );

        drop(slot);
        assert_eq!(
            active.load(Ordering::Acquire),
            0,
            "AdbSessionSlot must be released after idle timeout"
        );
    }

    #[test]
    fn test_bh2_escape_xdg_desktop_exec_arg() {
        assert_eq!(
            escape_xdg_desktop_exec_arg("/usr/bin/audioshare-ultra"),
            "/usr/bin/audioshare-ultra"
        );
        assert_eq!(
            escape_xdg_desktop_exec_arg("/home/user/My Apps/AudioShare Ultra"),
            "/home/user/My Apps/AudioShare Ultra"
        );
        assert_eq!(
            escape_xdg_desktop_exec_arg("/opt/app%f/100%/bin%U"),
            "/opt/app%%f/100%%/bin%%U"
        );
        assert_eq!(
            escape_xdg_desktop_exec_arg(r#"/opt/"quoted"\path"#),
            r#"/opt/\\"quoted\\"\\\\path"#
        );
        assert_eq!(
            escape_xdg_desktop_exec_arg("/opt/$HOME/`id`/app"),
            r"/opt/\\$HOME/\\`id\\`/app"
        );
        assert_eq!(
            escape_xdg_desktop_exec_arg("/opt/app\nExec=evil\r\n\0"),
            "/opt/appExec=evil"
        );
        assert_eq!(
            escape_xdg_desktop_exec_arg("/opt/\"$a`b\"\\c%d\r\n"),
            r#"/opt/\\"\\$a\\`b\\"\\\\c%%d"#
        );

        // XDG Desktop Entry Spec 1.5 two-pass unescape oracle.
        fn xdg_two_pass_unescape_quoted_arg(raw: &str) -> String {
            // Pass 1: desktop entry `string` value unescaping (g_key_file_get_string rules).
            let mut pass1 = String::with_capacity(raw.len());
            let mut chars = raw.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next().expect("dangling backslash in pass 1") {
                        's' => pass1.push(' '),
                        'n' => pass1.push('\n'),
                        't' => pass1.push('\t'),
                        'r' => pass1.push('\r'),
                        '\\' => pass1.push('\\'),
                        other => panic!("invalid Desktop Entry string escape \\{other}"),
                    }
                } else {
                    pass1.push(ch);
                }
            }
            // Pass 2: Exec= double-quoted argument unescaping + field code `%%` -> `%`.
            let mut pass2 = String::with_capacity(pass1.len());
            let mut chars = pass1.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next().expect("dangling backslash in pass 2") {
                        '\\' => pass2.push('\\'),
                        '"' => pass2.push('"'),
                        '`' => pass2.push('`'),
                        '$' => pass2.push('$'),
                        other => panic!("invalid Exec= quoted-arg escape \\{other}"),
                    }
                } else if ch == '%' {
                    match chars.next().expect("dangling percent in pass 2") {
                        '%' => pass2.push('%'),
                        other => panic!("unexpanded Exec= field code %{other}"),
                    }
                } else {
                    assert_ne!(ch, '"', "unescaped quote terminates Exec= argument");
                    assert_ne!(ch, '`', "unescaped backtick in Exec= argument");
                    assert_ne!(ch, '$', "unescaped dollar sign in Exec= argument");
                    pass2.push(ch);
                }
            }
            pass2
        }

        for sample in [
            "/usr/bin/audioshare-ultra",
            "/home/user/My Apps/AudioShare Ultra",
            "/opt/app%f/100%/bin%U",
            r#"/opt/"quoted"\path"#,
            "/opt/$HOME/`id`/app",
            "/opt/\"$a`b\"\\c%d\r\n",
        ] {
            let escaped = escape_xdg_desktop_exec_arg(sample);
            let expected: String = sample
                .chars()
                .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
                .collect();
            assert_eq!(xdg_two_pass_unescape_quoted_arg(&escaped), expected);
        }
    }

    #[test]
    fn test_windows_volume_mirror_rapid_toggle_resyncs_os_volume() {
        let telemetry = HostTelemetry::new();
        telemetry.set_volume_mirror_enabled(true);
        telemetry.set_virtual_speaker_active(true);
        let mut was_mirroring = false;
        let mut last_os_volume = None;

        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            Some(35)
        });
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), 35);

        // Rapid disable + re-enable within the 500 ms sleep resets host_volume to unity.
        telemetry.set_volume_mirror_enabled(false);
        assert_eq!(
            telemetry.host_volume.load(Ordering::Relaxed),
            UNITY_HOST_VOLUME
        );
        telemetry.set_volume_mirror_enabled(true);

        // Next poll sees the same OS volume (35) and must re-apply it instead of staying stuck at 100.
        apply_windows_volume_mirror_step(&telemetry, &mut was_mirroring, &mut last_os_volume, || {
            Some(35)
        });
        assert_eq!(telemetry.host_volume.load(Ordering::Relaxed), 35);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_firewall_exit_status_distinguishes_no_firewall_from_cancel_or_failure() {
        let (_, ok_zero) = classify_linux_firewall_exit_status(Some(0));
        assert!(ok_zero);

        let (_, ok_no_fw) = classify_linux_firewall_exit_status(Some(LINUX_NO_ACTIVE_FIREWALL_EXIT_CODE));
        assert!(ok_no_fw);

        let (msg_cancel, ok_cancel) = classify_linux_firewall_exit_status(Some(126));
        assert!(!ok_cancel);
        assert!(msg_cancel.contains("cancelled"));

        let (_, ok_missing) = classify_linux_firewall_exit_status(Some(127));
        assert!(!ok_missing);

        let (_, ok_err) = classify_linux_firewall_exit_status(Some(1));
        assert!(!ok_err);

        let (_, ok_sig) = classify_linux_firewall_exit_status(None);
        assert!(!ok_sig);
    }

    #[test]
    fn linux_firewall_open_cmd_forces_c_locale_for_ufw_status() {
        let cmd = build_linux_firewall_open_cmd();
        assert!(
            cmd.contains("LC_ALL=C LANG=C ufw status | grep -qi 'Status: active'"),
            "ufw status check must force LC_ALL=C LANG=C inside sh -c because pkexec strips env: {cmd}"
        );
    }
}
