//! The x86-64 driver on a legacy PCI device that segments TCPv4: a batch goes
//! out as one chain over the pages of its payload, for one notice, and those
//! pages stay referenced until the device returns the chain. Frames that come
//! while the driver empties its receive queue raise no interrupt, and the one
//! after that does.
use virtio_net_host_tests::drivers::virtio::{net_legacy, net_offload::TxOffload, pci_x86};
use virtio_net_host_tests::net::packet::{FramePoolBuilder, Fragments};
use virtio_net_host_tests::support::{frame_number, numbered_frame, tcp_frame};

const MAC: u64 = 1 << 5;
const CSUM: u64 = 1;
const HOST_TSO4: u64 = 1 << 11;
const ANY_LAYOUT: u64 = 1 << 27;
/// Ethernet, IPv4, and TCP headers.
const HEADERS: usize = 54;

fn receive_all() -> Vec<u32> {
    let mut buffer = [0; 2048];
    std::iter::from_fn(|| net_legacy::receive(0, &mut buffer).map(|len| frame_number(&buffer[..len]))).collect()
}

#[test]
fn a_batch_is_one_notice_and_a_burst_is_one_interrupt() {
    pci_x86::offer(MAC | CSUM | HOST_TSO4 | ANY_LAYOUT);
    net_legacy::init().expect("init");
    assert!(net_legacy::tso_max_frame(0).is_some());

    // Sixteen pages of payload in segments of 1448 bytes.
    let mut pages = FramePoolBuilder::<16>::new();
    pages.provision(16);
    let pages = pages.finish::<0>();
    let len = 15 * 4096 + 1000;
    let frame = tcp_frame(1000, 22, len);
    let mut payload = Fragments::new();
    for piece in frame[HEADERS..].chunks(4096) {
        let mut page = pages.take().expect("a page");
        page.writable()[..piece.len()].copy_from_slice(piece);
        payload.try_push(page.into_fragment(0..piece.len())).unwrap();
    }
    pci_x86::with(|d| {
        d.holds_tx = true;
        d.notices = [0; 2];
    });
    net_legacy::transmit_fragments(0, &frame[..HEADERS], &payload, Some(TxOffload::Tcp4 { mss: 1448 })).expect("sent");
    drop(payload);
    pci_x86::with(|d| {
        assert_eq!(d.notices, [0, 1]);
        let sent = &d.sent[0];
        assert_eq!(sent.parts.len(), 17, "{:?}", sent.parts);
        // NEEDS_CSUM, GSO_TCPV4, and the lengths of section 5.1.6.
        assert_eq!(sent.bytes[..10], [1, 1, 54, 0, 0xa8, 5, 34, 0, 16, 0]);
        assert!(sent.bytes[10..] == frame[..], "the frame changed on its way");
    });
    assert_eq!(receive_all(), []);
    assert!(!pages.has_free(), "the device still reads these pages");
    pci_x86::with(|d| {
        d.finish_tx();
        d.holds_tx = false;
        d.notices = [0; 2];
        d.interrupts = 0;
    });
    assert_eq!(receive_all(), []);
    assert!(pages.has_free(), "the pages come back when the receive queue is empty");

    // A burst longer than the queue, whose frames come while it is emptied.
    let mut buffer = [0; 2048];
    for n in 0..1000 {
        assert!(pci_x86::deliver(10, &numbered_frame(n)));
        if n >= 100 {
            let len = net_legacy::receive(0, &mut buffer).expect("a frame");
            assert_eq!(frame_number(&buffer[..len]), n - 100);
        }
    }
    assert_eq!(receive_all(), (900..1000).collect::<Vec<_>>());
    pci_x86::with(|d| {
        // One for each of the hundred frames before the driver ran.
        assert!(d.interrupts <= 101, "{} interrupts", d.interrupts);
        assert!(d.notices[0] <= 1000 / 64 + 1, "{} notices", d.notices[0]);
        d.interrupts = 0;
    });
    assert!(pci_x86::deliver(10, &numbered_frame(7)));
    pci_x86::with(|d| assert_eq!(d.interrupts, 1, "nothing tells the driver of this frame"));
    assert_eq!(receive_all(), [7]);
}
