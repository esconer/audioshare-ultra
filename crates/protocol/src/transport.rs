//! Packet transport abstraction for zero-overhead UDP I/O and deterministic tests.

use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};

/// Minimal datagram transport trait implemented by [`std::net::UdpSocket`] and
/// [`MockPacketTransport`].
pub trait PacketTransport: Send {
    fn send_to(&self, buf: &[u8], addr: SocketAddr) -> io::Result<usize>;
    fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)>;
    fn local_addr(&self) -> io::Result<SocketAddr>;
}

impl PacketTransport for UdpSocket {
    #[inline]
    fn send_to(&self, buf: &[u8], addr: SocketAddr) -> io::Result<usize> {
        UdpSocket::send_to(self, buf, addr)
    }

    #[inline]
    fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        UdpSocket::recv_from(self, buf)
    }

    #[inline]
    fn local_addr(&self) -> io::Result<SocketAddr> {
        UdpSocket::local_addr(self)
    }
}

#[derive(Debug)]
struct MockTransportState {
    local_addr: SocketAddr,
    tx_queue: VecDeque<(Vec<u8>, SocketAddr)>,
    rx_queue: VecDeque<(Vec<u8>, SocketAddr)>,
    next_send_error: Option<io::ErrorKind>,
    next_recv_error: Option<io::ErrorKind>,
}

/// Thread-safe in-memory [`PacketTransport`] with TX/RX queues and one-shot
/// fault injection for deterministic transport and failover testing.
#[derive(Debug, Clone)]
pub struct MockPacketTransport {
    state: Arc<Mutex<MockTransportState>>,
}

impl MockPacketTransport {
    pub fn new(local_addr: SocketAddr) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockTransportState {
                local_addr,
                tx_queue: VecDeque::new(),
                rx_queue: VecDeque::new(),
                next_send_error: None,
                next_recv_error: None,
            })),
        }
    }

    /// Enqueues a datagram to be returned by the next [`PacketTransport::recv_from`].
    pub fn push_recv(&self, payload: Vec<u8>, from: SocketAddr) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.rx_queue.push_back((payload, from));
    }

    /// Pops the oldest datagram sent via [`PacketTransport::send_to`].
    pub fn pop_sent(&self) -> Option<(Vec<u8>, SocketAddr)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tx_queue.pop_front()
    }

    /// Drains all datagrams currently buffered in the TX queue.
    pub fn drain_sent(&self) -> Vec<(Vec<u8>, SocketAddr)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tx_queue.drain(..).collect()
    }

    /// Returns the number of datagrams currently waiting in the TX queue.
    pub fn sent_len(&self) -> usize {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tx_queue.len()
    }

    /// Injects a one-shot error returned by the next [`PacketTransport::send_to`].
    pub fn inject_next_send_error(&self, kind: io::ErrorKind) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next_send_error = Some(kind);
    }

    /// Injects a one-shot error returned by the next [`PacketTransport::recv_from`].
    pub fn inject_next_recv_error(&self, kind: io::ErrorKind) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next_recv_error = Some(kind);
    }
}

impl Default for MockPacketTransport {
    fn default() -> Self {
        Self::new(SocketAddr::from(([127, 0, 0, 1], 0)))
    }
}

impl PacketTransport for MockPacketTransport {
    fn send_to(&self, buf: &[u8], addr: SocketAddr) -> io::Result<usize> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kind) = st.next_send_error.take() {
            return Err(io::Error::from(kind));
        }
        st.tx_queue.push_back((buf.to_vec(), addr));
        Ok(buf.len())
    }

    fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kind) = st.next_recv_error.take() {
            return Err(io::Error::from(kind));
        }
        let Some((payload, from)) = st.rx_queue.pop_front() else {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        };
        let n = payload.len().min(buf.len());
        buf[..n].copy_from_slice(&payload[..n]);
        Ok((n, from))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.local_addr)
    }
}
