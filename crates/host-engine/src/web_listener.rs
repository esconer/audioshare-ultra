//! Pure-std HTTP + RFC 6455 WebSocket audio bridge for zero-install browser
//! listening ("QR-to-Browser WebAudio Party Listener").
//!
//! Zero external crates: includes minimal FIPS 180-4 SHA-1, RFC 4648 Base64,
//! RFC 6455 server frame encoding/decoding, and an embedded self-contained
//! HTML5 + WebAudio API player page streaming interleaved little-endian `i16`
//! stereo PCM at 48 kHz.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HTTP_REQUEST_BYTES: usize = 4096;
const MAX_CLIENTS: usize = 16;
/// Bounded per-client frame queue (~250 ms at 2.5 ms/subframe) so slow browsers
/// drop frames instead of backpressuring the host RT TX thread.
const CLIENT_QUEUE_CAP: usize = 100;

/// Self-contained HTML5 + WebAudio API player served at `GET /`.
const EMBEDDED_PLAYER_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>AudioShare Ultra — Live Web Listener</title>
<style>
  :root { color-scheme: dark; font-family: system-ui, -apple-system, sans-serif; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: #0d1117; color: #e6edf3; }
  .card { width: min(92vw, 380px); padding: 24px; border-radius: 16px; background: #161b22; border: 1px solid #30363d; box-shadow: 0 12px 32px rgba(0,0,0,.45); }
  h1 { margin: 0 0 6px; font-size: 1.25rem; }
  p.sub { margin: 0 0 18px; color: #8b949e; font-size: .9rem; }
  button { width: 100%; padding: 12px; border: 0; border-radius: 10px; font-size: 1rem; font-weight: 600; cursor: pointer; background: #2f81f7; color: #fff; }
  button.active { background: #da3633; }
  .row { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-top: 16px; font-size: .9rem; }
  input[type=range] { flex: 1; accent-color: #2f81f7; }
  .status { margin-top: 16px; padding: 10px 12px; border-radius: 8px; background: #0d1117; border: 1px solid #30363d; font-size: .82rem; color: #8b949e; }
</style>
</head>
<body>
<div class="card">
  <h1>AudioShare Ultra</h1>
  <p class="sub">Zero-install 48 kHz Stereo WebAudio Listener</p>
  <button id="toggle">Connect</button>
  <div class="row">
    <label for="vol">Volume</label>
    <input id="vol" type="range" min="0" max="100" value="90">
    <span id="volVal">90%</span>
  </div>
  <div class="status" id="status">Status: Idle | Buffer: 0 ms</div>
</div>
<script>
(function () {
  const toggle = document.getElementById('toggle');
  const vol = document.getElementById('vol');
  const volVal = document.getElementById('volVal');
  const statusEl = document.getElementById('status');
  let ctx = null, gain = null, ws = null, nextPlayTime = 0;

  function setStatus(state, bufMs) {
    statusEl.textContent = `Status: ${state} | Buffer: ${Math.max(0, Math.round(bufMs))} ms`;
  }

  vol.addEventListener('input', () => {
    volVal.textContent = `${vol.value}%`;
    if (gain) gain.gain.value = Number(vol.value) / 100;
  });

  function stop(statusText) {
    if (ws) { try { ws.close(); } catch (_) {} ws = null; }
    if (ctx) { try { ctx.close(); } catch (_) {} ctx = null; gain = null; }
    connecting = false;
    toggle.disabled = false;
    nextPlayTime = 0;
    toggle.textContent = 'Connect';
    toggle.classList.remove('active');
    setStatus(statusText || 'Idle', 0);
  }

  let connecting = false;
  let hadError = false;
  toggle.addEventListener('click', async () => {
    if (ws || connecting) { stop(); return; }
    connecting = true;
    hadError = false;
    toggle.disabled = true;
    try {
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      const localCtx = new AudioCtx({ sampleRate: 48000 });
      const localGain = localCtx.createGain();
      localGain.gain.value = Number(vol.value) / 100;
      localGain.connect(localCtx.destination);
      ctx = localCtx;
      gain = localGain;
      await localCtx.resume();
      if (!connecting || ctx !== localCtx) {
        try { localCtx.close(); } catch (_) {}
        return;
      }

      const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
      const token = new URLSearchParams(location.search).get('token') || '';
      const wsQuery = token ? `?token=${encodeURIComponent(token)}` : '';
      ws = new WebSocket(`${proto}//${location.host}/ws${wsQuery}`);
      ws.binaryType = 'arraybuffer';
      toggle.textContent = 'Disconnect';
      toggle.classList.add('active');
      setStatus('Connecting...', 0);
    } catch (_) {
      stop('Connection error');
      return;
    } finally {
      connecting = false;
      toggle.disabled = false;
    }

    ws.onopen = () => { hadError = false; setStatus('Connected (48 kHz PCM16)', 0); };
    ws.onclose = () => { if (ctx) stop(hadError ? 'Connection error' : 'Idle'); };
    ws.onerror = () => { hadError = true; setStatus('Connection error', 0); };
    ws.onmessage = (ev) => {
      if (!ctx || !gain || !(ev.data instanceof ArrayBuffer)) return;
      const view = new Int16Array(ev.data);
      const frames = (view.length / 2) | 0;
      if (frames <= 0) return;
      const buf = ctx.createBuffer(2, frames, 48000);
      const L = buf.getChannelData(0);
      const R = buf.getChannelData(1);
      for (let i = 0; i < frames; i++) {
        L[i] = view[i * 2] / 32768;
        R[i] = view[i * 2 + 1] / 32768;
      }
      const now = ctx.currentTime;
      if (nextPlayTime < now || nextPlayTime - now > 0.25) {
        nextPlayTime = now + 0.04;
      }
      const src = ctx.createBufferSource();
      src.buffer = buf;
      src.connect(gain);
      src.start(nextPlayTime);
      nextPlayTime += buf.duration;
      setStatus('Playing (48 kHz PCM16)', (nextPlayTime - now) * 1000);
    };
  });
})();
</script>
</body>
</html>
"#;

/// Pure-Rust FIPS 180-4 SHA-1 implementation (used only for RFC 6455 handshake).
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in w[..16].iter_mut().enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Pure-Rust RFC 4648 standard Base64 encoder.
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Compute the RFC 6455 `Sec-WebSocket-Accept` header value from a client key.
pub fn ws_accept_key(client_key: &str) -> String {
    let mut combined = String::with_capacity(client_key.len() + WS_GUID.len());
    combined.push_str(client_key.trim());
    combined.push_str(WS_GUID);
    base64_encode(&sha1_digest(combined.as_bytes()))
}

/// Encode an unmasked RFC 6455 server frame (`opcode`: `0x2` binary, `0x8` close, `0xA` pong).
pub fn encode_ws_server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len <= 125 {
        frame.push(len as u8);
    } else if len <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

/// Convert interleaved `f32` stereo samples to interleaved little-endian `i16` PCM bytes.
pub fn f32_stereo_to_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let i = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&i.to_le_bytes());
    }
    out
}

const MAX_SUBFRAME_PCM16_BYTES: usize = 480;

/// Fixed-size stack buffer for one 2.5 ms stereo 48 kHz `i16` LE subframe.
/// Avoids heap allocation on the host real-time TX thread.
#[derive(Clone, Copy)]
struct Pcm16Frame {
    len: usize,
    bytes: [u8; MAX_SUBFRAME_PCM16_BYTES],
}

impl Pcm16Frame {
    #[cfg(test)]
    fn from_f32_stereo(samples: &[f32]) -> Self {
        Self::from_f32_stereo_scaled(samples, 100)
    }

    fn from_f32_stereo_scaled(samples: &[f32], volume_pct: u8) -> Self {
        let mut bytes = [0u8; MAX_SUBFRAME_PCM16_BYTES];
        let count = samples.len().min(MAX_SUBFRAME_PCM16_BYTES / 2);
        if volume_pct == 0 {
            return Self {
                len: count * 2,
                bytes,
            };
        }
        let gain = if volume_pct >= 100 {
            1.0f32
        } else {
            (volume_pct as f32) / 100.0
        };
        for (idx, &s) in samples[..count].iter().enumerate() {
            let clamped = if s.is_finite() {
                (s * gain).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let le = ((clamped * 32767.0).round() as i16).to_le_bytes();
            bytes[idx * 2] = le[0];
            bytes[idx * 2 + 1] = le[1];
        }
        Self {
            len: count * 2,
            bytes,
        }
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Parse a single masked RFC 6455 client control frame (FIN=1, RSV=0, len <= 125).
/// Returns `(opcode, unmasked_payload)` or `None` if malformed/incomplete.
enum WsCtrlParse {
    Incomplete,
    Invalid,
    Frame {
        opcode: u8,
        payload: Vec<u8>,
        consumed: usize,
    },
}

fn parse_ws_client_control_frame_incremental(buf: &[u8]) -> WsCtrlParse {
    if buf.len() < 2 {
        return WsCtrlParse::Incomplete;
    }
    let fin = (buf[0] & 0x80) != 0;
    let rsv = buf[0] & 0x70;
    let opcode = buf[0] & 0x0F;
    let masked = (buf[1] & 0x80) != 0;
    let payload_len = (buf[1] & 0x7F) as usize;
    if !fin || rsv != 0 || !masked || payload_len > 125 {
        return WsCtrlParse::Invalid;
    }
    let total = 2 + 4 + payload_len;
    if buf.len() < total {
        return WsCtrlParse::Incomplete;
    }
    let mask = &buf[2..6];
    let mut payload = Vec::with_capacity(payload_len);
    for (i, &b) in buf[6..total].iter().enumerate() {
        payload.push(b ^ mask[i & 3]);
    }
    WsCtrlParse::Frame {
        opcode,
        payload,
        consumed: total,
    }
}

/// Parse a single masked RFC 6455 client control frame (FIN=1, RSV=0, len <= 125).
/// Returns `(opcode, unmasked_payload)` or `None` if malformed/incomplete.
pub fn parse_ws_client_control_frame(buf: &[u8]) -> Option<(u8, Vec<u8>)> {
    match parse_ws_client_control_frame_incremental(buf) {
        WsCtrlParse::Frame {
            opcode, payload, ..
        } => Some((opcode, payload)),
        _ => None,
    }
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct RunningWebListener {
    port: u16,
    token: Arc<str>,
    running: Arc<AtomicBool>,
    accept_handle: Option<JoinHandle<()>>,
}

/// Generate a fresh 64-bit (16 lowercase hex char) ephemeral pairing token
/// using the OS CSPRNG backing `SessionHandshakeSalt`.
fn generate_ephemeral_token() -> String {
    let salt = audioshare_protocol::crypto::SessionHandshakeSalt::generate();
    let bytes = &salt.as_bytes()[..8];
    let mut out = String::with_capacity(bytes.len() * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Validate the `?token=<hex>` query parameter in constant time.
/// Rejects missing, empty, bare, or duplicated `token` parameters.
fn is_valid_query_token(query: Option<&str>, expected_token: &str) -> bool {
    let Some(query) = query else {
        return false;
    };
    if expected_token.is_empty() {
        return false;
    }
    let mut found: Option<&str> = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("token", v)) => {
                if found.is_some() {
                    return false;
                }
                found = Some(v);
            }
            None if pair == "token" => return false,
            _ => {}
        }
    }
    found.is_some_and(|tok| {
        !tok.is_empty()
            && audioshare_protocol::crypto::ct_eq_bytes(tok.as_bytes(), expected_token.as_bytes())
    })
}

impl RunningWebListener {
    fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.accept_handle.take() {
            // Poke the listener once so a blocking accept wakes immediately.
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            let _ = h.join();
        }
    }
}

impl Drop for RunningWebListener {
    fn drop(&mut self) {
        self.stop();
    }
}

type WsClientList = Arc<Mutex<Vec<(usize, SyncSender<Pcm16Frame>)>>>;

/// Thread-safe hub attached to `HostEngine` for zero-overhead WebAudio fanout.
///
/// When no browser clients are connected, `has_clients()` is a single relaxed
/// atomic load (`false`), avoiding any locking or allocation on the RT TX thread.
pub struct WebListenerHub {
    has_clients: Arc<AtomicBool>,
    client_count: Arc<AtomicUsize>,
    next_client_id: Arc<AtomicUsize>,
    active_conn_threads: Arc<AtomicUsize>,
    clients: WsClientList,
    lifecycle: Mutex<()>,
    server: Mutex<Option<RunningWebListener>>,
}

impl Default for WebListenerHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WebListenerHub {
    pub fn new() -> Self {
        Self {
            has_clients: Arc::new(AtomicBool::new(false)),
            client_count: Arc::new(AtomicUsize::new(0)),
            next_client_id: Arc::new(AtomicUsize::new(1)),
            active_conn_threads: Arc::new(AtomicUsize::new(0)),
            clients: Arc::new(Mutex::new(Vec::new())),
            lifecycle: Mutex::new(()),
            server: Mutex::new(None),
        }
    }

    #[inline]
    pub fn has_clients(&self) -> bool {
        self.has_clients.load(Ordering::Relaxed)
    }

    pub fn client_count(&self) -> usize {
        self.client_count.load(Ordering::Relaxed)
    }

    pub fn token(&self) -> Option<String> {
        let guard = self.server.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|srv| srv.token.to_string())
    }

    pub fn url(&self, host_ip: &str) -> Option<String> {
        let guard = self.server.lock().unwrap_or_else(|e| e.into_inner());
        let srv = guard.as_ref()?;
        let port = srv.port;
        let token = &srv.token;
        let ip = host_ip.trim();
        if ip.contains(':') && !ip.starts_with('[') {
            Some(format!("http://[{}]:{}/?token={}", ip, port, token))
        } else {
            Some(format!("http://{}:{}/?token={}", ip, port, token))
        }
    }

    pub fn start(&self, port: u16) -> io::Result<u16> {
        let _lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_locked();

        let listener = TcpListener::bind(("0.0.0.0", port))?;
        let local_port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let token: Arc<str> = Arc::from(generate_ephemeral_token());
        let t_token = Arc::clone(&token);
        let running = Arc::new(AtomicBool::new(true));
        let t_running = Arc::clone(&running);
        let clients = Arc::clone(&self.clients);
        let client_count = Arc::clone(&self.client_count);
        let has_clients = Arc::clone(&self.has_clients);
        let next_client_id = Arc::clone(&self.next_client_id);
        let active_conns = Arc::clone(&self.active_conn_threads);

        let accept_handle = std::thread::Builder::new()
            .name("as-ultra-web-listener".into())
            .spawn(move || {
                while t_running.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // Enforce connection cap BEFORE spawning an OS thread
                            // so a slow-TCP flood cannot exhaust thread/memory limits.
                            let prev = active_conns.fetch_add(1, Ordering::AcqRel);
                            if prev >= MAX_CLIENTS {
                                active_conns.fetch_sub(1, Ordering::Relaxed);
                                let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                                let _ = stream.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                continue;
                            }
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            let t_clients = Arc::clone(&clients);
                            let t_count = Arc::clone(&client_count);
                            let t_has = Arc::clone(&has_clients);
                            let t_next_id = Arc::clone(&next_client_id);
                            let t_run = Arc::clone(&t_running);
                            let t_conn_token = Arc::clone(&t_token);
                            let guard = ConnGuard(Arc::clone(&active_conns));
                            if std::thread::Builder::new()
                                .name("as-ultra-web-client".into())
                                .spawn(move || {
                                    let _guard = guard;
                                    handle_connection(
                                        stream,
                                        t_run,
                                        t_conn_token,
                                        t_clients,
                                        t_count,
                                        t_has,
                                        t_next_id,
                                    );
                                })
                                .is_err()
                            {
                                // ConnGuard drops here and decrements `active_conns`.
                            }
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                clients.lock().unwrap_or_else(|e| e.into_inner()).clear();
                client_count.store(0, Ordering::Relaxed);
                has_clients.store(false, Ordering::Relaxed);
            })?;

        *self.server.lock().unwrap_or_else(|e| e.into_inner()) = Some(RunningWebListener {
            port: local_port,
            token,
            running,
            accept_handle: Some(accept_handle),
        });
        Ok(local_port)
    }

    pub fn stop(&self) {
        let _lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_locked();
    }

    fn stop_locked(&self) {
        if let Some(mut srv) = self.server.lock().unwrap_or_else(|e| e.into_inner()).take() {
            srv.stop();
        }
        self.clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.client_count.store(0, Ordering::Relaxed);
        self.has_clients.store(false, Ordering::Relaxed);
    }

    /// Push a single stereo `f32` subframe to all connected browser listeners.
    /// Zero heap allocation and strictly non-blocking (`try_lock` + `try_send`)
    /// so slow or disconnected browsers never stall the host RT TX thread.
    pub fn push_f32_subframe(&self, subframe: &[f32]) {
        self.push_f32_subframe_with_volume(subframe, 100);
    }

    /// Push a single stereo `f32` subframe scaled by the host master volume
    /// (`0..=100`, where `0` mutes browser listeners to digital silence).
    pub fn push_f32_subframe_with_volume(&self, subframe: &[f32], host_volume: u8) {
        if !self.has_clients() {
            return;
        }
        let Ok(mut guard) = self.clients.try_lock() else {
            return;
        };
        let frame = Pcm16Frame::from_f32_stereo_scaled(subframe, host_volume);
        guard.retain(|(_, tx)| match tx.try_send(frame) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => true,
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        });
        let count = guard.len();
        self.client_count.store(count, Ordering::Relaxed);
        self.has_clients.store(count > 0, Ordering::Relaxed);
    }
}

impl Drop for WebListenerHub {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<String> {
    const TOTAL_HEADER_DEADLINE: Duration = Duration::from_secs(2);
    let deadline = Instant::now() + TOTAL_HEADER_DEADLINE;
    let mut buf = vec![0u8; MAX_HTTP_REQUEST_BYTES];
    let mut used = 0usize;
    let mut header_end = None;
    while used < buf.len() {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        let n = match stream.read(&mut buf[used..]) {
            Ok(0) => return None,
            Ok(n) => n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        used += n;
        if let Some(pos) = buf[..used].windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            break;
        }
    }
    let end = header_end?;
    String::from_utf8(buf[..end].to_vec()).ok()
}

fn write_ws_frame(stream: &mut TcpStream, frame: &[u8], running: &AtomicBool) -> bool {
    const WRITE_DEADLINE: Duration = Duration::from_millis(50);
    let deadline = Instant::now() + WRITE_DEADLINE;
    let mut written = 0usize;
    while written < frame.len() {
        if !running.load(Ordering::Relaxed) {
            return false;
        }
        match stream.write(&frame[written..]) {
            Ok(0) => return false,
            Ok(n) => written += n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                if !running.load(Ordering::Relaxed) || Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
    true
}

fn header_values<'a>(req: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    req.lines()
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(move |line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then_some(v.trim())
        })
}

fn extract_header<'a>(req: &'a str, name: &str) -> Option<&'a str> {
    req.lines()
        .skip(1)
        .take_while(|line| !line.is_empty())
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then_some(v.trim())
        })
}

fn has_connection_upgrade(req: &str) -> bool {
    header_values(req, "connection").any(|val| {
        val.split(',')
            .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
    })
}

fn is_valid_ws_origin(req: &str) -> bool {
    let mut origins = header_values(req, "origin");
    let Some(origin) = origins.next() else {
        // Absent Origin header remains allowed for non-browser local/test clients.
        return true;
    };
    if origins.next().is_some() {
        return false;
    }

    let rest = if origin
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &origin[7..]
    } else if origin
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &origin[8..]
    } else {
        return false;
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }

    let mut hosts = header_values(req, "host");
    let Some(host) = hosts.next() else {
        return false;
    };
    if hosts.next().is_some() || host.is_empty() {
        return false;
    }

    authority.eq_ignore_ascii_case(host)
}

fn handle_connection(
    mut stream: TcpStream,
    running: Arc<AtomicBool>,
    expected_token: Arc<str>,
    clients: WsClientList,
    client_count: Arc<AtomicUsize>,
    has_clients: Arc<AtomicBool>,
    next_client_id: Arc<AtomicUsize>,
) {
    let Some(req) = read_http_request(&mut stream) else {
        return;
    };
    if !running.load(Ordering::Acquire) {
        return;
    }
    let mut first_line = req.lines().next().unwrap_or("").split_whitespace();
    let method = first_line.next().unwrap_or("");
    let path = first_line.next().unwrap_or("");
    let (route_path, query) = match path.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (path, None),
    };

    if method != "GET" {
        let _ = stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }

    match route_path {
        "/" | "/index.html" => {
            if !is_valid_query_token(query, &expected_token) {
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
            let body = EMBEDDED_PLAYER_HTML.as_bytes();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        }
        "/ws" => {
            if !is_valid_query_token(query, &expected_token) {
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
            let is_upgrade = extract_header(&req, "upgrade")
                .map(|v| v.eq_ignore_ascii_case("websocket"))
                .unwrap_or(false);
            let has_conn_upgrade = has_connection_upgrade(&req);
            let ws_key = extract_header(&req, "sec-websocket-key").filter(|v| !v.is_empty());
            let (true, true, Some(ws_key)) = (is_upgrade, has_conn_upgrade, ws_key) else {
                let _ = stream.write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            };
            let is_version_13 = extract_header(&req, "sec-websocket-version")
                .map(|v| v.trim() == "13")
                .unwrap_or(false);
            if !is_version_13 {
                let _ = stream.write_all(
                    b"HTTP/1.1 426 Upgrade Required\r\nSec-WebSocket-Version: 13\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
            if !is_valid_ws_origin(&req) {
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
            let client_id = next_client_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = mpsc::sync_channel::<Pcm16Frame>(CLIENT_QUEUE_CAP);
            {
                let mut guard = clients.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= MAX_CLIENTS {
                    let _ = stream.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return;
                }
                guard.push((client_id, tx));
                let count = guard.len();
                client_count.store(count, Ordering::Relaxed);
                has_clients.store(count > 0, Ordering::Relaxed);
            }

            let accept = ws_accept_key(ws_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept
            );
            if stream.write_all(resp.as_bytes()).is_ok() {
                // Non-blocking control reads so audio subframes are flushed immediately
                // without waiting on a 5 ms read timeout per frame.
                let _ = stream.set_nonblocking(true);
                let mut ctrl_buf = [0u8; 512];
                let mut ctrl_len = 0usize;
                'ws: while running.load(Ordering::Relaxed) {
                    let mut sent_any = false;
                    // Bound per-iteration audio drain so sustained audio never
                    // starves incoming WebSocket Ping/Close control frames.
                    for _ in 0..16 {
                        let Ok(pcm16) = rx.try_recv() else {
                            break;
                        };
                        let frame = encode_ws_server_frame(0x2, pcm16.as_bytes());
                        if !write_ws_frame(&mut stream, &frame, &running) {
                            break 'ws;
                        }
                        sent_any = true;
                    }

                    if ctrl_len < ctrl_buf.len() {
                        match stream.read(&mut ctrl_buf[ctrl_len..]) {
                            Ok(0) => break 'ws,
                            Ok(n) => {
                                ctrl_len += n;
                                let mut offset = 0usize;
                                while offset < ctrl_len {
                                    match parse_ws_client_control_frame_incremental(
                                        &ctrl_buf[offset..ctrl_len],
                                    ) {
                                        WsCtrlParse::Frame {
                                            opcode,
                                            payload,
                                            consumed,
                                        } => {
                                            offset += consumed;
                                            if opcode == 0x8 {
                                                let close = encode_ws_server_frame(0x8, &[]);
                                                let _ =
                                                    write_ws_frame(&mut stream, &close, &running);
                                                break 'ws;
                                            } else if opcode == 0x9 {
                                                // RFC 6455 §5.5.2: echo Ping application data in Pong.
                                                let pong = encode_ws_server_frame(0xA, &payload);
                                                if !write_ws_frame(&mut stream, &pong, &running) {
                                                    break 'ws;
                                                }
                                            }
                                        }
                                        WsCtrlParse::Incomplete => break,
                                        WsCtrlParse::Invalid => {
                                            // RFC 6455 §7.4.1: protocol error (1002) closes the connection
                                            // so subsequent stream bytes cannot desynchronize frame parsing.
                                            let close = encode_ws_server_frame(0x8, &[0x03, 0xEA]);
                                            let _ = write_ws_frame(&mut stream, &close, &running);
                                            break 'ws;
                                        }
                                    }
                                }
                                if offset > 0 {
                                    ctrl_buf.copy_within(offset..ctrl_len, 0);
                                    ctrl_len -= offset;
                                }
                            }
                            Err(ref e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::WouldBlock
                                        | io::ErrorKind::TimedOut
                                        | io::ErrorKind::Interrupted
                                ) => {}
                            Err(_) => break 'ws,
                        }
                    } else {
                        ctrl_len = 0;
                    }

                    if !sent_any {
                        match rx.recv_timeout(Duration::from_millis(10)) {
                            Ok(pcm16) => {
                                let frame = encode_ws_server_frame(0x2, pcm16.as_bytes());
                                if !write_ws_frame(&mut stream, &frame, &running) {
                                    break 'ws;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break 'ws,
                        }
                    }
                }
            }

            let mut guard = clients.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|(id, _)| *id != client_id);
            let count = guard.len();
            client_count.store(count, Ordering::Relaxed);
            has_clients.store(count > 0, Ordering::Relaxed);
        }
        _ => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rfc6455_ws_accept_key_vector() {
        // Official RFC 6455 Section 1.3 test vector.
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        assert_eq!(ws_accept_key(key), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn test_encode_ws_server_frame_lengths() {
        let small = encode_ws_server_frame(0x2, &[1, 2, 3, 4]);
        assert_eq!(small[0], 0x82);
        assert_eq!(small[1], 4);
        assert_eq!(&small[2..], &[1, 2, 3, 4]);

        let medium_payload = vec![0xAAu8; 480];
        let med = encode_ws_server_frame(0x2, &medium_payload);
        assert_eq!(med[0], 0x82);
        assert_eq!(med[1], 126);
        assert_eq!(u16::from_be_bytes([med[2], med[3]]), 480);
        assert_eq!(&med[4..], &medium_payload[..]);
    }

    #[test]
    fn test_f32_stereo_to_pcm16_le_clamps_and_sanitizes() {
        let bytes = f32_stereo_to_pcm16_le(&[0.0, 1.0, -1.0, 2.5, f32::NAN]);
        assert_eq!(bytes.len(), 10);
        assert_eq!(i16::from_le_bytes([bytes[0], bytes[1]]), 0);
        assert_eq!(i16::from_le_bytes([bytes[2], bytes[3]]), 32767);
        assert_eq!(i16::from_le_bytes([bytes[4], bytes[5]]), -32767);
        assert_eq!(i16::from_le_bytes([bytes[6], bytes[7]]), 32767);
        assert_eq!(i16::from_le_bytes([bytes[8], bytes[9]]), 0);
    }

    #[test]
    fn test_parse_ws_client_control_frame_unmasks_ping_payload() {
        let mask = [0x37u8, 0xFA, 0x21, 0x3D];
        let app = b"ping";
        let mut frame = vec![0x89u8, 0x80 | app.len() as u8];
        frame.extend_from_slice(&mask);
        for (i, &b) in app.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        assert_eq!(
            parse_ws_client_control_frame(&frame),
            Some((0x9, b"ping".to_vec()))
        );
        // Unmasked client frame must be rejected per RFC 6455.
        assert_eq!(parse_ws_client_control_frame(&[0x89, 0x00, 0, 0, 0, 0]), None);
    }

    #[test]
    fn test_pcm16_frame_respects_host_mute_and_volume_scaling() {
        let input = [0.5f32, -0.5, 1.0, -1.0];
        let muted = Pcm16Frame::from_f32_stereo_scaled(&input, 0);
        assert_eq!(muted.as_bytes(), &[0u8; 8]);

        let half = Pcm16Frame::from_f32_stereo_scaled(&input, 50);
        let half_s0 = i16::from_le_bytes([half.as_bytes()[0], half.as_bytes()[1]]);
        let half_s2 = i16::from_le_bytes([half.as_bytes()[4], half.as_bytes()[5]]);
        assert!((half_s0 - 8192).abs() <= 1, "expected ~8192 at 50% vol, got {half_s0}");
        assert!((half_s2 - 16384).abs() <= 1, "expected ~16384 at 50% vol, got {half_s2}");

        let unity = Pcm16Frame::from_f32_stereo(&input);
        let full = Pcm16Frame::from_f32_stereo_scaled(&input, 100);
        assert_eq!(unity.as_bytes(), full.as_bytes());
    }

    #[test]
    fn test_read_http_request_rejects_oversized_unterminated_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // Oversized payload with no CRLF-CRLF terminator must be rejected.
        let writer = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            let junk = vec![b'A'; MAX_HTTP_REQUEST_BYTES + 64];
            let _ = s.write_all(&junk);
        });
        let (mut server_stream, _) = listener.accept().unwrap();
        assert!(read_http_request(&mut server_stream).is_none());
        let _ = writer.join();

        // Properly terminated HTTP request succeeds.
        let writer2 = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            let _ = s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        });
        let (mut server_stream2, _) = listener.accept().unwrap();
        let req = read_http_request(&mut server_stream2).expect("valid HTTP header");
        assert!(req.starts_with("GET / HTTP/1.1"));
        let _ = writer2.join();
    }

    #[test]
    fn test_write_ws_frame_respects_running_flag_and_writes_complete_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            let mut buf = [0u8; 6];
            s.read_exact(&mut buf).unwrap();
            buf
        });
        let (mut server_stream, _) = listener.accept().unwrap();
        let running = AtomicBool::new(true);
        let frame = encode_ws_server_frame(0x2, &[1, 2, 3, 4]);
        assert!(write_ws_frame(&mut server_stream, &frame, &running));
        assert_eq!(client.join().unwrap(), frame.as_slice());

        running.store(false, Ordering::Release);
        assert!(!write_ws_frame(&mut server_stream, &frame, &running));
    }

    #[test]
    fn extract_header_stops_at_header_terminator() {
        let req = "GET /ws HTTP/1.1\r\nHost: localhost\r\n\r\nUpgrade: websocket\r\nSec-WebSocket-Key: spoofed\r\n";
        assert_eq!(extract_header(req, "host"), Some("localhost"));
        assert_eq!(extract_header(req, "upgrade"), None);
        assert_eq!(extract_header(req, "sec-websocket-key"), None);
    }

    #[test]
    fn incremental_ws_control_parser_handles_split_and_coalesced_frames() {
        // Masked Ping ("hi") + Masked Close (empty)
        let mask = [0x11, 0x22, 0x33, 0x44];
        let mut combined = vec![0x89, 0x82, mask[0], mask[1], mask[2], mask[3], b'h' ^ mask[0], b'i' ^ mask[1]];
        combined.extend_from_slice(&[0x88, 0x80, 0x01, 0x02, 0x03, 0x04]);

        // Split mid-frame -> Incomplete
        assert!(matches!(
            parse_ws_client_control_frame_incremental(&combined[..4]),
            WsCtrlParse::Incomplete
        ));
        // Coalesced -> first frame Ping, then Close
        match parse_ws_client_control_frame_incremental(&combined) {
            WsCtrlParse::Frame { opcode, payload, consumed } => {
                assert_eq!(opcode, 0x9);
                assert_eq!(payload, b"hi");
                match parse_ws_client_control_frame_incremental(&combined[consumed..]) {
                    WsCtrlParse::Frame { opcode: op2, payload: p2, consumed: c2 } => {
                        assert_eq!(op2, 0x8);
                        assert!(p2.is_empty());
                        assert_eq!(consumed + c2, combined.len());
                    }
                    _ => panic!("expected coalesced close frame"),
                }
            }
            _ => panic!("expected ping frame"),
        }
    }

    const TEST_TOKEN: &str = "0123456789abcdef";

    fn send_http_request(req: &str) -> String {
        send_http_request_with_token(req, TEST_TOKEN)
    }

    fn send_http_request_with_token(req: &str, expected_token: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let token: Arc<str> = Arc::from(expected_token);
        let clients: WsClientList = Arc::new(Mutex::new(Vec::new()));
        let client_count = Arc::new(AtomicUsize::new(0));
        let has_clients = Arc::new(AtomicBool::new(false));
        let next_client_id = Arc::new(AtomicUsize::new(1));

        let r = Arc::clone(&running);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_connection(
                stream,
                r,
                token,
                clients,
                client_count,
                has_clients,
                next_client_id,
            );
        });

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(req.as_bytes()).unwrap();

        let mut buf = Vec::new();
        let mut tmp = [0u8; 512];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match client.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(_) => break,
            }
        }
        running.store(false, Ordering::Release);
        drop(client);
        let _ = server.join();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn ws_handshake_connection_header_validation() {
        let missing = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(missing).starts_with("HTTP/1.1 400 Bad Request"));

        let wrong = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: keep-alive\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(wrong).starts_with("HTTP/1.1 400 Bad Request"));

        let multiline = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: keep-alive\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        let resp = send_http_request(multiline);
        assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols"), "got: {resp}");
    }

    #[test]
    fn ws_handshake_version_validation() {
        let missing = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
        let resp = send_http_request(missing);
        assert!(resp.starts_with("HTTP/1.1 426 Upgrade Required"), "got: {resp}");
        assert!(resp.contains("Sec-WebSocket-Version: 13"), "got: {resp}");

        let wrong = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 8\r\n\r\n";
        let resp2 = send_http_request(wrong);
        assert!(resp2.starts_with("HTTP/1.1 426 Upgrade Required"), "got: {resp2}");
        assert!(resp2.contains("Sec-WebSocket-Version: 13"), "got: {resp2}");
    }

    #[test]
    fn ws_handshake_origin_cswsh_validation() {
        let cases_403 = [
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: http://evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: null\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: http://127.0.0.1:8080\r\nOrigin: http://evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: http://127.0.0.1@evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: http:/é\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: https:/é\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            "GET /ws?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nHost: evil.example\r\nOrigin: http://127.0.0.1:8080\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        ];
        for req in cases_403 {
            let resp = send_http_request(req);
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "req={req:?} got={resp:?}");
        }

        let same_ipv4 = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Origin: http://127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(same_ipv4).starts_with("HTTP/1.1 101 Switching Protocols"));

        let same_ipv6 = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: [::1]:8080\r\n\
            Origin: http://[::1]:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(same_ipv6).starts_with("HTTP/1.1 101 Switching Protocols"));
    }

    #[test]
    fn query_string_routes_cleanly() {
        let html_req = "GET /?v=1&token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n";
        let html_resp = send_http_request(html_req);
        assert!(html_resp.starts_with("HTTP/1.1 200 OK"), "got: {html_resp}");

        let ws_req = "GET /ws?v=1&token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        let ws_resp = send_http_request(ws_req);
        assert!(ws_resp.starts_with("HTTP/1.1 101 Switching Protocols"), "got: {ws_resp}");
    }

    #[test]
    fn embedded_html_preserves_connection_error_on_close() {
        assert!(EMBEDDED_PLAYER_HTML.contains("let hadError = false;"));
        assert!(EMBEDDED_PLAYER_HTML.contains("function stop(statusText)"));
        assert!(EMBEDDED_PLAYER_HTML.contains("setStatus(statusText || 'Idle', 0);"));
        assert!(EMBEDDED_PLAYER_HTML.contains("stop('Connection error');"));
        assert!(EMBEDDED_PLAYER_HTML.contains("hadError = true; setStatus('Connection error', 0);"));
        assert!(EMBEDDED_PLAYER_HTML.contains("if (ctx) stop(hadError ? 'Connection error' : 'Idle');"));
        assert!(EMBEDDED_PLAYER_HTML.contains("new URLSearchParams(location.search).get('token')"));
        assert!(EMBEDDED_PLAYER_HTML.contains("`${proto}//${location.host}/ws${wsQuery}`"));
    }

    #[test]
    fn ephemeral_token_guard_rejects_missing_wrong_or_duplicate_tokens() {
        assert!(!is_valid_query_token(None, TEST_TOKEN));
        assert!(!is_valid_query_token(Some(""), TEST_TOKEN));
        assert!(!is_valid_query_token(Some("token="), TEST_TOKEN));
        assert!(!is_valid_query_token(Some("token=deadbeefdeadbeef"), TEST_TOKEN));
        assert!(!is_valid_query_token(
            Some("token=0123456789abcdef&token=0123456789abcdef"),
            TEST_TOKEN
        ));
        assert!(is_valid_query_token(
            Some("token=0123456789abcdef"),
            TEST_TOKEN
        ));
        assert!(is_valid_query_token(
            Some("v=1&token=0123456789abcdef"),
            TEST_TOKEN
        ));

        let html_no_tok = "GET / HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n";
        assert!(send_http_request(html_no_tok).starts_with("HTTP/1.1 403 Forbidden"));

        let html_bad_tok = "GET /?token=bad HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n";
        assert!(send_http_request(html_bad_tok).starts_with("HTTP/1.1 403 Forbidden"));

        let ws_no_tok = "GET /ws HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(ws_no_tok).starts_with("HTTP/1.1 403 Forbidden"));

        let ws_bad_tok = "GET /ws?token=deadbeefdeadbeef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(ws_bad_tok).starts_with("HTTP/1.1 403 Forbidden"));

        let ws_dup_tok = "GET /ws?token=0123456789abcdef&token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request(ws_dup_tok).starts_with("HTTP/1.1 403 Forbidden"));

        // Bare duplicate `token` without `=`, empty duplicate, double-?, uppercase, percent-encoded, fragment, off-by-one length
        for bad_q in [
            "token=0123456789abcdef&token",
            "token&token=0123456789abcdef",
            "token=0123456789abcdef&token=",
            "?token=0123456789abcdef",
            "token=0123456789ABCDEF",
            "token=%30123456789abcdef",
            "token=0123456789abcdef#frag",
            "token=0123456789abcde",
            "token=0123456789abcdef0",
        ] {
            assert!(
                !is_valid_query_token(Some(bad_q), TEST_TOKEN),
                "expected rejection for query={bad_q:?}"
            );
        }

        // /index.html requires valid token and sets Referrer-Policy + Cache-Control
        let idx_no_tok = "GET /index.html HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n";
        let idx_no_tok_resp = send_http_request(idx_no_tok);
        assert!(idx_no_tok_resp.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(idx_no_tok_resp.contains("Connection: close"));

        let idx_ok = "GET /index.html?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n";
        let idx_ok_resp = send_http_request(idx_ok);
        assert!(idx_ok_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(idx_ok_resp.contains("Referrer-Policy: no-referrer"));
        assert!(idx_ok_resp.contains("Cache-Control: no-store"));

        // Path normalization variants must 404 even with a valid token
        for bad_path in ["/ws/", "//ws", "/./ws", "//"] {
            let req = format!(
                "GET {bad_path}?token=0123456789abcdef HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n"
            );
            assert!(
                send_http_request(&req).starts_with("HTTP/1.1 404 Not Found"),
                "expected 404 for {bad_path}"
            );
        }

        let ws_ok = "GET /ws?token=0123456789abcdef HTTP/1.1\r\n\
            Host: 127.0.0.1:8080\r\n\
            Upgrade: websocket\r\n\
            Connection: Upgrade\r\n\
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
            Sec-WebSocket-Version: 13\r\n\r\n";
        assert!(send_http_request_with_token(ws_ok, TEST_TOKEN)
            .starts_with("HTTP/1.1 101 Switching Protocols"));
    }

    #[test]
    fn ephemeral_token_rotates_on_restart_and_formats_urls() {
        let hub = WebListenerHub::new();
        assert!(hub.token().is_none());
        let p1 = hub.start(0).expect("first start");
        let t1 = hub.token().expect("token after start");
        assert_eq!(t1.len(), 16);
        assert!(t1.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(
            hub.url("127.0.0.1").as_deref(),
            Some(format!("http://127.0.0.1:{p1}/?token={t1}").as_str())
        );
        assert_eq!(
            hub.url("::1").as_deref(),
            Some(format!("http://[::1]:{p1}/?token={t1}").as_str())
        );

        let p2 = hub.start(0).expect("second start");
        let t2 = hub.token().expect("token after restart");
        assert_ne!(t1, t2, "token must rotate on every start()");

        // Old token t1 must be rejected with 403 on the restarted listener.
        let mut old_tok_conn = TcpStream::connect(("127.0.0.1", p2)).expect("connect restarted listener");
        old_tok_conn
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        old_tok_conn
            .write_all(
                format!(
                    "GET /?token={t1} HTTP/1.1\r\nHost: 127.0.0.1:{p2}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut resp = String::new();
        old_tok_conn.read_to_string(&mut resp).unwrap();
        assert!(
            resp.starts_with("HTTP/1.1 403 Forbidden"),
            "old token t1 should be rejected after restart, got: {resp}"
        );

        hub.stop();
        assert!(hub.token().is_none());
    }

    #[test]
    fn web_listener_concurrent_and_repeated_start_stop_cleans_up() {
        let hub = Arc::new(WebListenerHub::new());
        // Back-to-back start on port 0 replaces the previous listener cleanly.
        let p1 = hub.start(0).expect("first start");
        assert!(p1 > 0);
        let p2 = hub.start(0).expect("second start");
        assert!(p2 > 0);
        assert!(hub.url("127.0.0.1").is_some());

        // Concurrent starts serialized by lifecycle mutex must never leak or panic.
        let mut handles = Vec::new();
        for _ in 0..4 {
            let h = Arc::clone(&hub);
            handles.push(std::thread::spawn(move || {
                let port = h.start(0).expect("concurrent start");
                assert!(port > 0);
            }));
        }
        for handle in handles {
            handle.join().expect("start thread panicked");
        }

        let final_port = hub
            .url("127.0.0.1")
            .and_then(|u| {
                u.split('?')
                    .next()
                    .and_then(|base| base.rsplit(':').next())
                    .and_then(|s| s.trim_end_matches('/').parse::<u16>().ok())
            })
            .expect("final port present");
        hub.stop();
        assert!(hub.url("127.0.0.1").is_none());
        // Listener socket must be closed after stop.
        assert!(
            TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], final_port)),
                Duration::from_millis(200),
            )
            .is_err(),
            "listener port {final_port} remained open after stop()"
        );
    }
}
