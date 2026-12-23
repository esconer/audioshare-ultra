//! Lightweight host media metadata reader (Linux MPRIS2 / Windows SMTC)
//! for text-only "Now Playing" metadata transmitted over authenticated/encrypted
//! host-to-client `ASULMET1` control packets (never broadcast in plaintext over LAN).

#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Maximum Unicode scalar values (characters) permitted per metadata field.
pub const MAX_METADATA_FIELD_CHARS: usize = 80;

/// Default short timeout for non-blocking Linux MPRIS2 `playerctl` queries.
#[cfg(target_os = "linux")]
const DEFAULT_MPRIS_QUERY_TIMEOUT: Duration = Duration::from_millis(250);

/// Sanitized text-only "Now Playing" metadata reported by the host OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlayingMetadata {
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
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
        }
    }

    /// Returns `true` when neither `title` nor `artist` contains displayable text.
    pub fn is_empty(&self) -> bool {
        self.title.is_empty() && self.artist.is_empty()
    }
}

/// Sanitize a single metadata string for safe wire/UI transport:
/// - strips all Unicode control characters (including `\n`, `\r`, `\t`, `\0`)
/// - strips the delimiter `|`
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
/// `playerctl -a metadata --format '{{status}}\t{{title}}\t{{artist}}'`.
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

/// Select the best active MPRIS2 player from multi-line `playerctl -a` output:
/// prefers the first `Playing` player, falling back to the first `Paused` player.
pub fn select_best_mpris_metadata(text: &str) -> Option<NowPlayingMetadata> {
    let mut first_paused: Option<NowPlayingMetadata> = None;
    for line in text.lines() {
        if let Some(meta) = parse_mpris_tab_line(line) {
            if meta.is_playing {
                return Some(meta);
            }
            if first_paused.is_none() {
                first_paused = Some(meta);
            }
        }
    }
    first_paused
}

/// Query Linux MPRIS2 metadata across all active players via `playerctl -a`
/// with a strict bounded timeout.
///
/// Gracefully returns `None` if `playerctl` is not installed, D-Bus has no
/// active media player, or the query exceeds `timeout`. Never panics or hangs.
#[cfg(target_os = "linux")]
pub fn read_linux_mpris_metadata(timeout: Duration) -> Option<NowPlayingMetadata> {
    let mut child = Command::new("playerctl")
        .args(["-a", "metadata", "--format", "{{status}}\t{{title}}\t{{artist}}"])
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
                return select_best_mpris_metadata(&text);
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
        let emoji_heavy = "🎵🎶🎧🚀✨".repeat(25);
        let bounded = sanitize_metadata_field(&emoji_heavy, MAX_METADATA_FIELD_CHARS);
        assert_eq!(bounded.chars().count(), MAX_METADATA_FIELD_CHARS);
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());

        let cjk = "夜に駆ける｜YOASOBI\n東京サウンドテスト";
        let cjk_short = sanitize_metadata_field(cjk, 12);
        assert_eq!(cjk_short.chars().count(), 12);
        assert!(!cjk_short.contains('\n'));
        assert_eq!(cjk_short, "夜に駆ける｜YOASOB");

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
            })
        );

        assert_eq!(
            parse_mpris_tab_line("Paused\tMidnight City | Live\tM83\r\n"),
            Some(NowPlayingMetadata {
                title: "Midnight City  Live".to_string(),
                artist: "M83".to_string(),
                is_playing: false,
            })
        );

        assert_eq!(
            parse_mpris_tab_line("Playing\tLo-Fi Beats 🎧\t"),
            Some(NowPlayingMetadata {
                title: "Lo-Fi Beats 🎧".to_string(),
                artist: String::new(),
                is_playing: true,
            })
        );

        assert_eq!(parse_mpris_tab_line("Stopped\tTrack\tArtist"), None);
        assert_eq!(parse_mpris_tab_line("Playing\t   \t|||"), None);
        assert_eq!(parse_mpris_tab_line(""), None);
    }

    #[test]
    fn test_select_best_mpris_metadata_prefers_playing_over_stopped_or_paused() {
        let multi = "Stopped\tIdle Tab\tBrowser\nPaused\tOld Track\tArtist A\nPlaying\tActive Song\tSpotify\n";
        assert_eq!(
            select_best_mpris_metadata(multi),
            Some(NowPlayingMetadata {
                title: "Active Song".to_string(),
                artist: "Spotify".to_string(),
                is_playing: true,
            })
        );

        let paused_only = "Stopped\tIdle Tab\tBrowser\nPaused\tPaused Song\tArtist B\n";
        assert_eq!(
            select_best_mpris_metadata(paused_only),
            Some(NowPlayingMetadata {
                title: "Paused Song".to_string(),
                artist: "Artist B".to_string(),
                is_playing: false,
            })
        );

        assert_eq!(select_best_mpris_metadata("Stopped\tA\tB\n"), None);
    }

    #[test]
    fn test_bh_he_h3_parse_mpris_tab_line_uses_splitn_and_sanitizes_controls() {
        assert_eq!(
            parse_mpris_tab_line("Playing\tMy Track\tArtist A\tFeat B\r\n"),
            Some(NowPlayingMetadata {
                title: "My Track".to_string(),
                artist: "Artist AFeat B".to_string(),
                is_playing: true,
            })
        );
        assert_eq!(
            parse_mpris_tab_line("Paused\tLine\rBreak\nTitle\tArtist\tTab\nEnd"),
            Some(NowPlayingMetadata {
                title: "LineBreakTitle".to_string(),
                artist: "ArtistTabEnd".to_string(),
                is_playing: false,
            })
        );
    }
}
