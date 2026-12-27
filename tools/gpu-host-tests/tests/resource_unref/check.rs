use super::*;
use crate::gpu::dma::refuse_frames;

#[test]
fn submit_refuses_each_missing_dma_buffer_before_queueing() {
    use crate::gpu::dma::{frame_attempts, refuse_frame_at};

    let build = || -> Option<Request> { submit(Tag::Sync(3), 7, Some(5), WordBuf::new()).into() };
    refuse_frame_at(0);
    let accepted = build().unwrap();
    let count = frame_attempts();
    assert_eq!(count, 2);
    assert_eq!(accepted.segment_count(), 2);
    assert_eq!(accepted.command_type(), cmd::SUBMIT_3D);
    for ordinal in 1..=count {
        refuse_frame_at(ordinal);
        assert!(build().is_none());
        assert_eq!(frame_attempts(), ordinal);
    }
    refuse_frame_at(0);
    assert!(build().is_some());
}

#[test]
fn context_destroy_uses_storage_reserved_before_frame_refusal() {
    let id = 19;
    let request = reserve_ctx_destroy(Tag::Sync(2), id).unwrap();
    refuse_frames();
    assert!(DmaBox::try_new(wire::HDR).is_none());

    assert_eq!(request.command_type(), cmd::CTX_DESTROY);
    assert_eq!(request.hdr.u32_at(wire::HDR_CTX), id);
    assert_eq!(request.tag, Tag::Sync(2));
    assert_eq!(request.segment_count(), 2);
}

/// QEMU's card answers a longer list with an error, which resets it for every program.
#[test]
fn a_backing_in_more_pieces_than_one_command_carries_is_refused() {
    let attach = |pages| attach_backing(Tag::Sync(1), 5, Arc::new(Pages::new(pages).unwrap()));
    assert!(attach(16_384).is_some());
    assert!(attach(16_385).is_none());
}

fn device() -> Device {
    let queue = Queue::new(32).unwrap();
    let size = usize::from(queue.size());
    Device {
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
    }
}

#[test]
fn native_fence_follows_queue_order() {
    let mut dev = device();
    let tokens = [Some(44), None, Some(9), Some(88)];
    for (context, token) in tokens.into_iter().enumerate() {
        let req = submit(
            Tag::Sync(context as u64),
            context as u32,
            token,
            WordBuf::new(),
        )
        .unwrap();
        assert!(dev.send(req).is_ok());
    }
    let avail = dev.queue.avail_addr();
    for (position, token) in tokens.into_iter().enumerate() {
        // The PCI double reads each available-ring head in the order the
        // renderer sees it. Each head indexes the request retained by send.
        let head = unsafe { ((avail as *const u16).add(2 + position)).read() } as usize;
        let request = dev.inflight[head].as_ref().unwrap();
        let issued = position as u64 + 1;
        assert_eq!(
            request.hdr.u64_at(wire::HDR_FENCE),
            token.map_or(0, |_| issued)
        );
        assert_eq!(
            request.fence, token,
            "native numbering changed the admission identity"
        );
        assert_eq!(dev.made_at[head], issued);
    }
    assert_eq!(dev.made(), 4);
}

#[test]
fn native_fence_backpressure_keeps_the_request_unchanged() {
    let mut dev = device();
    let filler = submit(Tag::Background, 0, None, WordBuf::new()).unwrap();
    let head = dev.queue.add(filler.segments()).unwrap();
    while dev.has_room(filler.segment_count()) {
        dev.queue.add(filler.segments()).unwrap();
    }
    let request = submit(Tag::Sync(90), 7, Some(90), WordBuf::new()).unwrap();
    let request = dev
        .send(request)
        .err()
        .expect("a full queue accepted the request");
    assert_eq!(dev.made(), 0);
    assert_eq!(request.hdr.u64_at(wire::HDR_FENCE), 90);
    assert_eq!(request.fence, Some(90));

    let used = dev.queue.used_addr();
    // Return the first two-descriptor fixture chain to make space for a retry.
    unsafe {
        ((used + 4) as *mut u32).write(u32::from(head));
        ((used + 8) as *mut u32).write(wire::HDR as u32);
        ((used + 2) as *mut u16).write(1);
    }
    assert_eq!(dev.queue.pop_used(), Ok(Some((head, wire::HDR as u32))));
    assert!(dev.send(request).is_ok());
    assert_eq!(dev.made(), 1);
    let mut sent = dev.inflight.iter().flatten();
    let accepted = sent.next().unwrap();
    assert_eq!(accepted.hdr.u64_at(wire::HDR_FENCE), 1);
    assert_eq!(accepted.fence, Some(90));
    assert!(sent.next().is_none());
}

#[test]
fn resource_unref_retires_backing_with_no_free_frames() {
    let mut dev = device();
    let (desc, avail, used) = (
        dev.queue.desc_addr(),
        dev.queue.avail_addr(),
        dev.queue.used_addr(),
    );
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
