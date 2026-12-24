//! Reusable, zero-heap-allocation multi-client UDP TX batch fan-out.
//!
//! On Linux and Android, when streaming the same encoded audio datagram to
//! 2 or more peers (Party Mode / Multi-Room Group Sync), [`UdpBatchTx`] submits
//! all peer destinations in a single `libc::sendmmsg(..., MSG_DONTWAIT)`
//! syscall with a single shared `iovec` pointing directly at the payload slice.
//! Single-target sessions bypass `sendmmsg` entirely and take the direct
//! `UdpSocket::send_to` fast path so 1-client latency pays zero extra overhead.

use std::net::{SocketAddr, UdpSocket};

use super::{is_fatal_route_error, PeerSendOutcome};

/// Outcome counts returned by [`UdpBatchTx::send_batch`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BatchSendStats {
    pub(crate) sent_pkts: u64,
    pub(crate) send_errs: u64,
}

/// Reusable, stack-backed batch sender for broadcasting one payload slice to
/// multiple UDP peers without per-call heap allocations.
///
/// Up to `N` peers are submitted per `sendmmsg` syscall. Slices longer than
/// `N` are automatically processed in chunks of `N`.
pub(crate) struct UdpBatchTx<const N: usize> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    addrs: [libc::sockaddr_storage; N],
    #[cfg(any(target_os = "linux", target_os = "android"))]
    msgs: [libc::mmsghdr; N],
}

impl<const N: usize> Default for UdpBatchTx<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[inline]
pub(crate) fn socket_addr_to_sockaddr_storage(
    addr: SocketAddr,
) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: `sockaddr_storage`, `sockaddr_in`, and `sockaddr_in6` are plain
    // C integer/byte structs with no invalid bit patterns; zero-initializing
    // ensures all padding fields (e.g. `sin_zero`) are cleared.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match addr {
        SocketAddr::V4(v4) => {
            let sin = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: v4.port().to_be(),
                sin_addr: libc::in_addr {
                    s_addr: u32::from_ne_bytes(v4.ip().octets()),
                },
                sin_zero: [0; 8],
            };
            let len = std::mem::size_of::<libc::sockaddr_in>();
            // SAFETY: `sockaddr_storage` is strictly larger and at least as
            // strictly aligned as `sockaddr_in` on Linux and Android.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&sin as *const libc::sockaddr_in).cast::<u8>(),
                    (&mut storage as *mut libc::sockaddr_storage).cast::<u8>(),
                    len,
                );
            }
            (storage, len as libc::socklen_t)
        }
        SocketAddr::V6(v6) => {
            let sin6 = libc::sockaddr_in6 {
                sin6_family: libc::AF_INET6 as libc::sa_family_t,
                sin6_port: v6.port().to_be(),
                sin6_flowinfo: v6.flowinfo(),
                sin6_addr: libc::in6_addr {
                    s6_addr: v6.ip().octets(),
                },
                sin6_scope_id: v6.scope_id(),
            };
            let len = std::mem::size_of::<libc::sockaddr_in6>();
            // SAFETY: `sockaddr_storage` is strictly larger and at least as
            // strictly aligned as `sockaddr_in6` on Linux and Android.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&sin6 as *const libc::sockaddr_in6).cast::<u8>(),
                    (&mut storage as *mut libc::sockaddr_storage).cast::<u8>(),
                    len,
                );
            }
            (storage, len as libc::socklen_t)
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[cfg(test)]
#[inline]
pub(crate) fn sockaddr_storage_to_socket_addr(
    storage: &libc::sockaddr_storage,
    len: libc::socklen_t,
) -> Option<SocketAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

    match storage.ss_family as libc::c_int {
        libc::AF_INET => {
            if (len as usize) < std::mem::size_of::<libc::sockaddr_in>() {
                return None;
            }
            let sin = unsafe {
                std::ptr::read_unaligned((storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>())
            };
            let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
            let port = u16::from_be(sin.sin_port);
            Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        libc::AF_INET6 => {
            if (len as usize) < std::mem::size_of::<libc::sockaddr_in6>() {
                return None;
            }
            let sin6 = unsafe {
                std::ptr::read_unaligned((storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>())
            };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            let port = u16::from_be(sin6.sin6_port);
            Some(SocketAddr::V6(SocketAddrV6::new(
                ip,
                port,
                sin6.sin6_flowinfo,
                sin6.sin6_scope_id,
            )))
        }
        _ => None,
    }
}

impl<const N: usize> UdpBatchTx<N> {
    /// Creates a new zero-initialized batch transmitter with capacity `N`.
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            // SAFETY: `sockaddr_storage` and `mmsghdr` are plain C structs
            // where all-zeroes is a valid initial representation.
            addrs: unsafe { std::mem::zeroed() },
            #[cfg(any(target_os = "linux", target_os = "android"))]
            msgs: unsafe { std::mem::zeroed() },
        }
    }

    /// Sends `payload` to every address in `targets`.
    ///
    /// - `targets.len() == 0`: no-op.
    /// - `targets.len() == 1`: direct `UdpSocket::send_to` fast path.
    /// - `targets.len() >= 2`: batched `sendmmsg(..., MSG_DONTWAIT)` on Linux
    ///   and Android (zero-copy shared `iovec`), or `send_to` loop elsewhere.
    #[inline]
    pub(crate) fn send_batch(
        &mut self,
        socket: &UdpSocket,
        payload: &[u8],
        targets: &[SocketAddr],
        any_peer_has_send_errors: bool,
        outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
    ) -> BatchSendStats {
        match targets {
            [] => BatchSendStats::default(),
            [single] => send_single(socket, payload, *single, any_peer_has_send_errors, outcomes),
            _ => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    if N == 0 {
                        return send_fallback_loop(
                            socket,
                            payload,
                            targets,
                            any_peer_has_send_errors,
                            outcomes,
                        );
                    }
                    self.send_batch_linux(
                        socket,
                        payload,
                        targets,
                        any_peer_has_send_errors,
                        outcomes,
                    )
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                {
                    send_fallback_loop(socket, payload, targets, any_peer_has_send_errors, outcomes)
                }
            }
        }
    }

    /// Linux/Android `sendmmsg` path. Uses a single shared `iovec` pointing to
    /// `payload` for all targets in each chunk of up to `N` peers.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn send_batch_linux(
        &mut self,
        socket: &UdpSocket,
        payload: &[u8],
        targets: &[SocketAddr],
        any_peer_has_send_errors: bool,
        outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
    ) -> BatchSendStats {
        use std::os::unix::io::AsRawFd;

        let fd = socket.as_raw_fd();
        let mut stats = BatchSendStats::default();

        // Single zero-copy iovec shared by every mmsghdr entry in the batch.
        // The kernel only reads from `iov_base` during `sendmmsg`.
        let mut iov = libc::iovec {
            iov_base: payload.as_ptr() as *mut libc::c_void,
            iov_len: payload.len(),
        };
        let iov_ptr: *mut libc::iovec = std::ptr::addr_of_mut!(iov);

        for chunk in targets.chunks(N) {
            let chunk_len = chunk.len();
            if chunk_len == 1 {
                let s = send_single(socket, payload, chunk[0], any_peer_has_send_errors, outcomes);
                stats.sent_pkts += s.sent_pkts;
                stats.send_errs += s.send_errs;
                continue;
            }

            // Encode each destination and wire its `mmsghdr`.
            for (i, &target_addr) in chunk.iter().enumerate() {
                let (storage, addr_len) = socket_addr_to_sockaddr_storage(target_addr);
                self.addrs[i] = storage;
                let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
                hdr.msg_name = (&mut self.addrs[i] as *mut libc::sockaddr_storage).cast::<libc::c_void>();
                hdr.msg_namelen = addr_len;
                hdr.msg_iov = iov_ptr;
                hdr.msg_iovlen = 1 as _;
                hdr.msg_control = std::ptr::null_mut();
                hdr.msg_controllen = 0;
                hdr.msg_flags = 0;
                self.msgs[i] = libc::mmsghdr {
                    msg_hdr: hdr,
                    msg_len: 0,
                };
            }

            let mut offset = 0usize;
            while offset < chunk_len {
                let remaining = chunk_len - offset;
                // SAFETY: `self.msgs[offset..offset + remaining]` is initialized,
                // each `msg_name` points to the corresponding live element in
                // `self.addrs`, and `msg_iov` points to the live stack `iov`
                // referencing `payload`.
                let ret = unsafe {
                    libc::sendmmsg(
                        fd,
                        self.msgs[offset..].as_mut_ptr(),
                        remaining as _,
                        libc::MSG_DONTWAIT as _,
                    )
                };

                if ret > 0 {
                    let sent = (ret as usize).min(remaining);
                    stats.sent_pkts += sent as u64;
                    if any_peer_has_send_errors {
                        for &target_addr in &chunk[offset..offset + sent] {
                            outcomes.push((target_addr, PeerSendOutcome::Sent));
                        }
                    }
                    offset += sent;
                } else if ret == 0 {
                    // Should not happen with `remaining > 0`, guard against
                    // infinite loop.
                    stats.send_errs += remaining as u64;
                    break;
                } else {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    if err.kind() == std::io::ErrorKind::WouldBlock {
                        // Kernel TX queue is saturated; avoid spinning through
                        // the remaining peers with guaranteed EAGAIN syscalls.
                        stats.send_errs += remaining as u64;
                        break;
                    }
                    // `sendmmsg` failed on `chunk[offset]` before any datagram
                    // in this sub-slice was accepted. Record the error for this
                    // peer and continue sending to the remaining peers.
                    stats.send_errs += 1;
                    if is_fatal_route_error(&err) {
                        outcomes.push((chunk[offset], PeerSendOutcome::FatalRouteError));
                    }
                    offset += 1;
                }
            }
        }

        stats
    }
}

#[inline]
pub(crate) fn send_single(
    socket: &UdpSocket,
    payload: &[u8],
    target_addr: SocketAddr,
    any_peer_has_send_errors: bool,
    outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
) -> BatchSendStats {
    match socket.send_to(payload, target_addr) {
        Ok(_) => {
            if any_peer_has_send_errors {
                outcomes.push((target_addr, PeerSendOutcome::Sent));
            }
            BatchSendStats {
                sent_pkts: 1,
                send_errs: 0,
            }
        }
        Err(err) => {
            if is_fatal_route_error(&err) {
                outcomes.push((target_addr, PeerSendOutcome::FatalRouteError));
            }
            BatchSendStats {
                sent_pkts: 0,
                send_errs: 1,
            }
        }
    }
}

#[inline]
fn send_fallback_loop(
    socket: &UdpSocket,
    payload: &[u8],
    targets: &[SocketAddr],
    any_peer_has_send_errors: bool,
    outcomes: &mut Vec<(SocketAddr, PeerSendOutcome)>,
) -> BatchSendStats {
    let mut stats = BatchSendStats::default();
    for &target_addr in targets {
        let s = send_single(socket, payload, target_addr, any_peer_has_send_errors, outcomes);
        stats.sent_pkts += s.sent_pkts;
        stats.send_errs += s.send_errs;
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::{Duration, Instant};

    fn make_ipv4_peers(count: usize) -> (Vec<UdpSocket>, Vec<SocketAddr>) {
        let mut sockets = Vec::with_capacity(count);
        let mut addrs = Vec::with_capacity(count);
        for _ in 0..count {
            let rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind rx v4");
            rx.set_read_timeout(Some(Duration::from_millis(500)))
                .expect("set_read_timeout");
            addrs.push(rx.local_addr().expect("local_addr"));
            sockets.push(rx);
        }
        (sockets, addrs)
    }

    #[test]
    fn single_target_fast_path_delivers_exact_payload() {
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind tx");
        tx.set_nonblocking(true).expect("set_nonblocking");
        let (rxs, addrs) = make_ipv4_peers(1);

        let payload = b"ASUL-single-fast-path-payload";
        let mut batch = UdpBatchTx::<32>::new();
        let mut outcomes = Vec::new();
        let stats = batch.send_batch(&tx, payload, &addrs, true, &mut outcomes);

        assert_eq!(
            stats,
            BatchSendStats {
                sent_pkts: 1,
                send_errs: 0,
            }
        );
        assert_eq!(outcomes, vec![(addrs[0], PeerSendOutcome::Sent)]);

        let mut buf = [0u8; 256];
        let (n, _) = rxs[0].recv_from(&mut buf).expect("recv");
        assert_eq!(&buf[..n], payload);
    }

    #[test]
    fn empty_targets_is_noop() {
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind tx");
        let mut batch = UdpBatchTx::<32>::new();
        let mut outcomes = Vec::new();
        let stats = batch.send_batch(&tx, b"ignored", &[], true, &mut outcomes);
        assert_eq!(stats, BatchSendStats::default());
        assert!(outcomes.is_empty());
    }

    #[test]
    fn ipv4_loopback_fanout_2_4_8_16_peers_exact_payload() {
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind tx");
        tx.set_nonblocking(true).expect("set_nonblocking");

        for count in [2usize, 4, 8, 16] {
            let (rxs, addrs) = make_ipv4_peers(count);
            let mut payload = vec![0u8; 512];
            for (i, b) in payload.iter_mut().enumerate() {
                *b = ((i * 31 + count) & 0xff) as u8;
            }

            let mut batch = UdpBatchTx::<32>::new();
            let mut outcomes = Vec::new();
            let stats = batch.send_batch(&tx, &payload, &addrs, true, &mut outcomes);

            assert_eq!(
                stats.sent_pkts, count as u64,
                "expected all {count} peers sent"
            );
            assert_eq!(stats.send_errs, 0);
            assert_eq!(outcomes.len(), count);
            for (&addr, &(out_addr, outcome)) in addrs.iter().zip(outcomes.iter()) {
                assert_eq!(out_addr, addr);
                assert_eq!(outcome, PeerSendOutcome::Sent);
            }

            let mut buf = [0u8; 1024];
            for (i, rx) in rxs.iter().enumerate() {
                let (n, _) = rx
                    .recv_from(&mut buf)
                    .unwrap_or_else(|e| panic!("peer {i}/{count} recv failed: {e}"));
                assert_eq!(&buf[..n], &payload[..], "payload mismatch on peer {i}/{count}");
            }
        }
    }

    #[test]
    fn chunked_fanout_exceeding_capacity_delivers_all() {
        // Use N=4 with 11 targets to exercise chunking across 4 + 4 + 3.
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind tx");
        tx.set_nonblocking(true).expect("set_nonblocking");
        let (rxs, addrs) = make_ipv4_peers(11);
        let payload = b"chunked-fanout-check-0123456789";

        let mut batch = UdpBatchTx::<4>::new();
        let mut outcomes = Vec::new();
        let stats = batch.send_batch(&tx, payload, &addrs, true, &mut outcomes);

        assert_eq!(stats.sent_pkts, 11);
        assert_eq!(stats.send_errs, 0);
        assert_eq!(outcomes.len(), 11);

        let mut buf = [0u8; 128];
        for (i, rx) in rxs.iter().enumerate() {
            let (n, _) = rx.recv_from(&mut buf).unwrap_or_else(|e| panic!("peer {i}: {e}"));
            assert_eq!(&buf[..n], payload);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn ipv6_loopback_fanout_if_available() {
        let Ok(tx) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return; // IPv6 loopback unavailable in this environment
        };
        tx.set_nonblocking(true).expect("set_nonblocking");

        let mut rxs = Vec::new();
        let mut addrs = Vec::new();
        for _ in 0..4 {
            let Ok(rx) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
                return;
            };
            rx.set_read_timeout(Some(Duration::from_millis(500)))
                .expect("set_read_timeout");
            addrs.push(rx.local_addr().expect("local_addr"));
            rxs.push(rx);
        }

        let payload = b"ASUL-ipv6-sendmmsg-fanout";
        let mut batch = UdpBatchTx::<8>::new();
        let mut outcomes = Vec::new();
        let stats = batch.send_batch(&tx, payload, &addrs, true, &mut outcomes);

        assert_eq!(stats.sent_pkts, 4);
        assert_eq!(stats.send_errs, 0);
        assert_eq!(outcomes.len(), 4);

        let mut buf = [0u8; 128];
        for (i, rx) in rxs.iter().enumerate() {
            let (n, _) = rx.recv_from(&mut buf).unwrap_or_else(|e| panic!("v6 peer {i}: {e}"));
            assert_eq!(&buf[..n], payload);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn sockaddr_storage_roundtrip_and_byte_order() {
        use std::net::{SocketAddrV4, SocketAddrV6};

        let v4 = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 42, 7), 48123));
        let (st4, len4) = socket_addr_to_sockaddr_storage(v4);
        assert_eq!(len4 as usize, std::mem::size_of::<libc::sockaddr_in>());
        assert_eq!(st4.ss_family as libc::c_int, libc::AF_INET);
        let sin = unsafe {
            std::ptr::read_unaligned((&st4 as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>())
        };
        assert_eq!(sin.sin_port, 48123u16.to_be());
        assert_eq!(sin.sin_addr.s_addr.to_ne_bytes(), [192, 168, 42, 7]);
        assert_eq!(sockaddr_storage_to_socket_addr(&st4, len4), Some(v4));

        // Truncated length must be rejected.
        assert_eq!(sockaddr_storage_to_socket_addr(&st4, len4 - 1), None);

        let v6 = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::new(0xfe80, 0, 0, 0, 0x0211, 0x22ff, 0xfe33, 0x4455),
            55001,
            0x12345,
            3,
        ));
        let (st6, len6) = socket_addr_to_sockaddr_storage(v6);
        assert_eq!(len6 as usize, std::mem::size_of::<libc::sockaddr_in6>());
        assert_eq!(st6.ss_family as libc::c_int, libc::AF_INET6);
        let sin6 = unsafe {
            std::ptr::read_unaligned((&st6 as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>())
        };
        assert_eq!(sin6.sin6_port, 55001u16.to_be());
        assert_eq!(sin6.sin6_flowinfo, 0x12345);
        assert_eq!(sin6.sin6_scope_id, 3);
        assert_eq!(sockaddr_storage_to_socket_addr(&st6, len6), Some(v6));
        assert_eq!(sockaddr_storage_to_socket_addr(&st6, len6 - 1), None);
    }

    #[test]
    fn bench_loopback_send_to_vs_sendmmsg_4_8_16_peers() {
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind tx");
        tx.set_nonblocking(true).expect("set_nonblocking");
        let payload = [0xABu8; 1024];
        let iters = 2_000usize;
        let mut batch = UdpBatchTx::<32>::new();
        let mut outcomes = Vec::with_capacity(32);

        for count in [4usize, 8, 16] {
            let (rxs, addrs) = make_ipv4_peers(count);
            for rx in &rxs {
                rx.set_nonblocking(true).expect("rx nonblocking");
            }

            // Warm up both paths.
            for _ in 0..50 {
                let _ = send_fallback_loop(&tx, &payload, &addrs, false, &mut outcomes);
                let _ = batch.send_batch(&tx, &payload, &addrs, false, &mut outcomes);
            }
            // Drain receivers.
            let mut drain = [0u8; 2048];
            for rx in &rxs {
                while rx.recv_from(&mut drain).is_ok() {}
            }

            let t0 = Instant::now();
            let mut loop_sent = 0u64;
            for _ in 0..iters {
                outcomes.clear();
                loop_sent += send_fallback_loop(&tx, &payload, &addrs, false, &mut outcomes).sent_pkts;
            }
            let loop_elapsed = t0.elapsed();

            for rx in &rxs {
                while rx.recv_from(&mut drain).is_ok() {}
            }

            let t1 = Instant::now();
            let mut batch_sent = 0u64;
            for _ in 0..iters {
                outcomes.clear();
                batch_sent += batch
                    .send_batch(&tx, &payload, &addrs, false, &mut outcomes)
                    .sent_pkts;
            }
            let batch_elapsed = t1.elapsed();

            let loop_ns = loop_elapsed.as_nanos() as f64 / iters as f64;
            let batch_ns = batch_elapsed.as_nanos() as f64 / iters as f64;
            let speedup = loop_ns / batch_ns.max(1.0);
            println!(
                "[W3-03 BENCH] peers={count:2} iters={iters} | send_to_loop={loop_ns:8.1} ns/batch (sent={loop_sent}) | sendmmsg={batch_ns:8.1} ns/batch (sent={batch_sent}) | speedup={speedup:.2}x"
            );
            assert!(loop_sent > 0 && batch_sent > 0);
        }
    }
}
