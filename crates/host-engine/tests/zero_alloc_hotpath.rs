//! Integration verification that steady-state audio TX/RX hot paths perform
//! zero heap allocations (and zero reallocations) after warmup.
//!
//! This lives in its own integration test binary so the `#[global_allocator]`
//! wrapper never interferes with other unit tests in `audioshare-host-engine`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use audioshare_protocol::bundle::{pack_bundle, unpack_bundle};
use audioshare_protocol::crypto::{CipherSuite, SessionKey};
use audioshare_protocol::wire::{
    pack_datagram_with_capabilities, CodecMode, ParsedPacket, WireHeader,
};
use audioshare_protocol::MAX_SAFE_UDP_PAYLOAD;

struct CountingAllocator;

static COUNTING_ENABLED: AtomicBool = AtomicBool::new(false);
static ALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static REALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

// SAFETY: Every allocation, deallocation, and reallocation is forwarded
// unchanged to `std::alloc::System`. Counting uses lock-free relaxed atomics
// with no TLS, no allocation, and no re-entrancy.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            REALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn measure_allocs<F: FnOnce()>(f: F) -> (usize, usize) {
    ALLOC_CALLS.store(0, Ordering::SeqCst);
    REALLOC_CALLS.store(0, Ordering::SeqCst);
    COUNTING_ENABLED.store(true, Ordering::SeqCst);
    f();
    COUNTING_ENABLED.store(false, Ordering::SeqCst);
    (
        ALLOC_CALLS.load(Ordering::SeqCst),
        REALLOC_CALLS.load(Ordering::SeqCst),
    )
}

fn make_header(seq: u16, encrypted: bool) -> WireHeader {
    WireHeader {
        mode: CodecMode::OpusRld,
        subframe_count: 1,
        encrypted,
        sequence: seq,
        tx_timestamp_us: u32::from(seq) * 2500,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 0,
        header_crc16: 0,
    }
}

/// Single test entry point so libtest runs no concurrent worker threads while
/// `COUNTING_ENABLED` is true.
#[test]
fn steady_state_hot_paths_perform_zero_heap_allocations() {
    const WARMUP_ITERS: u16 = 16;
    const STEADY_ITERS: u16 = 500;

    let payload = [0xABu8; 240];
    let fec_n1 = [0xCDu8; 40];
    let mut tx_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut rx_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];

    // 1. Plaintext WirePacket pack + parse roundtrip.
    for i in 0..WARMUP_ITERS {
        let len = pack_datagram_with_capabilities(
            make_header(i, false),
            true,
            &payload,
            &fec_n1,
            &[],
            None,
            &mut tx_buf,
        )
        .expect("warmup plaintext pack");
        let parsed = ParsedPacket::parse_and_decrypt(&mut tx_buf[..len], None)
            .expect("warmup plaintext parse");
        assert_eq!(parsed.primary_payload.len(), payload.len());
    }
    let (allocs, reallocs) = measure_allocs(|| {
        for i in WARMUP_ITERS..(WARMUP_ITERS + STEADY_ITERS) {
            let len = pack_datagram_with_capabilities(
                make_header(i, false),
                true,
                &payload,
                &fec_n1,
                &[],
                None,
                &mut tx_buf,
            )
            .expect("plaintext pack");
            let parsed = ParsedPacket::parse_and_decrypt(&mut tx_buf[..len], None)
                .expect("plaintext parse");
            assert_eq!(parsed.primary_payload.len(), payload.len());
        }
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "plaintext pack/parse allocated in steady state"
    );

    // 2. AEAD ChaCha20-Poly1305 pack + decrypt roundtrip.
    let chacha_key = SessionKey::from_pin_with_suite("482913", CipherSuite::ChaCha20Poly1305);
    for i in 0..WARMUP_ITERS {
        let len = pack_datagram_with_capabilities(
            make_header(i, true),
            true,
            &payload,
            &fec_n1,
            &[],
            Some(&chacha_key),
            &mut tx_buf,
        )
        .expect("warmup chacha pack");
        let parsed = ParsedPacket::parse_and_decrypt(&mut tx_buf[..len], Some(&chacha_key))
            .expect("warmup chacha decrypt");
        assert_eq!(parsed.primary_payload.len(), payload.len());
    }
    let (allocs, reallocs) = measure_allocs(|| {
        for i in WARMUP_ITERS..(WARMUP_ITERS + STEADY_ITERS) {
            let len = pack_datagram_with_capabilities(
                make_header(i, true),
                true,
                &payload,
                &fec_n1,
                &[],
                Some(&chacha_key),
                &mut tx_buf,
            )
            .expect("chacha pack");
            let parsed = ParsedPacket::parse_and_decrypt(&mut tx_buf[..len], Some(&chacha_key))
                .expect("chacha decrypt");
            assert_eq!(parsed.primary_payload.len(), payload.len());
        }
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "ChaCha20-Poly1305 pack/decrypt allocated in steady state"
    );

    // 3. AEAD AES-128-GCM pack + decrypt roundtrip.
    let aes_key = SessionKey::from_pin_with_suite("482913", CipherSuite::Aes128Gcm);
    for i in 0..WARMUP_ITERS {
        let len = pack_datagram_with_capabilities(
            make_header(i, true),
            true,
            &payload,
            &fec_n1,
            &[],
            Some(&aes_key),
            &mut tx_buf,
        )
        .expect("warmup aes pack");
        let parsed = ParsedPacket::parse_and_decrypt(&mut tx_buf[..len], Some(&aes_key))
            .expect("warmup aes decrypt");
        assert_eq!(parsed.primary_payload.len(), payload.len());
    }
    let (allocs, reallocs) = measure_allocs(|| {
        for i in WARMUP_ITERS..(WARMUP_ITERS + STEADY_ITERS) {
            let len = pack_datagram_with_capabilities(
                make_header(i, true),
                true,
                &payload,
                &fec_n1,
                &[],
                Some(&aes_key),
                &mut tx_buf,
            )
            .expect("aes pack");
            let parsed = ParsedPacket::parse_and_decrypt(&mut tx_buf[..len], Some(&aes_key))
                .expect("aes decrypt");
            assert_eq!(parsed.primary_payload.len(), payload.len());
        }
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "AES-128-GCM pack/decrypt allocated in steady state"
    );

    // 4. Subframe bundle encode + decode roundtrip (2 and 4 subframes).
    let sf_a = [0x11u8; 80];
    let sf_b = [0x22u8; 80];
    let sf_c = [0x33u8; 80];
    let sf_d = [0x44u8; 80];
    let frames_2: [&[u8]; 2] = [&sf_a, &sf_b];
    let frames_4: [&[u8]; 4] = [&sf_a, &sf_b, &sf_c, &sf_d];
    let mut bundle_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];

    for _ in 0..WARMUP_ITERS {
        let len2 = pack_bundle(&frames_2, &mut bundle_buf).expect("warmup pack_bundle 2");
        let u2 = unpack_bundle(&bundle_buf[..len2]).expect("warmup unpack_bundle 2");
        assert_eq!(u2.len(), 2);
        let len4 = pack_bundle(&frames_4, &mut bundle_buf).expect("warmup pack_bundle 4");
        let u4 = unpack_bundle(&bundle_buf[..len4]).expect("warmup unpack_bundle 4");
        assert_eq!(u4.len(), 4);
    }
    let (allocs, reallocs) = measure_allocs(|| {
        for _ in 0..STEADY_ITERS {
            let len2 = pack_bundle(&frames_2, &mut bundle_buf).expect("pack_bundle 2");
            let u2 = unpack_bundle(&bundle_buf[..len2]).expect("unpack_bundle 2");
            assert_eq!(u2.len(), 2);
            let len4 = pack_bundle(&frames_4, &mut bundle_buf).expect("pack_bundle 4");
            let u4 = unpack_bundle(&bundle_buf[..len4]).expect("unpack_bundle 4");
            assert_eq!(u4.len(), 4);
        }
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "bundle pack/unpack allocated in steady state"
    );

    // 5. Loopback UDP single-peer encrypted pack + send_to + recv_from + decrypt.
    let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx");
    let rx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
    rx_sock
        .set_read_timeout(Some(Duration::from_millis(500)))
        .expect("set_read_timeout");
    let dst = rx_sock.local_addr().expect("local_addr");

    for i in 0..WARMUP_ITERS {
        let len = pack_datagram_with_capabilities(
            make_header(i, true),
            true,
            &payload,
            &[],
            &[],
            Some(&chacha_key),
            &mut tx_buf,
        )
        .expect("warmup udp pack");
        tx_sock.send_to(&tx_buf[..len], dst).expect("warmup send");
        let (n, _) = rx_sock.recv_from(&mut rx_buf).expect("warmup recv");
        let parsed = ParsedPacket::parse_and_decrypt(&mut rx_buf[..n], Some(&chacha_key))
            .expect("warmup udp decrypt");
        assert_eq!(parsed.header.sequence, i);
    }
    let (allocs, reallocs) = measure_allocs(|| {
        for i in WARMUP_ITERS..(WARMUP_ITERS + 128) {
            let len = pack_datagram_with_capabilities(
                make_header(i, true),
                true,
                &payload,
                &[],
                &[],
                Some(&chacha_key),
                &mut tx_buf,
            )
            .expect("udp pack");
            tx_sock.send_to(&tx_buf[..len], dst).expect("udp send");
            let (n, _) = rx_sock.recv_from(&mut rx_buf).expect("udp recv");
            let parsed = ParsedPacket::parse_and_decrypt(&mut rx_buf[..n], Some(&chacha_key))
                .expect("udp decrypt");
            assert_eq!(parsed.header.sequence, i);
        }
    });
    assert_eq!(
        (allocs, reallocs),
        (0, 0),
        "UDP loopback encrypted send/recv/decrypt allocated in steady state"
    );
}
