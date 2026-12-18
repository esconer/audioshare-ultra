use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use audioshare_host_engine::discovery_and_os::DiscoveryScanner;
use audioshare_host_engine::list_valid_host_interfaces;

use crate::party_tx::LocalIpSnapshotCache;

pub(crate) static GLOBAL_SCANNER: OnceLock<DiscoveryScanner> = OnceLock::new();

pub fn get_or_start_scanner() -> &'static DiscoveryScanner {
    GLOBAL_SCANNER.get_or_init(DiscoveryScanner::start)
}

pub(crate) fn set_scanner_paused_in(slot: &OnceLock<DiscoveryScanner>, paused: bool) {
    if paused {
        if let Some(scanner) = slot.get() {
            scanner.set_paused(true);
        }
    } else {
        slot.get_or_init(DiscoveryScanner::start).set_paused(false);
    }
}

pub fn android_set_scanner_paused(paused: bool) {
    set_scanner_paused_in(&GLOBAL_SCANNER, paused);
}

pub(crate) const DISCOVERY_LOCAL_IP_TTL: Duration = Duration::from_secs(10);

pub(crate) struct DiscoveryLocalIpCache {
    pub(crate) cache: LocalIpSnapshotCache,
    pub(crate) last_refresh: std::sync::Mutex<Option<Instant>>,
}

impl DiscoveryLocalIpCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: LocalIpSnapshotCache::new(Vec::new()),
            last_refresh: std::sync::Mutex::new(None),
        }
    }

    pub(crate) fn snapshot_with_ttl(&self, ttl: Duration) -> Arc<Vec<IpAddr>> {
        let now = Instant::now();
        let needs_refresh = {
            let guard = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .map(|prev| now.duration_since(prev) >= ttl)
                .unwrap_or(true)
        };
        if needs_refresh {
            let ips: Vec<IpAddr> = list_valid_host_interfaces()
                .into_iter()
                .map(|iface| iface.ip)
                .collect();
            self.cache.publish(ips);
            let mut guard = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(now);
        }
        self.cache.current_snapshot().0
    }
}

pub(crate) static DISCOVERY_LOCAL_IP_CACHE: OnceLock<DiscoveryLocalIpCache> = OnceLock::new();

pub(crate) fn format_discovered_hosts_csv(
    hosts: &[audioshare_host_engine::discovery_and_os::DiscoveredHost],
    local_ips: &[IpAddr],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(hosts.len().saturating_mul(48));
    for h in hosts {
        // Party hosts beacon their own label. Showing it in the listener list
        // would let the phone connect to itself and feed its own speaker
        // output back into the capture path.
        if local_ips.contains(&h.addr.ip()) {
            continue;
        }
        let safe_hostname = sanitize_pipe_field(&h.hostname);
        let mode = if h.is_usb { "USB" } else { "WiFi" };
        let enc = u8::from(h.encrypted);
        let _ = writeln!(&mut out, "{}|{}|{}|{}", safe_hostname, h.addr, mode, enc);
    }
    out
}

/// Returns newline-delimited list of auto-discovered hosts: "Hostname|IP:Port|USB_or_WiFi"
pub fn android_get_discovered_hosts_csv() -> String {
    let Some(scanner) = GLOBAL_SCANNER.get() else {
        return String::new();
    };
    let hosts = scanner.discovered_hosts();
    if hosts.is_empty() {
        return String::new();
    }
    let local_ips = DISCOVERY_LOCAL_IP_CACHE
        .get_or_init(DiscoveryLocalIpCache::new)
        .snapshot_with_ttl(DISCOVERY_LOCAL_IP_TTL);
    format_discovered_hosts_csv(&hosts, &local_ips)
}

pub(crate) fn sanitize_pipe_field(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '|')
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn format_discovered_host_metadata(
    mac: Option<&str>,
    now_playing: Option<&audioshare_host_engine::media_metadata::NowPlayingMetadata>,
) -> String {
    let clean_mac = mac.map(sanitize_pipe_field).unwrap_or_default();
    if clean_mac.is_empty() && now_playing.is_none() {
        return String::new();
    }
    let (state, title, artist) = match now_playing {
        Some(np) => (
            if np.is_playing { "1" } else { "0" },
            sanitize_pipe_field(&np.title),
            sanitize_pipe_field(&np.artist),
        ),
        None => ("", String::new(), String::new()),
    };
    format!("{}|{}|{}|{}", clean_mac, state, title, artist)
}

/// Returns pipe-delimited metadata (`mac|state|title|artist`) for a recently
/// discovered host address, or an empty string when unavailable.
pub fn android_get_discovered_host_metadata(host_addr: &str) -> String {
    let trimmed = host_addr.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some(scanner) = GLOBAL_SCANNER.get() else {
        return String::new();
    };
    let resolved_addr = if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        sock
    } else {
        let bare = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        let Ok(ip) = bare.parse::<IpAddr>() else {
            return String::new();
        };
        scanner
            .discovered_hosts()
            .into_iter()
            .find(|h| h.addr.ip() == ip)
            .map(|h| h.addr)
            .unwrap_or_else(|| SocketAddr::new(ip, 65530))
    };
    let mac = scanner.discovered_host_mac(resolved_addr);
    let now_playing = scanner.discovered_host_now_playing(resolved_addr);
    format_discovered_host_metadata(mac.as_deref(), now_playing.as_ref())
}
