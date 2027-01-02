//! Zero-dependency opt-in update checker and verified standalone installer.
//!
//! Security invariants:
//! - Strictly opt-in (`auto_check_updates` defaults to `false`).
//! - All manifest and asset URLs are pinned to `PINNED_RELEASE_URL_PREFIX` (HTTPS).
//! - OS-native `curl` / `curl.exe` (`--proto =https --tlsv1.2`) handles TLS so no
//!   extra crates are added to `Cargo.lock`.
//! - Downloads are verified against the manifest's 64-hex SHA-256 digest before
//!   touching the running executable.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const LATEST_MANIFEST_URL: &str =
    "https://github.com/esconer/audioshare-ultra/releases/latest/download/latest.json";
pub(crate) const PINNED_RELEASE_URL_PREFIX: &str =
    "https://github.com/esconer/audioshare-ultra/releases/";
pub(crate) const UPDATE_CHECK_INTERVAL_SECS: u64 = 86_400;
pub(crate) const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub(crate) const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdateAsset {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdateManifest {
    pub(crate) version: String,
    pub(crate) tag: String,
    pub(crate) release_url: String,
    pub(crate) windows_x64: Option<UpdateAsset>,
    pub(crate) linux_appimage_x64: Option<UpdateAsset>,
    pub(crate) android_apk: Option<UpdateAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallCapability {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    StandaloneWindowsExe(PathBuf),
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    LinuxAppImage(PathBuf),
    ExternalReleasePage,
}

impl InstallCapability {
    pub(crate) fn can_self_install(&self) -> bool {
        !matches!(self, Self::ExternalReleasePage)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdateOffer {
    pub(crate) version: String,
    pub(crate) tag: String,
    pub(crate) release_url: String,
    pub(crate) asset: Option<UpdateAsset>,
    pub(crate) capability: InstallCapability,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateCheckOutcome {
    UpToDate { checked_version: String },
    Available(UpdateOffer),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateUiStatus {
    Idle,
    Checking,
    UpToDate { checked_version: String },
    Available(UpdateOffer),
    Installing,
    InstalledPendingExit,
    InstalledManualRestartRequired(String),
    Error(String),
}

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Validates that `url` is a pinned HTTPS GitHub release URL under this repo,
/// rejecting traversal (`..`) and enforcing a strict ASCII allowlist so no
/// shell/`cmd.exe` metacharacters, whitespace, control characters, query
/// strings, fragments, or backslashes can pass.
pub(crate) fn is_pinned_release_url(url: &str) -> bool {
    let Some(suffix) = url.strip_prefix(PINNED_RELEASE_URL_PREFIX) else {
        return false;
    };
    if suffix.is_empty() || url.contains("..") {
        return false;
    }
    suffix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'+' | b'~'))
}

pub(crate) fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreReleaseId {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre_release: Vec<PreReleaseId>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let core_cmp = (self.major, self.minor, self.patch).cmp(&(
            other.major,
            other.minor,
            other.patch,
        ));
        if core_cmp != Ordering::Equal {
            return core_cmp;
        }
        match (self.pre_release.is_empty(), other.pre_release.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => self.pre_release.cmp(&other.pre_release),
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn is_valid_ident_chars(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_prerelease(raw: &str) -> Option<Vec<PreReleaseId>> {
    if raw.is_empty() {
        return None;
    }
    let mut ids = Vec::new();
    for part in raw.split('.') {
        if !is_valid_ident_chars(part) {
            return None;
        }
        if part.bytes().all(|b| b.is_ascii_digit()) {
            if part.len() > 1 && part.starts_with('0') {
                return None;
            }
            ids.push(PreReleaseId::Numeric(part.parse::<u64>().ok()?));
        } else {
            ids.push(PreReleaseId::AlphaNum(part.to_string()));
        }
    }
    Some(ids)
}

fn parse_build_metadata(raw: &str) -> bool {
    !raw.is_empty() && raw.split('.').all(is_valid_ident_chars)
}

fn parse_semver_full(v: &str) -> Option<SemVer> {
    let trimmed = v.trim();
    let no_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);

    let (without_build, build) = match no_prefix.split_once('+') {
        Some((before, after)) => (before, Some(after)),
        None => (no_prefix, None),
    };
    if let Some(meta) = build {
        if !parse_build_metadata(meta) {
            return None;
        }
    }

    let (core, pre_release) = match without_build.split_once('-') {
        Some((before, after)) => (before, parse_prerelease(after)?),
        None => (without_build, Vec::new()),
    };

    let mut parts = core.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let parse_num = |s: &str| -> Option<u64> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if s.len() > 1 && s.starts_with('0') {
            return None;
        }
        s.parse::<u64>().ok()
    };
    Some(SemVer {
        major: parse_num(major)?,
        minor: parse_num(minor)?,
        patch: parse_num(patch)?,
        pre_release,
    })
}

/// Parses `MAJOR.MINOR.PATCH` after trimming whitespace and stripping a leading
/// `v`/`V`, validating any `-prerelease` and `+build` suffixes per SemVer 2.0.0.
pub(crate) fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let sv = parse_semver_full(v)?;
    Some((sv.major, sv.minor, sv.patch))
}

pub(crate) fn is_newer_version(remote: &str, local: &str) -> bool {
    match (parse_semver_full(remote), parse_semver_full(local)) {
        (Some(r), Some(l)) => r > l,
        _ => false,
    }
}

/// Strict opt-in guard for automatic startup update checks.
pub(crate) fn should_auto_check(
    enabled: bool,
    is_idle: bool,
    last_check_epoch_secs: u64,
    now_epoch_secs: u64,
) -> bool {
    if !enabled || !is_idle {
        return false;
    }
    if last_check_epoch_secs == 0 || now_epoch_secs < last_check_epoch_secs {
        return true;
    }
    now_epoch_secs - last_check_epoch_secs >= UPDATE_CHECK_INTERVAL_SECS
}

// ---------------------------------------------------------------------------
// Zero-dependency FIPS 180-4 SHA-256
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c,
                0x1f83_d9ab, 0x5be0_cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                Self::compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let chunk: &[u8; 64] = data[..64].try_into().expect("slice len is 64");
            Self::compress(&mut self.state, chunk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            Self::compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress(&mut self.state, &self.block);

        let mut out = String::with_capacity(64);
        for word in self.state {
            for b in word.to_be_bytes() {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

fn sha256_reader_hex<R: Read>(reader: &mut R) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Failed to read file for SHA-256: {e}")),
        };
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

#[cfg(test)]
pub(crate) fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open file for SHA-256: {e}"))?;
    sha256_reader_hex(&mut file)
}

// ---------------------------------------------------------------------------
// Zero-dependency JSON parser for `latest.json`
// ---------------------------------------------------------------------------

enum JsonValue {
    Null,
    Bool,
    U64(u64),
    Number,
    String(String),
    Array,
    Object(BTreeMap<String, JsonValue>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_root(mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        let val = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err("Unexpected trailing characters in JSON manifest.".into());
        }
        Ok(val)
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > 16 {
            return Err("JSON manifest nesting too deep.".into());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.expect_bytes(b"true", JsonValue::Bool),
            Some(b'f') => self.expect_bytes(b"false", JsonValue::Bool),
            Some(b'n') => self.expect_bytes(b"null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => Err(format!("Unexpected token '{}' in JSON manifest.", b as char)),
            None => Err("Unexpected end of JSON manifest.".into()),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(val)
        } else {
            Err("Invalid literal in JSON manifest.".into())
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err("Expected string key in JSON object.".into());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("Expected ':' after JSON object key.".into());
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err("Expected ',' or '}' in JSON object.".into()),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array);
        }
        loop {
            let _ = self.parse_value(depth)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array);
                }
                _ => return Err("Expected ',' or ']' in JSON array.".into()),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "Truncated \\uXXXX escape in JSON string.".to_string())?;
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return Err("Invalid hex digit in \\uXXXX escape.".to_string());
        }
        let s = std::str::from_utf8(slice).map_err(|_| "Invalid \\uXXXX escape.".to_string())?;
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| "Invalid hex digit in \\uXXXX escape.".to_string())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self
                        .bytes
                        .get(self.pos)
                        .copied()
                        .ok_or_else(|| "Truncated escape in JSON string.".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err("Missing low surrogate in JSON string.".into());
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("Invalid low surrogate in JSON string.".into());
                                }
                                let cp = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                let ch = char::from_u32(cp)
                                    .ok_or_else(|| "Invalid Unicode scalar value.".to_string())?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(u32::from(code))
                                    .ok_or_else(|| "Invalid Unicode escape value.".to_string())?;
                                out.push(ch);
                            }
                        }
                        _ => return Err("Unsupported escape sequence in JSON string.".into()),
                    }
                }
                c if c < 0x20 => return Err("Control character in JSON string.".into()),
                c if c < 0x80 => out.push(c as char),
                _ => {
                    // Decode UTF-8 multi-byte sequence cleanly from the slice.
                    let start = self.pos - 1;
                    let mut end = self.pos;
                    while end < self.bytes.len() && (self.bytes[end] & 0xC0) == 0x80 {
                        end += 1;
                    }
                    let s = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| "Invalid UTF-8 sequence in JSON string.".to_string())?;
                    out.push_str(s);
                    self.pos = end;
                }
            }
        }
        Err("Unterminated JSON string.".into())
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        let is_neg = self.peek() == Some(b'-');
        if is_neg {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err("Leading zeros are not allowed in JSON numbers.".into());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("Invalid number syntax in JSON manifest.".into()),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err("Expected digit after decimal point in JSON number.".into());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err("Expected digit in JSON number exponent.".into());
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "Invalid number in JSON manifest.".to_string())?;
        if !is_neg && !is_float {
            if let Ok(u) = s.parse::<u64>() {
                return Ok(JsonValue::U64(u));
            }
        }
        let n = s
            .parse::<f64>()
            .map_err(|_| "Invalid number syntax in JSON manifest.".to_string())?;
        if !n.is_finite() {
            return Err("Non-finite number in JSON manifest.".into());
        }
        Ok(JsonValue::Number)
    }
}

fn json_str<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &str) -> Option<&'a str> {
    match obj.get(key) {
        Some(JsonValue::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn json_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Option<u64> {
    match obj.get(key) {
        Some(JsonValue::U64(u)) => Some(*u),
        _ => None,
    }
}

fn parse_asset(
    assets_obj: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<UpdateAsset>, String> {
    let Some(val) = assets_obj.get(key) else {
        return Ok(None);
    };
    if matches!(val, JsonValue::Null) {
        return Ok(None);
    }
    let JsonValue::Object(obj) = val else {
        return Err(format!("Manifest asset '{key}' must be an object."));
    };
    let name = json_str(obj, "name")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Manifest asset '{key}' missing valid 'name'."))?
        .to_string();
    let url = json_str(obj, "url")
        .ok_or_else(|| format!("Manifest asset '{key}' missing 'url'."))?
        .to_string();
    if !is_pinned_release_url(&url) {
        return Err(format!(
            "Manifest asset '{key}' URL rejected (must start with {PINNED_RELEASE_URL_PREFIX})."
        ));
    }
    let sha256 = json_str(obj, "sha256")
        .ok_or_else(|| format!("Manifest asset '{key}' missing 'sha256'."))?
        .to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha256) {
        return Err(format!(
            "Manifest asset '{key}' has invalid SHA-256 digest."
        ));
    }
    let size = json_u64(obj, "size")
        .filter(|&s| s > 0 && s <= MAX_BINARY_BYTES)
        .ok_or_else(|| format!("Manifest asset '{key}' missing valid positive 'size'."))?;
    Ok(Some(UpdateAsset {
        name,
        url,
        sha256,
        size,
    }))
}

pub(crate) fn parse_latest_manifest(json: &str) -> Result<UpdateManifest, String> {
    if json.len() > MAX_MANIFEST_BYTES {
        return Err("Update manifest exceeds maximum allowed size (64 KiB).".into());
    }
    let JsonValue::Object(root) = JsonParser::new(json).parse_root()? else {
        return Err("Update manifest root must be a JSON object.".into());
    };
    match json_u64(&root, "schema_version") {
        Some(1) => {}
        Some(schema_ver) => {
            return Err(format!("Unsupported manifest schema_version: {schema_ver}."));
        }
        None => {
            return Err("Manifest missing valid integer 'schema_version'.".into());
        }
    }
    let version = json_str(&root, "version")
        .filter(|v| parse_semver(v).is_some())
        .ok_or_else(|| "Manifest missing valid semver 'version'.".to_string())?
        .to_string();
    let tag = json_str(&root, "tag")
        .filter(|t| !t.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("v{version}"));
    let release_url = json_str(&root, "release_url")
        .ok_or_else(|| "Manifest missing 'release_url'.".to_string())?
        .to_string();
    if !is_pinned_release_url(&release_url) {
        return Err(format!(
            "Manifest release_url rejected (must start with {PINNED_RELEASE_URL_PREFIX})."
        ));
    }

    let (windows_x64, linux_appimage_x64, android_apk) = match root.get("assets") {
        Some(JsonValue::Object(assets)) => (
            parse_asset(assets, "windows_x64")?,
            parse_asset(assets, "linux_appimage_x64")?,
            parse_asset(assets, "android_apk")?,
        ),
        Some(JsonValue::Null) | None => (None, None, None),
        Some(_) => return Err("Manifest 'assets' field must be an object.".into()),
    };

    Ok(UpdateManifest {
        version,
        tag,
        release_url,
        windows_x64,
        linux_appimage_x64,
        android_apk,
    })
}

// ---------------------------------------------------------------------------
// Platform capability detection & OS-native curl transport
// ---------------------------------------------------------------------------

pub(crate) fn detect_install_capability() -> InstallCapability {
    #[cfg(target_os = "windows")]
    {
        if let Ok(exe) = std::env::current_exe() {
            if exe.is_file() {
                return InstallCapability::StandaloneWindowsExe(exe);
            }
        }
        return InstallCapability::ExternalReleasePage;
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(appimage) = std::env::var_os("APPIMAGE") {
            let p = PathBuf::from(appimage);
            if p.is_absolute() {
                if let Ok(canon) = fs::canonicalize(&p) {
                    if canon.is_file() {
                        return InstallCapability::LinuxAppImage(canon);
                    }
                }
            }
        }
        InstallCapability::ExternalReleasePage
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        InstallCapability::ExternalReleasePage
    }
}

fn select_asset_for_current_platform(
    manifest: &UpdateManifest,
    cap: &InstallCapability,
) -> Option<UpdateAsset> {
    match cap {
        InstallCapability::StandaloneWindowsExe(_) => manifest.windows_x64.clone(),
        InstallCapability::LinuxAppImage(_) => manifest.linux_appimage_x64.clone(),
        InstallCapability::ExternalReleasePage => None,
    }
}

#[cfg(target_os = "windows")]
fn windows_system32_binary(name: &str) -> Result<PathBuf, String> {
    let sys_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| "SystemRoot environment variable is unset.".to_string())?;
    let path = PathBuf::from(sys_root).join("System32").join(name);
    if !path.is_file() {
        return Err(format!("System binary not found: {}", path.display()));
    }
    Ok(path)
}

fn curl_command() -> Result<Command, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let curl_path = windows_system32_binary("curl.exe")?;
        let mut cmd = Command::new(curl_path);
        cmd.creation_flags(CREATE_NO_WINDOW);
        // Must be argv[1] so curl ignores any user-writable .curlrc / _curlrc.
        cmd.arg("-q");
        Ok(cmd)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new("curl");
        // Must be argv[1] so curl ignores any user-writable .curlrc.
        cmd.arg("-q");
        Ok(cmd)
    }
}

fn run_curl_streaming<W: Write + Send + 'static>(
    mut cmd: Command,
    mut writer: W,
    max_bytes: u64,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(W, u64), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let mut child: Child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to invoke curl: {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture curl stdout.".to_string())?;
    let mut stderr = child.stderr.take();

    let cap_exceeded = Arc::new(AtomicBool::new(false));
    let cap_flag = Arc::clone(&cap_exceeded);
    let stdout_handle = std::thread::spawn(move || -> (W, u64, Option<String>) {
        let mut buf = [0u8; 16 * 1024];
        let mut total = 0u64;
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => return (writer, total, None),
                Ok(n) => {
                    let next = total.saturating_add(n as u64);
                    if next > max_bytes {
                        cap_flag.store(true, Ordering::Release);
                        return (writer, total, None);
                    }
                    if let Err(e) = writer.write_all(&buf[..n]) {
                        cap_flag.store(true, Ordering::Release);
                        return (writer, total, Some(format!("Failed writing download: {e}")));
                    }
                    total = next;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return (writer, total, Some(format!("Failed reading curl output: {e}")));
                }
            }
        }
    });

    let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(ref mut err) = stderr {
            let _ = err.take(4096).read_to_end(&mut out);
        }
        out
    });

    let mut cancelled = false;
    let status = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            cancelled = true;
            let _ = child.kill();
            break child.wait();
        }
        if cap_exceeded.load(Ordering::Acquire) {
            let _ = child.kill();
            break child.wait();
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(format!("Failed waiting for curl: {e}"));
            }
        }
    };

    let (writer, total, write_err) = stdout_handle
        .join()
        .map_err(|_| "Download reader thread panicked.".to_string())?;
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    if cancelled {
        return Err("Update cancelled during shutdown.".into());
    }
    if let Some(err) = write_err {
        return Err(err);
    }
    if cap_exceeded.load(Ordering::Acquire) {
        return Err("Response exceeds maximum allowed size.".into());
    }

    let status = status.map_err(|e| format!("Failed waiting for curl: {e}"))?;
    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes);
        let detail = stderr_str.trim();
        return Err(if detail.is_empty() {
            format!("curl failed (exit {status}).")
        } else {
            format!("curl failed: {detail}")
        });
    }
    Ok((writer, total))
}

fn create_exclusive_temp_file(path: &Path) -> Result<File, String> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .map_err(|e| format!("Failed to create temporary update file: {e}"))
}

#[cfg(test)]
pub(crate) fn create_exclusive_temp_file_for_test(path: &Path) -> Result<File, String> {
    create_exclusive_temp_file(path)
}

pub(crate) fn fetch_latest_manifest(
    current_version: &str,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<UpdateCheckOutcome, String> {
    if !is_pinned_release_url(LATEST_MANIFEST_URL) {
        return Err("Manifest URL failed pinning check.".into());
    }
    let mut cmd = curl_command()?;
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "15",
        "--max-filesize",
        &MAX_MANIFEST_BYTES.to_string(),
        LATEST_MANIFEST_URL,
    ]);

    let (bytes, _) = run_curl_streaming(cmd, Vec::new(), MAX_MANIFEST_BYTES as u64, cancel)
        .map_err(|e| format!("Update check failed: {e}"))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("Update manifest exceeds maximum allowed size.".into());
    }
    let body =
        String::from_utf8(bytes).map_err(|_| "Update manifest is not valid UTF-8.".to_string())?;
    let manifest = parse_latest_manifest(&body)?;
    if is_newer_version(&manifest.version, current_version) {
        let capability = detect_install_capability();
        let asset = select_asset_for_current_platform(&manifest, &capability);
        let capability = if asset.is_some() {
            capability
        } else {
            InstallCapability::ExternalReleasePage
        };
        Ok(UpdateCheckOutcome::Available(UpdateOffer {
            version: manifest.version,
            tag: manifest.tag,
            release_url: manifest.release_url,
            asset,
            capability,
        }))
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            checked_version: current_version.to_string(),
        })
    }
}

pub(crate) fn spawn_detached_relaunch(target: &Path) -> Result<(), String> {
    let mut cmd = Command::new(target);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map_err(|e| format!("Update installed, but relaunch failed: {e}"))?;
    Ok(())
}

pub(crate) fn download_and_apply_update(
    asset: &UpdateAsset,
    cap: &InstallCapability,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(String, PathBuf), String> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Update cancelled during shutdown.".into());
    }
    if !is_pinned_release_url(&asset.url) {
        return Err("Asset URL rejected by HTTPS release pinning policy.".into());
    }
    if !is_valid_sha256_hex(&asset.sha256) {
        return Err("Asset manifest is missing a valid SHA-256 digest.".into());
    }
    if asset.size == 0 || asset.size > MAX_BINARY_BYTES {
        return Err("Update binary has invalid or oversized manifest size (max 128 MiB).".into());
    }

    let target = match cap {
        InstallCapability::StandaloneWindowsExe(p) | InstallCapability::LinuxAppImage(p) => p,
        InstallCapability::ExternalReleasePage => {
            return Err("In-place install is not supported for this package type.".into());
        }
    };

    let parent = target
        .parent()
        .ok_or_else(|| "Unable to determine target directory for update.".to_string())?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audioshare-ultra");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(
        ".{file_name}.update.{}.{nonce}.tmp",
        std::process::id()
    ));

    let tmp_file = create_exclusive_temp_file(&tmp_path)?;

    let mut cmd = match curl_command() {
        Ok(c) => c,
        Err(e) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "120",
        "--max-filesize",
        &MAX_BINARY_BYTES.to_string(),
    ])
    .arg(&asset.url);

    let (mut tmp_file, written) =
        match run_curl_streaming(cmd, tmp_file, MAX_BINARY_BYTES, Some(cancel)) {
            Ok(res) => res,
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("Download failed: {e}"));
            }
        };
    if let Err(e) = tmp_file.flush() {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed flushing downloaded update: {e}"));
    }

    // Verify metadata, size, and SHA-256 directly on the open file descriptor
    // so a same-user swap at `tmp_path` cannot introduce a TOCTOU race.
    let meta = match tmp_file.metadata() {
        Ok(m) => m,
        Err(e) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to stat downloaded update: {e}"));
        }
    };
    if !meta.file_type().is_file() {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err("Downloaded update temp path is not a regular file.".into());
    }
    if written == 0 || meta.len() == 0 || meta.len() > MAX_BINARY_BYTES {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err("Downloaded update has invalid file size.".into());
    }
    if meta.len() != asset.size {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Downloaded size mismatch (expected {} bytes, got {} bytes).",
            asset.size,
            meta.len()
        ));
    }

    if let Err(e) = std::io::Seek::seek(&mut tmp_file, std::io::SeekFrom::Start(0)) {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed seeking downloaded update for SHA-256: {e}"));
    }
    let actual_sha256 = match sha256_reader_hex(&mut tmp_file) {
        Ok(h) => h,
        Err(e) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };
    if !actual_sha256.eq_ignore_ascii_case(&asset.sha256) {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(
            "SHA-256 verification failed! Downloaded file was discarded without modifying the app."
                .into(),
        );
    }

    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err("Update cancelled during shutdown.".into());
    }

    match cap {
        InstallCapability::StandaloneWindowsExe(_) => {
            drop(tmp_file);
            let old_path = target.with_extension("exe.old");
            let _ = fs::remove_file(&old_path);
            fs::rename(target, &old_path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("Failed to move running executable aside: {e}")
            })?;
            if let Err(e) = fs::rename(&tmp_path, target) {
                let _ = fs::rename(&old_path, target);
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("Failed to install verified update: {e}"));
            }
            Ok((
                format!("Installed {}. Restarting…", asset.name),
                target.to_path_buf(),
            ))
        }
        InstallCapability::LinuxAppImage(_) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Apply executable mode on the open file descriptor (fchmod)
                // rather than by path to eliminate the chmod TOCTOU window.
                if let Err(e) = tmp_file.set_permissions(fs::Permissions::from_mode(0o755)) {
                    drop(tmp_file);
                    let _ = fs::remove_file(&tmp_path);
                    return Err(format!("Failed to mark updated AppImage executable: {e}"));
                }
            }
            drop(tmp_file);
            fs::rename(&tmp_path, target).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("Failed to replace AppImage atomically: {e}")
            })?;
            Ok((
                format!("Installed {}. Restarting…", asset.name),
                target.to_path_buf(),
            ))
        }
        InstallCapability::ExternalReleasePage => unreachable!(),
    }
}

/// Best-effort cleanup of `<current_exe>.old` left behind by a previous Windows
/// self-update.
pub(crate) fn cleanup_stale_old_binary() {
    #[cfg(target_os = "windows")]
    if let Ok(exe) = std::env::current_exe() {
        let old_path = exe.with_extension("exe.old");
        if old_path.is_file() {
            let _ = fs::remove_file(old_path);
        }
    }
}

pub(crate) fn open_release_page(url: &str) -> Result<(), String> {
    if !is_pinned_release_url(url) {
        return Err("Release URL rejected by HTTPS pinning policy.".into());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let cmd_path = windows_system32_binary("cmd.exe")?;
        Command::new(cmd_path)
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to open browser: {e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to open browser: {e}"))?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to open browser: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod updater_security_tests {
    use super::*;

    #[test]
    fn curl_command_passes_dash_q_as_first_arg() {
        let cmd = curl_command().expect("curl_command should succeed");
        let first = cmd.get_args().next().and_then(|a| a.to_str());
        assert_eq!(first, Some("-q"), "-q must be argv[1] to ignore .curlrc");
    }
}
