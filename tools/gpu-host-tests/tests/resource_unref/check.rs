use super::*;
use crate::gpu::dma::refuse_frames;

#[test]
fn context_destroy_uses_storage_reserved_before_frame_refusal() {
    let id = 19;
    let retire = || ctx_destroy(Tag::Sync(2), id);
    refuse_frames();
    assert!(DmaBox::try_new(wire::HDR).is_none());

    let request = retire();
    assert_eq!(request.command_type(), cmd::CTX_DESTROY);
    assert_eq!(request.hdr.u32_at(wire::HDR_CTX), id);
    assert_eq!(request.tag, Tag::Sync(2));
    assert_eq!(request.segment_count(), 2);
}

#[test]
fn resource_unref_retires_backing_with_no_free_frames() {
    let queue = Queue::new(32).unwrap();
    let (desc, avail, used) = (queue.desc_addr(), queue.avail_addr(), queue.used_addr());
    let size = usize::from(queue.size());
    let mut dev = Device {
        pci: VirtioPciDevice,
        queue,
        inflight: (0..size).map(|_| None).collect(),
        made_at: vec![0; size],
        made: 0,
        answered: 0,
        info: Info {
            features: 0,
            capset_ids: Vec::new(),
            capset: None,
            scanouts: Vec::new(),
            num_scanouts: 0,
        },
        irq: Irq::Intx(0),
        isr: 0,
    };
    let id = 73;
    let backing = Arc::new(Pages::new(1).unwrap());
    let pinned = Arc::downgrade(&backing);
    let reserved = reserve_resource_unref().expect("resource creation reserves UNREF");
    refuse_frames();
    assert!(DmaBox::try_new(wire::HDR).is_none());

    let req = resource_unref(reserved, 1, id, backing);
    assert!(dev.send(req).is_ok());
    assert!(
        pinned.upgrade().is_some(),
        "backing freed while the device owns the request"
    );

    // Read the chain as the device would and put its success response on the used ring.
    unsafe {
        let head = u64::from(((avail + 4) as *const u16).read());
        let header = desc + 16 * head;
        let cmd = (header as *const u64).read();
        assert_eq!((cmd as *const u32).read(), wire::cmd::RESOURCE_UNREF);
        assert_eq!(((cmd + wire::HDR as u64) as *const u32).read(), id);
        let next = u64::from(((header + 14) as *const u16).read());
        let response = ((desc + 16 * next) as *const u64).read();
        (response as *mut u32).write(wire::resp::OK_NODATA);
        ((used + 4) as *mut u32).write(head as u32);
        ((used + 8) as *mut u32).write(wire::HDR as u32);
        ((used + 2) as *mut u16).write(1);
    }
    assert!(
        matches!(dev.reap(), Reap::Done(d) if d.answer == resp::OK_NODATA && d.tag == Tag::Sync(1))
    );
    assert!(
        pinned.upgrade().is_none(),
        "the answer did not release the backing"
    );
}
