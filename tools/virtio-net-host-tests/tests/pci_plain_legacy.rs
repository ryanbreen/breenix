//! The x86-64 driver on a legacy PCI device without offloads and without
//! VIRTIO_F_ANY_LAYOUT: `virtio_net_hdr` is in a descriptor of its own (virtio
//! 1.0 section 5.1.6.6), payload pages are still gathered, and a frame that
//! needs the device's checksum goes back to the caller.
use virtio_net_host_tests::drivers::virtio::net_offload::{OffloadError, TxOffload};
use virtio_net_host_tests::drivers::virtio::{net_legacy, pci_x86};
use virtio_net_host_tests::net::packet::{FramePoolBuilder, Fragments};
use virtio_net_host_tests::support::tcp_frame;

#[test]
fn the_header_has_its_own_descriptor_and_no_offload_is_used() {
    // Segmentation without the checksums it needs is not used either.
    pci_x86::offer(1 << 5 | 1 << 11);
    net_legacy::init().expect("init");
    assert!(net_legacy::gathers(0));
    assert_eq!(net_legacy::tso_max_frame(0), None);

    let frame = tcp_frame(1000, 22, 1000);
    net_legacy::transmit(0, &frame).expect("sent");

    let mut pages = FramePoolBuilder::<1>::new();
    pages.provision(1);
    let mut page = pages.finish::<0>().take().expect("a page");
    page.writable()[..1000].copy_from_slice(&frame[54..]);
    let payload = Fragments::from_fragment(page.into_fragment(0..1000));
    net_legacy::transmit_fragments(0, &frame[..54], &payload, None).expect("sent");
    let offload = Some(TxOffload::Tcp4 { mss: 1460 });
    let refused = net_legacy::transmit_fragments(0, &frame[..54], &payload, offload);
    assert!(matches!(refused, Err(OffloadError::Unsupported(_))));

    pci_x86::with(|d| {
        let parts: Vec<_> = d.sent.iter().map(|sent| &sent.parts[..]).collect();
        assert_eq!(parts, [&[10, 1054][..], &[10, 54, 1000]]);
        for sent in &d.sent {
            assert_eq!(sent.bytes[..10], [0; 10]);
            assert!(sent.bytes[10..] == frame[..]);
        }
    });
}
