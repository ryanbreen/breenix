use super::*;
use crate::gpu::dma::REFUSE_DMA;

static FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn with_submission_chunk(test: impl FnOnce(encode::Chunk, &mut Device) -> bool) {
    let _fixture = FIXTURE.lock().unwrap();
    let mut ids = Ids {
        sids: Pool::new(1, 2).unwrap(),
        mobs: Pool::new(1, 16).unwrap(),
        cids: Pool::new(1, 2).unwrap(),
        gen: 0,
        res: Rows::new(),
        ctxs: Rows::new(),
        transient: Rows::new(),
        screen: None,
        screen_plan: None,
        screen_sid: None,
        screen_max: (2560, 1600),
        orphans: false,
    };
    ids.ctxs.try_insert(1, Dx {
        cid: 1, gen: 0, owned: true, defined: true, mobs_defined: 0xff,
        objects: objects::Context::new(1, [1, 2, 3, 4, 5, 6, 7, 8], 1, 1).unwrap(),
    }).unwrap();
    *IDS.lock() = Some(ids);
    let pages = Arc::new(Pages::new(1).unwrap());
    let (sid, mob) = transient(Some(Arc::clone(&pages))).unwrap();
    let mut b = Builder::new();
    define_transient(&mut b, sid, 0, wire::format::BGRA, 1, 1);
    destroy_transient(&mut b, sid);
    let mut chunk = encode::chunk(b).unwrap();
    chunk.transient.push(sid);
    let mut registers = [0; 256];
    let fence = Arc::new(PageTree::new(Arc::new(Pages::new(1).unwrap())).unwrap());
    let mut device = idle_device(&mut registers);
    device.fence = Some((15, Arc::clone(&fence)));
    if test(chunk, &mut device) {
        let (address, _, _) = reported_buffer(&registers);
        complete(address);
        fence.data.write(0, &1u64.to_le_bytes());
        assert!(matches!(device.reap(), Reap::Done(_)));
    } else {
        assert_eq!(registers[wire::reg::COMMAND_HIGH as usize], 0);
        assert_eq!(registers[wire::reg::COMMAND_LOW as usize], 0);
    }
    assert_eq!(device.outstanding(), 0);
    assert_eq!(transient(Some(pages)), Some((sid, mob)), "submission leaked transient IDs");
    IDS.lock().take().unwrap();
}

fn idle_device(registers: &mut [u32; 256]) -> Device {
    Device {
        registers: registers.as_mut_ptr() as u64,
        profile: Profile {
            dx: 0, bgra: 0, rgba: 0, r8: 0, width: 0, height: 0,
            screen_width: 0, screen_height: 0, contexts: 0, surfaces: 0,
        },
        pending: VecDeque::with_capacity(1),
        tables: Vec::new(),
        fence: None,
        next_id: 1,
        next_slot: 0,
        stopped: false,
        reset: Reset::Idle,
        reset_backing: ResetBacking::reserve().unwrap(),
        cleaning: false,
        service_dma: None,
    }
}

fn reported_buffer(registers: &[u32]) -> (u64, u64, usize) {
    let addr = (registers[wire::reg::COMMAND_HIGH as usize] as u64) << 32
        | u64::from(registers[wire::reg::COMMAND_LOW as usize]);
    assert_ne!(addr, 0, "reset did not issue a teardown buffer");
    let header = addr as *const u32;
    // The host DMA fixture keeps the submitted header stable until completion.
    let id = unsafe { header.add(2).cast::<u64>().read() };
    let len = unsafe { header.add(5).read() } as usize;
    assert!((1..=wire::CB_MAX_BYTES).contains(&len));
    (addr, id, len)
}

fn complete(addr: u64) {
    // Emulate a device completing queue 0. The header allocation remains live.
    unsafe { (addr as *mut u32).write(wire::status::COMPLETED) };
}

#[test]
fn reset_confirms_only_after_bounded_batches_using_one_dma_buffer() {
    let _fixture = FIXTURE.lock().unwrap();
    // The 13,108th bound surface exceeds one command buffer.
    let count = wire::CB_MAX_BYTES / 40 + 1;
    let mut registers = [0; 256];
    let tree = Arc::new(PageTree::new(Arc::new(Pages::new(1).unwrap())).unwrap());
    let mut ids = Ids {
        sids: Pool::new(1, 32768).unwrap(),
        mobs: Pool::new(1, 32768).unwrap(),
        cids: Pool::new(1, 256).unwrap(),
        gen: 1,
        res: Rows::new(),
        ctxs: Rows::new(),
        transient: Rows::new(),
        screen: None,
        screen_plan: None,
        screen_sid: None,
        screen_max: (2560, 1600),
        orphans: false,
    };
    ids.res.try_reserve(count + 1).unwrap();
    for id in 1..=(count as u32 + 1) {
        ids.res.insert_reserved(id, Surface {
            sid: id,
            format: wire::format::BGRA,
            flags: 0,
            gen: u64::from(id as usize > count),
            owned: true,
            defined: true,
            mob: Some(Mob { id, tree: Arc::clone(&tree), bytes: PAGE as u32, defined: true }),
            bound: true,
        });
    }
    *IDS.lock() = Some(ids);
    let mut device = Device {
        registers: registers.as_mut_ptr() as u64,
        profile: Profile {
            dx: 0, bgra: 0, rgba: 0, r8: 0, width: 0, height: 0,
            screen_width: 0, screen_height: 0, contexts: 0, surfaces: 0,
        },
        pending: VecDeque::new(),
        tables: Vec::new(),
        fence: None,
        next_id: 1,
        next_slot: 0,
        stopped: true,
        reset: Reset::Drain,
        reset_backing: ResetBacking::reserve().unwrap(),
        cleaning: false,
        service_dma: None,
    };

    assert!(!device.reset_done());
    let first = reported_buffer(&registers);
    REFUSE_DMA.set(true);
    assert!(!device.reset_done());
    assert_eq!(reported_buffer(&registers), first, "pending backing was overwritten");

    complete(first.0);
    assert!(!device.reset_done(), "a partial teardown confirmed reset");
    let second = reported_buffer(&registers);
    assert_eq!(second.0, first.0);
    assert_ne!(second.1, first.1);
    assert_eq!(first.2 + second.2, count * 40);
    assert!(!device.reset_done());

    complete(second.0);
    assert!(device.reset_done());
    assert!(device.reset_done());
    REFUSE_DMA.set(false);

    let ids = IDS.lock().take().unwrap();
    for surface in ids.res.values() {
        let live = surface.gen == ids.gen;
        assert_eq!((surface.defined, surface.bound), (live, live));
        assert_eq!(surface.mob.as_ref().unwrap().defined, live);
    }
}

fn empty_ids() -> Ids {
    Ids {
        sids: Pool::new(1, 2).unwrap(),
        mobs: Pool::new(1, 2).unwrap(),
        cids: Pool::new(1, 2).unwrap(),
        gen: 0,
        res: Default::default(),
        ctxs: Default::default(),
        transient: Default::default(),
        screen: None,
        screen_plan: None,
        screen_sid: None,
        screen_max: (2560, 1600),
        orphans: false,
    }
}

#[test]
fn resource_retirement_fits_its_dma_reservation() {
    let _fixture = FIXTURE.lock().unwrap();
    *IDS.lock() = Some(empty_ids());
    let tag = Tag::Background;
    let id = 1;
    let pages = Arc::new(Pages::new(1).unwrap());
    let reserved = Retirement::resource().unwrap();
    let mut registers = [0; 256];
    let mut device = idle_device(&mut registers);

    let create = resource_create(
        tag,
        id,
        gpu_abi::kind::TARGET,
        gpu_abi::format::B8G8R8A8,
        1,
        1,
        true,
    )
    .unwrap();
    let attach = attach_backing(tag, id, Arc::clone(&pages)).unwrap();
    let scanout = set_scanout(tag, id, 1, 1).unwrap();
    for mut req in [create, attach, scanout] {
        req.prepare().unwrap();
        req.admit();
        assert!(device.send(req).is_ok());
        complete(reported_buffer(&registers).0);
        assert!(matches!(device.reap(), Reap::Done(_)));
    }

    let req = resource_unref(tag, id, pages, reserved);
    assert!(device.send(req).is_ok());
    let (address, _, len) = reported_buffer(&registers);
    assert_eq!(len, 64);
    complete(address);
    assert!(matches!(device.reap(), Reap::Done(_)));
    let ids = IDS.lock().take().unwrap();
    assert!(ids.res.get(&id).is_none());
}

#[test]
fn transient_metadata_refusal_preserves_the_surface_id() {
    let _fixture = FIXTURE.lock().unwrap();
    *IDS.lock() = Some(empty_ids());
    crate::REFUSE_HEAP.set(true);
    let refused = transient(None);
    crate::REFUSE_HEAP.set(false);
    assert_eq!(refused, None);
    assert_eq!(transient(None), Some((1, None)));
    assert_eq!(transient(None), None);
    IDS.lock().take().unwrap();
}
