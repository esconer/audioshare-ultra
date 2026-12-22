//! Cross-platform Wi-Fi WMM QoS / DSCP socket tagging helpers (`IP_TOS` / `IPV6_TCLASS`).
//!
//! All DSCP values are 6-bit RFC 2474 codepoints (`0..=63`). When encoded into
//! the IPv4 TOS / IPv6 Traffic Class byte, ECN bits (bits 0..=1) are always
//! preserved as `0`: `tos_byte = dscp << 2`.
//!
//! Tagging at call sites MUST be best-effort (`let _ = apply_udp_dscp(...)`):
//! restricted sandboxes, VPNs, or OS policies may deny `setsockopt`, and audio
//! socket creation must never fail because of QoS marking.

use std::io;
use std::net::UdpSocket;

/// DSCP CS0 (`0`, TOS `0x00`): Best-effort traffic (`WMM AC_BE`).
pub const DSCP_CS0: u8 = 0;

/// DSCP CS4 (`32`, TOS `0x80`): Real-time interactive (`WMM AC_VI`).
pub const DSCP_CS4: u8 = 32;

/// DSCP AF41 (`34`, TOS `0x88`): Assured Forwarding video (`WMM AC_VI`).
/// Often safer on consumer routers that throttle `AC_VO` for high-bitrate streams.
pub const DSCP_AF41: u8 = 34;

/// DSCP CS5 (`40`, TOS `0xA0`): Broadcast/multimedia (`WMM AC_VI` / `AC_VO`).
/// Matches AudioShare's historical `0xA0` default for 802.11n/ax MCS & Block-ACK on 2.4 GHz.
pub const DSCP_CS5: u8 = 40;

/// DSCP EF (`46`, TOS `0xB8`): Expedited Forwarding (`WMM AC_VO`, RFC 8325).
pub const DSCP_EF: u8 = 46;

/// Encode a 6-bit DSCP codepoint into an IPv4 TOS / IPv6 Traffic Class byte
/// with ECN bits strictly preserved as `0`.
#[inline]
pub const fn dscp_to_tos_byte(dscp: u8) -> u8 {
    debug_assert!(dscp <= 63, "DSCP value must fit in 6 bits (0..=63)");
    (dscp & 0x3F) << 2
}

/// Typed DSCP / WMM Access Category class for UDP audio sockets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DscpClass {
    /// Best Effort (`DSCP 0`, TOS `0x00`, WMM `AC_BE`).
    BestEffort,
    /// Video / high-throughput media (`DSCP AF41 = 34`, TOS `0x88`, WMM `AC_VI`).
    /// Preferred when routers aggressively throttle `AC_VO` on high-bitrate streams.
    VideoAf41,
    /// AudioShare historical default (`DSCP CS5 = 40`, TOS `0xA0`, WMM `AC_VI`).
    /// Preserves full 802.11n/ax MCS & Block-ACK aggregation on 2.4 GHz Wi-Fi.
    #[default]
    MediaCs5,
    /// Expedited Forwarding voice (`DSCP EF = 46`, TOS `0xB8`, WMM `AC_VO`).
    /// Lowest airtime contention on RFC 8325 APs when bitrate fits `AC_VO`.
    VoiceEf,
}

impl DscpClass {
    /// Returns the 6-bit RFC 2474 DSCP codepoint (`0..=63`).
    #[inline]
    pub const fn dscp(self) -> u8 {
        match self {
            Self::BestEffort => DSCP_CS0,
            Self::VideoAf41 => DSCP_AF41,
            Self::MediaCs5 => DSCP_CS5,
            Self::VoiceEf => DSCP_EF,
        }
    }

    /// Returns the IPv4 `IP_TOS` / IPv6 `IPV6_TCLASS` byte with ECN bits cleared (`dscp << 2`).
    #[inline]
    pub const fn tos_byte(self) -> u8 {
        dscp_to_tos_byte(self.dscp())
    }

    /// Returns the conventional IEEE 802.11e WMM Access Category name.
    #[inline]
    pub const fn wmm_ac_name(self) -> &'static str {
        match self {
            Self::BestEffort => "AC_BE",
            Self::VideoAf41 | Self::MediaCs5 => "AC_VI",
            Self::VoiceEf => "AC_VO",
        }
    }
}

/// Apply DSCP / Traffic Class marking to a bound `UdpSocket`.
///
/// - On Unix (Linux, Android, macOS, BSD): calls `setsockopt` with `IP_TOS` for
///   IPv4 sockets, or `IPV6_TCLASS` (plus best-effort `IP_TOS` for dual-stack
///   sockets) for IPv6 sockets.
/// - On Windows: safe no-op returning `Ok(())`, because Windows deprecates raw
///   `IP_TOS` unless `DisableUserTOSSetting` is configured in the registry.
/// - On all platforms: callers should treat failures as best-effort and never
///   abort audio socket creation.
pub fn apply_udp_dscp(socket: &UdpSocket, class: DscpClass) -> io::Result<()> {
    let tos = class.tos_byte();
    apply_udp_tos_raw(socket, tos)
}

#[cfg(unix)]
fn apply_udp_tos_raw(socket: &UdpSocket, tos: u8) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let fd = socket.as_raw_fd();
    let val: libc::c_int = i32::from(tos);
    let len = std::mem::size_of_val(&val) as libc::socklen_t;
    let is_ipv6 = socket.local_addr().is_ok_and(|a| a.is_ipv6());

    let ret = if is_ipv6 {
        // SAFETY: `fd` is a valid open socket owned by `socket`, and `val` is a
        // valid initialized `libc::c_int` whose size matches `len`.
        let r6 = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IPV6,
                libc::IPV6_TCLASS,
                &val as *const libc::c_int as *const libc::c_void,
                len,
            )
        };
        // Best-effort IPv4-mapped dual-stack marking; ignore errors on v6-only sockets.
        let _ = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                libc::IP_TOS,
                &val as *const libc::c_int as *const libc::c_void,
                len,
            )
        };
        r6
    } else {
        // SAFETY: `fd` is a valid open socket owned by `socket`, and `val` is a
        // valid initialized `libc::c_int` whose size matches `len`.
        unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                libc::IP_TOS,
                &val as *const libc::c_int as *const libc::c_void,
                len,
            )
        }
    };

    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn apply_udp_tos_raw(_socket: &UdpSocket, _tos: u8) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dscp_constants_and_tos_bytes_preserve_zero_ecn() {
        assert_eq!(DscpClass::BestEffort.dscp(), 0);
        assert_eq!(DscpClass::BestEffort.tos_byte(), 0x00);
        assert_eq!(DscpClass::BestEffort.wmm_ac_name(), "AC_BE");

        assert_eq!(DSCP_CS4, 32);
        assert_eq!(dscp_to_tos_byte(DSCP_CS4), 0x80);

        assert_eq!(DscpClass::VideoAf41.dscp(), 34);
        assert_eq!(DscpClass::VideoAf41.tos_byte(), 0x88);
        assert_eq!(DscpClass::VideoAf41.tos_byte(), 136);
        assert_eq!(DscpClass::VideoAf41.wmm_ac_name(), "AC_VI");

        assert_eq!(DscpClass::MediaCs5.dscp(), 40);
        assert_eq!(DscpClass::MediaCs5.tos_byte(), 0xA0);
        assert_eq!(DscpClass::MediaCs5.tos_byte(), 160);
        assert_eq!(DscpClass::MediaCs5.wmm_ac_name(), "AC_VI");

        assert_eq!(DscpClass::VoiceEf.dscp(), 46);
        assert_eq!(DscpClass::VoiceEf.tos_byte(), 0xB8);
        assert_eq!(DscpClass::VoiceEf.tos_byte(), 184);
        assert_eq!(DscpClass::VoiceEf.wmm_ac_name(), "AC_VO");

        assert_eq!(DscpClass::default(), DscpClass::MediaCs5);

        for class in [
            DscpClass::BestEffort,
            DscpClass::VideoAf41,
            DscpClass::MediaCs5,
            DscpClass::VoiceEf,
        ] {
            assert!(class.dscp() <= 63);
            assert_eq!(class.tos_byte() & 0x03, 0, "ECN bits must stay 0");
        }
    }

    #[cfg(all(unix, not(miri)))]
    fn read_sockopt_int(
        socket: &UdpSocket,
        level: libc::c_int,
        optname: libc::c_int,
    ) -> io::Result<i32> {
        use std::os::fd::AsRawFd;

        let mut val: libc::c_int = 0;
        let mut len: libc::socklen_t = std::mem::size_of_val(&val) as libc::socklen_t;
        // SAFETY: `socket` owns a valid fd, and `val`/`len` are valid initialized out-params.
        let ret = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                level,
                optname,
                &mut val as *mut libc::c_int as *mut libc::c_void,
                &mut len,
            )
        };
        if ret == 0 {
            Ok(val)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(all(unix, not(miri)))]
    #[test]
    fn ipv4_loopback_sets_and_reads_back_ip_tos() {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind IPv4 loopback");
        for class in [
            DscpClass::MediaCs5,
            DscpClass::VideoAf41,
            DscpClass::VoiceEf,
            DscpClass::BestEffort,
        ] {
            apply_udp_dscp(&sock, class).expect("apply IP_TOS");
            let readback = read_sockopt_int(&sock, libc::IPPROTO_IP, libc::IP_TOS)
                .expect("readback IP_TOS");
            assert_eq!(
                readback,
                i32::from(class.tos_byte()),
                "IP_TOS mismatch for {class:?}"
            );
        }
    }

    #[cfg(all(unix, not(miri)))]
    #[test]
    fn ipv6_loopback_best_effort_tclass() {
        let Ok(sock) = UdpSocket::bind("[::1]:0") else {
            return; // IPv6 loopback disabled in this environment
        };
        if apply_udp_dscp(&sock, DscpClass::MediaCs5).is_ok() {
            let readback = read_sockopt_int(&sock, libc::IPPROTO_IPV6, libc::IPV6_TCLASS)
                .expect("readback IPV6_TCLASS");
            assert_eq!(readback, i32::from(DscpClass::MediaCs5.tos_byte()));
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn kani_dscp_to_tos_byte_ecn_zero_and_bijection() {
        let dscp: u8 = kani::any();
        // Matches the `debug_assert!(dscp <= 63)` RFC 2474 6-bit codepoint contract.
        kani::assume(dscp <= 63);

        let tos = dscp_to_tos_byte(dscp);

        // (a) ECN bits (bits 0..=1) are strictly preserved as 0.
        assert!((tos & 0x03) == 0);
        // (b) Exact bijection on all 64 DSCP codepoints.
        assert!((tos >> 2) == dscp);

        // Anti-vacuity witnesses across the full 6-bit range.
        kani::cover!(dscp == 0 && tos == 0x00, "DSCP CS0 witness");
        kani::cover!(dscp == DSCP_CS5 && tos == 0xA0, "DSCP CS5 witness");
        kani::cover!(dscp == 63 && tos == 0xFC, "DSCP max 63 witness");

        // (c) All DscpClass variants map to distinct, valid, ECN-zero TOS bytes.
        let classes = [
            DscpClass::BestEffort,
            DscpClass::VideoAf41,
            DscpClass::MediaCs5,
            DscpClass::VoiceEf,
        ];
        let mut i = 0;
        while i < classes.len() {
            let c = classes[i];
            let c_dscp = c.dscp();
            let c_tos = c.tos_byte();
            assert!(c_dscp <= 63);
            assert!((c_tos & 0x03) == 0);
            assert!((c_tos >> 2) == c_dscp);
            let mut j = i + 1;
            while j < classes.len() {
                assert!(c_tos != classes[j].tos_byte());
                assert!(c_dscp != classes[j].dscp());
                j += 1;
            }
            i += 1;
        }
    }
}

