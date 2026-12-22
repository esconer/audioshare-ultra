//! Reusable, zero-per-call-allocation batched UDP receive helper.
//!
//! On Linux and Android this wraps `libc::recvmmsg(..., MSG_DONTWAIT, null)`
//! so a burst of arriving audio datagrams can be drained in a single syscall
//! instead of one `recv_from` syscall per packet. On all other platforms it
//! falls back cleanly to a single `UdpSocket::recv_from` call.

use std::io;
use std::net::{SocketAddr, UdpSocket};

use audioshare_protocol::MAX_SAFE_UDP_PAYLOAD;

/// Default batch size for the client hot RX drain loop.
pub const UDP_BATCH_SIZE: usize = 32;

/// Clamp a reported datagram length to the fixed slot capacity and propagate
/// kernel truncation status.
#[inline]
pub(crate) fn clamp_packet_len(raw_len: usize, max_len: usize, trunc_flag: bool) -> (usize, bool) {
    let truncated = trunc_flag || raw_len > max_len;
    (raw_len.min(max_len), truncated)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use linux::UdpBatchRx;

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub use fallback::UdpBatchRx;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
    use std::os::fd::AsRawFd;

    /// Convert a raw `sockaddr_storage` populated by `recvmmsg` into a
    /// [`SocketAddr`], validating `addr_len` before reading unaligned fields.
    #[inline]
    pub(crate) fn sockaddr_storage_to_socket_addr(
        storage: &libc::sockaddr_storage,
        addr_len: libc::socklen_t,
    ) -> Option<SocketAddr> {
        let len = addr_len as usize;
        if len < std::mem::size_of::<libc::sa_family_t>() {
            return None;
        }
        match storage.ss_family as libc::c_int {
            libc::AF_INET => {
                if len < std::mem::size_of::<libc::sockaddr_in>() {
                    return None;
                }
                // SAFETY: `len` was verified to cover a full `sockaddr_in`.
                // `read_unaligned` avoids any alignment assumptions.
                let sin = unsafe {
                    std::ptr::read_unaligned(
                        (storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>(),
                    )
                };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                let port = u16::from_be(sin.sin_port);
                Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
            }
            libc::AF_INET6 => {
                if len < std::mem::size_of::<libc::sockaddr_in6>() {
                    return None;
                }
                // SAFETY: `len` was verified to cover a full `sockaddr_in6`.
                // `read_unaligned` avoids any alignment assumptions.
                let sin6 = unsafe {
                    std::ptr::read_unaligned(
                        (storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>(),
                    )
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

    /// Reusable `recvmmsg` batch receiver holding `N` packet slots.
    ///
    /// All backing storage is heap-allocated once in [`UdpBatchRx::new`] so
    /// the audio thread stack stays small and [`UdpBatchRx::recv_batch`]
    /// performs zero heap allocations per call. `iovec` and `msghdr` pointers
    /// are wired immediately before each syscall so the struct contains no
    /// persistent self-references and can be freely moved.
    pub struct UdpBatchRx<const N: usize> {
        bufs: Box<[[u8; MAX_SAFE_UDP_PAYLOAD]; N]>,
        addrs: Box<[libc::sockaddr_storage; N]>,
        iovecs: Box<[libc::iovec; N]>,
        msgs: Box<[libc::mmsghdr; N]>,
        lens: [usize; N],
        sources: [Option<SocketAddr>; N],
        truncated: [bool; N],
    }

    impl<const N: usize> UdpBatchRx<N> {
        /// Allocate a new batch receiver with `N` packet slots.
        pub fn new() -> Self {
            assert!(N > 0, "UdpBatchRx capacity N must be greater than zero");
            // SAFETY: `sockaddr_storage`, `iovec`, and `mmsghdr` are C POD
            // structs for which all-zero bit patterns are valid.
            let addrs = unsafe { Box::new(std::mem::zeroed::<[libc::sockaddr_storage; N]>()) };
            let iovecs = unsafe { Box::new(std::mem::zeroed::<[libc::iovec; N]>()) };
            let msgs = unsafe { Box::new(std::mem::zeroed::<[libc::mmsghdr; N]>()) };
            Self {
                bufs: Box::new([[0u8; MAX_SAFE_UDP_PAYLOAD]; N]),
                addrs,
                iovecs,
                msgs,
                lens: [0; N],
                sources: [None; N],
                truncated: [false; N],
            }
        }

        /// Drain up to `max_packets.min(N)` datagrams from `socket` without
        /// blocking. Retries on `EINTR` and returns `Err(WouldBlock)` when the
        /// kernel receive queue is empty.
        pub fn recv_batch(&mut self, socket: &UdpSocket, max_packets: usize) -> io::Result<usize> {
            let vlen = max_packets.min(N);
            if vlen == 0 {
                return Ok(0);
            }

            let addr_cap = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            for i in 0..vlen {
                self.iovecs[i].iov_base = self.bufs[i].as_mut_ptr().cast::<libc::c_void>();
                self.iovecs[i].iov_len = MAX_SAFE_UDP_PAYLOAD;
                self.addrs[i].ss_family = libc::AF_UNSPEC as libc::sa_family_t;

                let hdr = &mut self.msgs[i].msg_hdr;
                hdr.msg_name = (&mut self.addrs[i] as *mut libc::sockaddr_storage)
                    .cast::<libc::c_void>();
                hdr.msg_namelen = addr_cap;
                hdr.msg_iov = &mut self.iovecs[i];
                hdr.msg_iovlen = 1 as _;
                hdr.msg_control = std::ptr::null_mut();
                hdr.msg_controllen = 0;
                hdr.msg_flags = 0;
                self.msgs[i].msg_len = 0;
            }

            let fd = socket.as_raw_fd();
            let received = loop {
                // SAFETY: `self.msgs[..vlen]` references `self.iovecs[..vlen]`,
                // `self.bufs[..vlen]`, and `self.addrs[..vlen]`, all of which
                // remain uniquely borrowed and unmoved for the duration of this
                // syscall. Passing `null` timeout with `MSG_DONTWAIT` makes
                // the call non-blocking.
                let rc = unsafe {
                    libc::recvmmsg(
                        fd,
                        self.msgs.as_mut_ptr(),
                        vlen as libc::c_uint,
                        libc::MSG_DONTWAIT as _,
                        std::ptr::null_mut(),
                    )
                };
                if rc >= 0 {
                    break rc as usize;
                }
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            };

            let count = received.min(vlen);
            for i in 0..count {
                let raw_len = self.msgs[i].msg_len as usize;
                let trunc_flag = (self.msgs[i].msg_hdr.msg_flags & libc::MSG_TRUNC) != 0;
                let (clamped_len, is_truncated) =
                    clamp_packet_len(raw_len, MAX_SAFE_UDP_PAYLOAD, trunc_flag);
                self.lens[i] = clamped_len;
                self.truncated[i] = is_truncated;
                self.sources[i] = sockaddr_storage_to_socket_addr(
                    &self.addrs[i],
                    self.msgs[i].msg_hdr.msg_namelen,
                );
            }

            Ok(count)
        }

        /// Return a mutable slice to slot `idx`'s payload along with its
        /// decoded source address and truncation flag.
        #[inline]
        pub fn packet_mut(&mut self, idx: usize) -> (&mut [u8], Option<SocketAddr>, bool) {
            let len = self.lens[idx].min(MAX_SAFE_UDP_PAYLOAD);
            (
                &mut self.bufs[idx][..len],
                self.sources[idx],
                self.truncated[idx],
            )
        }
    }

    impl<const N: usize> Default for UdpBatchRx<N> {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod fallback {
    use super::*;

    /// Portable single-packet fallback for non-Linux/Android targets.
    pub struct UdpBatchRx<const N: usize> {
        buf: Box<[u8; MAX_SAFE_UDP_PAYLOAD]>,
        len: usize,
        source: Option<SocketAddr>,
    }

    impl<const N: usize> UdpBatchRx<N> {
        pub fn new() -> Self {
            assert!(N > 0, "UdpBatchRx capacity N must be greater than zero");
            Self {
                buf: Box::new([0u8; MAX_SAFE_UDP_PAYLOAD]),
                len: 0,
                source: None,
            }
        }

        pub fn recv_batch(&mut self, socket: &UdpSocket, max_packets: usize) -> io::Result<usize> {
            if max_packets == 0 || N == 0 {
                return Ok(0);
            }
            let (len, addr) = socket.recv_from(&mut *self.buf)?;
            self.len = len.min(MAX_SAFE_UDP_PAYLOAD);
            self.source = Some(addr);
            Ok(1)
        }

        #[inline]
        pub fn packet_mut(&mut self, idx: usize) -> (&mut [u8], Option<SocketAddr>, bool) {
            debug_assert_eq!(idx, 0);
            (&mut self.buf[..self.len], self.source, false)
        }
    }

    impl<const N: usize> Default for UdpBatchRx<N> {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::net::Ipv4Addr;

    fn bind_loopback_v4() -> UdpSocket {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind IPv4 loopback");
        sock.set_nonblocking(true).expect("set nonblocking");
        sock
    }

    #[test]
    fn empty_socket_returns_would_block() {
        let rx_sock = bind_loopback_v4();
        let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
        let err = batch.recv_batch(&rx_sock, UDP_BATCH_SIZE).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn zero_max_packets_is_noop() {
        let rx_sock = bind_loopback_v4();
        let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
        assert_eq!(batch.recv_batch(&rx_sock, 0).unwrap(), 0);
    }

    #[test]
    fn clamp_packet_len_handles_exact_oversize_and_trunc_flag() {
        assert_eq!(clamp_packet_len(0, MAX_SAFE_UDP_PAYLOAD, false), (0, false));
        assert_eq!(
            clamp_packet_len(MAX_SAFE_UDP_PAYLOAD, MAX_SAFE_UDP_PAYLOAD, false),
            (MAX_SAFE_UDP_PAYLOAD, false)
        );
        assert_eq!(
            clamp_packet_len(MAX_SAFE_UDP_PAYLOAD, MAX_SAFE_UDP_PAYLOAD, true),
            (MAX_SAFE_UDP_PAYLOAD, true)
        );
        assert_eq!(
            clamp_packet_len(MAX_SAFE_UDP_PAYLOAD + 128, MAX_SAFE_UDP_PAYLOAD, false),
            (MAX_SAFE_UDP_PAYLOAD, true)
        );
    }

    #[test]
    fn ipv4_loopback_burst_preserves_order() {
        for burst in [1usize, 16, 32, 64] {
            let rx_sock = bind_loopback_v4();
            let tx_sock = bind_loopback_v4();
            let dst = rx_sock.local_addr().unwrap();
            let expected_src = tx_sock.local_addr().unwrap();

            for seq in 0..burst {
                let mut payload = [0u8; 16];
                payload[..8].copy_from_slice(&(seq as u64).to_be_bytes());
                payload[8..].copy_from_slice(&0xA5A5_5A5A_1234_5678u64.to_be_bytes());
                tx_sock.send_to(&payload, dst).expect("send burst datagram");
            }

            let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
            let mut got = Vec::with_capacity(burst);
            for _ in 0..16 {
                match batch.recv_batch(&rx_sock, UDP_BATCH_SIZE) {
                    Ok(0) => break,
                    Ok(n) => {
                        for i in 0..n {
                            let (data, src, truncated) = batch.packet_mut(i);
                            assert!(!truncated, "unexpected truncation for burst={burst}");
                            assert_eq!(src, Some(expected_src));
                            assert_eq!(data.len(), 16);
                            let seq = u64::from_be_bytes(data[..8].try_into().unwrap()) as usize;
                            got.push(seq);
                        }
                        if got.len() >= burst {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if got.len() >= burst {
                            break;
                        }
                        std::thread::yield_now();
                    }
                    Err(e) => panic!("unexpected recv_batch error: {e}"),
                }
            }

            let expected: Vec<usize> = (0..burst).collect();
            assert_eq!(got, expected, "burst={burst} order mismatch");
        }
    }

    #[test]
    fn ipv6_loopback_burst_if_available() {
        use std::net::Ipv6Addr;
        let Ok(rx_sock) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return; // IPv6 loopback unavailable in this environment.
        };
        let Ok(tx_sock) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return;
        };
        rx_sock.set_nonblocking(true).unwrap();
        let dst = rx_sock.local_addr().unwrap();
        let expected_src = tx_sock.local_addr().unwrap();

        let burst = 16usize;
        for seq in 0..burst {
            let payload = (seq as u32).to_be_bytes();
            tx_sock.send_to(&payload, dst).expect("send IPv6 datagram");
        }

        let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
        let mut got = Vec::new();
        for _ in 0..16 {
            match batch.recv_batch(&rx_sock, UDP_BATCH_SIZE) {
                Ok(n) if n > 0 => {
                    for i in 0..n {
                        let (data, src, truncated) = batch.packet_mut(i);
                        assert!(!truncated);
                        assert_eq!(src, Some(expected_src));
                        assert_eq!(data.len(), 4);
                        got.push(u32::from_be_bytes(data.try_into().unwrap()) as usize);
                    }
                    if got.len() >= burst {
                        break;
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if got.len() >= burst {
                        break;
                    }
                    std::thread::yield_now();
                }
                Err(e) => panic!("unexpected IPv6 recv_batch error: {e}"),
            }
        }
        assert_eq!(got, (0..burst).collect::<Vec<_>>());
    }

    #[test]
    fn oversized_datagram_is_flagged_truncated() {
        let rx_sock = bind_loopback_v4();
        let tx_sock = bind_loopback_v4();
        let dst = rx_sock.local_addr().unwrap();

        let big = vec![0x42u8; MAX_SAFE_UDP_PAYLOAD + 64];
        tx_sock.send_to(&big, dst).expect("send oversized datagram");

        let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
        let n = batch.recv_batch(&rx_sock, UDP_BATCH_SIZE).unwrap();
        assert_eq!(n, 1);
        let (data, src, truncated) = batch.packet_mut(0);
        assert!(src.is_some());
        assert_eq!(data.len(), MAX_SAFE_UDP_PAYLOAD);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert!(truncated, "Linux/Android must flag MSG_TRUNC");
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let _ = truncated;
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn sockaddr_conversion_edge_cases() {
        use super::linux::sockaddr_storage_to_socket_addr;

        // Zeroed storage (AF_UNSPEC) -> None
        let zeroed: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        assert_eq!(
            sockaddr_storage_to_socket_addr(
                &zeroed,
                std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t
            ),
            None
        );
        // Short addr_len -> None
        assert_eq!(sockaddr_storage_to_socket_addr(&zeroed, 0), None);
        assert_eq!(sockaddr_storage_to_socket_addr(&zeroed, 1), None);

        // Truncated AF_INET addr_len -> None
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        storage.ss_family = libc::AF_INET as libc::sa_family_t;
        assert_eq!(
            sockaddr_storage_to_socket_addr(
                &storage,
                (std::mem::size_of::<libc::sockaddr_in>() - 1) as libc::socklen_t
            ),
            None
        );

        // Valid AF_INET -> Some(127.0.0.1:4242)
        let sin = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: 4242u16.to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            },
            sin_zero: [0; 8],
        };
        let mut storage_v4: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        unsafe {
            std::ptr::write_unaligned(
                (&mut storage_v4 as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in>(),
                sin,
            );
        }
        assert_eq!(
            sockaddr_storage_to_socket_addr(
                &storage_v4,
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t
            ),
            Some("127.0.0.1:4242".parse().unwrap())
        );

        // Truncated AF_INET6 addr_len -> None
        let mut storage_v6_short: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        storage_v6_short.ss_family = libc::AF_INET6 as libc::sa_family_t;
        assert_eq!(
            sockaddr_storage_to_socket_addr(
                &storage_v6_short,
                (std::mem::size_of::<libc::sockaddr_in6>() - 1) as libc::socklen_t
            ),
            None
        );

        // Valid AF_INET6 -> Some([::1]:5353)
        let mut sin6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
        sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        sin6.sin6_port = 5353u16.to_be();
        sin6.sin6_addr.s6_addr = std::net::Ipv6Addr::LOCALHOST.octets();
        let mut storage_v6: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        unsafe {
            std::ptr::write_unaligned(
                (&mut storage_v6 as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in6>(),
                sin6,
            );
        }
        assert_eq!(
            sockaddr_storage_to_socket_addr(
                &storage_v6,
                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t
            ),
            Some("[::1]:5353".parse().unwrap())
        );
    }
}
