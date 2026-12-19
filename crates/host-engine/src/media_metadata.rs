//! Lightweight host media metadata reader (Linux MPRIS2 / Windows SMTC)
//! for text-only "Now Playing" advertisement over discovery beacons.
//!
//! Intentionally skips album-art transfer to keep LAN beacons small, safe,
//! and 100% backward-compatible with v1.1.x clients.

#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Maximum Unicode scalar values (characters) permitted per metadata field so
/// UDP discovery beacons stay compact and well under a single Ethernet MTU.
pub const MAX_METADATA_FIELD_CHARS: usize = 80;

/// Default short timeout for non-blocking Linux MPRIS2 `playerctl` queries.
#[cfg(target_os = "linux")]
const DEFAULT_MPRIS_QUERY_TIMEOUT: Duration = Duration::from_millis(250);

/// Sanitized text-only "Now Playing" metadata reported by the host OS,
/// optionally carrying a compact 24-bit ambient aura RGB color extracted from
/// album art (zero image transfer over LAN beacons).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlayingMetadata {
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub aura_rgb: Option<[u8; 3]>,
}

/// Extract a deterministic dominant ambient aura RGB color from raw RGBA8888
/// pixels using a saturation-weighted 4-bit/channel quantized histogram.
///
/// Skips transparent (`a < 128`), near-black, and near-white pixels so dark
/// borders and white backgrounds do not wash out the accent color.
pub fn extract_dominant_aura_rgb(rgba: &[u8]) -> Option<[u8; 3]> {
    // 12-bit quantized color key (4 bits per channel) -> (weight, sum_r, sum_g, sum_b).
    let mut bins = [(0u64, 0u64, 0u64, 0u64); 4096];
    let mut found = false;

    for px in rgba.as_chunks::<4>().0 {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        if a < 128 {
            continue;
        }
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        // Skip near-black and near-white pixels.
        if max_c < 28 || min_c > 235 {
            continue;
        }
        let sat = max_c.saturating_sub(min_c) as u64;
        // Weight vibrant colors higher while still allowing muted covers to win
        // if no vivid pixels exist.
        let weight = 1 + (sat * sat) / 16;
        let idx = (((r >> 4) as usize) << 8) | (((g >> 4) as usize) << 4) | ((b >> 4) as usize);
        let entry = &mut bins[idx];
        entry.0 = entry.0.saturating_add(weight);
        entry.1 = entry.1.saturating_add((r as u64) * weight);
        entry.2 = entry.2.saturating_add((g as u64) * weight);
        entry.3 = entry.3.saturating_add((b as u64) * weight);
        found = true;
    }

    if !found {
        return None;
    }

    let best = bins.iter().max_by_key(|e| e.0)?;
    if best.0 == 0 {
        return None;
    }
    Some([
        (best.1 / best.0).min(255) as u8,
        (best.2 / best.0).min(255) as u8,
        (best.3 / best.0).min(255) as u8,
    ])
}

/// Format an RGB triplet as 6 uppercase hex digits (`RRGGBB`).
pub fn format_aura_rgb_hex(rgb: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

/// Parse a 6-character hex RGB string (`RRGGBB`, case-insensitive).
pub fn parse_aura_rgb_hex(hex: &str) -> Option<[u8; 3]> {
    let s = hex.trim();
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

impl NowPlayingMetadata {
    /// Construct a sanitized [`NowPlayingMetadata`] instance where both `title`
    /// and `artist` have control characters and `|` stripped and are bounded
    /// to [`MAX_METADATA_FIELD_CHARS`].
    pub fn sanitized(title: &str, artist: &str, is_playing: bool) -> Self {
        Self {
            title: sanitize_metadata_field(title, MAX_METADATA_FIELD_CHARS),
            artist: sanitize_metadata_field(artist, MAX_METADATA_FIELD_CHARS),
            is_playing,
            aura_rgb: None,
        }
    }

    /// Builder helper to attach an ambient aura RGB color.
    pub fn with_aura_rgb(mut self, aura_rgb: Option<[u8; 3]>) -> Self {
        self.aura_rgb = aura_rgb;
        self
    }

    /// Returns `true` when neither `title` nor `artist` contains displayable text.
    pub fn is_empty(&self) -> bool {
        self.title.is_empty() && self.artist.is_empty()
    }

    /// Encode this metadata into compact `|`-delimited key=value beacon attributes:
    /// `np_state=<0|1>[|np_title=<title>][|np_artist=<artist>][|np_rgb=RRGGBB]`.
    ///
    /// Returns `None` when both `title` and `artist` are empty after sanitization.
    pub fn to_beacon_fields(&self) -> Option<String> {
        let title = sanitize_metadata_field(&self.title, MAX_METADATA_FIELD_CHARS);
        let artist = sanitize_metadata_field(&self.artist, MAX_METADATA_FIELD_CHARS);
        if title.is_empty() && artist.is_empty() {
            return None;
        }
        let mut out = format!("np_state={}", u8::from(self.is_playing));
        if !title.is_empty() {
            out.push_str("|np_title=");
            out.push_str(&title);
        }
        if !artist.is_empty() {
            out.push_str("|np_artist=");
            out.push_str(&artist);
        }
        if let Some(rgb) = self.aura_rgb {
            out.push_str("|np_rgb=");
            out.push_str(&format_aura_rgb_hex(rgb));
        }
        Some(out)
    }

    /// Extract optional `np_state`/`np_title`/`np_artist`/`np_rgb` attributes
    /// from the `|`-delimited body of a discovery beacon.
    pub fn from_beacon_fields(rest: &str) -> Option<Self> {
        let mut raw_title: Option<&str> = None;
        let mut raw_artist: Option<&str> = None;
        let mut aura_rgb: Option<[u8; 3]> = None;
        let mut is_playing = true;
        let mut saw_np_field = false;

        for part in rest.split('|').skip(3) {
            if let Some(v) = part.strip_prefix("np_title=") {
                raw_title = Some(v);
                saw_np_field = true;
            } else if let Some(v) = part.strip_prefix("np_artist=") {
                raw_artist = Some(v);
                saw_np_field = true;
            } else if let Some(v) = part.strip_prefix("np_state=") {
                is_playing = v == "1";
                saw_np_field = true;
            } else if let Some(v) = part.strip_prefix("np_rgb=") {
                aura_rgb = parse_aura_rgb_hex(v);
                saw_np_field = true;
            }
        }

        if !saw_np_field {
            return None;
        }

        let meta = Self::sanitized(
            raw_title.unwrap_or(""),
            raw_artist.unwrap_or(""),
            is_playing,
        )
        .with_aura_rgb(aura_rgb);
        (!meta.is_empty()).then_some(meta)
    }
}

/// Sanitize a single metadata string for safe wire/UI transport:
/// - strips all Unicode control characters (including `\n`, `\r`, `\t`, `\0`)
/// - strips the beacon delimiter `|`
/// - trims leading/trailing whitespace
/// - truncates to at most `max_chars` Unicode scalar values without ever
///   slicing mid-UTF-8 codepoint.
pub fn sanitize_metadata_field(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 || raw.is_empty() {
        return String::new();
    }
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && c != '|')
        .collect();
    cleaned
        .trim()
        .chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Parse one tab-delimited line emitted by:
/// `playerctl metadata --format '{{status}}\t{{title}}\t{{artist}}'`.
///
/// Returns `None` when the player is stopped, the line is empty, or both title
/// and artist are blank after sanitization.
pub fn parse_mpris_tab_line(line: &str) -> Option<NowPlayingMetadata> {
    let trimmed_line = line.trim_end_matches(['\r', '\n']);
    if trimmed_line.is_empty() {
        return None;
    }
    let mut parts = trimmed_line.splitn(3, '\t');
    let status = parts.next()?.trim();
    if status.is_empty() || status.eq_ignore_ascii_case("stopped") {
        return None;
    }
    let is_playing = status.eq_ignore_ascii_case("playing");
    let raw_title: String = parts
        .next()
        .unwrap_or("")
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let raw_artist: String = parts
        .next()
        .unwrap_or("")
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let meta = NowPlayingMetadata::sanitized(&raw_title, &raw_artist, is_playing);
    (!meta.is_empty()).then_some(meta)
}

/// Query Linux MPRIS2 metadata via `playerctl` with a strict bounded timeout.
///
/// Gracefully returns `None` if `playerctl` is not installed, D-Bus has no
/// active media player, or the query exceeds `timeout`. Never panics or hangs.
#[cfg(target_os = "linux")]
pub fn read_linux_mpris_metadata(timeout: Duration) -> Option<NowPlayingMetadata> {
    let mut child = Command::new("playerctl")
        .args(["metadata", "--format", "{{status}}\t{{title}}\t{{artist}}"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    use std::io::Read;
    use std::os::fd::AsRawFd;

    const MAX_MPRIS_STDOUT_BYTES: usize = 16 * 1024;
    let mut stdout = child.stdout.take()?;
    unsafe {
        let fd = stdout.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let mut drain = |stdout: &mut std::process::ChildStdout, buf: &mut Vec<u8>| {
        loop {
            if Instant::now() >= deadline {
                break;
            }
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() < MAX_MPRIS_STDOUT_BYTES {
                        let keep = n.min(MAX_MPRIS_STDOUT_BYTES - buf.len());
                        buf.extend_from_slice(&chunk[..keep]);
                    }
                }
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
    };
    loop {
        drain(&mut stdout, &mut buf);
        match child.try_wait() {
            Ok(Some(status)) => {
                drain(&mut stdout, &mut buf);
                if !status.success() {
                    return None;
                }
                let text = String::from_utf8_lossy(&buf);
                return text.lines().find_map(parse_mpris_tab_line);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Windows SMTC metadata reader placeholder.
///
/// Currently returns `None` unconditionally until native WinRT SMTC bindings
/// are added (avoiding slow shell subprocesses on Windows).
#[cfg(target_os = "windows")]
pub fn read_windows_smtc_metadata() -> Option<NowPlayingMetadata> {
    None
}

/// Read the host OS's current "Now Playing" text metadata without blocking.
///
/// Uses MPRIS2 (`playerctl`) on Linux and the non-blocking SMTC helper on
/// Windows, returning `None` gracefully on unsupported platforms or when no
/// media session is active.
pub fn read_current_now_playing() -> Option<NowPlayingMetadata> {
    #[cfg(target_os = "linux")]
    {
        read_linux_mpris_metadata(DEFAULT_MPRIS_QUERY_TIMEOUT)
    }
    #[cfg(target_os = "windows")]
    {
        read_windows_smtc_metadata()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_metadata_field_strips_control_chars_and_pipes() {
        let raw = "  Track\x00 | Title\r\nWith\tTabs\x1b[31m | End  ";
        let cleaned = sanitize_metadata_field(raw, MAX_METADATA_FIELD_CHARS);
        assert!(!cleaned.contains('|'));
        assert!(!cleaned.contains('\n'));
        assert!(!cleaned.contains('\r'));
        assert!(!cleaned.contains('\t'));
        assert!(!cleaned.contains('\0'));
        assert!(!cleaned.chars().any(char::is_control));
        assert_eq!(cleaned, "Track  TitleWithTabs[31m  End");
    }

    #[test]
    fn test_sanitize_metadata_field_utf8_emoji_and_cjk_boundaries() {
        // Multi-byte UTF-8: 4-byte emojis + 3-byte CJK characters.
        let emoji_heavy = "🎵🎶🎧🚀✨".repeat(25); // 125 chars, 500 bytes
        let bounded = sanitize_metadata_field(&emoji_heavy, MAX_METADATA_FIELD_CHARS);
        assert_eq!(bounded.chars().count(), MAX_METADATA_FIELD_CHARS);
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());

        let cjk = "夜に駆ける｜YOASOBI\n東京サウンドテスト";
        let cjk_short = sanitize_metadata_field(cjk, 12);
        assert_eq!(cjk_short.chars().count(), 12);
        assert!(!cjk_short.contains('\n'));
        assert_eq!(cjk_short, "夜に駆ける｜YOASOB");

        // Zero max_chars or empty string returns empty cleanly.
        assert_eq!(sanitize_metadata_field("Hello", 0), "");
        assert_eq!(sanitize_metadata_field("   \r\n|  ", 80), "");
    }

    #[test]
    fn test_parse_mpris_tab_line_playing_paused_stopped_and_malformed() {
        assert_eq!(
            parse_mpris_tab_line("Playing\tBohemian Rhapsody\tQueen\n"),
            Some(NowPlayingMetadata {
                title: "Bohemian Rhapsody".to_string(),
                artist: "Queen".to_string(),
                is_playing: true,
                aura_rgb: None,
            })
        );

        assert_eq!(
            parse_mpris_tab_line("Paused\tMidnight City | Live\tM83\r\n"),
            Some(NowPlayingMetadata {
                title: "Midnight City  Live".to_string(),
                artist: "M83".to_string(),
                is_playing: false,
                aura_rgb: None,
            })
        );

        // Title-only stream (e.g. YouTube / browser tab without artist tag).
        assert_eq!(
            parse_mpris_tab_line("Playing\tLo-Fi Beats 🎧\t"),
            Some(NowPlayingMetadata {
                title: "Lo-Fi Beats 🎧".to_string(),
                artist: String::new(),
                is_playing: true,
                aura_rgb: None,
            })
        );

        // Stopped or blank metadata yields None.
        assert_eq!(parse_mpris_tab_line("Stopped\tTrack\tArtist"), None);
        assert_eq!(parse_mpris_tab_line("Playing\t   \t|||"), None);
        assert_eq!(parse_mpris_tab_line(""), None);
    }

    #[test]
    fn test_now_playing_compact_wire_formatting_roundtrip() {
        let meta = NowPlayingMetadata::sanitized(
            "Starlight | 2026 Remaster\n",
            "Muse\r\x07",
            true,
        );
        let wire = meta.to_beacon_fields().expect("non-empty metadata");
        assert_eq!(wire, "np_state=1|np_title=Starlight  2026 Remaster|np_artist=Muse");

        let full_beacon_body = format!("Studio-PC|65530|1|mac=AA:BB:CC:11:22:33|{}", wire);
        let parsed = NowPlayingMetadata::from_beacon_fields(&full_beacon_body)
            .expect("should parse metadata from beacon");
        assert_eq!(parsed, meta);

        // Paused state with artist omitted.
        let paused = NowPlayingMetadata::sanitized("Podcast Ep. 42", "", false);
        let paused_wire = paused.to_beacon_fields().expect("title present");
        assert_eq!(paused_wire, "np_state=0|np_title=Podcast Ep. 42");
        assert_eq!(
            NowPlayingMetadata::from_beacon_fields(&format!("PC|65530|0|{}", paused_wire)),
            Some(paused)
        );

        // Empty metadata omits wire fields entirely.
        let empty = NowPlayingMetadata::sanitized("|||", "\n\r", true);
        assert!(empty.is_empty());
        assert_eq!(empty.to_beacon_fields(), None);
        assert_eq!(NowPlayingMetadata::from_beacon_fields("PC|65530|0"), None);
    }

    #[test]
    fn test_bh_he_h3_parse_mpris_tab_line_uses_splitn_and_sanitizes_controls() {
        // Extra tabs in the trailing artist slice must not be dropped, and \t/\r/\n are stripped.
        assert_eq!(
            parse_mpris_tab_line("Playing\tMy Track\tArtist A\tFeat B\r\n"),
            Some(NowPlayingMetadata {
                title: "My Track".to_string(),
                artist: "Artist AFeat B".to_string(),
                is_playing: true,
                aura_rgb: None,
            })
        );
        assert_eq!(
            parse_mpris_tab_line("Paused\tLine\rBreak\nTitle\tArtist\tTab\nEnd"),
            Some(NowPlayingMetadata {
                title: "LineBreakTitle".to_string(),
                artist: "ArtistTabEnd".to_string(),
                is_playing: false,
                aura_rgb: None,
            })
        );
    }

    #[test]
    fn test_stab1_from_beacon_fields_skips_positional_prefix_fields() {
        // Hostname starting with np_title= must NOT be parsed as Now Playing metadata.
        assert_eq!(
            NowPlayingMetadata::from_beacon_fields("np_title=SpoofedTrack|65530|0"),
            None
        );
        assert_eq!(
            NowPlayingMetadata::from_beacon_fields("np_artist=SpoofedArtist|65530|1|mac=AA:BB:CC:11:22:33"),
            None
        );
        // Real attributes after the 3 positional fields (hostname|port|enc) still parse normally.
        assert_eq!(
            NowPlayingMetadata::from_beacon_fields(
                "np_title=HostNamedWeird|65530|1|np_state=1|np_title=RealSong|np_artist=RealArtist"
            ),
            Some(NowPlayingMetadata {
                title: "RealSong".to_string(),
                artist: "RealArtist".to_string(),
                is_playing: true,
                aura_rgb: None,
            })
        );
    }

    #[test]
    fn test_extract_dominant_aura_rgb_filters_alpha_black_white_and_favors_saturation() {
        // Only transparent, near-black, and near-white pixels -> None.
        let empty_px: Vec<u8> = [
            [255, 0, 0, 0],     // transparent
            [10, 10, 10, 255],  // near-black
            [250, 250, 250, 255], // near-white
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(extract_dominant_aura_rgb(&empty_px), None);

        // Two gray pixels + one vivid cyan pixel -> cyan dominates due to saturation weighting.
        let mixed: Vec<u8> = [
            [120, 120, 120, 255],
            [122, 122, 122, 255],
            [20, 200, 220, 255],
            [0, 0, 0, 10], // transparent noise
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(extract_dominant_aura_rgb(&mixed), Some([20, 200, 220]));
    }

    #[test]
    fn test_now_playing_aura_rgb_wire_roundtrip() {
        let meta = NowPlayingMetadata::sanitized("Neon Skyline", "Synthwave", true)
            .with_aura_rgb(Some([0x14, 0xC8, 0xDC]));
        let wire = meta.to_beacon_fields().expect("metadata fields");
        assert!(wire.ends_with("|np_rgb=14C8DC"), "wire={wire}");
        let body = format!("Studio-PC|65530|1|mac=AA:BB:CC:11:22:33|{}", wire);
        assert_eq!(NowPlayingMetadata::from_beacon_fields(&body), Some(meta));
    }
}
