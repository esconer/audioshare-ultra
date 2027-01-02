use std::sync::Condvar;

use super::*;

/// Initial interval between ADB reverse-tunnel reconnect attempts after the TCP
/// stream hits EOF or an error (a USB cable yank silently kills `adb reverse`).
pub(crate) const ADB_TCP_RECONNECT_INTERVAL: Duration = Duration::from_millis(400);

/// Maximum interval between ADB reverse-tunnel reconnect attempts under
/// sustained failure so the supervisor never polls indefinitely at 400 ms.
pub(crate) const ADB_TCP_RECONNECT_MAX_INTERVAL: Duration = Duration::from_millis(10_000);

/// Minimum healthy session duration that resets reconnect backoff even when the
/// host sent zero frames (e.g., muted / DTX idle period), without resetting on
/// immediate-EOF spin loops.
pub(crate) const ADB_HEALTHY_SESSION_MIN_DURATION: Duration = Duration::from_secs(5);

#[inline]
pub(crate) fn should_reset_adb_backoff(exchanged_frame: bool, session_duration: Duration) -> bool {
    exchanged_frame || session_duration >= ADB_HEALTHY_SESSION_MIN_DURATION
}

/// Creates the bounded exponential backoff state machine used by
/// [`AdbTcpClientBridge`]'s supervisor loop (400 ms doubling up to 10 s).
#[inline]
pub(crate) fn adb_reconnect_backoff() -> crate::rebind::RebindBackoff {
    crate::rebind::RebindBackoff::new(
        ADB_TCP_RECONNECT_INTERVAL.as_millis() as u64,
        ADB_TCP_RECONNECT_MAX_INTERVAL.as_millis() as u64,
    )
}

/// Upper bound on completing one length-prefixed TCP frame. Each `read` on the
/// tunnel is itself capped by the 200 ms socket read timeout, so the deadline
/// must span several timeout cycles to tolerate a slow/stalled peer.
pub(crate) const ADB_FRAME_READ_DEADLINE: Duration = Duration::from_millis(1_000);

/// Enable `TCP_QUICKACK` on Linux/Android so small length-prefixed ADB control
/// and feedback frames are ACKed immediately instead of waiting on delayed-ACK
/// timers (40 ms). Best-effort: ignores non-fatal socket option errors.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn enable_tcp_quickack(stream: &TcpStream) {
    use std::os::fd::AsRawFd;
    let on: libc::c_int = 1;
    // SAFETY: `stream.as_raw_fd()` is a live TCP socket owned by `stream`,
    // `on` is a properly aligned initialized `c_int`, and its byte length is
    // passed accurately to `setsockopt`.
    unsafe {
        let _ = libc::setsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_QUICKACK,
            (&on as *const libc::c_int).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn enable_tcp_quickack(_stream: &TcpStream) {}

/// Read a 2-byte big-endian frame length prefix while allowing the ADB TCP
/// tunnel to remain idle between frames (`filled == 0`, e.g. when the host
/// mutes the client or pauses audio) without disconnecting every 1.0 s.
/// Once the first byte of a frame arrives (`filled == 1`), enforces
/// `ADB_FRAME_READ_DEADLINE` so a half-open stalled peer still times out.
pub(crate) fn read_frame_len_interruptible<T: Read>(
    reader: &mut T,
    alive: &AtomicBool,
    running: &AtomicBool,
) -> std::io::Result<u16> {
    let mut len_buf = [0u8; 2];
    let mut filled = 0usize;
    let mut partial_deadline: Option<Instant> = None;
    while filled < 2 {
        if !alive.load(Ordering::Relaxed) || !running.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ADB TCP client bridge stopping",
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
                    partial_deadline = Some(Instant::now() + ADB_FRAME_READ_DEADLINE);
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                if let Some(dl) = partial_deadline {
                    if Instant::now() >= dl {
                        return Err(std::io::Error::new(
                            e.kind(),
                            "timed out waiting for the remainder of an ADB TCP length prefix",
                        ));
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(u16::from_be_bytes(len_buf))
}

/// Fill `buf` completely from `reader`, tolerating `WouldBlock`/`TimedOut`
/// without discarding bytes already read.
///
/// `Read::read_exact` returns on a timeout and leaves partially-filled bytes in
/// `buf`; the old ADB reader ignored that error and restarted the frame into the
/// same buffer, corrupting the big-endian `u16` length prefix. This loop keeps
/// track of how many bytes are already in `buf` and resumes exactly where it stopped.
#[cfg(test)]
pub(crate) fn read_exact_interruptible<T: Read>(
    reader: &mut T,
    buf: &mut [u8],
    deadline: Instant,
) -> std::io::Result<()> {
    static ALWAYS_TRUE: AtomicBool = AtomicBool::new(true);
    read_exact_interruptible_checked(reader, buf, deadline, &ALWAYS_TRUE, &ALWAYS_TRUE)
}

pub(crate) fn read_exact_interruptible_checked<T: Read>(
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
                "ADB TCP reader stopped mid-frame",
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
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        e.kind(),
                        "timed out waiting for the remainder of an ADB TCP frame",
                    ));
                }
                // Retry, preserving `filled` bytes already in `buf`.
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write one length-prefixed feedback/control frame to the ADB TCP tunnel.
///
/// Transient `WouldBlock`/`TimedOut`/`Interrupted` before any byte of the frame
/// hits the wire drops the stale feedback packet cleanly instead of tearing down
/// the healthy audio RX TCP session. Once a partial frame has been written,
/// finishes it up to `deadline` so big-endian framing is never corrupted.
pub(crate) fn write_adb_feedback_frame<W: Write>(
    writer: &mut W,
    frame: &[u8],
    deadline: Instant,
) -> bool {
    let mut written = 0usize;
    while written < frame.len() {
        match writer.write(&frame[written..]) {
            Ok(0) => return false,
            Ok(n) => written += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                if written == 0 {
                    // Nothing entered the stream yet: drop this stale feedback
                    // packet cleanly without disturbing TCP framing or RX.
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

/// Loopback TCP↔UDP bridge for `adb reverse tcp:P tcp:P`. When the configured
/// server is loopback and a TCP listener is reachable, ClientEngine's UDP
/// datagrams are tunnelled over `TCP_NODELAY` to that listener instead of being
/// sent as plain loopback UDP. Both directions use `[u16_be len][datagram]`.
///
/// The initial connect is synchronous and bounded to 150 ms so plain loopback
/// UDP (no ADB tunnel) falls through immediately. From then on a supervisor
/// thread owns the TCP stream and reconnects every 400 ms on EOF/error until
/// the bridge is dropped.
/// Cloneable handle that stops an active [`AdbTcpClientBridge`] supervisor
/// (e.g. after USB -> Wi-Fi cord-pull failover so the bridge stops polling
/// loopback and cannot reconnect to a stale UDP port on USB replug).
#[derive(Clone)]
pub(crate) struct AdbBridgeStopHandle {
    running: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    active_tcp: Arc<Mutex<Option<TcpStream>>>,
}

impl AdbBridgeStopHandle {
    pub(crate) fn stop(&self) {
        self.running.store(false, Ordering::Release);
        {
            let (lock, cvar) = &*self.wake;
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            cvar.notify_all();
        }
        if let Some(stream) = self
            .active_tcp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

/// Connect to an `adb reverse` loopback TCP listener while rejecting Linux's
/// TCP simultaneous-open self-connect (`local_addr == peer_addr`).
///
/// When `server_addr.port()` falls in the OS ephemeral port range (e.g.
/// `32768..60999` on Linux), `TcpStream::connect_timeout(127.0.0.1:P)` can
/// randomly draw `P` as its own ephemeral source port and complete a loopback
/// TCP handshake to *itself* with no listener present. Rejecting
/// `local_addr == peer_addr` prevents false-positive ADB tunnel detection on
/// local UDP ports.
pub(crate) fn connect_adb_tcp_filtered(
    server_addr: SocketAddr,
    timeout: Duration,
) -> std::io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&server_addr, timeout)?;
    if let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) {
        if local == peer {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "rejected loopback TCP self-connect (local_addr == peer_addr)",
            ));
        }
    }
    Ok(stream)
}

pub(crate) struct AdbTcpClientBridge {
    running: Arc<AtomicBool>,
    link_lost: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    pub(crate) local_udp_addr: SocketAddr,
    active_tcp: Arc<Mutex<Option<TcpStream>>>,
    wake_udp: Option<UdpSocket>,
    supervisor_handle: Option<std::thread::JoinHandle<()>>,
}

impl AdbTcpClientBridge {
    /// Returns a shared flag set to `true` immediately when the active ADB TCP
    /// tunnel drops with EOF/error (before the 400 ms reconnect sleep).
    pub(crate) fn link_lost_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.link_lost)
    }

    /// Returns a handle that stops the bridge supervisor immediately.
    pub(crate) fn stop_handle(&self) -> AdbBridgeStopHandle {
        AdbBridgeStopHandle {
            running: Arc::clone(&self.running),
            wake: Arc::clone(&self.wake),
            active_tcp: Arc::clone(&self.active_tcp),
        }
    }

    /// Returns whether the supervisor has observed a link loss since the last
    /// successful TCP session connect.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_link_lost(&self) -> bool {
        self.link_lost.load(Ordering::Acquire)
    }

    pub(crate) fn try_connect(server_addr: SocketAddr, client_udp_port: u16) -> Option<Self> {
        if !server_addr.ip().is_loopback() {
            return None;
        }
        // On desktop, fail immediately when no ADB reverse TCP listener exists
        // so normal localhost UDP clients/tests do not pay a reconnect-loop
        // penalty. On Android, 127.0.0.1 is exclusively the `adb reverse`
        // USB tunnel (never a local UDP host), so always start the supervisor
        // even if `adb reverse` has not finished setting up yet.
        #[cfg(not(target_os = "android"))]
        let probe = Some(
            connect_adb_tcp_filtered(server_addr, Duration::from_millis(300)).ok()?,
        );
        #[cfg(target_os = "android")]
        let probe = connect_adb_tcp_filtered(server_addr, Duration::from_millis(150)).ok();

        // Stable UDP endpoint handed to ClientEngine. Match the address family
        // of `server_addr` so both `127.0.0.1` and `[::1]` work cleanly across
        // IPv4/IPv6 sockets without cross-family send errors.
        let loopback_ip = if server_addr.is_ipv6() {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        } else {
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let udp_base = UdpSocket::bind(SocketAddr::new(loopback_ip, 0)).ok()?;
        let local_udp_addr = udp_base.local_addr().ok()?;
        // Apply DSCP/WMM marking and keep the full 1 MiB SO_RCVBUF/SO_SNDBUF
        // headroom on the bridge loopback socket (`udp_tx` forwards audio to
        // ClientEngine; `udp_rx` forwards feedback/commands to TCP and drains
        // stale datagrams on reconnect below).
        let _ = configure_realtime_udp_socket(&udp_base);
        let wake_udp = udp_base.try_clone().ok();
        // A bounded read lets the supervisor join the per-session out thread
        // promptly on yank/shutdown instead of blocking forever in recv().
        let _ = udp_base.set_read_timeout(Some(Duration::from_millis(200)));

        let running = Arc::new(AtomicBool::new(true));
        let link_lost = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));
        let active_tcp = Arc::new(Mutex::new(None));
        let run_supervisor = Arc::clone(&running);
        let link_lost_sup = Arc::clone(&link_lost);
        let wake_sup = Arc::clone(&wake);
        let active_tcp_sup = Arc::clone(&active_tcp);
        let server_addr_clone = server_addr;
        let supervisor_handle = std::thread::Builder::new()
            .name("as-ultra-adb-cli-supervisor".into())
            .spawn(move || {
                let client_addr = SocketAddr::new(loopback_ip, client_udp_port);
                // Reuse the probe as the first session when already connected.
                let mut pending_stream = probe;
                let mut next_connect = Instant::now();
                let mut reconnect_backoff = adb_reconnect_backoff();
                let mut first_connect = true;

                while run_supervisor.load(Ordering::Acquire) {
                    let tcp_reader = if let Some(stream) = pending_stream.take() {
                        stream
                    } else {
                        let now = Instant::now();
                        if now < next_connect {
                            let (lock, cvar) = &*wake_sup;
                            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if run_supervisor.load(Ordering::Acquire) {
                                let _ = cvar.wait_timeout(guard, next_connect - now);
                            }
                            continue;
                        }
                        match connect_adb_tcp_filtered(
                            server_addr_clone,
                            Duration::from_millis(150),
                        ) {
                            Ok(stream) => stream,
                            Err(_) => {
                                next_connect = Instant::now() + reconnect_backoff.next_delay();
                                continue;
                            }
                        }
                    };
                    if !run_supervisor.load(Ordering::Acquire) {
                        break;
                    }
                    // Drain stale feedback/media commands queued in `udp_base`
                    // only on reconnects; on the initial connect `ClientEngine`
                    // may already have posted its unauthenticated `HELLO`.
                    if !first_connect && udp_base.set_nonblocking(true).is_ok() {
                        let mut discard = [0u8; MAX_SAFE_UDP_PAYLOAD];
                        while udp_base.recv(&mut discard).is_ok() {}
                        if udp_base.set_nonblocking(false).is_err() {
                            next_connect = Instant::now() + reconnect_backoff.next_delay();
                            continue;
                        }
                        let _ = udp_base.set_read_timeout(Some(Duration::from_millis(200)));
                    }
                    first_connect = false;
                    if !run_supervisor.load(Ordering::Acquire) {
                        break;
                    }
                    link_lost_sup.store(false, Ordering::Release);
                    let _ = tcp_reader.set_nodelay(true);
                    let sock_ref = socket2::SockRef::from(&tcp_reader);
                    let _ = sock_ref.set_send_buffer_size(32_768);
                    let _ = sock_ref.set_recv_buffer_size(32_768);
                    enable_tcp_quickack(&tcp_reader);
                    let _ = tcp_reader.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = tcp_reader.set_write_timeout(Some(Duration::from_millis(250)));
                    if let Ok(shutdown_handle) = tcp_reader.try_clone() {
                        *active_tcp_sup.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(shutdown_handle);
                    }
                    let (mut tcp_writer, udp_tx, udp_rx) = match (
                        tcp_reader.try_clone(),
                        udp_base.try_clone(),
                        udp_base.try_clone(),
                    ) {
                        (Ok(tw), Ok(utx), Ok(urx)) => (tw, utx, urx),
                        _ => {
                            *active_tcp_sup.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            next_connect = Instant::now() + reconnect_backoff.next_delay();
                            continue;
                        }
                    };
                    // One TCP session: two short-lived I/O threads. Either
                    // side ending the session (EOF/error) drops `session_alive`
                    // so the supervisor can join them and reconnect.
                    let session_started = Instant::now();
                    let session_alive = Arc::new(AtomicBool::new(true));
                    let exchanged_frame = Arc::new(AtomicBool::new(false));
                    let alive_in = Arc::clone(&session_alive);
                    let exchanged_in = Arc::clone(&exchanged_frame);
                    let run_in = Arc::clone(&run_supervisor);
                    let wake_in = Arc::clone(&wake_sup);
                    let in_handle = std::thread::Builder::new()
                        .name("as-ultra-adb-cli-in".into())
                        .spawn(move || {
                            let _rt_guard = RealtimeThreadGuard::enter();
                            let mut buffered_tcp = std::io::BufReader::with_capacity(8192, tcp_reader);
                            let mut pkt = [0u8; MAX_SAFE_UDP_PAYLOAD];
                            while alive_in.load(Ordering::Relaxed) && run_in.load(Ordering::Relaxed)
                            {
                                match read_frame_len_interruptible(
                                    &mut buffered_tcp,
                                    &alive_in,
                                    &run_in,
                                ) {
                                    Ok(raw_len) => {
                                        let len = raw_len as usize;
                                        if len == 0 || len > pkt.len() {
                                            break;
                                        }
                                        if read_exact_interruptible_checked(
                                            &mut buffered_tcp,
                                            &mut pkt[..len],
                                            Instant::now() + ADB_FRAME_READ_DEADLINE,
                                            &alive_in,
                                            &run_in,
                                        )
                                        .is_err()
                                        {
                                            break;
                                        }
                                        exchanged_in.store(true, Ordering::Release);
                                        enable_tcp_quickack(buffered_tcp.get_ref());
                                        let _ = udp_tx.send_to(&pkt[..len], client_addr);
                                    }
                                    Err(_) => break,
                                }
                            }
                            alive_in.store(false, Ordering::Release);
                            let (lock, cvar) = &*wake_in;
                            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            cvar.notify_all();
                        })
                        .ok();

                    let alive_out = Arc::clone(&session_alive);
                    let run_out = Arc::clone(&run_supervisor);
                    let wake_out = Arc::clone(&wake_sup);
                    let out_handle = std::thread::Builder::new()
                        .name("as-ultra-adb-cli-out".into())
                        .spawn(move || {
                            let _rt_guard = RealtimeThreadGuard::enter();
                            let mut framed = [0u8; 2 + MAX_SAFE_UDP_PAYLOAD];
                            while alive_out.load(Ordering::Relaxed) && run_out.load(Ordering::Relaxed)
                            {
                                match udp_rx.recv(&mut framed[2..]) {
                                    Ok(len) if len > 0 && len <= MAX_SAFE_UDP_PAYLOAD => {
                                        framed[0..2].copy_from_slice(&(len as u16).to_be_bytes());
                                        if !write_adb_feedback_frame(
                                            &mut tcp_writer,
                                            &framed[..2 + len],
                                            Instant::now() + ADB_FRAME_READ_DEADLINE,
                                        ) {
                                            break;
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(ref e)
                                        if e.kind() == std::io::ErrorKind::WouldBlock
                                            || e.kind() == std::io::ErrorKind::TimedOut
                                            || e.kind() == std::io::ErrorKind::Interrupted => {}
                                    Err(_) => break,
                                }
                            }
                            // Session end: wake the paired reader, which may
                            // still be parked in a bounded TCP read. Shutting
                            // down the writer clone breaks that wait so the
                            // supervisor can join and reconnect promptly.
                            let _ = tcp_writer.shutdown(std::net::Shutdown::Both);
                            alive_out.store(false, Ordering::Release);
                            let (lock, cvar) = &*wake_out;
                            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            cvar.notify_all();
                        })
                        .ok();

                    if in_handle.is_none() || out_handle.is_none() {
                        session_alive.store(false, Ordering::Release);
                    } else {
                        let (lock, cvar) = &*wake_sup;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while session_alive.load(Ordering::Acquire)
                            && run_supervisor.load(Ordering::Acquire)
                        {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    session_alive.store(false, Ordering::Release);
                    if run_supervisor.load(Ordering::Acquire) {
                        link_lost_sup.store(true, Ordering::Release);
                    }
                    if let Some(stream) = active_tcp_sup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                    }
                    if let Some(h) = in_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = out_handle {
                        let _ = udp_base.send_to(&[], local_udp_addr);
                        let _ = h.join();
                    }
                    // Reset backoff when the peer delivered at least one valid frame, or
                    // when the session stayed open long enough to prove it was healthy
                    // (e.g., host DTX/mute idle) rather than an immediate-EOF spin loop.
                    if should_reset_adb_backoff(
                        exchanged_frame.load(Ordering::Acquire),
                        session_started.elapsed(),
                    ) {
                        reconnect_backoff.reset();
                    }
                    next_connect = Instant::now() + reconnect_backoff.next_delay();
                }
            })
            .ok();

        supervisor_handle.as_ref()?;
        Some(Self {
            running,
            link_lost,
            wake,
            local_udp_addr,
            active_tcp,
            wake_udp,
            supervisor_handle,
        })
    }
}

impl Drop for AdbTcpClientBridge {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        {
            let (lock, cvar) = &*self.wake;
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            cvar.notify_all();
        }
        if let Some(stream) = self
            .active_tcp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(ref wake) = self.wake_udp {
            let _ = wake.send_to(&[], self.local_udp_addr);
        }
        if let Some(h) = self.supervisor_handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn test_adb_bridge_stop_handle_halts_supervisor() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback tcp");
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || listener.accept().ok());

        let client_udp = UdpSocket::bind("127.0.0.1:0").expect("bind loopback udp");
        let client_port = client_udp.local_addr().unwrap().port();
        let bridge = AdbTcpClientBridge::try_connect(
            SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            client_port,
        )
        .expect("bridge should connect to loopback listener");
        let _server_conn = accept_thread.join().unwrap();

        let stop = bridge.stop_handle();
        assert!(stop.is_running(), "bridge should be running initially");
        stop.stop();
        assert!(
            !stop.is_running(),
            "stop_handle().stop() must clear running flag for failover cleanup"
        );
        drop(bridge);
    }

    #[test]
    fn test_adb_reconnect_backoff_bounds_and_resets() {
        let mut backoff = adb_reconnect_backoff();
        assert_eq!(backoff.consecutive_attempts(), 0);
        let expected_ms = [400, 800, 1_600, 3_200, 6_400, 10_000, 10_000];
        for (idx, &expected) in expected_ms.iter().enumerate() {
            assert_eq!(backoff.consecutive_attempts(), idx as u32);
            assert_eq!(backoff.next_delay(), Duration::from_millis(expected));
        }
        assert_eq!(backoff.current_delay(), ADB_TCP_RECONNECT_MAX_INTERVAL);

        // Reset restores the initial 400 ms reconnect delay.
        backoff.reset();
        assert_eq!(backoff.consecutive_attempts(), 0);
        assert_eq!(backoff.next_delay(), ADB_TCP_RECONNECT_INTERVAL);
    }

    #[test]
    fn test_adb_bridge_immediate_eof_backs_off_instead_of_resetting() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback tcp");
        let port = listener.local_addr().unwrap().port();
        let stop_server = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop_server);
        let (tx, rx) = std::sync::mpsc::channel::<Instant>();
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            while !stop_srv.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = tx.send(Instant::now());
                        // Immediately close (EOF) without sending any frame.
                        drop(stream);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let client_udp = UdpSocket::bind("127.0.0.1:0").expect("bind loopback udp");
        let client_port = client_udp.local_addr().unwrap().port();
        let bridge = AdbTcpClientBridge::try_connect(
            SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            client_port,
        )
        .expect("bridge should connect to loopback listener");

        // Expect 3 accepts: gap 1 ~= 400 ms, gap 2 ~= 800 ms (proving no reset to 400 ms).
        let t1 = rx.recv_timeout(Duration::from_secs(2)).expect("first accept");
        let t2 = rx.recv_timeout(Duration::from_secs(2)).expect("second accept");
        let t3 = rx.recv_timeout(Duration::from_secs(3)).expect("third accept");

        stop_server.store(true, Ordering::Release);
        bridge.stop_handle().stop();
        drop(bridge);
        let _ = accept_thread.join();

        let gap1 = t2.saturating_duration_since(t1);
        let gap2 = t3.saturating_duration_since(t2);
        assert!(
            gap2 > Duration::from_millis(600),
            "expected exponential backoff on immediate EOF (gap1={gap1:?}, gap2={gap2:?})"
        );
        assert!(
            gap2 > gap1 + Duration::from_millis(150),
            "second reconnect gap must exceed first (gap1={gap1:?}, gap2={gap2:?})"
        );
    }

    #[test]
    fn test_should_reset_adb_backoff_on_frame_or_healthy_idle_duration() {
        assert!(!should_reset_adb_backoff(false, Duration::from_millis(0)));
        assert!(!should_reset_adb_backoff(
            false,
            ADB_HEALTHY_SESSION_MIN_DURATION - Duration::from_millis(1)
        ));
        assert!(should_reset_adb_backoff(true, Duration::from_millis(1)));
        assert!(should_reset_adb_backoff(
            false,
            ADB_HEALTHY_SESSION_MIN_DURATION
        ));
        assert!(should_reset_adb_backoff(
            false,
            ADB_HEALTHY_SESSION_MIN_DURATION + Duration::from_secs(10)
        ));
    }
}
