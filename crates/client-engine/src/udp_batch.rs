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

/// Maximum allowed divergence (microseconds) between a mapped kernel
/// `SO_TIMESTAMPNS` (`CLOCK_REALTIME`) arrival timestamp and the userspace
/// monotonic clock before the anchor is considered stepped (NTP/DST/user jump).
pub const KERNEL_RX_STEP_THRESHOLD_US: u64 = 50_000;

/// Backward jitter tolerance (microseconds) for minor out-of-order kernel
/// timestamps before treating a backward jump as a clock step and re-anchoring.
/// Even within this tolerance, [`KernelRxClock::resolve_us`] clamps output to
/// preserve strict non-decreasing monotonicity.
pub const KERNEL_RX_BACKWARD_JITTER_US: u64 = 2_000;

/// Pure, zero-allocation monotonicizer and wall-clock step guard that converts
/// kernel `SO_TIMESTAMPNS` (`CLOCK_REALTIME`, nanoseconds) RX timestamps into
/// monotonic session-relative microseconds bounded against userspace `now`.
///
/// Guarantees for all `(kernel_rx_ns, userspace_mono_us)` inputs:
/// 1. **Monotonicity**: output `t >= previous_output`.
/// 2. **Boundedness**: whenever `userspace_mono_us >= previous_output`,
///    `|t - userspace_mono_us| <= step_threshold_us`.
/// 3. **Zero-overflow / zero-panic**: handles `0`, `u64::MAX`, backward steps,
///    and multi-hour NTP/DST jumps safely without panicking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelRxClock {
    anchor_kernel_ns: u64,
    anchor_mono_us: u64,
    has_anchor: bool,
    last_output_us: Option<u64>,
    step_threshold_us: u64,
    backward_jitter_us: u64,
}

impl Default for KernelRxClock {
    fn default() -> Self {
        Self::new()
    }
}

impl KernelRxClock {
    /// Create a new guard using the default step and backward-jitter thresholds.
    #[inline]
    pub const fn new() -> Self {
        Self {
            anchor_kernel_ns: 0,
            anchor_mono_us: 0,
            has_anchor: false,
            last_output_us: None,
            step_threshold_us: KERNEL_RX_STEP_THRESHOLD_US,
            backward_jitter_us: KERNEL_RX_BACKWARD_JITTER_US,
        }
    }

    /// Create a guard with custom thresholds (for testing/tuning).
    #[cfg(test)]
    #[inline]
    pub const fn with_thresholds(step_threshold_us: u64, backward_jitter_us: u64) -> Self {
        Self {
            anchor_kernel_ns: 0,
            anchor_mono_us: 0,
            has_anchor: false,
            last_output_us: None,
            step_threshold_us,
            backward_jitter_us,
        }
    }

    /// Clear the kernel-to-monotonic anchor (e.g. after UDP socket rebind).
    /// Preserves `last_output_us` so timestamps remain globally monotonic
    /// across rebinds.
    #[inline]
    pub fn reset(&mut self) {
        self.anchor_kernel_ns = 0;
        self.anchor_mono_us = 0;
        self.has_anchor = false;
    }

    /// Resolve a packet's arrival timestamp in monotonic microseconds.
    ///
    /// - When `kernel_rx_ns` is `None`, falls back to `userspace_mono_us`
    ///   (clamped to `>= last_output_us`).
    /// - When no anchor exists yet, anchors `(kernel_rx_ns, userspace_mono_us)`
    ///   and returns `userspace_mono_us` (clamped to `>= last_output_us`).
    /// - When a kernel timestamp steps forward/backward beyond
    ///   `step_threshold_us` relative to `userspace_mono_us`, overflows `u64`,
    ///   or regresses backwards past `backward_jitter_us`, re-anchors to
    ///   `(kernel_rx_ns, userspace_mono_us)` and falls back to
    ///   `userspace_mono_us` (clamped to `>= last_output_us`).
    #[inline]
    pub fn resolve_us(&mut self, kernel_rx_ns: Option<u64>, userspace_mono_us: u64) -> u64 {
        let out = match kernel_rx_ns {
            None => self.clamp_monotonic(userspace_mono_us),
            Some(k_ns) => {
                if !self.has_anchor {
                    self.anchor_kernel_ns = k_ns;
                    self.anchor_mono_us = userspace_mono_us;
                    self.has_anchor = true;
                    self.clamp_monotonic(userspace_mono_us)
                } else {
                    let forward = k_ns >= self.anchor_kernel_ns;
                    let k_delta_us = if forward {
                        (k_ns - self.anchor_kernel_ns) / 1_000
                    } else {
                        (self.anchor_kernel_ns - k_ns) / 1_000
                    };
                    let mapped_us = if forward {
                        self.anchor_mono_us.checked_add(k_delta_us)
                    } else {
                        self.anchor_mono_us.checked_sub(k_delta_us)
                    };
                    let valid = match mapped_us {
                        Some(mapped) => {
                            let step_ok = mapped.abs_diff(userspace_mono_us) <= self.step_threshold_us;
                            let back_ok = match self.last_output_us {
                                Some(last) => last.saturating_sub(mapped) <= self.backward_jitter_us,
                                None => true,
                            };
                            step_ok && back_ok
                        }
                        None => false,
                    };
                    if valid {
                        let mapped = mapped_us.unwrap_or(userspace_mono_us);
                        self.clamp_monotonic(mapped)
                    } else {
                        self.anchor_kernel_ns = k_ns;
                        self.anchor_mono_us = userspace_mono_us;
                        self.clamp_monotonic(userspace_mono_us)
                    }
                }
            }
        };
        self.last_output_us = Some(out);
        out
    }

    #[inline]
    fn clamp_monotonic(&self, candidate: u64) -> u64 {
        match self.last_output_us {
            Some(last) => candidate.max(last),
            None => candidate,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use linux::{enable_kernel_rx_timestamps, UdpBatchRx};

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub use fallback::{enable_kernel_rx_timestamps, UdpBatchRx};

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
    use std::os::fd::AsRawFd;

    /// Fixed per-slot control-message buffer size for `SCM_TIMESTAMPNS`.
    /// On 64-bit Linux/Android `CMSG_SPACE(sizeof(timespec))` is 32 bytes;
    /// 64 bytes provides headroom across 32/64-bit glibc, bionic, and musl
    /// ABIs while fitting cleanly in a single cache line.
    pub(crate) const CMSG_BUF_LEN: usize = 64;

    /// 16-byte-aligned backing buffer for kernel ancillary control messages.
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    struct CmsgBuf([u8; CMSG_BUF_LEN]);

    /// Best-effort enablement of kernel packet-arrival timestamps
    /// (`SOL_SOCKET` / `SO_TIMESTAMPNS`). Returns `true` if the kernel accepted
    /// the socket option and `false` otherwise without failing the caller.
    pub fn enable_kernel_rx_timestamps(socket: &UdpSocket) -> bool {
        let on: libc::c_int = 1;
        // SAFETY: `fd` is owned by the live `&UdpSocket`, and `on` is a valid
        // initialized `c_int` whose byte length matches the `setsockopt` arg.
        let rc = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TIMESTAMPNS,
                (&on as *const libc::c_int).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        rc == 0
    }

    /// Round `len` up to `size_of::<usize>()` alignment (matching POSIX/Linux
    /// `CMSG_ALIGN`), returning `None` on overflow.
    #[inline]
    pub(crate) const fn cmsg_align_checked(len: usize) -> Option<usize> {
        let align = std::mem::size_of::<usize>();
        let mask = align - 1;
        match len.checked_add(mask) {
            Some(v) => Some(v & !mask),
            None => None,
        }
    }

    /// Convert a raw `(tv_sec, tv_nsec)` pair from `libc::timespec` into
    /// nanoseconds since the Unix epoch, rejecting negative seconds,
    /// out-of-range nanoseconds (`>= 1_000_000_000`), and `u64` overflow.
    #[inline]
    pub(crate) const fn timespec_to_ns(tv_sec: i64, tv_nsec: i64) -> Option<u64> {
        if tv_sec < 0 || tv_nsec < 0 || tv_nsec >= 1_000_000_000 {
            return None;
        }
        match (tv_sec as u64).checked_mul(1_000_000_000) {
            Some(sec_ns) => sec_ns.checked_add(tv_nsec as u64),
            None => None,
        }
    }

    /// Extract the `SCM_TIMESTAMPNS` kernel receive timestamp (nanoseconds)
    /// from a raw ancillary control-message buffer returned by `recvmmsg`.
    ///
    /// Performs strict slice-bounds checks on `control_len`, every
    /// `cmsghdr::cmsg_len`, and the trailing `libc::timespec` payload, using
    /// `ptr::read_unaligned` so truncated or malformed buffers cannot trigger
    /// UB or panics across 32/64-bit glibc, bionic, or musl ABIs.
    pub(crate) fn extract_scm_timestampns(cmsg_buf: &[u8], control_len: usize) -> Option<u64> {
        let usable_len = control_len.min(cmsg_buf.len());
        let hdr_len = cmsg_align_checked(std::mem::size_of::<libc::cmsghdr>())?;
        let ts_size = std::mem::size_of::<libc::timespec>();
        let ts_end_rel = hdr_len.checked_add(ts_size)?;

        debug_assert_eq!(hdr_len, unsafe { libc::CMSG_LEN(0) } as usize);

        if usable_len < hdr_len {
            return None;
        }

        let base = cmsg_buf.as_ptr();
        let mut offset = 0usize;

        while let Some(hdr_end) = offset.checked_add(hdr_len) {
            if hdr_end > usable_len {
                break;
            }
            // SAFETY: `offset + size_of::<cmsghdr>() <= offset + hdr_len <= usable_len <= cmsg_buf.len()`.
            // `read_unaligned` avoids any alignment requirement on `cmsg_buf`.
            let hdr = unsafe { std::ptr::read_unaligned(base.add(offset).cast::<libc::cmsghdr>()) };
            let cmsg_len = hdr.cmsg_len as usize;
            if cmsg_len < hdr_len {
                break;
            }
            let Some(cmsg_end) = offset.checked_add(cmsg_len) else {
                break;
            };
            if cmsg_end > usable_len {
                break;
            }

            if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_TIMESTAMPNS {
                if cmsg_len >= ts_end_rel {
                    let data_offset = offset + hdr_len;
                    // SAFETY: `cmsg_len >= hdr_len + ts_size` and
                    // `offset + cmsg_len <= usable_len <= cmsg_buf.len()`, so
                    // `[data_offset .. data_offset + ts_size]` is strictly in bounds.
                    let ts = unsafe {
                        std::ptr::read_unaligned(base.add(data_offset).cast::<libc::timespec>())
                    };
                    return timespec_to_ns(ts.tv_sec as i64, ts.tv_nsec as i64);
                }
                return None;
            }

            let Some(step) = cmsg_align_checked(cmsg_len) else {
                break;
            };
            let Some(next) = offset.checked_add(step) else {
                break;
            };
            if next <= offset {
                break;
            }
            offset = next;
        }

        None
    }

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
    /// performs zero heap allocations per call. `iovec`, `msghdr`, and
    /// `msg_control` pointers are wired immediately before each syscall so the
    /// struct contains no persistent self-references and can be freely moved.
    pub struct UdpBatchRx<const N: usize> {
        bufs: Box<[[u8; MAX_SAFE_UDP_PAYLOAD]; N]>,
        addrs: Box<[libc::sockaddr_storage; N]>,
        cmsg_bufs: Box<[CmsgBuf; N]>,
        iovecs: Box<[libc::iovec; N]>,
        msgs: Box<[libc::mmsghdr; N]>,
        lens: [usize; N],
        sources: [Option<SocketAddr>; N],
        truncated: [bool; N],
        rx_timestamps_ns: [Option<u64>; N],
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
                cmsg_bufs: Box::new([CmsgBuf([0u8; CMSG_BUF_LEN]); N]),
                iovecs,
                msgs,
                lens: [0; N],
                sources: [None; N],
                truncated: [false; N],
                rx_timestamps_ns: [None; N],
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
                hdr.msg_control = self.cmsg_bufs[i].0.as_mut_ptr().cast::<libc::c_void>();
                hdr.msg_controllen = CMSG_BUF_LEN as _;
                hdr.msg_flags = 0;
                self.msgs[i].msg_len = 0;
            }

            let fd = socket.as_raw_fd();
            let received = loop {
                // SAFETY: `self.msgs[..vlen]` references `self.iovecs[..vlen]`,
                // `self.bufs[..vlen]`, `self.addrs[..vlen]`, and
                // `self.cmsg_bufs[..vlen]`, all of which remain uniquely
                // borrowed and unmoved for the duration of this syscall.
                // Passing `null` timeout with `MSG_DONTWAIT` makes the call
                // non-blocking.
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
                #[allow(clippy::unnecessary_cast)]
                let control_len = self.msgs[i].msg_hdr.msg_controllen as usize;
                self.rx_timestamps_ns[i] =
                    extract_scm_timestampns(&self.cmsg_bufs[i].0, control_len);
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

        /// Return the kernel arrival timestamp in nanoseconds (from
        /// `SCM_TIMESTAMPNS`) for slot `idx`, if available.
        #[inline]
        pub fn packet_rx_timestamp_ns(&self, idx: usize) -> Option<u64> {
            self.rx_timestamps_ns.get(idx).copied().flatten()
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

    /// Kernel arrival timestamps are unavailable on non-Linux/Android targets.
    #[inline]
    pub fn enable_kernel_rx_timestamps(_socket: &UdpSocket) -> bool {
        false
    }

    /// Portable single-packet fallback for non-Linux/Android targets.
    pub struct UdpBatchRx<const N: usize> {
        buf: Box<[u8; MAX_SAFE_UDP_PAYLOAD]>,
        len: usize,
        source: Option<SocketAddr>,
        truncated: bool,
    }

    impl<const N: usize> UdpBatchRx<N> {
        pub fn new() -> Self {
            assert!(N > 0, "UdpBatchRx capacity N must be greater than zero");
            Self {
                buf: Box::new([0u8; MAX_SAFE_UDP_PAYLOAD]),
                len: 0,
                source: None,
                truncated: false,
            }
        }

        pub fn recv_batch(&mut self, socket: &UdpSocket, max_packets: usize) -> io::Result<usize> {
            if max_packets == 0 || N == 0 {
                return Ok(0);
            }
            match socket.recv_from(&mut *self.buf) {
                Ok((len, addr)) => {
                    self.len = len.min(MAX_SAFE_UDP_PAYLOAD);
                    self.source = Some(addr);
                    self.truncated = false;
                    Ok(1)
                }
                // On Windows Winsock, receiving a UDP datagram larger than the
                // buffer returns WSAEMSGSIZE (10040) instead of MSG_TRUNC.
                #[cfg(windows)]
                Err(e) if e.raw_os_error() == Some(10040) => {
                    self.len = MAX_SAFE_UDP_PAYLOAD;
                    self.source = None;
                    self.truncated = true;
                    Ok(1)
                }
                Err(e) => Err(e),
            }
        }

        #[inline]
        pub fn packet_mut(&mut self, idx: usize) -> (&mut [u8], Option<SocketAddr>, bool) {
            debug_assert_eq!(idx, 0);
            (&mut self.buf[..self.len], self.source, self.truncated)
        }

        #[inline]
        pub fn packet_rx_timestamp_ns(&self, _idx: usize) -> Option<u64> {
            None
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
            for _ in 0..(burst + 64) {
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
        for _ in 0..(burst + 64) {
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
        #[cfg(not(windows))]
        assert!(src.is_some());
        #[cfg(windows)]
        let _ = src;
        assert_eq!(data.len(), MAX_SAFE_UDP_PAYLOAD);
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        assert!(truncated, "oversized datagram must be flagged truncated");
        #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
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

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[allow(clippy::unnecessary_cast)]
    fn clock_realtime_ns() -> u64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
        assert_eq!(rc, 0, "clock_gettime(CLOCK_REALTIME) failed");
        linux::timespec_to_ns(ts.tv_sec as i64, ts.tv_nsec as i64)
            .expect("CLOCK_REALTIME must be representable in u64 ns")
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn write_test_cmsg(
        buf: &mut [u8],
        offset: usize,
        level: libc::c_int,
        ty: libc::c_int,
        payload: &[u8],
    ) -> usize {
        let hdr_len = linux::cmsg_align_checked(std::mem::size_of::<libc::cmsghdr>()).unwrap();
        let cmsg_len = hdr_len + payload.len();
        let mut hdr: libc::cmsghdr = unsafe { std::mem::zeroed() };
        hdr.cmsg_len = cmsg_len as _;
        hdr.cmsg_level = level;
        hdr.cmsg_type = ty;
        unsafe {
            std::ptr::write_unaligned(buf.as_mut_ptr().add(offset).cast::<libc::cmsghdr>(), hdr);
        }
        buf[offset + hdr_len..offset + cmsg_len].copy_from_slice(payload);
        linux::cmsg_align_checked(cmsg_len).unwrap()
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn cmsg_abi_matches_libc_macros() {
        let hdr_len = linux::cmsg_align_checked(std::mem::size_of::<libc::cmsghdr>()).unwrap();
        let libc_hdr_len = unsafe { libc::CMSG_LEN(0) } as usize;
        assert_eq!(hdr_len, libc_hdr_len);

        let ts_space =
            unsafe { libc::CMSG_SPACE(std::mem::size_of::<libc::timespec>() as _) } as usize;
        assert!(
            linux::CMSG_BUF_LEN >= ts_space,
            "CMSG_BUF_LEN={} < CMSG_SPACE(timespec)={ts_space}",
            linux::CMSG_BUF_LEN
        );
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn timespec_to_ns_guards_bounds_and_overflow() {
        use super::linux::timespec_to_ns;

        assert_eq!(timespec_to_ns(0, 0), Some(0));
        assert_eq!(timespec_to_ns(0, 999_999_999), Some(999_999_999));
        assert_eq!(
            timespec_to_ns(1_700_000_000, 123_456_789),
            Some(1_700_000_000_123_456_789)
        );
        // Negative sec / nsec rejected
        assert_eq!(timespec_to_ns(-1, 0), None);
        assert_eq!(timespec_to_ns(0, -1), None);
        assert_eq!(timespec_to_ns(i64::MIN, 0), None);
        // nsec >= 1e9 rejected
        assert_eq!(timespec_to_ns(0, 1_000_000_000), None);
        assert_eq!(timespec_to_ns(1, 1_000_000_001), None);
        assert_eq!(timespec_to_ns(1, i64::MAX), None);
        // Exact u64::MAX boundary
        let max_sec = (u64::MAX / 1_000_000_000) as i64;
        let max_nsec = (u64::MAX % 1_000_000_000) as i64;
        assert_eq!(timespec_to_ns(max_sec, max_nsec), Some(u64::MAX));
        assert_eq!(timespec_to_ns(max_sec, max_nsec + 1), None);
        assert_eq!(timespec_to_ns(max_sec + 1, 0), None);
        assert_eq!(timespec_to_ns(i64::MAX, 0), None);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn extract_scm_timestampns_edge_cases() {
        use super::linux::{cmsg_align_checked, extract_scm_timestampns};

        let hdr_len = cmsg_align_checked(std::mem::size_of::<libc::cmsghdr>()).unwrap();
        let ts_size = std::mem::size_of::<libc::timespec>();

        // Empty and zero control_len -> None
        let empty = [0u8; 64];
        assert_eq!(extract_scm_timestampns(&[], 0), None);
        assert_eq!(extract_scm_timestampns(&empty, 0), None);
        // Truncated header -> None
        assert_eq!(extract_scm_timestampns(&empty, hdr_len - 1), None);
        // Zero cmsg_len (must not loop forever) -> None
        assert_eq!(extract_scm_timestampns(&empty, empty.len()), None);

        // cmsg_len smaller than hdr_len -> None
        let mut bad = [0u8; 64];
        let mut hdr: libc::cmsghdr = unsafe { std::mem::zeroed() };
        hdr.cmsg_len = (hdr_len - 1) as _;
        hdr.cmsg_level = libc::SOL_SOCKET;
        hdr.cmsg_type = libc::SCM_TIMESTAMPNS;
        unsafe {
            std::ptr::write_unaligned(bad.as_mut_ptr().cast::<libc::cmsghdr>(), hdr);
        }
        assert_eq!(extract_scm_timestampns(&bad, bad.len()), None);

        // Valid SCM_TIMESTAMPNS payload
        let ts = libc::timespec {
            tv_sec: 1_766_400_000 as _,
            tv_nsec: 42_000_789 as _,
        };
        let ts_bytes: &[u8] =
            unsafe { std::slice::from_raw_parts((&ts as *const libc::timespec).cast::<u8>(), ts_size) };

        let mut buf = [0u8; 128];
        let n1 = write_test_cmsg(&mut buf, 0, libc::SOL_SOCKET, libc::SCM_TIMESTAMPNS, ts_bytes);
        assert_eq!(
            extract_scm_timestampns(&buf, n1),
            Some(1_766_400_000_042_000_789)
        );
        // control_len > buf.len() safely clamped to buf.len()
        assert_eq!(
            extract_scm_timestampns(&buf, usize::MAX),
            Some(1_766_400_000_042_000_789)
        );
        // Truncated timespec (control_len cuts 1 byte off) -> None
        assert_eq!(extract_scm_timestampns(&buf, hdr_len + ts_size - 1), None);

        // Non-matching cmsg followed by SCM_TIMESTAMPNS
        let mut multi = [0u8; 128];
        let dummy = [1u8, 2, 3, 4];
        let off = write_test_cmsg(&mut multi, 0, libc::SOL_SOCKET, libc::SCM_TIMESTAMPNS + 1, &dummy);
        let n2 = write_test_cmsg(
            &mut multi,
            off,
            libc::SOL_SOCKET,
            libc::SCM_TIMESTAMPNS,
            ts_bytes,
        );
        assert_eq!(
            extract_scm_timestampns(&multi, off + n2),
            Some(1_766_400_000_042_000_789)
        );

        // Unaligned slice start (offset 1 byte)
        let mut unaligned = [0u8; 129];
        let nu = write_test_cmsg(
            &mut unaligned[1..],
            0,
            libc::SOL_SOCKET,
            libc::SCM_TIMESTAMPNS,
            ts_bytes,
        );
        assert_eq!(
            extract_scm_timestampns(&unaligned[1..], nu),
            Some(1_766_400_000_042_000_789)
        );

        // Non-matching cmsg only -> None
        let mut other = [0u8; 64];
        let no = write_test_cmsg(&mut other, 0, libc::SOL_SOCKET, libc::SCM_TIMESTAMPNS + 1, &dummy);
        assert_eq!(extract_scm_timestampns(&other, no), None);

        // SCM_TIMESTAMPNS with negative tv_sec -> None
        let bad_ts = libc::timespec {
            tv_sec: -5 as _,
            tv_nsec: 100 as _,
        };
        let bad_ts_bytes: &[u8] = unsafe {
            std::slice::from_raw_parts((&bad_ts as *const libc::timespec).cast::<u8>(), ts_size)
        };
        let mut bad_ts_buf = [0u8; 64];
        let nb = write_test_cmsg(
            &mut bad_ts_buf,
            0,
            libc::SOL_SOCKET,
            libc::SCM_TIMESTAMPNS,
            bad_ts_bytes,
        );
        assert_eq!(extract_scm_timestampns(&bad_ts_buf, nb), None);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn enable_and_receive_kernel_rx_timestamps_on_loopback() {
        let rx_sock = bind_loopback_v4();
        let tx_sock = bind_loopback_v4();
        let dst = rx_sock.local_addr().unwrap();

        assert!(
            enable_kernel_rx_timestamps(&rx_sock),
            "SO_TIMESTAMPNS should be supported on Linux/Android UDP socket"
        );

        let before_ns = clock_realtime_ns();
        let burst = 32usize;
        for seq in 0..burst {
            let payload = (seq as u64).to_be_bytes();
            tx_sock.send_to(&payload, dst).expect("send datagram");
        }

        let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
        let mut timestamps = Vec::with_capacity(burst);
        for _ in 0..16 {
            match batch.recv_batch(&rx_sock, UDP_BATCH_SIZE) {
                Ok(n) if n > 0 => {
                    for i in 0..n {
                        let ts = batch
                            .packet_rx_timestamp_ns(i)
                            .expect("expected SCM_TIMESTAMPNS when enabled");
                        timestamps.push(ts);
                    }
                    if timestamps.len() >= burst {
                        break;
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if timestamps.len() >= burst {
                        break;
                    }
                    std::thread::yield_now();
                }
                Err(e) => panic!("unexpected recv_batch error: {e}"),
            }
        }
        let after_ns = clock_realtime_ns();

        assert_eq!(timestamps.len(), burst);
        // Out-of-bounds slot returns None safely without panicking.
        assert_eq!(batch.packet_rx_timestamp_ns(UDP_BATCH_SIZE + 5), None);

        // Allow 50ms slack for coarse timer / VM scheduling differences vs CLOCK_REALTIME.
        let slack_ns = 50_000_000u64;
        for (idx, &ts) in timestamps.iter().enumerate() {
            assert!(
                ts >= before_ns.saturating_sub(slack_ns) && ts <= after_ns.saturating_add(slack_ns),
                "pkt {idx}: ts={ts} outside [{before_ns}, {after_ns}] +/- {slack_ns}"
            );
            if idx > 0 {
                assert!(
                    ts >= timestamps[idx - 1],
                    "pkt {idx}: non-monotonic timestamp {ts} < {}",
                    timestamps[idx - 1]
                );
            }
        }
    }

    #[test]
    fn disabled_so_timestampns_returns_none() {
        let rx_sock = bind_loopback_v4();
        let tx_sock = bind_loopback_v4();
        let dst = rx_sock.local_addr().unwrap();

        for seq in 0..8usize {
            tx_sock.send_to(&(seq as u32).to_be_bytes(), dst).unwrap();
        }

        let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();
        let mut received = 0usize;
        for _ in 0..16 {
            match batch.recv_batch(&rx_sock, UDP_BATCH_SIZE) {
                Ok(n) if n > 0 => {
                    for i in 0..n {
                        assert_eq!(batch.packet_rx_timestamp_ns(i), None);
                        received += 1;
                    }
                    if received >= 8 {
                        break;
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if received >= 8 {
                        break;
                    }
                    std::thread::yield_now();
                }
                Err(e) => panic!("unexpected recv_batch error: {e}"),
            }
        }
        assert_eq!(received, 8);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    #[ignore = "manual benchmark: run with --release -- --ignored --nocapture"]
    fn bench_recvmmsg_so_timestampns_overhead() {
        use std::time::Instant;

        let iterations = 5_000usize;
        let payload = [0xABu8; 256];

        for burst in [16usize, 32] {
            for enabled in [false, true] {
                let rx_sock = bind_loopback_v4();
                let tx_sock = bind_loopback_v4();
                let dst = rx_sock.local_addr().unwrap();
                if enabled {
                    assert!(enable_kernel_rx_timestamps(&rx_sock));
                }
                let mut batch: UdpBatchRx<UDP_BATCH_SIZE> = UdpBatchRx::new();

                let mut total_rx = 0usize;
                let mut total_ts_some = 0usize;
                let start = Instant::now();
                for _ in 0..iterations {
                    for _ in 0..burst {
                        let _ = tx_sock.send_to(&payload, dst);
                    }
                    let mut got = 0usize;
                    while got < burst {
                        match batch.recv_batch(&rx_sock, UDP_BATCH_SIZE) {
                            Ok(n) if n > 0 => {
                                for i in 0..n {
                                    if batch.packet_rx_timestamp_ns(i).is_some() {
                                        total_ts_some += 1;
                                    }
                                }
                                got += n;
                                total_rx += n;
                            }
                            Ok(_) => break,
                            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                std::thread::yield_now();
                            }
                            Err(e) => panic!("bench recv_batch error: {e}"),
                        }
                    }
                }
                let elapsed = start.elapsed();
                let ns_per_pkt = elapsed.as_nanos() as f64 / total_rx.max(1) as f64;
                let ns_per_batch = elapsed.as_nanos() as f64 / iterations as f64;
                println!(
                    "BENCH burst={burst:2} so_timestampns={enabled:<5} rx={total_rx} ts_some={total_ts_some} ns/batch={ns_per_batch:.1} ns/pkt={ns_per_pkt:.1}"
                );
            }
        }
    }

    #[test]
    fn kernel_rx_clock_tracks_relative_kernel_deltas() {
        let mut clk = KernelRxClock::new();
        // Anchor on first packet: kernel=1_000_000_000 ns, mono=100_000 us.
        assert_eq!(clk.resolve_us(Some(1_000_000_000), 100_000), 100_000);
        // Packet arrived in kernel 2.5 ms later, but userspace woke up 15 ms late
        // (115_000 us). Kernel timestamp removes the scheduling delay!
        assert_eq!(clk.resolve_us(Some(1_002_500_000), 115_000), 102_500);
        // Next packet arrived 2.5 ms after that while userspace still drains
        // the same batch (mono=115_000 us).
        assert_eq!(clk.resolve_us(Some(1_005_000_000), 115_000), 105_000);
    }

    #[test]
    fn kernel_rx_clock_none_falls_back_monotonically() {
        let mut clk = KernelRxClock::new();
        assert_eq!(clk.resolve_us(None, 50_000), 50_000);
        // Even if caller passes a regressed userspace timestamp, output is monotonic.
        assert_eq!(clk.resolve_us(None, 40_000), 50_000);
        assert_eq!(clk.resolve_us(None, 60_000), 60_000);
        // Anchor still establishes cleanly when kernel timestamps appear.
        assert_eq!(clk.resolve_us(Some(10_000_000_000), 62_500), 62_500);
        assert_eq!(clk.resolve_us(Some(10_002_500_000), 65_000), 65_000);
    }

    #[test]
    fn kernel_rx_clock_guards_forward_and_backward_ntp_jumps() {
        let mut clk = KernelRxClock::new();
        let base_k = 1_766_400_000_000_000_000u64;
        assert_eq!(clk.resolve_us(Some(base_k), 1_000_000), 1_000_000);
        assert_eq!(
            clk.resolve_us(Some(base_k + 2_500_000), 1_002_500),
            1_002_500
        );

        // NTP forward jump of > 1 hour (3_600 s).
        let fwd_k = base_k + 3_600_005_000_000;
        assert_eq!(clk.resolve_us(Some(fwd_k), 1_005_000), 1_005_000);
        // Subsequent packet tracks cleanly from the new anchor.
        assert_eq!(
            clk.resolve_us(Some(fwd_k + 2_500_000), 1_007_500),
            1_007_500
        );

        // NTP backward jump of > 1 hour (3_600 s).
        let bwd_k = base_k.saturating_sub(3_600_000_000_000);
        assert_eq!(clk.resolve_us(Some(bwd_k), 1_010_000), 1_010_000);
        // Subsequent packet tracks cleanly from the new anchor.
        assert_eq!(
            clk.resolve_us(Some(bwd_k + 2_500_000), 1_012_500),
            1_012_500
        );
    }

    #[test]
    fn kernel_rx_clock_guards_extreme_u64_values_and_underflow() {
        let mut clk = KernelRxClock::new();
        // Start at 0 ns and mono 0 us.
        assert_eq!(clk.resolve_us(Some(0), 0), 0);
        // Jump straight to u64::MAX.
        assert_eq!(clk.resolve_us(Some(u64::MAX), 2_500), 2_500);
        // Jump back to 0 ns.
        assert_eq!(clk.resolve_us(Some(0), 5_000), 5_000);

        // Start near u64::MAX mono_us to test checked_add overflow guard.
        let mut hi = KernelRxClock::new();
        assert_eq!(hi.resolve_us(Some(1_000_000), u64::MAX - 10), u64::MAX - 10);
        assert_eq!(hi.resolve_us(Some(1_020_000), u64::MAX - 5), u64::MAX - 5);

        // Start at mono_us = 100 us and step kernel back by 500 us (underflow guard).
        let mut lo = KernelRxClock::new();
        assert_eq!(lo.resolve_us(Some(10_000_000), 100), 100);
        assert_eq!(lo.resolve_us(Some(9_500_000), 102), 102);
    }

    #[test]
    fn kernel_rx_clock_clamps_small_backward_jitter_and_resets_anchor() {
        let mut clk = KernelRxClock::with_thresholds(50_000, 2_000);
        assert_eq!(clk.resolve_us(Some(10_000_000_000), 100_000), 100_000);
        assert_eq!(clk.resolve_us(Some(10_005_000_000), 105_000), 105_000);
        // Small backward jitter of 500 us (<= 2_000 us) is clamped monotonically.
        assert_eq!(clk.resolve_us(Some(10_004_500_000), 105_500), 105_500 - 500);
        // Larger backward regression of 5 ms (> 2_000 us) re-anchors to userspace now.
        assert_eq!(clk.resolve_us(Some(10_000_000_000), 106_000), 106_000);

        // Reset clears kernel anchor but preserves last_output_us monotonicity.
        clk.reset();
        assert_eq!(clk.resolve_us(Some(50_000_000_000), 100_000), 106_000);
        // Next packet maps to 102_500 (< 106_000 - 2_000), so it re-anchors to mono=108_500.
        assert_eq!(clk.resolve_us(Some(50_002_500_000), 108_500), 108_500);
    }

    #[test]
    fn kernel_rx_clock_step_threshold_boundary() {
        let mut clk = KernelRxClock::new();
        assert_eq!(clk.resolve_us(Some(1_000_000_000), 100_000), 100_000);
        // Exactly at +50 ms divergence: accepted (kernel timestamp leads mono by 50 ms).
        let exact_delta_ns = KERNEL_RX_STEP_THRESHOLD_US * 1_000;
        assert_eq!(
            clk.resolve_us(Some(1_000_000_000 + exact_delta_ns), 100_000),
            100_000 + KERNEL_RX_STEP_THRESHOLD_US
        );
        // Just over 50 ms divergence: rejected and re-anchored to userspace now.
        assert_eq!(
            clk.resolve_us(
                Some(1_000_000_000 + exact_delta_ns + 1_000),
                100_000
            ),
            100_000 + KERNEL_RX_STEP_THRESHOLD_US
        );
    }
}

#[allow(unexpected_cfgs)]
mod kani_proofs {
    #[cfg(kani)]
    use super::*;

    /// Prove that for arbitrary sequences of kernel timestamps (including 0,
    /// u64::MAX, backward steps, and >1 hour NTP jumps) and non-decreasing
    /// userspace monotonic timestamps, KernelRxClock::resolve_us:
    /// 1. Never panics or overflows.
    /// 2. Is strictly non-decreasing (monotonic).
    /// 3. Always stays within `step_threshold_us` of `userspace_mono_us`.
    #[cfg(kani)]
    #[kani::proof]
    fn prove_kernel_rx_clock_monotonic_and_bounded() {
        let mut clk = KernelRxClock::new();
        let mut prev_out: Option<u64> = None;
        let mut mono_us: u64 = kani::any();

        for _ in 0..3 {
            let k_ns: Option<u64> = kani::any();
            let out = clk.resolve_us(k_ns, mono_us);

            if let Some(prev) = prev_out {
                assert!(out >= prev, "KernelRxClock violated monotonicity");
            }
            assert!(
                out.abs_diff(mono_us) <= KERNEL_RX_STEP_THRESHOLD_US,
                "KernelRxClock exceeded step threshold bound"
            );

            prev_out = Some(out);
            let step: u64 = kani::any();
            mono_us = mono_us.saturating_add(step);
        }
    }

    /// Prove that reset() preserves global monotonicity across socket rebinds.
    #[cfg(kani)]
    #[kani::proof]
    fn prove_kernel_rx_clock_reset_preserves_monotonicity() {
        let mut clk = KernelRxClock::new();
        let k1: Option<u64> = kani::any();
        let m1: u64 = kani::any();
        let o1 = clk.resolve_us(k1, m1);

        clk.reset();

        let k2: Option<u64> = kani::any();
        let m2: u64 = kani::any();
        let o2 = clk.resolve_us(k2, m2);

        assert!(o2 >= o1, "reset() must preserve global monotonicity");
    }
}
