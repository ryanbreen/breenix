//! E24 coordinator ledger 597(x11a), #3072: check only; no publication repair.
use super::*;
use alloc::vec;
use std::println;
use super::super::{btree, preempt::context::{self, Event}};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc,
    sync::{Mutex as HostMutex, atomic::AtomicUsize, mpsc}, thread, time::{Duration, Instant}};

const FILES: usize = 4400;
const DIRTY_OPS: u64 = 100;
// 597 permits pointer/queue swaps, not generation work. Freeze exchanges the
// Files view, node/dirty/touch/deferred queues, grant custody and generation
// policy; install exchanges durable/pending/publication ownership. Budget two
// guard accesses per exchanged owner, at most eight owners in either section.
// Tree records/decodes/slots, cache visits and preemption work are also charged;
// a traversal cannot be hidden by borrowing the guard once before a loop.
const MAX_EXCLUDED_ITEMS: u64 = 16;

struct YieldWait;
impl Wait for YieldWait {
    fn generation(&self) -> u64 { 0 }
    fn wait(&self, _: u64) { thread::yield_now(); }
    fn wake_all(&self) {}
}
struct Disk {
    bytes: HostMutex<Vec<u8>>,
    mid_write: HostMutex<Option<Vec<u8>>>,
    record: core::sync::atomic::AtomicBool,
    reads: AtomicUsize,
}
impl Disk {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes: HostMutex::new(bytes), mid_write: HostMutex::new(None),
            record: core::sync::atomic::AtomicBool::new(false), reads: AtomicUsize::new(0) }
    }
    fn image(&self) -> Vec<u8> { self.bytes.lock().unwrap().clone() }
}
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { self.bytes.lock().unwrap().len() as u64 / BLOCK_SIZE as u64 }
    fn read_block(&self, n: u64, b: &mut [u8]) -> Result<(), BlockError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let at = n as usize * BLOCK_SIZE;
        b.copy_from_slice(&self.bytes.lock().unwrap()[at..at+b.len()]); Ok(())
    }
    fn write_block(&self, n: u64, b: &[u8]) -> Result<(), BlockError> {
        let mut image = self.bytes.lock().unwrap();
        let at = n as usize * BLOCK_SIZE;
        image[at..at+b.len()].copy_from_slice(b);
        // Fixed mid-write cut: the first issued block survives, later writes
        // do not. Other cuts retain the issued prefix too, including ring writes.
        if self.record.swap(false, Ordering::SeqCst) {
            *self.mid_write.lock().unwrap() = Some(image.clone());
        }
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}
type Fs = BreenFs<YieldWait>;
type Manifest = BTreeMap<format::Key, Vec<u8>>;
fn mount(disk: Arc<Disk>, writable: bool, id: usize) -> Arc<Fs> {
    let cache = Arc::new(BufferCache::new(YieldWait));
    if writable { BreenFs::mount_writable(disk, cache, id, 1).unwrap() }
    else { BreenFs::mount(disk, cache, id, 1).unwrap() }
}
// Compare the complete FS tree, including names, metadata, orphan records and
// data bytes. Replace physical EXTENT pointers with their actual block bytes:
// address allocation is not a POSIX property. No sampled-inode crash oracle.
fn manifest(fs: &Fs, image: &[u8]) -> Manifest {
    fs.inner.state.lock().files.items().unwrap().into_iter().map(|(key, value)| {
        let value = if key.item_type == format::EXTENT {
            let extent = format::Extent::decode(&value).unwrap();
            let at = (extent.phys_start + u64::from(extent.extent_offset)) as usize * BLOCK_SIZE;
            image[at..at + extent.num_blocks as usize * BLOCK_SIZE].to_vec()
        } else { value };
        (key, value)
    }).collect()
}
fn inode_key(ino: u64) -> format::Key { format::Key { object: ino, item_type: format::INODE, offset: 0 } }
fn expected_n(previous: &Manifest) -> Manifest {
    let mut expected = previous.clone();
    // Independent expected state for the two writes and 98 chmod operations.
    // The fixture starts with one data block filled with 0 per file; host time is 1.
    for ino in 16..16+DIRTY_OPS {
        let key = inode_key(ino);
        let mut inode = Inode::decode(&expected[&key]).unwrap();
        inode.ctime = Time { seconds: 1, nanos: 0 };
        if ino < 18 {
            inode.size = BLOCK_SIZE as u64;
            inode.mtime = inode.ctime;
            expected.insert(format::Key { object: ino, item_type: format::EXTENT, offset: 0 }, vec![b'N'; BLOCK_SIZE]);
        } else { inode.mode = 0o100600; }
        expected.insert(key, inode.encode().to_vec());
    }
    expected
}
fn write(fs: &Fs, node: &VNode, byte: u8) {
    assert_eq!(fs.write(node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
        clear_setid: false }, &vec![byte; BLOCK_SIZE]).unwrap().bytes, BLOCK_SIZE);
}
fn read(fs: &Fs, node: &VNode, byte: u8) -> bool {
    let mut bytes = [0; BLOCK_SIZE];
    fs.read(node, 0, &mut bytes) == Ok(BLOCK_SIZE) && bytes == [byte; BLOCK_SIZE]
}

#[test]
fn path_cache_reads_the_namespace_and_attributes_selected_by_crash_recovery() {
    use crate::fs::vfs::path_cache::{lookup_attrs, lookup_open};

    fn check(fs: &Fs, root: &VNode, name: &[u8]) -> Option<NodeAttrs> {
        let attrs = lookup_attrs(root, name).unwrap();
        let full = match fs.lookup_open(root, name) {
            Ok(node) => Some(fs.read_attrs(node.ino).unwrap()),
            Err(Errno(ENOENT)) => None,
            Err(error) => panic!("full lookup of {name:?} failed: {error:?}"),
        };
        assert_eq!(attrs, full);
        attrs
    }

    let disk = Arc::new(Disk::new(incremental_files_view::populated_image(2, 1, 16384)));
    let id = 630_506;
    let fs = mount(disk.clone(), true, id);
    let root = fs.open(2).unwrap();
    let (before, old_attrs) = lookup_open(&root, b"file-0000").unwrap().unwrap();
    assert_eq!(check(&fs, &root, b"file-0000"), Some(old_attrs));
    let (replaced, _) = lookup_open(&root, b"file-0001").unwrap().unwrap();
    let generation = fs.inner.state.lock().durable.generation;
    let old_image = disk.image();

    fs.rename(2, b"file-0000", 2, b"file-0001", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    let offset = old_attrs.size;
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&before, req, b"new").unwrap().bytes, 3);
    fs.setattr(before.ino, SetAttr { mode: Some(0o640), ..SetAttr::default() }).unwrap();
    let (live, changed) = lookup_open(&root, b"file-0001").unwrap().unwrap();
    assert!(Arc::ptr_eq(&live, &before));
    assert!(lookup_open(&root, b"file-0000").unwrap().is_none());
    assert_eq!(changed.size, offset + 3);
    assert_eq!(changed.attrs.mode & 0o777, 0o640);
    assert_eq!(fs.getattr(replaced.ino).unwrap().nlink, 0);
    assert!(fs.commit_generation_up_to(0, generation + 1, true).unwrap());
    assert_eq!(check(&fs, &root, b"file-0001"), Some(changed));

    // The same VFS mount number can see either crash image. The old
    // mount's warm entries cannot answer on either recovered mount.
    let prior = mount(Arc::new(Disk::new(old_image)), true, id);
    let prior_root = prior.open(2).unwrap();
    assert_eq!(check(&prior, &prior_root, b"file-0000"), Some(old_attrs));
    assert_eq!(check(&prior, &prior_root, b"file-0001").unwrap().ino, replaced.ino);
    let recovered = mount(Arc::new(Disk::new(disk.image())), true, id);
    let recovered_root = recovered.open(2).unwrap();
    assert_eq!(check(&recovered, &recovered_root, b"file-0000"), None);
    assert_eq!(check(&recovered, &recovered_root, b"file-0001"), Some(changed));
    let (node, attrs) = lookup_open(&recovered_root, b"file-0001").unwrap().unwrap();
    assert_eq!(attrs, changed);
    let mut data = [0; 3];
    assert_eq!(recovered.read(&node, offset, &mut data), Ok(data.len()));
    assert_eq!(&data, b"new");
}
#[derive(Default, Debug)]
struct Observed {
    sections: Vec<u64>,
    held: bool,
    accesses: u64,
    tree_start: [[u64; 3]; 2],
    cache_start: u64,
    excluded_yields: u64,
    preparing: bool,
    publication: bool,
    in_drain: bool,
    steps: u64,
    blocked_steps: u64,
    coherent_steps: u64,
    incoherent_steps: u64,
    issued: bool,
    preparation_end_seen: bool,
    next_generation_steps: u64,
    progress_before_end: [bool; 4],
    cuts: Vec<(&'static str, Vec<u8>)>,
}

#[test]
fn frozen_generation_keeps_foreground_progress_and_atomic_recovery() {
    let started = Instant::now();
    let disk = Arc::new(Disk::new(incremental_files_view::image(FILES).clone()));
    let fs = mount(disk.clone(), true, 241515597);
    let previous = manifest(&fs, &disk.image());
    let expected = expected_n(&previous);
    let generation = fs.inner.state.lock().durable.generation + 1;
    let first = fs.open(16).unwrap();
    let overwritten = fs.open(17).unwrap();
    write(&fs, &first, b'N');
    write(&fs, &overwritten, b'N');
    for ino in 18..16+DIRTY_OPS {
        fs.setattr(ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    }
    assert_eq!(fs.inner.state.lock().durable.generation, generation-1);
    let observed = Rc::new(RefCell::new(Observed::default()));
    observed.borrow_mut().cuts.push(("before-freeze", disk.image()));
    let completed = Arc::new([const { AtomicUsize::new(0) }; 4]);
    let jobs = Rc::new(RefCell::new(Vec::<thread::JoinHandle<()>>::new()));
    let lock_id = &fs.inner.state as *const _ as usize;
    let (capture, workers, done, live, device, n_page, next_page) =
        (observed.clone(), jobs.clone(), completed.clone(), fs.clone(), disk.clone(), first.clone(), overwritten.clone());
    context::request();
    disk.record.store(true, Ordering::SeqCst);
    context::observer(Some(Box::new(move |event| {
        let mut o = capture.borrow_mut();
        match event {
            Event::Acquire(id) if id == lock_id => {
                o.held = true; o.accesses = 0;
                o.tree_start = btree::measurement::publication_counts();
                o.cache_start = crate::block::cache::measurement::discard_visits();
            }
            Event::Access(id) if id == lock_id && o.held => { o.accesses += 1; }
            Event::Release(id) if id == lock_id && o.held => {
                let trees = btree::measurement::publication_counts();
                let work = o.accesses + trees.iter().flatten().sum::<u64>()
                    - o.tree_start.iter().flatten().sum::<u64>()
                    + crate::block::cache::measurement::discard_visits() - o.cache_start;
                o.sections.push(work); o.held = false;
            }
            Event::Yield if o.held => { o.excluded_yields += 1; }
            Event::Phase { op: "commit", phase: "publication", begin } => {
                o.publication = begin;
                if begin { o.preparing = true; }
            }
            Event::Phase { op: "commit", phase: "drain-dirty", begin } => { o.in_drain = begin; }
            Event::Phase { op: "commit", phase: "next-files-view", begin: false } => {
                o.preparation_end_seen = true;
                o.progress_before_end = core::array::from_fn(|i| done[i].load(Ordering::SeqCst) == 2);
            }
            Event::Phase { op: "commit", phase: "write-cached", begin: true } => {
                o.preparing = false;
                // Join only AFTER measuring progress at preparation end. A
                // blocked operation may now finish; that cannot pass progress.
                drop(o);
                for job in workers.borrow_mut().drain(..) { job.join().unwrap(); }
                return;
            }
            Event::Phase { op: "commit", phase: "write-cached", begin: false } => {
                o.cuts.push(("before-install", device.image()));
            }
            Event::Point if o.preparing && o.publication => {
                context::request_reschedule();
                o.steps += 1;
                if o.held { o.accesses += 1; }
                if o.in_drain && !o.issued {
                    o.issued = true;
                    o.cuts.push(("mid-preparation", device.image()));
                    let parks = live.inner.state.parks();
                    for kind in 0..4 {
                        let (fs, node, flags) = (live.clone(), if kind == 0 { n_page.clone() } else { next_page.clone() }, done.clone());
                        workers.borrow_mut().push(thread::spawn(move || {
                            flags[kind].store(1, Ordering::SeqCst);
                            match kind {
                                0 => assert!(read(&fs, &node, b'N')),
                                1 => assert_eq!(fs.lookup(2, b"file-0000").unwrap(), 16),
                                2 => { fs.create(2, b"next-generation", NewNode::Regular {
                                    attrs: InodeAttrs::new(0o100600, 0, 0) }).unwrap(); }
                                3 => write(&fs, &node, b'O'),
                                _ => unreachable!(),
                            }
                            flags[kind].store(2, Ordering::SeqCst);
                        }));
                    }
                    // Scheduling watchdog only. The verdict compares completion
                    // ordering: finish OR demonstrably park behind exclusion.
                    let until = Instant::now()+Duration::from_secs(3);
                    loop {
                        let finished = done.iter().filter(|n| n.load(Ordering::SeqCst) == 2).count();
                        if finished == 4 || live.inner.state.parks()-parks + finished as u64 >= 4 { break; }
                        assert!(Instant::now()<until, "foreground actors did not run or park");
                        thread::yield_now();
                    }
                }
                // At EACH scheduler-exposed preparation step try to enter the
                // production read path. An excluded step is counted as a failed
                // observation, not bypassed with direct/unsafe MountState reads.
                if o.held { o.blocked_steps += 1; }
                else {
                    // At an unlocked boundary the paused publisher cannot
                    // obstruct these finite foreground operations. Join before
                    // choosing the expected layer, avoiding a read/write race.
                    for job in workers.borrow_mut().drain(..) { job.join().unwrap(); }
                    let newest = if done[3].load(Ordering::SeqCst) == 2 { b'O' } else { b'N' };
                    if read(&live, &n_page, b'N') && read(&live, &next_page, newest) {
                        o.coherent_steps += 1;
                        o.next_generation_steps += u64::from(newest == b'O');
                    } else { o.incoherent_steps += 1; }
                }
            }
            _ => (),
        }
    })));
    assert!(fs.commit_generation_up_to(0, generation, true).unwrap());
    context::observer(None);
    context::preempt_enable();
    let mut o = observed.borrow_mut();
    o.cuts.insert(2, ("mid-write", disk.mid_write.lock().unwrap().take().unwrap()));
    o.cuts.push(("after-install", disk.image()));
    assert_eq!(o.cuts.len(), 5);
    let mut crash_failures = 0;
    for (index, (cut, bytes)) in o.cuts.iter().enumerate() {
        let cold = mount(Arc::new(Disk::new(bytes.clone())), false, 241515600+index);
        let recovered = cold.inner.state.lock().durable.generation;
        let actual = manifest(&cold, bytes);
        let matches = (recovered == generation-1 && actual == previous)
            || (recovered == generation && actual == expected);
        println!("FROZEN_CRASH cut={cut} generation={recovered} exact={matches} records={}", actual.len());
        crash_failures += usize::from(!matches);
    }
    // Old handles and independently opened live handles must agree after N is
    // installed, including an N page overwritten into N+1 during preparation.
    let agree = read(&fs, &first, b'N') && read(&fs, &fs.open(16).unwrap(), b'N')
        && read(&fs, &overwritten, b'O') && read(&fs, &fs.open(17).unwrap(), b'O');
    // Freeze and install, then (design 6.1) the worker's replay holds:
    // its takes, its tail of at most REPLAY_TAIL records a hold, the swap
    // and the refresh shares. Each stays within c and no section yields.
    let exclusion_ok = o.sections.len() >= 2 && o.sections.iter().all(|n| *n <= MAX_EXCLUDED_ITEMS)
        && o.excluded_yields == 0;
    let progress_ok = o.issued && o.preparation_end_seen && o.progress_before_end == [true; 4];
    let coherence_ok = o.steps > 0 && o.coherent_steps == o.steps
        && o.next_generation_steps > 0 && o.blocked_steps == 0 && o.incoherent_steps == 0 && agree;
    println!("FROZEN files={FILES} dirty={DIRTY_OPS} c={MAX_EXCLUDED_ITEMS} sections={:?} excluded_yields={} steps={} blocked={} coherent={} incoherent={} progress={:?} next_generation_steps={} after_install_agree={agree} crash_failures={crash_failures} seconds={:.3}",
        o.sections, o.excluded_yields, o.steps, o.blocked_steps, o.coherent_steps,
        o.incoherent_steps, o.progress_before_end, o.next_generation_steps, started.elapsed().as_secs_f64());
    assert!(exclusion_ok && progress_ok && coherence_ok && crash_failures == 0,
        "597(x11a): exclusion={exclusion_ok}, progress={progress_ok}, coherence={coherence_ok}, crash_failures={crash_failures}");
}

const CREATE_REPLAY_WATCHDOG: Duration = Duration::from_secs(20);
const CREATE_ACQUISITIONS: usize = 8;

struct PausedPublication {
    resume: mpsc::Sender<()>,
    installed: mpsc::Receiver<Result<bool, Errno>>,
}

impl PausedPublication {
    fn install(self) {
        self.resume.send(()).unwrap();
        self.wait_for_install();
    }
    fn wait_for_install(self) {
        assert_eq!(self.installed.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap(), Ok(true));
    }
}

#[derive(Debug)]
struct InstallWait {
    epoch: u64,
    generation: Option<u64>,
    free: u64,
    reserve: u64,
    outstanding: u64,
}

#[derive(Debug, Default)]
struct CreateCosts {
    locks: usize,
    waits: Vec<InstallWait>,
    pressure_work: Vec<[u64; 3]>,
}

/// Count at the VFS entry used by open(O_CREAT). The mount acquisitions
/// used by the test to sample accounting are outside the observed call.
fn create_during_publication(
    fs: &Arc<Fs>,
    index: usize,
    frozen_grants: u64,
    pause: &Rc<RefCell<Option<PausedPublication>>>,
) -> (usize, usize, u64, u64, usize) {
    use super::super::reserve::observation;

    let lock_id = &fs.inner.state as *const _ as usize;
    let signal_id = Arc::as_ptr(&fs.inner.signal) as usize;
    let worker_epoch = fs.inner.signal.worker.epoch();
    let (generation, free, reserve, frozen, open, expected_available) = {
        let state = fs.inner.state.lock();
        let free = state.durable.free_blocks;
        // A refusal on this one-ROOT volume reports D10-1R's allowance
        // (DEV-225(4e)): main's, or less where FREE units bind. The
        // expected value is d10_allowance's, from the definition.
        assert_eq!(state.roots.len(), 1, "the fixture holds one ROOT");
        let stock = state.files.live_free().unwrap_or((free, state.durable_units));
        let floor_units = state.files.single_root_floor().expect("a priceable geometry").units;
        let available = d10_allowance(free, state.durable.global_reserve, state.reservations.charged(),
            stock, floor_units);
        (state.durable.generation, free, state.durable.global_reserve,
            if state.pending.is_some() { frozen_grants } else { 0 }, state.grants.blocks, available)
    };
    let main_available = free.saturating_sub(reserve).saturating_sub(frozen + open);
    assert!(expected_available <= main_available);
    let costs = Rc::new(RefCell::new(CreateCosts::default()));
    let (capture, live, publication) = (costs.clone(), fs.clone(), pause.clone());
    context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => capture.borrow_mut().locks += 1,
        Event::CommitWait { signal, epoch } if signal == signal_id => {
            let state = live.inner.state.try_lock().expect("admission waited with mount exclusion held");
            capture.borrow_mut().waits.push(InstallWait {
                epoch,
                generation: state.pending.as_ref().map(|_| state.durable.generation + 1),
                free: state.durable.free_blocks,
                reserve: state.durable.global_reserve,
                outstanding: state.reservations.outstanding(),
            });
            drop(state);
            if let Some(publisher) = publication.borrow_mut().take() {
                // The first wait belongs to the publication already in flight.
                publisher.install();
                let state = live.inner.state.lock();
                assert_eq!(state.durable.generation, generation + 1);
                assert!(state.pending.is_none());
                assert!(state.files.log.as_ref().unwrap().len() >= MATERIALIZE_STEPS);
            } else {
                // A new pressure request must make the worker runnable even
                // though the previous publisher installed and has exited.
                assert!(capture.borrow().pressure_work.is_empty(), "repeated pressure wait");
                assert_ne!(live.inner.signal.worker.epoch(), worker_epoch, "pressure did not wake the worker");
                let publisher = live.clone();
                let (complete, completed) = mpsc::channel();
                let worker = thread::spawn(move || {
                    let result = measurement::service(&publisher);
                    complete.send((result, measurement::take_work())).unwrap();
                });
                let (result, work) = completed.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap();
                worker.join().unwrap();
                assert_eq!(result, Ok(true));
                capture.borrow_mut().pressure_work.push(work);
            }
        }
        _ => (),
    })));
    measurement::take_events();
    measurement::take_materialized();
    measurement::take_work();
    observation::take_write_grant();
    let name = alloc::format!("create-{index:03}");
    let mut node = None;
    let result = fs.create_open(2, name.as_bytes(), NodeKind::Regular,
        &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
        &mut |prepared| { node = Some(prepared); Ok(()) });
    context::observer(None);
    let replay = measurement::take_materialized();
    let work = measurement::take_work();
    let events = measurement::take_events();
    let allocation = observation::take_write_grant();
    let costs = costs.borrow();
    println!("CREATE index={index} durable={generation} free={free} reserve={reserve} frozen={frozen} open={open} available={expected_available} allocation={allocation:?} locks={} replay={replay} waits={:?} work={work:?} pressure_work={:?} result={result:?}",
        costs.locks, costs.waits, costs.pressure_work);
    assert_eq!(result, Ok(()));
    assert!(node.is_some(), "create did not prepare the opened VNode");
    assert!(costs.locks > 0);
    assert!(replay <= MATERIALIZE_STEPS as u64, "create {index} replayed {replay} steps");
    assert!(costs.locks <= CREATE_ACQUISITIONS, "create {index} acquired {} times", costs.locks);
    assert_eq!(work, [0; 3], "create {index} published during the replay");

    let mut admissions = events.into_iter().filter_map(|event| match event {
        measurement::Event::Admission { attempts, pressure } => Some((attempts, pressure)),
        _ => None,
    });
    let (attempts, pressure) = admissions.next().unwrap();
    assert!(admissions.next().is_none());
    if costs.pressure_work.is_empty() {
        assert!(pressure.is_empty(), "create {index} published with sufficient installed space");
    } else {
        assert_eq!(costs.pressure_work, [[1, 0, 1]]);
        assert_eq!(pressure, [true]);
    }
    let (success, refusals) = attempts.split_last().unwrap();
    assert_eq!(success.error, None);
    assert_eq!(success.refusal, None);
    let [admitted_free, admitted_reserve, charged_with_grant, request, available] = allocation.unwrap();
    assert!(request <= available);
    assert_eq!(available, admitted_free.saturating_sub(admitted_reserve)
        .saturating_sub(charged_with_grant - request));
    assert_eq!(refusals.len(), costs.waits.len(), "create {index} refusal-to-wait attribution");
    let mut installed = generation;
    for (refusal, wait) in refusals.iter().zip(&costs.waits) {
        println!("CREATE_REFUSAL index={index} epoch={} refusal={:?}", wait.epoch, refusal.refusal);
        assert_eq!(refusal.error, Some(ENOSPC));
        let [free_at_refusal, reserve_at_refusal, outstanding, requested, space] = refusal.refusal.unwrap();
        assert_eq!(wait.generation, (frozen > 0).then_some(generation + 1), "wait epoch {}", wait.epoch);
        assert_eq!((wait.free, wait.reserve, wait.outstanding),
            (free_at_refusal, reserve_at_refusal, outstanding));
        assert_eq!((free_at_refusal, reserve_at_refusal, outstanding, space),
            (free, reserve, frozen + open, expected_available));
        assert!(requested > space, "create {index} waited for install with adequate space");
        installed += 1;
    }
    assert_eq!(fs.inner.state.lock().durable.generation, installed);
    if costs.waits.is_empty() {
        // The grant record keeps main's gate, which admission also passes.
        assert_eq!((admitted_free, admitted_reserve, charged_with_grant - request, available),
            (free, reserve, frozen + open, main_available));
        assert!(request <= expected_available);
    }
    (costs.waits.len(), costs.locks, replay, available - request, costs.pressure_work.len())
}

#[test]
fn create_during_frozen_preparation_has_exact_admission_and_bounded_replay() {
    create_during_frozen_preparation(measurement::ReplayMode::Shares);
}

// Design 6.1: the creates arrive after the install, before the worker's
// replay without the mount lock has run. They replay no record themselves.
#[test]
fn create_during_frozen_preparation_leaves_the_replay_to_the_worker() {
    create_during_frozen_preparation(measurement::ReplayMode::Deferred);
}

fn create_during_frozen_preparation(mode: measurement::ReplayMode) {
    const CREATES: usize = 300;
    let started = Instant::now();
    let disk = Arc::new(Disk::new(incremental_files_view::image(FILES).clone()));
    let fs = mount(disk, true, 241515613);
    measurement::set_replay_mode(&fs, mode);
    write(&fs, &fs.open(16).unwrap(), b'N');
    write(&fs, &fs.open(17).unwrap(), b'N');
    for ino in 18..16 + DIRTY_OPS {
        fs.setattr(ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    }
    let (generation, frozen_grants) = {
        let state = fs.inner.state.lock();
        (state.durable.generation + 1, state.grants.blocks)
    };
    assert!(frozen_grants > 0);
    let (ready_tx, ready) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel();
    let (installed_tx, installed) = mpsc::channel();
    let publisher = fs.clone();
    let worker = thread::spawn(move || {
        let mut armed = false;
        context::observer(Some(Box::new(move |event| match event {
            Event::Phase { op: "commit", phase: "drain-dirty", begin: true } => armed = true,
            Event::Point if armed => {
                armed = false;
                ready_tx.send(()).unwrap();
                resume_rx.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap();
            }
            _ => (),
        })));
        installed_tx.send(publisher.commit_generation_up_to(0, generation, true)).unwrap();
        context::observer(None);
    });
    ready.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap();
    assert!(fs.inner.state.lock().pending.is_some());
    let pause = Rc::new(RefCell::new(Some(PausedPublication { resume, installed })));
    let (mut waits, mut locks, mut max_steps, mut min_headroom, mut pressure) = (0, 0, 0, u64::MAX, 0);
    let mut first_after_install = None;
    for i in 0..=CREATES {
        let after_install = pause.borrow().is_none() && first_after_install.is_none();
        let (waited, acquired, steps, headroom, publications) = create_during_publication(&fs, i, frozen_grants, &pause);
        if after_install {
            first_after_install = Some((waited, acquired, steps));
        }
        waits += waited;
        locks += acquired;
        max_steps = max_steps.max(steps);
        min_headroom = min_headroom.min(headroom);
        pressure += publications;
    }
    if let Some(publication) = pause.borrow_mut().take() {
        publication.install();
    }
    worker.join().unwrap();
    // A create while preparation is held has no installed log to replay.
    // Exercise the bound with the same log still backlogged after install.
    let (after_waits, after_locks, after_steps) = first_after_install.unwrap();
    if mode == measurement::ReplayMode::Shares {
        assert!(after_steps > 0, "post-install create reached no queued replay");
    } else {
        assert_eq!(max_steps, 0, "a create replayed records the worker holds");
    }
    assert_eq!(pressure, 1, "post-install shortage must publish exactly once");
    println!("CREATE_SUMMARY files={FILES} dirty={DIRTY_OPS} creates={CREATES} generation={generation} waits={waits} locks={locks} peak_replay={max_steps} min_grant_headroom={min_headroom} post_install_waits={after_waits} post_install_locks={after_locks} post_install_replay={after_steps} pressure_publications={pressure} seconds={:.3}",
        started.elapsed().as_secs_f64());
}

// E24 coordinator 621(y2): create admission at the guest's real headroom.
// The stopped ARM root of run 20261119T051835Z-qemu-44689 (generation 889)
// had 19,092 FREE blocks, global_reserve 4,096 and 156 PENDING blocks.
const SHORTAGE_FREE: u64 = 19_092;
// outstanding_grants::populated_image(80_000) leaves 16,136 FREE blocks
// (16,084 before its settlement batched SPACE edits, DEV-319(3)).
const X1_FREE: u64 = 16_136;
// A refused admission records its first eight receipts per installed
// generation; the report keeps the newest RECEIPT_RING of them.
const RECEIPTS_PER_PUBLICATION: usize = 8;
const RECEIPT_RING: usize = 32;

/// One background publication, paused at its first drain-dirty preemption
/// point exactly as the commit worker's would be while it prepares N.
struct Publisher {
    paused: PausedPublication,
    preparing_reap: mpsc::Receiver<()>,
    thread: thread::JoinHandle<()>,
    generation: u64,
    grants: u64,
}

/// The commit worker's own entry, run when the x2 trigger asked for it.
fn start_publisher(fs: &Arc<Fs>) -> Publisher {
    let (generation, grants) = {
        let state = fs.inner.state.lock();
        assert!(state.pending.is_none());
        (state.durable.generation + 1, state.grants.blocks)
    };
    let (ready_tx, ready) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel();
    let (reap_tx, preparing_reap) = mpsc::channel();
    let (installed_tx, installed) = mpsc::channel();
    let worker = fs.clone();
    let thread = thread::spawn(move || {
        let mut armed = false;
        let paused = ready_tx.clone();
        context::observer(Some(Box::new(move |event| match event {
            Event::Phase { op: "commit", phase: "drain-dirty", begin: true } => armed = true,
            Event::Phase { op: "commit", phase: "prepare-reap", begin: true } => { let _ = reap_tx.send(()); }
            Event::Point if armed => {
                armed = false;
                paused.send(true).unwrap();
                resume_rx.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap();
            }
            _ => (),
        })));
        let result = measurement::service(&*worker);
        context::observer(None);
        // A publication that stopped before drain-dirty reports false.
        let _ = ready_tx.send(false);
        installed_tx.send(result).unwrap();
    });
    assert!(ready.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap(), "the trigger publication did not freeze");
    assert!(fs.inner.state.lock().pending.is_some());
    Publisher { paused: PausedPublication { resume, installed }, preparing_reap, thread, generation, grants }
}

/// PENDING blocks in the installed space tree and the oldest released
/// generation among them (design 2.4, 2.5 reuse rule).
fn pending_census(fs: &Fs) -> (u64, u64) {
    let state = fs.inner.state.lock();
    let sb = &state.durable;
    let store = fs.inner.cache.store(fs.inner.device.clone(), sb, &fs.inner.decoded);
    let lower = format::Key { object: 0xffff_ffff_ffff_ff30, item_type: format::PENDING, offset: 0 };
    let upper = format::Key { offset: u64::MAX, ..lower };
    let (mut blocks, mut oldest) = (0, 0);
    for (_, bytes) in btree::range(&store, sb.space_root, lower, upper).unwrap() {
        let pending = format::Pending::decode(&bytes).unwrap();
        // Commit G converts released_generation <= G - 2 (promote_pending).
        assert!(pending.released_generation + 2 > sb.generation,
            "installed generation {} still quarantines {pending:?}", sb.generation);
        blocks += pending.length;
        oldest = if oldest == 0 { pending.released_generation } else { oldest.min(pending.released_generation) };
    }
    (blocks, oldest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Receipt {
    op: &'static str,
    generation: u64,
    release_generation: u64,
    free: u64,
    reserve: u64,
    pending: u64,
    pending_oldest: u64,
    grants_n: u64,
    grants_next: u64,
    request: u64,
}

#[derive(Debug)]
struct ShortageWait {
    generation: u64,
    named: u64,
    free: u64,
    reserve: u64,
    outstanding: u64,
    grants_next: u64,
    pending: (u64, u64),
    /// D10-1R's inputs at the wait: the ledger's charged blocks, the open
    /// view's live FREE stock (blocks, units) and the floor R's units.
    charged: u64,
    live: (u64, u64),
    floor_units: u64,
}

/// D10-1R's ordinary allowance on a one-ROOT volume (DEV-225(4e),
/// DEV-250(2a)), written out from its definition rather than read from the
/// ledger: main's block formula `free - G - charged`, bounded by the FREE
/// units above the hold H = max(G/4, R) at four blocks a unit, less the
/// charged blocks the live stock has not yet spent.
fn d10_allowance(free: u64, reserve: u64, charged: u64, live: (u64, u64), floor_units: u64) -> u64 {
    let main = free.saturating_sub(reserve).saturating_sub(charged);
    let hold = (reserve / 4).max(floor_units);
    let spent = free.saturating_sub(live.0);
    let unspent = charged.saturating_sub(spent);
    let units = live.1.saturating_sub(hold).saturating_mul(4).saturating_sub(unspent);
    main.min(units)
}

fn report_receipts(fs: &Fs) -> Vec<(u64, Receipt)> {
    let mut text = String::new();
    fs.mutation_costs("root", &mut text).unwrap();
    text.lines().filter(|line| line.starts_with("admission_refusal ")).map(|line| {
        let value = |key: &str| line.split_whitespace()
            .find_map(|field| field.strip_prefix(key)).unwrap_or_else(|| panic!("{key} in {line}"));
        let number = |key: &str| value(key).parse::<u64>().unwrap();
        assert_eq!((number("mount="), number("root=")), (fs.inner.id as u64, fs.inner.root_id), "{line}");
        let op = match value("op=") { "create" => "create", "write" => "write", other => panic!("op {other}") };
        (number("seq="), Receipt {
            op, generation: number("generation="), release_generation: number("release_generation="),
            free: number("free="), reserve: number("reserve="), pending: number("pending="),
            pending_oldest: number("pending_oldest="), grants_n: number("grants_n="),
            grants_next: number("grants_next="), request: number("request="),
        })
    }).collect()
}

#[test]
fn create_shortage_waits_only_for_the_install_that_frees_it() {
    use super::super::reserve::observation;
    const CREATES: usize = 300;
    let started = Instant::now();
    let image = outstanding_grants::populated_image(80_000 + SHORTAGE_FREE - X1_FREE);
    let fs = mount(Arc::new(Disk::new(image)), true, 241515621);
    let built = started.elapsed().as_secs_f64();
    {
        let state = fs.inner.state.lock();
        assert_eq!((state.durable.free_blocks, state.durable.global_reserve), (SHORTAGE_FREE, 4096));
    }
    // libc's readdir-many creates its names in a fresh directory of the root.
    let dir = fs.lookup(2, b"tmp").unwrap();
    let signal_id = Arc::as_ptr(&fs.inner.signal) as usize;
    let publisher: Rc<RefCell<Option<Publisher>>> = Rc::new(RefCell::new(None));
    let mut expected = Vec::new();
    let mut in_window = (0, 0);
    let (mut publications, mut refusals, mut write_refusals, mut retries) = (0, 0, 0, 0);
    // Refusals where FREE units, not main's block formula, set the allowance.
    let mut units_bound = 0;
    let (mut peak_pending, mut max_replay, mut since_publication) = (0, 0, 0);
    let mut files_per_publication = Vec::new();
    let (mut create_requests, mut create_retained, mut write_grants) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..CREATES {
        if publisher.borrow().is_none() && fs.inner.signal.requested.load(Ordering::Acquire) {
            *publisher.borrow_mut() = Some(start_publisher(&fs));
            publications += 1;
            files_per_publication.push(core::mem::take(&mut since_publication));
        }
        since_publication += 1;
        let name = alloc::format!("f{i:03}xxxxxxxxx");
        let mut node = None;
        for op in ["create", "write"] {
            let waits = Rc::new(RefCell::new(Vec::<ShortageWait>::new()));
            let (observed, live, owner) = (waits.clone(), fs.clone(), publisher.clone());
            context::observer(Some(Box::new(move |event| {
                let Event::CommitWait { signal, .. } = event else { return };
                if signal != signal_id { return; }
                let (generation, free, reserve, outstanding, grants_next, pending, charged, stock, floor_units) = {
                    let state = live.inner.state.try_lock().expect("admission waited with mount exclusion held");
                    let free = state.durable.free_blocks;
                    assert_eq!(state.roots.len(), 1, "the fixture holds one ROOT");
                    let stock = state.files.live_free().unwrap_or((free, state.durable_units));
                    let floor_units = state.files.single_root_floor().expect("a priceable geometry").units;
                    (state.durable.generation, free, state.durable.global_reserve,
                        state.reservations.outstanding(), state.grants.blocks, state.pending.is_some(),
                        state.reservations.charged(), stock, floor_units)
                };
                assert!(pending, "{op} waited with no publication in flight");
                let census = pending_census(&live);
                let Publisher { paused, thread, generation: named, .. } =
                    owner.borrow_mut().take().expect("wait without the worker's publication");
                observed.borrow_mut().push(ShortageWait { generation, named, free, reserve,
                    outstanding, grants_next, pending: census, charged, live: stock, floor_units });
                // The install this refusal named: resume the worker and let it finish.
                paused.install();
                thread.join().unwrap();
            })));
            measurement::take_events();
            measurement::take_materialized();
            observation::take_write_grant();
            let (before, frozen) = (fs.inner.state.lock().reservations.outstanding(),
                publisher.borrow().as_ref().map_or(0, |p| p.grants));
            let named = publisher.borrow().as_ref().map(|p| p.generation);
            if op == "create" {
                fs.create_open(dir, name.as_bytes(), NodeKind::Regular,
                    &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
                    &mut |prepared| { node = Some(prepared); Ok(()) }).unwrap();
            } else {
                // h_put_file writes one byte and closes before the next create.
                let opened = node.take().unwrap();
                assert_eq!(fs.write(&opened, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
                    clear_setid: false }, b"x").unwrap().bytes, 1);
            }
            context::observer(None);
            let replay = measurement::take_materialized();
            assert!(replay <= MATERIALIZE_STEPS as u64, "{op} {i} replayed {replay} items");
            max_replay = max_replay.max(replay);
            let grant = observation::take_write_grant().unwrap();
            let after = fs.inner.state.lock().reservations.outstanding();
            if op == "create" {
                create_requests.push(grant[3]);
                create_retained.push(after.saturating_sub(before));
            } else {
                write_grants.push(grant[3]);
            }
            let mut admissions = measurement::take_events().into_iter().filter_map(|event| match event {
                measurement::Event::Admission { attempts, pressure } => Some((attempts, pressure)),
                _ => None,
            });
            let (attempts, pressure) = admissions.next().unwrap();
            assert!(admissions.next().is_none());
            assert!(pressure.is_empty(), "{op} {i}: the named install did not free its request");
            let (success, denied) = attempts.split_last().unwrap();
            assert_eq!((success.error, success.refusal), (None, None));
            let waits = core::mem::take(&mut *waits.borrow_mut());
            assert_eq!(denied.len(), waits.len(), "{op} {i}: refusal-to-wait attribution");
            for (refusal, wait) in denied.iter().zip(&waits) {
                assert_eq!(refusal.error, Some(ENOSPC));
                let [free, reserve, outstanding, request, available] = refusal.refusal.unwrap();
                assert_eq!((free, reserve, outstanding), (wait.free, wait.reserve, wait.outstanding));
                // The worker is paused between its freeze and install, so
                // outstanding equals frozen N's grants plus open N+1's.
                assert_eq!(outstanding, frozen + wait.grants_next, "{op} {i}");
                // A refusal on this one-ROOT volume reports D10-1R's allowance
                // (DEV-225(4e)): main's, or less where FREE units bind. The
                // expected value is d10_allowance's, from the definition.
                assert_eq!(wait.charged, frozen + wait.grants_next, "{op} {i}: nothing retired mid-publication");
                let main_formula = free.saturating_sub(reserve).saturating_sub(wait.charged);
                let expected_allowance = d10_allowance(free, reserve, wait.charged, wait.live, wait.floor_units);
                assert_eq!(available, expected_allowance, "{op} {i}");
                if expected_allowance < main_formula {
                    units_bound += 1;
                }
                assert!(available < request, "{op} {i} waited with {available} for {request}");
                assert_eq!(Some(wait.named), named);
                assert_eq!(wait.named, wait.generation + 1);
                println!("SHORTAGE op={op} index={i} generation={} release_generation={} free={free} reserve={reserve} pending={} pending_oldest={} grants_n={frozen} grants_next={} request={request} available={available}",
                    wait.generation, wait.named, wait.pending.0, wait.pending.1, wait.grants_next);
                if in_window.0 != wait.generation { in_window = (wait.generation, 0); }
                if in_window.1 < RECEIPTS_PER_PUBLICATION {
                    in_window.1 += 1;
                    expected.push(Receipt { op, generation: wait.generation, release_generation: wait.named,
                        free, reserve, pending: wait.pending.0, pending_oldest: wait.pending.1,
                        grants_n: frozen, grants_next: wait.grants_next, request });
                }
                if op == "create" { refusals += 1 } else { write_refusals += 1 }
            }
            if let Some(wait) = waits.last() {
                // The retry that succeeded ran after the install it named.
                assert_eq!(fs.inner.state.lock().durable.generation, wait.named);
                peak_pending = peak_pending.max(pending_census(&fs).0);
                retries += 1;
            }
        }
    }
    let leftover = publisher.borrow_mut().take();
    if let Some(Publisher { paused, thread, .. }) = leftover {
        paused.install();
        thread.join().unwrap();
        peak_pending = peak_pending.max(pending_census(&fs).0);
    }
    let range = |values: &[u64]| (values.iter().min().copied().unwrap_or(0), values.iter().max().copied().unwrap_or(0));
    println!("SHORTAGE_SUMMARY creates={CREATES} free={SHORTAGE_FREE} reserve=4096 publications={publications} files_per_publication={:?} create_refusals={refusals} write_refusals={write_refusals} retries_after_install={retries} pressure_publications=0 peak_pending={peak_pending} peak_replay={max_replay} create_request={:?} create_retained={:?} write_grant={:?} fixture_seconds={built:.3} seconds={:.3}",
        files_per_publication.get(1..).unwrap_or(&[]), range(&create_requests), range(&create_retained), range(&write_grants),
        started.elapsed().as_secs_f64());
    assert!(publications > 1 && refusals + write_refusals > 0, "the replay reached no real shortage");
    // At least one refusal separates D10-1R's allowance from main's formula,
    // so the exact-value check above tests the unit guard.
    println!("SHORTAGE_UNITS_BOUND {units_bound} of {}", refusals + write_refusals);
    assert!(units_bound > 0, "no refusal had FREE units binding below main's block formula");

    // 621(y2) receipt: the first eight refusals per installed generation,
    // emitted with the x10 mutation_cost records, newest RECEIPT_RING kept.
    let receipts = report_receipts(&fs);
    let kept = expected.len().min(RECEIPT_RING);
    assert_eq!(receipts.iter().map(|(_, receipt)| *receipt).collect::<Vec<_>>(),
        expected[expected.len() - kept..].to_vec(), "refusal receipts");
    assert!(receipts.windows(2).all(|pair| pair[0].0 + 1 == pair[1].0));
    assert_eq!(receipts.last().map(|(seq, _)| *seq), Some(expected.len() as u64));
}

#[test]
fn readdir_many_setups_enumerates_and_unlinks_with_bounded_grants() {
    use super::super::reserve::observation;

    const GUEST_FREE: u64 = 25_075;
    let started = Instant::now();
    let image = outstanding_grants::populated_image(80_000 + GUEST_FREE - X1_FREE);
    let fs = mount(Arc::new(Disk::new(image)), true, 241515630);
    {
        let state = fs.inner.state.lock();
        let paths = state.files.reservation_paths(2).unwrap();
        assert_eq!((paths.fs_height, paths.space_height), (1, 1));
        assert_eq!((state.durable.free_blocks, state.durable.global_reserve), (GUEST_FREE, 4096));
    }
    let attrs = InodeAttrs::new(0o644, 0, 0);
    let dir = fs.create(2, b"libc-readdir-many", NewNode::Directory {
        attrs: InodeAttrs::new(0o700, 0, 0),
    }).unwrap();
    let before = fs.inner.state.lock().durable.generation;
    // Calls, maximum and total granted blocks, retries, pressure publications,
    // worker publications, maximum replay steps.
    let mut rows = [[0u64; 7]; 3];
    let mut unlink_ns = 0;
    let mut names = BTreeMap::new();
    let mut observe = |phase: usize| {
        let grant = observation::take_write_grant();
        let events = measurement::take_events();
        let replay = measurement::take_materialized();
        let row = &mut rows[phase];
        row[0] += 1;
        if let Some(grant) = grant {
            row[1] = row[1].max(grant[3]);
            row[2] += grant[3];
        }
        row[6] = row[6].max(replay);
        for event in events {
            if let measurement::Event::Admission { attempts, pressure } = event {
                assert_eq!(attempts.last().unwrap().error, None);
                row[3] += (attempts.len() - 1) as u64;
                row[4] += pressure.into_iter().filter(|&worked| worked).count() as u64;
            }
        }
        // Deliver a deterministic worker service opportunity without running
        // the periodic timer. The y2 replay separately parks a frozen worker.
        if fs.inner.signal.requested.load(Ordering::Acquire) {
            let worked = fs.commit_due(0).unwrap();
            row[5] += u64::from(worked);
        }
    };
    measurement::take_events();
    measurement::take_materialized();
    publication_phases::take();
    let replay_started = Instant::now();
    for i in 0..300 {
        let name = alloc::format!("f{i:03}xxxxxxxxx");
        let mut node = None;
        fs.create_open(dir, name.as_bytes(), NodeKind::Regular,
            &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) }).unwrap();
        observe(0);
        let node = node.unwrap();
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
            clear_setid: true }, b"x").unwrap().bytes, 1);
        names.insert(name.into_bytes(), node.ino);
        drop(node);
        observe(1);
    }
    let mut seen = BTreeMap::new();
    let mut cursor = 2;
    loop {
        let mut count = 0;
        let next = fs.readdir(dir, cursor, &mut |entry, _| {
            if count == 32 { return Ok(false); }
            assert!(seen.insert(entry.name, entry.ino).is_none());
            count += 1;
            Ok(true)
        }).unwrap();
        if next == cursor { break; }
        cursor = next;
    }
    assert_eq!(seen, names);
    let parent = fs.getattr(dir).unwrap().attrs;
    for (name, ino) in names {
        let at = Instant::now();
        fs.remove(dir, &name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
        unlink_ns += at.elapsed().as_nanos();
        observe(2);
    }
    fs.remove(2, b"libc-readdir-many", Remove { directory: true, expected: dir, owner: 0,
        parent: fs.getattr(2).unwrap().attrs }).unwrap();
    let after = fs.inner.state.lock().durable.generation;
    let reap = publication_phases::take().remove("prepare_reap").unwrap_or_default();
    let publications = after - before;
    let replay_seconds = replay_started.elapsed().as_secs_f64();
    let mut costs = String::new();
    fs.mutation_costs("root", &mut costs).unwrap();
    for line in costs.lines().filter(|line| line.contains(" op=unlink ")) {
        println!("READDIR_MANY_UNLINK {line}");
    }
    fs.fsync(&fs.open(2).unwrap(), false).unwrap();
    assert_eq!(fs.lookup(2, b"libc-readdir-many"), Err(Errno(ENOENT)));
    println!(concat!("READDIR_MANY rows={:?} publications={} ",
        "prepare_work={:?} prepare_trees={:?} unlink_host_ns={} ",
        "guest_publication_seconds={:.3} replay_seconds={:.3} seconds={:.3}"),
        rows, publications, reap.work, reap.trees, unlink_ns, publications as f64 * (6.174_023_123 / 8.0),
        replay_seconds, started.elapsed().as_secs_f64());
    assert_eq!(rows.map(|row| row[0]), [300; 3]);
    assert_eq!(publications, rows.iter().map(|row| row[4] + row[5]).sum::<u64>());
    assert!(rows.iter().all(|row| row[6] <= MATERIALIZE_STEPS as u64));
    assert!(rows[0][1] < 400 && rows[1][2] < 300 * 160, "height-one admission: {rows:?}");
    assert!(publications <= 6, "reservation costs still dominate the libc case");
}

#[test]
fn readdir_many_admits_under_captured_headroom_during_publication() {
    use super::super::reserve::observation;

    const GUEST_FREE: u64 = 25_075;
    const HEADROOM: [u64; 6] = [178, 489, 257, 197, 169, 443];
    let started = Instant::now();
    let image = outstanding_grants::populated_image(80_000 + GUEST_FREE - X1_FREE);
    let fs = mount(Arc::new(Disk::new(image)), true, 241515646);
    {
        let state = fs.inner.state.lock();
        let paths = state.files.reservation_paths(2).unwrap();
        assert_eq!((paths.fs_height, paths.space_height), (1, 1));
        assert_eq!((state.durable.free_blocks, state.durable.global_reserve), (GUEST_FREE, 4096));
    }
    let attrs = InodeAttrs::new(0o644, 0, 0);
    let dir = fs.create(2, b"libc-readdir-many", NewNode::Directory {
        attrs: InodeAttrs::new(0o700, 0, 0),
    }).unwrap();
    let signal = Arc::as_ptr(&fs.inner.signal) as usize;
    let active = Rc::new(RefCell::new(None::<Publisher>));
    let waits = Rc::new(RefCell::new(0u64));
    let (wait_count, worker) = (waits.clone(), active.clone());
    let install = |publisher: Publisher| {
        publisher.paused.install();
        publisher.thread.join().unwrap();
    };
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::CommitWait { signal: id, .. } if id == signal) {
            *wait_count.borrow_mut() += 1;
            if let Some(publisher) = worker.borrow_mut().take() { install(publisher); }
        }
    })));

    let mut counts = [[0u64; 6]; 4];
    let mut publications = 0;
    let mut in_flight = 0;
    let mut drive = |phase: usize, overlaps: bool| {
        let row = &mut counts[phase];
        row[0] += 1;
        row[1] += u64::from(overlaps && active.borrow().is_some());
        let steps = measurement::take_materialized();
        row[4] += steps;
        row[5] = row[5].max(steps);
        for event in measurement::take_events() {
            if let measurement::Event::Admission { attempts, pressure } = event {
                assert_eq!(attempts.last().unwrap().error, None);
                row[2] += (attempts.len() - 1) as u64;
                row[3] += pressure.into_iter().filter(|&worked| worked).count() as u64;
            }
        }
        if overlaps && active.borrow().is_some() {
            in_flight += 1;
            if in_flight == 16 { install(active.borrow_mut().take().unwrap()); }
        }
        if active.borrow().is_none() && fs.inner.signal.requested.load(Ordering::Acquire) {
            *active.borrow_mut() = Some(start_publisher(&fs));
            publications += 1;
            in_flight = 0;
        }
    };
    measurement::take_events();
    measurement::take_materialized();
    let mut names = BTreeMap::new();
    let mut probes = Vec::new();
    let mut prefix = 0;
    let mut generation = None;
    let mut frozen_write = 0;
    for i in 0..300 {
        let name = alloc::format!("f{i:03}xxxxxxxxx");
        let mut opened = None;
        let frozen = active.borrow().as_ref().map(|p| p.generation);
        if frozen != generation { generation = frozen; prefix = 0; }
        // Match the capture's admission headroom after earlier scratch grants.
        // The fixture grant occupies only the difference and is released after
        // this operation. The worker owns N and resumes even on the red path.
        let probe = frozen.filter(|_| prefix >= 2).and_then(|_| HEADROOM.get(probes.len()).copied());
        let held = probe.map(|headroom| {
            let mut state = fs.inner.state.lock();
            let free = state.durable.free_blocks;
            let available = state.reservations.available(free);
            assert!(available >= headroom);
            let held = state.reservations.reserve(free, available - headroom, Operation::Allocate).unwrap();
            assert_eq!(state.reservations.available(free), headroom);
            held
        });
        fs.create_open(dir, name.as_bytes(), NodeKind::Regular,
            &|_| Ok(attrs), &mut |node| { opened = Some(node); Ok(()) }).unwrap();
        if let Some(held) = held {
            fs.inner.state.lock().reservations.release(held);
            probes.push((probe.unwrap(), active.borrow().is_some()));
        }
        drive(0, frozen.is_some());
        let node = opened.unwrap();
        let writing_frozen = active.borrow().as_ref().map(|p| p.generation);
        observation::take_write_grant();
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
            clear_setid: true }, b"x").unwrap().bytes, 1);
        if prefix >= 2 && writing_frozen.is_some() && writing_frozen == generation {
            frozen_write = frozen_write.max(observation::take_write_grant().unwrap()[3]);
        }
        names.insert(name.into_bytes(), node.ino);
        drop(node);
        drive(1, writing_frozen.is_some());
        prefix += 1;
    }
    // Start a fresh publication at enumeration. Its worker must advance from
    // drain to prepare-reap while readdir is still visiting its first entry.
    if let Some(publisher) = active.borrow_mut().take() { install(publisher); }
    fs.inner.signal.requested.store(true, Ordering::Release);
    drive(2, false);
    let mut seen = BTreeMap::new();
    let mut cursor = 2;
    loop {
        let mut count = 0;
        let overlaps = active.borrow().is_some();
        let next = fs.readdir(dir, cursor, &mut |entry, _| {
            if cursor == 2 && count == 0 {
                let worker = active.borrow();
                let publisher = worker.as_ref().unwrap();
                publisher.paused.resume.send(()).unwrap();
                publisher.preparing_reap.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap();
            }
            if count == 32 { return Ok(false); }
            assert!(seen.insert(entry.name, entry.ino).is_none());
            count += 1;
            Ok(true)
        }).unwrap();
        drive(2, overlaps);
        if cursor == 2 {
            let publisher = active.borrow_mut().take().unwrap();
            publisher.paused.wait_for_install();
            publisher.thread.join().unwrap();
        }
        if next == cursor { break; }
        cursor = next;
    }
    assert_eq!(seen, names);
    let parent = fs.getattr(dir).unwrap().attrs;
    if active.borrow().is_none() {
        fs.inner.signal.requested.store(true, Ordering::Release);
        drive(3, false);
    }
    for (name, ino) in names {
        let overlaps = active.borrow().is_some();
        fs.remove(dir, &name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
        drive(3, overlaps);
    }
    if let Some(publisher) = active.borrow_mut().take() { install(publisher); }
    context::observer(None);
    fs.remove(2, b"libc-readdir-many", Remove { directory: true, expected: dir, owner: 0,
        parent: fs.getattr(2).unwrap().attrs }).unwrap();
    fs.fsync(&fs.open(2).unwrap(), false).unwrap();
    assert_eq!(fs.lookup(2, b"libc-readdir-many"), Err(Errno(ENOENT)));
    println!("FROZEN_READDIR calls/overlap/refusals/pressure/replay/peak={counts:?} waits={} background_publications={publications} probes={probes:?} peak_shared_write={frozen_write} seconds={:.3}",
        waits.borrow(), started.elapsed().as_secs_f64());
    assert!(counts.iter().all(|row| row[1] > 0));
    assert_eq!(probes, HEADROOM.map(|blocks| (blocks, true)), "funded scratch generation should admit each create before install");
    assert!((1..169).contains(&frozen_write), "a subsequent first write must share the generation's SPACE base");
}

#[test]
fn frozen_create_and_first_write_replay_a_cascading_split() {
    use super::super::reserve::observation;

    let image = incremental_files_view::full_height_one_image();
    for create in [true, false] {
        let fs = mount(Arc::new(Disk::new(image.clone())), true, 646_000 + usize::from(create));
        fs.inner.signal.requested.store(true, Ordering::Release);
        let publisher = start_publisher(&fs);
        let installed = publisher.generation;
        let node = if create {
            let ino = fs.create(2, b"new", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
            assert_eq!(ino, 17);
            fs.open(ino).unwrap()
        } else {
            let opened = fs.open(16).unwrap();
            assert_eq!(fs.write(&opened, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
                clear_setid: false }, b"x").unwrap().bytes, 1);
            opened
        };
        let request = observation::take_write_grant().unwrap()[3];
        assert!(fs.inner.state.lock().pending.is_some());
        publisher.paused.install();
        publisher.thread.join().unwrap();
        let (before, retained, replay_height) = {
            let state = fs.foreground_lock().unwrap();
            assert_eq!(state.durable.generation, installed);
            (state.durable.free_blocks, state.grants.blocks, state.files.reservation_paths(node.ino).unwrap().fs_height)
        };
        assert_eq!(replay_height, if create { 2 } else { 1 });
        fs.fsync(&node, false).unwrap();
        let state = fs.foreground_lock().unwrap();
        assert_eq!(state.files.reservation_paths(node.ino).unwrap().fs_height, 2);
        let allocated = before.saturating_sub(state.durable.free_blocks);
        assert!(allocated > 0 && allocated <= retained && retained <= request,
            "create={create} allocated={allocated} retained={retained} request={request}");
        drop(state);
        if !create {
            let mut bytes = [0];
            assert_eq!(fs.read(&node, 0, &mut bytes), Ok(1));
            assert_eq!(bytes, [b'x']);
        }
        println!("FROZEN_SPLIT create={create} request={request} retained={retained} allocated={allocated}");
    }
}

#[test]
fn height_one_create_and_first_write_admit_a_cascading_split() {
    use super::super::reserve::observation;

    let image = incremental_files_view::full_height_one_image();
    for create in [true, false] {
        let fs = mount(Arc::new(Disk::new(image.clone())), true, 630_000 + usize::from(create));
        let (free, space_cap, held) = {
            let mut state = fs.inner.state.lock();
            let paths = state.files.reservation_paths(16).unwrap();
            assert_eq!((paths.fs_height, paths.space_height), (1, 1));
            let cap = 4 * (2 * paths.space_nodes + paths.space_height);
            let free = state.durable.free_blocks;
            // Test exactly the calculated admission headroom, with the
            // unrelated grant still held during prepare and publication.
            let headroom = if create { 44 + cap } else { 125 + cap };
            let held = state.reservations.available(free) - headroom;
            (free, cap, state.reservations.reserve(free, held, Operation::Allocate).unwrap())
        };
        let node = if create {
            let ino = fs.create(2, b"new", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
            assert_eq!(ino, 17);
            fs.open(ino).unwrap()
        } else {
            let opened = fs.open(16).unwrap();
            assert_eq!(fs.write(&opened, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
                clear_setid: false }, b"x").unwrap().bytes, 1);
            opened
        };
        let grant = observation::take_write_grant().unwrap()[3];
        fs.fsync(&node, false).unwrap();
        let mut state = fs.inner.state.lock();
        assert_eq!(state.files.reservation_paths(node.ino).unwrap().fs_height, 2);
        assert!(free - state.durable.free_blocks <= grant);
        println!("HEIGHT_ONE_SPLIT create={create} space_cap={space_cap} grant={grant} allocated={}",
            free - state.durable.free_blocks);
        assert!(held.blocks() > 0);
        state.reservations.release(held);
        drop(state);
        if !create {
            let mut bytes = [0];
            assert_eq!(fs.read(&node, 0, &mut bytes), Ok(1));
            assert_eq!(bytes, [b'x']);
        }
    }
}

// E24 coordinator 630(a5), review 638 C1: atime changes can copy durable
// inode leaves before the next operation asks to fund the open generation.
fn apply_atime_to_durable_leaves(fs: &Fs) {
    for ino in (17..1011).step_by(13) {
        let node = fs.open(ino).unwrap();
        node.pin::<NodePin<YieldWait>>().unwrap().touched
            .record(fs.inner.generation.load(Ordering::Acquire), true, 90_001);
        fs.getattr(ino).unwrap();
        assert_eq!(fs.inner.state.lock().files.stored_inode(ino).unwrap().atime.seconds, 90_000);
    }
}

#[test]
fn review_fixes_create_covers_earlier_inode_copies_and_publishes() {
    let disk = Arc::new(Disk::new(outstanding_grants::populated_image(80_000)));
    let fs = mount(disk.clone(), true, 630_501);
    let dir = fs.lookup(2, b"tmp").unwrap();
    let before = fs.inner.state.lock().durable.generation;
    let clean = fs.inner.state.lock().files.metadata_debt().unwrap();
    apply_atime_to_durable_leaves(&fs);
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.reservation_paths(dir).unwrap().fs_height, 1);
        // The copies' debt is priced under the SPACE tree's own size, so it
        // is compared with the clean mount's, not with a fixed count.
        let debt = state.files.metadata_debt().unwrap();
        assert!(debt > 10 * clean, "metadata debt after the atime copies: {debt}, before them: {clean}");
        assert!(state.grants.is_empty());
    }
    let ino = fs.create(dir, b"after-atime", NewNode::Regular {
        attrs: InodeAttrs::new(0o644, 0, 0),
    }).expect("create must fund the generation it settles");
    fs.fsync(&fs.open(ino).unwrap(), false).unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(!state.failed);
        assert_eq!(state.durable.generation, before + 1);
    }
    drop(fs);
    let remounted = mount(disk, false, 630_502);
    assert_eq!(remounted.lookup(dir, b"after-atime"), Ok(ino));
    assert_eq!(remounted.inner.state.lock().files.stored_inode(17).unwrap().atime.seconds, 90_000);
}

#[test]
fn review_fixes_first_write_retains_funds_for_earlier_inode_copies() {
    let fs = mount(Arc::new(Disk::new(outstanding_grants::populated_image(80_000))), true, 630_503);
    let ino = fs.create(2, b"empty", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    fs.fsync(&node, false).unwrap();
    let baseline = {
        let mut state = fs.inner.state.lock();
        let reservation = state.reserve_data(ino, 0, 1, Operation::Allocate, true).unwrap();
        let blocks = reservation.grant.blocks();
        state.reservations.release(reservation.grant);
        blocks
    };
    apply_atime_to_durable_leaves(&fs);
    let earlier_debt = fs.inner.state.lock().files.metadata_debt().unwrap();
    assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
        clear_setid: false }, b"x").unwrap().bytes, 1);
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.metadata_reserved, earlier_debt);
        let space_base = state.first_write_space;
        assert!(earlier_debt > space_base);
        assert!(state.grants.blocks >= baseline + earlier_debt - space_base,
            "retained {} blocks, including {earlier_debt} of earlier debt with at most {space_base} shared",
            state.grants.blocks);
    }
    fs.fsync(&node, false).unwrap();
}

#[test]
fn review_fixes_refusal_records_its_own_decision_without_device_io() {
    use super::super::reserve::observation;

    let disk = Arc::new(Disk::new(incremental_files_view::full_height_one_image()));
    let fs = mount(disk.clone(), true, 630_504);
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    let release_generation = publisher.generation;
    let (mut ledger, free, reserve, held) = {
        let mut state = fs.inner.state.lock();
        let free = state.durable.free_blocks;
        let held = state.reservations.available(free);
        let grant = state.reservations.reserve(free, held, Operation::Allocate).unwrap();
        (state.reservations.clone(), free, state.durable.global_reserve, grant)
    };
    let snapshot = Rc::new(RefCell::new(None));
    let outcome = snapshot.clone();
    let reads_between = Rc::new(RefCell::new(None));
    let reads = reads_between.clone();
    let mut publisher = Some(publisher);
    let mut held = Some(held);
    let mut second_grant = None;
    context::observer(Some(Box::new(move |event| match event {
        Event::Phase { op: "create", phase: "reservation", begin: false }
            if outcome.borrow().is_none() => {
                let decision = observation::take().expect("the create was actually denied");
                *outcome.borrow_mut() = Some((decision, disk.reads.load(Ordering::Relaxed)));
                // Simulate frozen prepare-reap acquiring the shared ledger
                // after this create's decision while the mount lock is held.
                second_grant = Some(ledger.reserve(free, 1, Operation::DeleteSnapshot).unwrap());
                assert!(ledger.reserve(free, reserve, Operation::DeleteSnapshot).is_err());
            }
        Event::CommitWait { .. } if publisher.is_some() => {
            let (_, before) = outcome.borrow().unwrap();
            *reads.borrow_mut() = Some(disk.reads.load(Ordering::Relaxed) - before);
            ledger.release(second_grant.take().unwrap());
            ledger.release(held.take().unwrap());
            let publisher = publisher.take().unwrap();
            publisher.paused.install();
            publisher.thread.join().unwrap();
        }
        _ => (),
    })));
    let create = fs.create(2, b"pressure", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) });
    context::observer(None);
    assert!(create.is_ok(), "{create:?}");
    let ([_, _, charged, request, available], _) = snapshot.borrow().unwrap();
    assert!(request > available);
    let receipts = report_receipts(&fs);
    assert_eq!(receipts.len(), 1);
    let receipt = receipts[0].1;
    assert_eq!((receipt.grants_n, receipt.request, *reads_between.borrow()),
        (charged, request, Some(0)), "the receipt must describe the original denial without I/O");
    assert_eq!(receipt.release_generation, release_generation);
}

#[test]
fn review_fixes_terminal_enospc_records_no_release() {
    let fs = mount(Arc::new(Disk::new(incremental_files_view::full_height_one_image())), true, 630_505);
    let (generation, free, reserve, held) = {
        let mut state = fs.inner.state.lock();
        let sb = &state.durable;
        let (generation, free, reserve) = (sb.generation, sb.free_blocks, sb.global_reserve);
        assert!(state.grants.is_empty());
        let held = state.reservations.reserve(free, free - reserve, Operation::Allocate).unwrap();
        (generation, free, reserve, held)
    };
    assert_eq!(pending_census(&fs), (0, 0));
    assert_eq!(fs.create(2, b"full", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }),
        Err(Errno(ENOSPC)));
    let receipts = report_receipts(&fs);
    assert_eq!(receipts.len(), 1, "terminal admission refusal must be observable");
    let receipt = receipts[0].1;
    assert_eq!(receipt, Receipt { op: "create", generation, release_generation: generation,
        free, reserve, pending: 0, pending_oldest: 0, grants_n: held.blocks(), grants_next: 0,
        request: 72 });
    assert_eq!(fs.lookup(2, b"full"), Err(Errno(ENOENT)));
    fs.inner.state.lock().reservations.release(held);
}

#[test]
fn populated_readdir_edit_and_publication_codec_budget() {
    use btree::measurement::{start_edit_cost, take_edit_cost, EditCost};
    use std::rc::Rc;

    const GUEST_FREE: u64 = 25_075;
    // New-view ROOT/SPACE endpoints and the single publication's reservation
    // shadow can revisit fixed roots. The edited paths have no per-edit slack.
    const FIXED_DECODES: u64 = 16;
    let image = outstanding_grants::populated_image(80_000 + GUEST_FREE - X1_FREE);
    let fs = mount(Arc::new(Disk::new(image)), true, 241515646);
    let dir = fs.create(2, b"libc-readdir-many", NewNode::Directory {
        attrs: InodeAttrs::new(0o700, 0, 0),
    }).unwrap();
    let attrs = InodeAttrs::new(0o644, 0, 0);
    let file = |i| alloc::format!("f{i:03}xxxxxxxxx");
    let files: Vec<_> = (0..300).map(|i| {
        fs.create(dir, file(i).as_bytes(), NewNode::Regular { attrs }).unwrap()
    }).collect();
    let root = fs.open(2).unwrap();
    fs.fsync(&root, false).unwrap();
    let state = fs.inner.state.lock();
    let paths = state.files.reservation_paths(dir).unwrap();
    assert_eq!((paths.fs_height, paths.space_height), (1, 1));
    drop(state);
    let parent = fs.getattr(dir).unwrap().attrs;
    let unlink = |i: usize| {
        fs.remove(dir, file(i).as_bytes(), Remove {
            directory: false, expected: files[i], owner: 0, parent,
        }).unwrap();
    };

    type Sample = (&'static str, EditCost, u128, u32, u32);
    let samples = Rc::new(RefCell::new(Vec::<Sample>::new()));
    let observed = samples.clone();
    let mut active = Vec::new();
    let mut points = 0u32;
    context::request();
    context::observer(Some(Box::new(move |event| {
        if let Event::Point = event { points += 1; }
        if let Event::Phase { op, phase, begin } = event {
            let name = match (op, phase) {
                ("create" | "unlink", "inode-edit") => op,
                ("commit", "drain-dirty" | "prepare-reap" | "publication") => phase,
                _ => return,
            };
            if begin {
                start_edit_cost();
                active.push((name, Instant::now(), points, context::yields()));
            } else {
                let (start_name, now, start_points, start_yields) = active.pop().unwrap();
                assert_eq!(start_name, name);
                observed.borrow_mut().push((
                    name, take_edit_cost(), now.elapsed().as_nanos(),
                    points - start_points, context::yields() - start_yields,
                ));
            }
        }
    })));
    fs.create(dir, b"new-entry", NewNode::Regular { attrs }).unwrap();
    unlink(299);
    context::observer(None);

    // One publication drains 10 dirty pages and reclaims 10 orphans, like
    // x8's 100-edit workload. The other operations touch distinct inodes.
    for i in 0..10 {
        let node = fs.open(files[i]).unwrap();
        fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX,
            clear_setid: false }, b"x").unwrap();
        unlink(i + 10);
        for j in 0..8 {
            fs.setattr(files[20 + i * 8 + j], SetAttr {
                mode: Some(0o600), ..SetAttr::default()
            }).unwrap();
        }
    }
    let observed = samples.clone();
    let mut active = Vec::new();
    let mut points = 0u32;
    context::request();
    context::observer(Some(Box::new(move |event| {
        if let Event::Point = event { points += 1; context::request_reschedule(); }
        if let Event::Phase { op: "commit", phase, begin } = event {
            if !matches!(phase, "drain-dirty" | "prepare-reap" | "publication") { return; }
            if begin {
                start_edit_cost();
                active.push((phase, Instant::now(), points, context::yields()));
            } else {
                let (start_phase, now, start_points, start_yields) = active.pop().unwrap();
                assert_eq!(start_phase, phase);
                observed.borrow_mut().push((
                    phase, take_edit_cost(), now.elapsed().as_nanos(),
                    points - start_points, context::yields() - start_yields,
                ));
            }
        }
    })));
    // The publication of the open generation: since E3-8 an fsync of the
    // unchanged root joins no generation (docs/plans/e3-page-cache.md 11.6).
    fs.sync_generation(None, false).unwrap();
    context::observer(None);

    let samples = samples.borrow();
    assert_eq!(samples.len(), 5);
    let mut failures = Vec::new();
    for (name, cost, ns, points, yields) in samples.iter() {
        let decodes = cost.decoded.values().sum::<u64>();
        let distinct = cost.decoded.len() as u64;
        let encodes = cost.encoded.values().sum::<u64>();
        let encoded = cost.encoded.len() as u64;
        println!("EDIT_COST phase={name} reads={} decodes={decodes}/{distinct} encodes={encodes}/{encoded} copies={} checksum_bytes={} slots={} points={points} yields={yields} ns={ns}",
            cost.reads, cost.copies, cost.checksum_bytes, cost.slots);
        if decodes > distinct + FIXED_DECODES || encodes > encoded {
            failures.push((*name, decodes, distinct, encodes, encoded));
        }
    }
    assert!(failures.is_empty(), "646(b2) codec budget: {failures:?}");
}

// BreenFS v2 M2 (design 3.7): an fsync while checkpoint N is frozen writes a
// journal entry instead of waiting for N's install. The entry holds N's
// unlogged page and the open generation's newer one, so a crash before N's
// superblock (recovery from N-1) and one after it (recovery from N, which
// skips the records N contains) both recover the fsynced bytes, and the
// ring continues after the install.
#[test]
fn journal_fsync_during_a_frozen_checkpoint_survives_either_install_outcome() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 297_050_101);
    let mut node = None;
    fs.create_open(2, b"j", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
        &mut |prepared| { node = Some(prepared); Ok(()) }).unwrap();
    let node = node.unwrap();
    let entries = |fs: &Fs| fs.inner.state.lock().journal.as_ref().map(|journal| journal.entries);
    write(&fs, &node, b'A');
    fs.fsync(&node, false).unwrap();
    assert_eq!(entries(&fs), Some(1));
    // N holds B and no entry does.
    write(&fs, &node, b'B');
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    write(&fs, &node, b'C');
    let (done_tx, done) = mpsc::channel();
    let (syncing, synced) = (fs.clone(), node.clone());
    let fsync = thread::spawn(move || done_tx.send(syncing.fsync(&synced, false)).unwrap());
    let result = done.recv_timeout(Duration::from_secs(5));
    assert_eq!(result, Ok(Ok(())), "the fsync waited for the frozen checkpoint's install");
    fsync.join().unwrap();
    assert!(fs.inner.state.lock().pending.is_some(), "N installed before the fsync's entry");
    assert_eq!(entries(&fs), Some(2));
    let before_install = disk.image();
    publisher.paused.install();
    publisher.thread.join().unwrap();
    let after_install = disk.image();
    write(&fs, &node, b'D');
    fs.fsync(&node, false).unwrap();
    assert_eq!(entries(&fs), Some(3));
    let after_next = disk.image();
    for (name, image, byte) in [("before N's install", before_install, b'C'), ("after N's install", after_install, b'C'),
        ("after the next entry", after_next, b'D')]
    {
        let recovered = mount(Arc::new(Disk::new(image)), true, 297_050_102);
        let ino = recovered.lookup(2, b"j").unwrap();
        let file = recovered.open(ino).unwrap();
        assert!(read(&recovered, &file, byte), "{name}: j did not recover as its fsynced {}", byte as char);
    }
}

// Review of #3678: the journal records no opens, so its replay of an unlink
// cannot tell an open file from a closed one. An unlink of an open, data-less
// file followed by a change to that file must still replay: the replay keeps
// the ORPHAN path, so the later record finds the inode.
#[test]
fn journal_replays_a_change_to_an_open_file_after_its_unlink() {
    let cases: [(&str, &dyn Fn(&Fs, &Arc<VNode>)); 3] = [
        ("chmod", &|fs, t| { fs.setattr(t.ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap(); }),
        ("write", &|fs, t| write(fs, t, b'T')),
        ("fsync", &|fs, t| { write(fs, t, b'T'); fs.fsync(t, false).unwrap(); }),
    ];
    for (i, (name, after_unlink)) in cases.into_iter().enumerate() {
        let seed = 367_800_001 + 10 * i;
        let disk = Arc::new(Disk::new(crate::test_image::image()));
        let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
        super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
        let fs = mount(disk.clone(), true, seed);
        let attrs = InodeAttrs::new(0o100644, 0, 0);
        let mut opened = Vec::new();
        for file in [b"t", b"k"] {
            fs.create_open(2, file, NodeKind::Regular, &|_| Ok(attrs), &mut |p| { opened.push(p); Ok(()) }).unwrap();
        }
        let (t, k) = (opened[0].clone(), opened[1].clone());
        assert_eq!(fs.commit_due(u64::MAX), Ok(true));
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, b"t", Remove { directory: false, expected: t.ino, owner: 0, parent }).unwrap();
        after_unlink(&fs, &t);
        write(&fs, &k, b'K');
        fs.fsync(&k, false).unwrap();
        let cache = Arc::new(BufferCache::new(YieldWait));
        let recovered = BreenFs::mount_writable(Arc::new(Disk::new(disk.image())), cache, seed + 1, 1)
            .unwrap_or_else(|e| panic!("{name} after unlink: recovery mount failed: {e:?}"));
        let file = recovered.open(recovered.lookup(2, b"k").unwrap()).unwrap();
        assert!(read(&recovered, &file, b'K'), "{name} after unlink: k lost its fsynced block");
        assert!(recovered.lookup(2, b"t").is_err(), "{name} after unlink: t is linked again");
    }
}

// BreenFS v2 (DEV-299(3b)): once frozen N is prepared, its grants settle to
// the FREE blocks its superblock consumes, before its writes and flush, so a
// caller refused space while N is frozen retries then rather than at N's
// install. Paused at N's first write, the ledger holds exactly what N's
// install then takes from FREE.
#[test]
fn journal_frozen_grants_settle_at_preparation() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 299_030_101);
    for name in [&b"s0"[..], b"s1", b"s2", b"s3"] {
        let mut node = None;
        fs.create_open(2, name, NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
            &mut |prepared| { node = Some(prepared); Ok(()) }).unwrap();
        write(&fs, &node.unwrap(), b'S');
    }
    let (free_before, granted) = {
        let state = fs.inner.state.lock();
        assert!(state.journal.is_some() && state.pending.is_none());
        (state.durable.free_blocks, state.grants.blocks)
    };
    fs.inner.signal.requested.store(true, Ordering::Release);
    let (paused_tx, paused) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel::<()>();
    let worker = fs.clone();
    let thread = thread::spawn(move || {
        context::observer(Some(Box::new(move |event| {
            if let Event::Phase { op: "commit", phase: "write-cached", begin: true } = event {
                paused_tx.send(()).unwrap();
                resume_rx.recv_timeout(CREATE_REPLAY_WATCHDOG).unwrap();
            }
        })));
        let result = measurement::service(&*worker);
        context::observer(None);
        result
    });
    paused.recv_timeout(CREATE_REPLAY_WATCHDOG).expect("the publication did not reach its writes");
    let (outstanding, open) = {
        let state = fs.inner.state.lock();
        assert!(state.pending.is_some());
        (state.reservations.outstanding(), state.grants.blocks)
    };
    resume.send(()).unwrap();
    thread.join().unwrap().unwrap();
    let consumed = free_before - fs.inner.state.lock().durable.free_blocks;
    assert!(consumed < granted, "N's grants ({granted}) leave nothing to settle against {consumed} consumed");
    assert_eq!(outstanding, open + consumed,
        "prepared N still held {} blocks of grants for {consumed} consumed", outstanding - open);
}

// #3604 review: a per-file entry reaches the frozen layer's unlogged pages
// again while N is frozen. A second fsync of the same file must not
// re-log N's copy of a page after the open generation's newer copy, which an
// earlier entry holds, or replay's last-record-wins restores N's bytes.
#[test]
fn second_fsync_during_a_frozen_checkpoint_keeps_the_fsynced_bytes() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 360_403);
    let mut node = None;
    fs.create_open(2, b"k", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
        &mut |prepared| { node = Some(prepared); Ok(()) }).unwrap();
    let node = node.unwrap();
    write(&fs, &node, b'B');
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    write(&fs, &node, b'C');
    fs.fsync(&node, false).unwrap();
    fs.fsync(&node, false).unwrap();
    assert!(read(&fs, &node, b'C'), "the live file is not C");
    let before_install = disk.image();
    publisher.paused.install();
    publisher.thread.join().unwrap();
    let after_install = disk.image();
    for (name, image) in [("before N's install", before_install), ("after N's install", after_install)] {
        let recovered = mount(Arc::new(Disk::new(image)), true, 360_404);
        let ino = recovered.lookup(2, b"k").unwrap();
        let file = recovered.open(ino).unwrap();
        assert!(read(&recovered, &file, b'C'), "{name}: k did not recover as its fsynced C");
    }
}

#[test]
fn truncate_and_regrow_during_a_frozen_checkpoint_keeps_a_hole() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 360_405);
    let mut node = None;
    fs.create_open(2, b"hole", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
        &mut |prepared| { node = Some(prepared); Ok(()) }).unwrap();
    let node = node.unwrap();
    // The file has a dirty page but no installed extent that leaves a pending trim.
    write(&fs, &node, b'B');
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    fs.resize(&node, 0, false, &|_| Ok(())).unwrap();
    assert!(fs.inner.state.lock().files.pending_trim(node.ino).is_none());
    fs.resize(&node, BLOCK_SIZE as u64, false, &|_| Ok(())).unwrap();
    fs.fsync(&node, false).unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(state.pending.is_some());
        assert_eq!(state.journal.as_ref().unwrap().entries, 1);
    }
    assert!(read(&fs, &node, 0), "the live file must read as a hole");
    let before_install = disk.image();
    publisher.paused.install();
    publisher.thread.join().unwrap();
    let after_install = disk.image();
    for (name, image) in [("before N installs", before_install), ("after N installs", after_install)] {
        let recovered = mount(Arc::new(Disk::new(image)), true, 360_406);
        let file = recovered.open(recovered.lookup(2, b"hole").unwrap()).unwrap();
        assert!(read(&recovered, &file, 0), "{name}: the fsynced hole did not recover as zeros");
    }
}

/// A journalled mount with `ORPHAN_BACKLOG + 1` files checkpointed, and an
/// open file `j` to fsync. Without `front`, the mount drops its empty front
/// namespace before any operation, as a mount with `front::FEATURE` off
/// does not build one (`BreenFs::mount`); the flag itself is process-wide, and host tests mount
/// in parallel.
fn orphan_backlog_mount(seed: usize, front: bool) -> (Arc<Fs>, Vec<Vec<u8>>, Vec<u64>, Arc<VNode>) {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, seed);
    {
        let mut state = fs.inner.state.lock();
        assert!(state.files.front.is_some(), "a journalled writable mount has the front end by default");
        if !front {
            state.files.front = None;
        }
    }
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let names: Vec<Vec<u8>> = (0..=ORPHAN_BACKLOG).map(|i| alloc::format!("o-{i:05}").into_bytes()).collect();
    let inos: Vec<u64> = names.iter().map(|name| fs.create(2, name, NewNode::Regular { attrs }).unwrap()).collect();
    if !front {
        // A tree unlink of a closed file without data deletes it in place and
        // leaves no orphan (DEV-329(2)): give each file a data block.
        for &ino in &inos {
            write(&fs, &fs.open(ino).unwrap(), b'o');
        }
    }
    let mut node = None;
    fs.create_open(2, b"j", NodeKind::Regular, &|_| Ok(attrs), &mut |prepared| { node = Some(prepared); Ok(()) })
        .unwrap();
    // The interval checkpoints the creates; the policy's next deadline is unreachable.
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    (fs, names, inos, node.unwrap())
}

/// DEV-302(4): only a checkpoint reclaims an orphan, and a journalled fsync no
/// longer checkpoints. An fsync that finds `ORPHAN_BACKLOG` orphans past the
/// last freeze asks the worker for one; the ask makes the next pass due even
/// before the interval, and that checkpoint empties the orphan list. The
/// mount runs without the front end, whose unlinks leave no tree orphan
/// (the next test); the unlinks it declines still do.
#[test]
fn journal_fsync_asks_for_the_checkpoint_that_reclaims_an_orphan_backlog() {
    let (fs, names, inos, node) = orphan_backlog_mount(302_040_101, false);
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.orphans_held(), names.len());
        assert!(!state.orphans_asked, "an unlink burst under ORPHAN_LIMIT asked for a checkpoint");
    }
    write(&fs, &node, b'J');
    fs.fsync(&node, false).unwrap();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.journal.as_ref().unwrap().entries, 1, "the fsync did not take the journal");
        assert!(state.orphans_asked, "the fsync left the orphan backlog to the interval");
    }
    assert_eq!(fs.commit_due(0), Ok(true), "the orphan ask did not make the checkpoint due");
    let state = fs.inner.state.lock();
    assert_eq!(state.files.orphans_held(), 0);
    assert!(!state.orphans_asked);
}

/// The front end's unlink of a closed file defers its tree edit, so the
/// tree gains no orphan and an fsync has no backlog to ask for; the
/// checkpoint that applies the removes reclaims them in its preparation and
/// leaves no orphan behind for the next one.
#[test]
fn front_end_unlinks_leave_no_orphan_backlog_past_their_checkpoint() {
    let (fs, names, inos, node) = orphan_backlog_mount(302_040_102, true);
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    write(&fs, &node, b'J');
    fs.fsync(&node, false).unwrap();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), names.len(), "the front end did not take the unlinks");
        assert_eq!(state.files.orphans_held(), 0);
        assert!(!state.orphans_asked, "the fsync asked for a backlog the tree does not hold");
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert_eq!(state.files.orphans_held(), 0, "the checkpoint that applied the removes left their orphans");
    assert!(names.iter().all(|name| state.files.files.lookup(2, name).is_err()));
}

/// #3618 review Major: a write that ends past a pending trim's recorded size
/// finishes the trim with tree edits (`finish_trim`), under the write's raw
/// lock. With a front-end create deferred, those edits need the front end
/// settled first; before the fix `trim_step`'s guard refused with EIO and
/// the mount latched failed.
#[test]
fn write_past_a_pending_trim_settles_the_front_end_first() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 361_800);
    assert!(fs.inner.state.lock().files.front.is_some());
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let mut node = None;
    fs.create_open(2, b"big", NodeKind::Regular, &|_| Ok(attrs), &mut |p| { node = Some(p); Ok(()) }).unwrap();
    let node = node.unwrap();
    // More than TRIM_BATCH extents, so a shrink to 0 leaves its trim pending.
    for i in 0..40u64 {
        fs.write(&node, WriteReq { at: WriteAt::Offset(2 * i * BLOCK_SIZE as u64), limit: u64::MAX, clear_setid: false },
            &vec![b'F'; BLOCK_SIZE]).unwrap();
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    fs.resize(&node, 0, false, &|_| Ok(())).unwrap();
    assert!(fs.inner.state.lock().files.pending_trim(node.ino).is_some(), "the shrink left no trim pending");
    fs.create_open(2, b"g", NodeKind::Regular, &|_| Ok(attrs), &mut |_| Ok(())).unwrap();
    assert!(fs.inner.state.lock().files.front_live() > 0, "the front end did not take the create");
    let written = fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false },
        &vec![b'W'; BLOCK_SIZE]).map(|w| w.bytes);
    let state = fs.inner.state.lock();
    assert!(matches!(written, Ok(n) if n == BLOCK_SIZE) && !state.failed,
        "write {written:?}, mount failed {}", state.failed);
    assert!(state.files.pending_trim(node.ino).is_none(), "the write left the trim pending");
    assert!(state.files.files.lookup(2, b"g").is_ok(), "the settle did not put the create in the tree");
}

/// #3618 review Minor: a tree-path create (here a mkdir) that waits for
/// space retries under the raw lock (`reserve_with_pressure`). A front-end
/// create made while it waited unlocked leaves a deferred change, and the
/// mkdir's tree edit needs the front end settled first; without that,
/// `front_guard` refused the edit with EIO and the mount latched failed.
#[test]
fn a_create_retry_settles_a_front_end_create_made_while_it_waited() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 361_801);
    assert!(fs.inner.state.lock().files.front.is_some());
    let other = fs.clone();
    measurement::busy_create(Box::new(move || {
        let attrs = InodeAttrs::new(0o100644, 0, 0);
        other.create_open(2, b"g", NodeKind::Regular, &|_| Ok(attrs), &mut |_| Ok(())).unwrap();
        assert!(other.inner.state.lock().files.front_live() > 0, "the front end did not take the create");
    }));
    let made = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) });
    assert!(!measurement::create_busy(), "the mkdir did not retry");
    let state = fs.inner.state.lock();
    assert!(made.is_ok() && !state.failed, "mkdir {made:?}, mount failed {}", state.failed);
    assert!(state.files.files.lookup(2, b"g").is_ok(), "the retry did not settle the front-end create");
    assert!(state.files.files.lookup(2, b"d").is_ok());
}

/// DEV-306: a chmod of a file the open generation has not touched and a
/// rename that replaces a file go through the front end, so neither applies
/// the deferred creates under the mount lock first (on the rig, blogd's chmod
/// and rename of its own files did, for tens of milliseconds, while bbench's
/// creates waited). The checkpoint then puts both in the tree and reclaims
/// the replaced file.
#[test]
fn chmod_and_rename_leave_the_deferred_creates_deferred() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 306_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let old = fs.create(2, b"old", NewNode::Regular { attrs }).unwrap();
    let victim = fs.create(2, b"victim", NewNode::Regular { attrs }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let mut born = Vec::new();
    for name in [&b"f0"[..], b"f1"] {
        fs.create_open(2, name, NodeKind::Regular, &|_| Ok(attrs), &mut |_| Ok(())).unwrap();
        born.push(fs.lookup(2, name).unwrap());
    }
    let live = fs.inner.state.lock().files.front_live();
    fs.setattr(old, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    fs.rename(2, b"f0", 2, b"victim", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), live + 2, "the chmod and rename did not go through the front end");
        assert!(state.files.files.lookup(2, b"f1").is_err(), "the chmod or rename settled the deferred creates");
    }
    assert_eq!(fs.getattr(old).unwrap().attrs.mode & 0o7777, 0o600);
    assert_eq!(fs.lookup(2, b"victim"), Ok(born[0]));
    assert!(fs.lookup(2, b"f0").is_err());
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert_eq!(state.files.files.lookup(2, b"victim"), Ok(born[0]));
    assert_eq!(state.files.files.lookup(2, b"f1"), Ok(born[1]));
    assert!(state.files.files.lookup(2, b"f0").is_err());
    assert_eq!(state.files.files.stored_inode(old).unwrap().mode & 0o7777, 0o600);
    assert!(state.files.files.stored_inode(victim).is_err(), "the replaced file was not reclaimed");
    assert_eq!(state.files.orphans_held(), 0);
}

/// Rig check 7: a file's create and its write took two changes of the
/// deferred list, so a sample's 10,000 files reached FRONT_MAX (16,384) at
/// 8,192 files while N+1's replay held off the next freeze, and the rest of
/// its creates waited for that freeze. The write's inode edit is folded into
/// the file's deferred create (design 7.3): one change per file, the edit's
/// journal record kept, and the checkpoint stores the inode the overlay
/// showed. A folded create is still cancelled by its unlink.
#[test]
fn a_written_files_inode_edit_is_folded_into_its_deferred_create() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 370_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let mut inos = Vec::new();
    for (i, name) in [&b"w0"[..], b"w1", b"w2"].into_iter().enumerate() {
        let mut node = None;
        fs.create_open(2, name, NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) }).unwrap();
        let node = node.unwrap();
        let data = vec![b'a' + i as u8; 128 + i];
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, &data)
            .unwrap().bytes, data.len());
        inos.push(node.ino);
        drop(node);
    }
    let shown: Vec<Inode> = {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), 3, "each file took more than one deferred change");
        assert!(state.files.front_deferred.iter().all(|change| matches!(change, Change::Born { .. })));
        inos.iter().map(|&ino| state.files.front_inode(ino).unwrap()).collect()
    };
    let parent = fs.getattr(2).unwrap().attrs;
    fs.remove(2, b"w1", Remove { directory: false, expected: inos[1], owner: 0, parent }).unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(matches!(state.files.front_deferred[1], Change::Vanished { .. }), "the unlink did not cancel the folded create");
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert!(state.files.files.lookup(2, b"w1").is_err());
    for i in [0, 2] {
        assert_eq!(state.files.files.lookup(2, [&b"w0"[..], b"w1", b"w2"][i]), Ok(inos[i]));
        let stored = state.files.files.stored_inode(inos[i]).unwrap();
        let mut expected = shown[i];
        expected.nblocks = stored.nblocks;
        assert_eq!(stored.size, 128 + i as u64);
        assert_eq!(stored, expected, "the checkpoint stored another inode than the overlay showed");
    }
}

/// DEV-330(2): a service's log fsync in the middle of a create burst writes
/// an entry that takes the whole record buffer, the burst's creates among them
/// (`JournalRecords::taken`). The burst's unlinks after it still cancel those
/// creates (design 7.2): the journal keeps each create, its edits and the
/// unlink's Remove in order, so recovery from the entries written so far
/// reaches the state of that prefix, and the checkpoint writes no item of
/// the files and leaves no orphan.
#[test]
fn another_files_fsync_leaves_a_burst_of_creates_cancellable() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 373_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let entries = |fs: &Fs| fs.inner.state.lock().journal.as_ref().map(|journal| journal.entries).unwrap();
    let mut log = None;
    fs.create_open(2, b"log", NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { log = Some(opened); Ok(()) }).unwrap();
    let log = log.unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let names = [&b"s0"[..], b"s1", b"s2"];
    let mut inos = Vec::new();
    for name in names {
        let mut node = None;
        fs.create_open(2, name, NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) }).unwrap();
        let node = node.unwrap();
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, &[0xa5; 128])
            .unwrap().bytes, 128);
        inos.push(node.ino);
    }
    let first = entries(&fs);
    write(&fs, &log, b'L');
    fs.fsync(&log, false).unwrap();
    assert_eq!(entries(&fs), first + 1, "the log's fsync wrote no entry");
    let after_creates = disk.image();
    for (name, &ino) in names.into_iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    {
        let state = fs.inner.state.lock();
        let vanished = state.files.front_deferred.iter().filter(|change| matches!(change, Change::Vanished { .. })).count();
        assert_eq!(vanished, 3, "an unlink after another file's fsync did not cancel its create");
    }
    write(&fs, &log, b'M');
    fs.fsync(&log, false).unwrap();
    assert_eq!(entries(&fs), first + 2);
    let after_removes = disk.image();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    {
        let state = fs.inner.state.lock();
        assert!(!state.failed);
        assert_eq!(state.files.orphans_held(), 0);
        for (name, &ino) in names.into_iter().zip(&inos) {
            assert!(state.files.files.lookup(2, name).is_err());
            assert!(state.files.files.stored_inode(ino).is_err(), "the checkpoint wrote a cancelled file's inode");
        }
    }
    let after_checkpoint = disk.image();
    for (label, image, present, byte) in [("after the creates' entry", after_creates, true, b'L'),
        ("after the removes' entry", after_removes, false, b'M'), ("after the checkpoint", after_checkpoint, false, b'M')]
    {
        let recovered = mount(Arc::new(Disk::new(image)), true, 373_002);
        for name in names {
            assert_eq!(recovered.lookup(2, name).is_ok(), present, "{label}: {}", String::from_utf8_lossy(name));
        }
        let file = recovered.open(recovered.lookup(2, b"log").unwrap()).unwrap();
        assert!(read(&recovered, &file, byte), "{label}: the log did not recover as its fsynced {}", byte as char);
    }
}

/// Rig check 8: until the next freeze, the writes to a file the front end
/// created are priced against the generation's deferred-key bound
/// (`front_data_grant`, design 7.1). Each write added the file's whole open
/// page count to that bound rather than the pages it adds, so a stream's
/// k-th write was charged for k writes' keys. A 1 GiB stream's grants reached
/// the volume's free space after about 140 MiB and its writer waited for a
/// publication. A write that adds as many pages as the one before it is
/// charged as much.
#[test]
fn a_front_created_files_stream_is_charged_for_the_pages_each_write_adds() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 380_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let mut node = None;
    fs.create_open(2, b"stream", NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) }).unwrap();
    let node = node.unwrap();
    let data = vec![0x5a; 64 * 1024];
    let mut charges = Vec::new();
    for _ in 0..12 {
        let before = fs.inner.state.lock().grants.blocks;
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Append, limit: u64::MAX, clear_setid: false }, &data)
            .unwrap().bytes, data.len());
        let state = fs.inner.state.lock();
        assert!(state.files.front_priced(node.ino), "the write left the front end's pricing");
        charges.push(state.grants.blocks - before);
    }
    assert!(charges[11] <= charges[1], "later writes of the stream were charged more: {charges:?}");
}

/// #3635 review: once a touch has ended a file's fold, a write's inode edit
/// takes a deferred-list slot. The write reserves it before its page edit,
/// so a refused allocation returns ENOMEM with the mount writable; reserved
/// after the page edit, the same refusal failed the mount.
#[test]
fn a_write_reserves_its_deferred_slot_before_its_page_edit() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 370_002);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let mut node = None;
    fs.create_open(2, b"t", NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) }).unwrap();
    let node = node.unwrap();
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&node, request, &[b'a'; 128]).unwrap().bytes, 128);
    crate::time::with_unix_time(4_000_000_000, || fs.touch(&node, false));
    fs.getattr(node.ino).unwrap();
    let grown = {
        let mut state = fs.inner.state.lock();
        assert!(matches!(state.files.front_deferred[..], [Change::Born { .. }, Change::Touch { .. }]),
            "the touch was not deferred after the folded create");
        state.files.front_deferred.shrink_to_fit();
        let len = state.files.front_deferred.len();
        assert_eq!(state.files.front_deferred.capacity(), len);
        (2 * len).max(4) * core::mem::size_of::<Change>()
    };
    let (refused, reached) = measurement::refuse_allocation(grown, 1, || fs.write(&node, request, &[b'b'; 256]));
    assert!(reached, "the write did not grow the deferred list");
    assert!(refused.is_err(), "the write succeeded without its deferred slot");
    {
        let state = fs.inner.state.lock();
        assert!(!state.failed, "the refused deferred slot failed the mount");
        assert_eq!(state.files.front_inode(node.ino).unwrap().size, 128, "the refused write changed the file");
    }
    assert_eq!(fs.write(&node, request, &[b'b'; 256]).unwrap().bytes, 256);
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert_eq!(state.files.files.stored_inode(node.ino).unwrap().size, 256);
}

/// DEV-307: while N is frozen with front-end unlinks, a tree edit of the open
/// generation (then bbench's rmdir of its sample directory; since DEV-332(3)
/// an empty directory's rmdir takes the front end, so a mkdir here) first
/// settles N's list onto the scratch fork. The debt that list adds there,
/// each unlink's orphan at the fork's per-orphan estimate, is N's, and N's
/// grants carry it. Charged to the tree edit, it lifted the open
/// generation's grants past half of free space between samples, which asked
/// for a checkpoint of a near-empty generation that the next sample's
/// creates queued behind. The edit keeps its own debt only, and N's share
/// leaves the reserved count when N lands. Before the fix the edit's charge
/// exceeded this volume's free space, and it waited for N's publication.
#[test]
fn a_tree_edit_is_not_charged_the_frozen_front_lists_debt() {
    let (fs, names, inos, _node) = orphan_backlog_mount(307_000_001, true);
    fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    assert_eq!(fs.inner.state.lock().files.front_live(), names.len(), "the front end did not take the unlinks");
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    let before = fs.inner.state.lock().grants.blocks;
    // Charged N's debt, the mkdir is refused space on this volume and waits
    // for N's publication, which is paused here.
    let (done_tx, done) = mpsc::channel();
    let editor = fs.clone();
    thread::spawn(move || {
        let _ = done_tx.send(editor.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }));
    });
    done.recv_timeout(CREATE_REPLAY_WATCHDOG).expect("the mkdir waited for N's publication").unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(state.files.front_frozen.as_ref().is_some_and(|list| state.files.front_frozen_applied == list.len()),
            "the mkdir did not settle N's list onto the fork");
        // One level of the per-orphan estimate for N's orphans: below what
        // they add to the fork at any height, above a mkdir's own debt.
        let charged = state.grants.blocks - before;
        assert!(charged < 12 * names.len() as u64, "the mkdir was charged {charged} blocks for N's {} unlinks", names.len());
        assert!(state.fork_reserved > 0);
    }
    publisher.paused.install();
    publisher.thread.join().unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert_eq!(state.fork_reserved, 0, "N's share stayed reserved after N landed");
    assert!(state.files.files.lookup(2, b"e").is_ok());
    assert!(names.iter().all(|name| state.files.files.lookup(2, name).is_err()));
}

/// #3628 review Minor: a settle books the whole rise in the fork's debt from
/// N's list as N's, so an N+1 tree edit of a node only N's list copied there
/// (directory 2's inode: N's unlinks and the mkdir both edit it) is priced
/// without that node. Once N lands, N+1's replay onto N's view copies the
/// node in N+1's own transaction while N's share has left the reserved
/// count. N+1, frozen with no edit after that, still holds a grant for each
/// FREE block its preparation takes; short, `settle_prepared` would return
/// before settling a grant, and the preparation would take blocks beyond
/// the grants N+1 holds.
#[test]
fn the_next_generation_holds_grants_for_a_node_the_frozen_list_copied() {
    let (fs, names, inos, _node) = orphan_backlog_mount(3_628_000_001, true);
    fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    assert_eq!(fs.inner.state.lock().files.front_live(), names.len(), "the front end did not take the unlinks");
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    let (done_tx, done) = mpsc::channel();
    let editor = fs.clone();
    thread::spawn(move || {
        let _ = done_tx.send(editor.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }));
    });
    done.recv_timeout(CREATE_REPLAY_WATCHDOG).expect("the mkdir waited for N's publication").unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(state.files.front_frozen.as_ref().is_some_and(|list| state.files.front_frozen_applied == list.len()),
            "the mkdir did not settle N's list onto the fork");
        assert!(state.fork_reserved > 0);
    }
    publisher.paused.install();
    publisher.thread.join().unwrap();
    {
        // N+1 as it freezes next, with no edit since N landed: its debt is
        // gross (the copies its replay made and what its preparation owes),
        // since a net FREE count here also takes in N's reclaimed orphans
        // and released PENDING blocks.
        let state = fs.inner.state.lock();
        assert!(state.pending.is_none() && state.files.log.is_none() && !state.files.front_in_flight,
            "N's install did not land N+1 on N's view");
        assert_eq!(state.fork_reserved, 0);
        let space = state.replay_space;
        let debt = state.metadata_debt(space, true).unwrap();
        let (granted, reserved) = (state.grants.blocks, state.metadata_reserved);
        println!("FRONT_SHARED_NODE debt={debt} reserved={reserved} granted={granted} copied={}",
            state.files.files.admission_allocated());
        assert!(debt > 0, "N+1's replay copied nothing");
        assert!(granted >= debt, "N+1 holds {granted} blocks of grants for a debt of {debt}");
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert!(state.files.files.lookup(2, b"e").is_ok());
}

/// The scenario above up to N's install: N frozen with front-end unlinks of
/// directory 2's files, and an N+1 tree edit of directory 2 (`edit`), which
/// settles N's list onto the fork, so N's share is reserved and N+1's
/// replay will copy directory 2's node.
fn frozen_list_settled<T: core::fmt::Debug + Send + 'static>(
    seed: usize,
    mode: measurement::ReplayMode,
    edit: impl FnOnce(&Fs, u64) -> Result<T, Errno> + Send + 'static,
) -> (Arc<Fs>, Publisher) {
    let (fs, names, inos, _node) = orphan_backlog_mount(seed, true);
    let made = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    measurement::set_replay_mode(&fs, mode);
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    let editor = fs.clone();
    let done = on_thread(move || edit(&editor, made));
    done.recv_timeout(CREATE_REPLAY_WATCHDOG).expect("the edit waited for N's publication").unwrap();
    assert!(fs.inner.state.lock().fork_reserved > 0, "the edit did not settle N's list onto the fork");
    (fs, publisher)
}

fn on_thread<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (done_tx, done) = mpsc::channel();
    thread::spawn(move || { let _ = done_tx.send(run()); });
    done
}

/// #3628 review Minor (fix 3): a mkdir while N is frozen takes a
/// replay-priced grant, which `finish_metadata` keeps whole for its replay's
/// copies on N's view (directory 2's path among them) while it adds only
/// the fork's measured debt to the reserved count. Measured against the
/// reserved count alone, N's landing found those copies short and granted
/// them a second time.
#[test]
fn landing_does_not_charge_again_what_a_replay_priced_grant_holds() {
    let (fs, publisher) = frozen_list_settled(3_628_000_002, measurement::ReplayMode::Away,
        |fs, _| fs.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }));
    let before = {
        let state = fs.inner.state.lock();
        assert!(state.replay_held > 0, "the mkdir's grant was not replay-priced");
        state.grants.blocks
    };
    publisher.paused.install();
    publisher.thread.join().unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(state.pending.is_none() && state.files.log.is_none(), "N's install did not land N+1 on N's view");
        let debt = state.metadata_debt(state.replay_space, false).unwrap();
        println!("REPLAY_PRICED debt={debt} reserved={} held={} granted={} before={before}",
            state.metadata_reserved, state.replay_held, state.grants.blocks);
        assert_eq!(state.grants.blocks, before, "N's landing charged again what the mkdir's grant holds");
        assert!(state.grants.blocks >= debt, "N+1 holds {} blocks of grants for a debt of {debt}", state.grants.blocks);
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert!(state.files.files.lookup(2, b"e").is_ok());
}

/// #3628 review Minor (fix 3): when N's landing is refused the grant for
/// N+1's shortfall, a later tree edit's admission collects it, but an N+1
/// with no tree edit after the landing froze short of it. The next
/// front-end grant collects it instead.
#[test]
fn a_front_end_grant_collects_a_refused_landing_shortfall() {
    // A directory's rename: a tree edit whose grant is not replay-priced (the
    // rmdir of an empty directory was, before DEV-332(3) gave it a front step).
    let (fs, publisher) = frozen_list_settled(3_628_000_003, measurement::ReplayMode::Deferred,
        |fs, _| fs.rename(2, b"d", 2, b"e", RenameMode::Replace, &|_, _, _, _| Ok(())));
    publisher.paused.install();
    publisher.thread.join().unwrap();
    assert!(fs.inner.state.lock().replaying(), "N's install did not leave N+1's replay to this thread");
    measurement::refuse_landing_grant(true);
    let landed = fs.replay_off_lock();
    measurement::refuse_landing_grant(false);
    landed.unwrap();
    let short = {
        let state = fs.inner.state.lock();
        assert!(!state.failed && state.pending.is_none() && state.files.log.is_none());
        let debt = state.metadata_debt(state.replay_space, false).unwrap();
        println!("REFUSED_LANDING debt={debt} reserved={} granted={} short={}",
            state.metadata_reserved, state.grants.blocks, state.landed_short);
        assert!(state.grants.blocks < debt, "the refused landing left N+1 holding its debt");
        state.landed_short
    };
    assert!(short > 0, "the refused landing recorded no shortfall");
    let mut node = None;
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    fs.create_open(2, b"z", NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) }).unwrap();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), 1, "the create did not take the front end");
        let debt = state.metadata_debt(state.replay_space, false).unwrap();
        assert!(state.grants.blocks >= debt, "N+1 holds {} blocks of grants for a debt of {debt}", state.grants.blocks);
        assert_eq!(state.landed_short, 0);
    }
    drop(node);
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    assert!(!fs.inner.state.lock().failed);
}

/// DEV-308(3): while N is frozen, the open generation's own front-end
/// unlinks go to its list, and a tree edit (then bbench's rmdir of its
/// sample directory; since DEV-332(3) a mkdir here) settles that list onto
/// the scratch fork. The fork prices each unlink's orphan at the per-orphan
/// estimate, which the front end's grants had priced on the nodes it can
/// copy; charged to the tree edit, the rig's open generation held 0.9-1.0 M
/// blocks of grant while N prepared, and creates were refused space until N
/// installed. The edit keeps its own debt only; once N lands, the open
/// generation holds grants for what N's installed trees say it owes.
#[test]
fn a_tree_edit_is_not_charged_the_fork_price_of_the_open_lists_unlinks() {
    let (fs, names, inos, _node) = orphan_backlog_mount(308_300_001, true);
    fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    fs.create(2, b"n", NewNode::Regular { attrs }).unwrap();
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    let before = {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), names.len(), "the front end did not take the open generation's unlinks");
        state.grants.blocks
    };
    let (done_tx, done) = mpsc::channel();
    let editor = fs.clone();
    thread::spawn(move || {
        let _ = done_tx.send(editor.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }));
    });
    done.recv_timeout(CREATE_REPLAY_WATCHDOG).expect("the mkdir waited for N's publication").unwrap();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), 0, "the mkdir did not settle the open list onto the fork");
        // One level of the per-orphan estimate for the open list's orphans:
        // below what they add to the fork at any height, above a mkdir's
        // own debt.
        let charged = state.grants.blocks - before;
        assert!(charged < 12 * names.len() as u64, "the mkdir was charged {charged} blocks for {} unlinks", names.len());
        assert!(state.fork_reserved > 0);
    }
    publisher.paused.install();
    publisher.thread.join().unwrap();
    {
        let state = fs.inner.state.lock();
        assert!(state.pending.is_none() && state.files.log.is_none(), "N's install did not land N+1 on N's view");
        assert_eq!(state.fork_reserved, 0, "the fork's share stayed reserved after N landed");
        let debt = state.metadata_debt(state.replay_space, true).unwrap();
        assert!(state.grants.blocks >= debt, "N+1 holds {} blocks of grants for a debt of {debt}", state.grants.blocks);
        // Priced on N's installed trees, the orphans' cleanup is under their
        // topology bound, not the fork's per-orphan estimate again.
        assert!(state.grants.blocks < before + 12 * names.len() as u64,
            "N+1 holds {} blocks of grants after N landed, from {before}", state.grants.blocks);
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let state = fs.inner.state.lock();
    assert!(!state.failed);
    assert!(state.files.files.lookup(2, b"e").is_ok());
    assert!(names.iter().all(|name| state.files.files.lookup(2, name).is_err()));
    assert!(inos.iter().all(|&ino| state.files.files.stored_inode(ino).is_err()), "an unlinked file was not reclaimed");
}

/// #3633 review Major: a topology read refused while N lands must not leave
/// the per-orphan estimate recorded as the orphans' price (`OrphanReach.priced`),
/// which a later successful walk keeps, so the next mkdir after the fault
/// clears is refused space and waits for a checkpoint it does not need.
#[test]
fn a_refused_landing_walk_does_not_price_the_next_admission() {
    let (fs, names, inos, _node) = orphan_backlog_mount(36_330_002, true);
    fs.create(2, b"n", NewNode::Regular { attrs: InodeAttrs::new(0o100644, 0, 0) }).unwrap();
    measurement::set_replay_mode(&fs, measurement::ReplayMode::Deferred);
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(2).unwrap().attrs;
        fs.remove(2, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    // A refused tree edit settles the list first (an rmdir of a missing name
    // did before DEV-332(3) gave rmdir a front step).
    assert_eq!(fs.create(2, b"n", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).err(), Some(Errno(EEXIST)));
    assert!(fs.inner.state.lock().fork_reserved > 0, "the open list was not settled onto the fork");
    publisher.paused.install();
    publisher.thread.join().unwrap();
    assert!(fs.inner.state.lock().replaying());
    btree::measurement::refuse_earlier_walks(true);
    let landed = fs.replay_off_lock();
    btree::measurement::refuse_earlier_walks(false);
    landed.unwrap();
    let generation = fs.inner.state.lock().durable.generation;
    let admitted = {
        let mut state = fs.inner.state.lock();
        let admission = state.reserve_create(2, false);
        let admitted = admission.is_ok();
        if let Ok(grant) = admission { state.reservations.release(grant.grant); }
        admitted
    };
    fs.create(2, b"next", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    let after = fs.inner.state.lock().durable.generation;
    assert_eq!((admitted, after), (true, generation), "the next mkdir paid for the refused walk's fallback price");
}

/// #3625 review Major 1: the front end's unlink and create are namespace
/// edits a readdir reply spanning batches must see. An unlink of an entry
/// in the first batch and a create at a fresh cookie between the batches
/// would otherwise put both names, which no generation held together, into
/// one reply.
#[test]
fn a_reply_across_batches_holds_no_front_end_unlink_and_create_together() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 362_501);
    assert!(fs.inner.state.lock().files.front.is_some());
    let dir = fs.create(2, b"long", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let name = |i: usize| alloc::format!("{i:04}-{}", "n".repeat(200)).into_bytes();
    let inos: Vec<u64> = (0..400).map(|i| fs.create(dir, &name(i), NewNode::Regular { attrs }).unwrap()).collect();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let editor = fs.clone();
    let mut edited = false;
    let mut got = Vec::new();
    fs.readdir(dir, 0, &mut |entry, _| {
        if !edited {
            // The first batch is collected; the next pass has not run.
            edited = true;
            let parent = editor.getattr(dir).unwrap().attrs;
            editor.remove(dir, &name(0), Remove { directory: false, expected: inos[0], owner: 0, parent }).unwrap();
            editor.create_open(dir, b"tail", NodeKind::Regular, &|_| Ok(attrs), &mut |_| Ok(())).unwrap();
            assert_eq!(editor.inner.state.lock().files.front_live(), 2, "the front end did not take both edits");
        }
        got.push(entry.name);
        Ok(true)
    }).unwrap();
    assert!(edited && got.len() > 1, "the edits did not run during the listing");
    assert!(!(got.contains(&name(0)) && got.iter().any(|n| n == b"tail")),
        "one reply held a front-end unlink's name and a later create's name");
}

/// #3628 review Nit: a front-end rename is a namespace edit too. A rename of
/// a first-batch entry to a fresh name between the batches would otherwise
/// put both the old name and the new one into one reply.
#[test]
fn a_reply_across_batches_holds_no_front_end_rename_source_and_target_together() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 362_503);
    let dir = fs.create(2, b"long", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let name = |i: usize| alloc::format!("{i:04}-{}", "n".repeat(200)).into_bytes();
    for i in 0..400 {
        fs.create(dir, &name(i), NewNode::Regular { attrs }).unwrap();
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let editor = fs.clone();
    let mut edited = false;
    let mut got = Vec::new();
    fs.readdir(dir, 0, &mut |entry, _| {
        if !edited {
            // The first batch is collected; the next pass has not run.
            edited = true;
            editor.rename(dir, &name(0), dir, b"tail", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
            assert_eq!(editor.inner.state.lock().files.front_live(), 1, "the front end did not take the rename");
        }
        got.push(entry.name);
        Ok(true)
    }).unwrap();
    assert!(edited && got.len() > 1, "the rename did not run during the listing");
    assert!(!(got.contains(&name(0)) && got.iter().any(|n| n == b"tail")),
        "one reply held a front-end rename's old name and its new one");
}

/// #3625 review Minor: a warm readdir at a directory's end finds no entry,
/// so it reserves no batch and a refused batch-sized request cannot fail it
/// with ENOMEM. The batch and its names were reserved before the walk.
#[test]
fn a_warm_readdir_at_the_end_reserves_no_batch() {
    let fs = mount(Arc::new(Disk::new(crate::test_image::image())), true, 362_502);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o040755, 0, 0) }).unwrap();
    for name in [b"a", b"b"] {
        fs.create(dir, name, NewNode::Regular { attrs }).unwrap();
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let mut end = None;
    fs.readdir(dir, 0, &mut |_, next| { end = Some(next); Ok(true) }).unwrap();
    let end = end.expect("the directory lists its two entries");
    let batch = super::READDIR_BATCH_START * core::mem::size_of::<(u64, NodeKind, u64, usize)>();
    for size in [batch, super::READDIR_BATCH_START * 16] {
        let (listed, requested) = super::dirty_heap_bound::refuse_allocation(size, 1, || {
            let mut entries = 0;
            let result = fs.readdir(dir, end, &mut |_, _| { entries += 1; Ok(true) });
            (result, entries)
        });
        assert_eq!(listed, (Ok(end), 0), "refusing a {size}-byte request failed a readdir at the end");
        assert!(!requested, "a readdir that found no entry asked for a {size}-byte batch buffer");
    }
}

#[test]
fn front_readdir_at_eof_does_not_allocate_and_sees_a_later_create() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap();
    let fs = mount(disk, true, 362_504);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory {
        attrs: InodeAttrs::new(0o040755, 0, 0),
    }).unwrap();
    fs.create(dir, b"base", NewNode::Regular { attrs }).unwrap();
    fs.create_open(dir, b"front", NodeKind::Regular, &|_| Ok(attrs), &mut |_| Ok(())).unwrap();
    assert_eq!(fs.inner.state.lock().files.front_live(), 1);

    let mut names = Vec::new();
    let eof = fs.readdir(dir, 2, &mut |entry, _| { names.push(entry.name); Ok(true) }).unwrap();
    assert_eq!(names, [b"base".to_vec(), b"front".to_vec()]);
    let overlay_entry = core::mem::size_of::<(&[u8], u64, u64, u32)>();
    let (read, _) = super::dirty_heap_bound::refuse_allocation(overlay_entry, 1, || {
        fs.readdir_names(dir, eof, &mut |_, _| panic!("entry after EOF"))
    });
    assert_eq!(read, Ok(eof));

    fs.create_open(dir, b"later", NodeKind::Regular, &|_| Ok(attrs), &mut |_| Ok(())).unwrap();
    let mut names = Vec::new();
    let next = fs.readdir(dir, eof, &mut |entry, _| { names.push(entry.name); Ok(true) }).unwrap();
    assert_eq!(names, [b"later".to_vec()]);
    assert_eq!(next, eof + 1);
}

/// #3626 review Minor: the front end's create reports an existing name
/// before EROFS, as the tree path does (vfs-host-tests checksum's
/// a_latched_mount_reports_an_existing_name_before_erofs). The committer
/// refuses commits while the mount has not latched yet, so the front end
/// still admits the create and its own order decides. Defect caught: a
/// front step that checks writability first fails open(existing, O_CREAT).
#[test]
fn the_front_end_reports_an_existing_name_before_erofs() {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 362_503);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    fs.create(2, b"kept", NewNode::Regular { attrs }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    {
        let mut state = fs.inner.state.lock();
        state.committer.as_mut().unwrap().fail();
        assert_eq!(state.front_admits(), Some(Ok(())), "the create takes the front end");
        assert_eq!(state.writable(), Err(Errno(EROFS)));
    }
    // `kept` is in the tree, so the tree path would give the same answers:
    // each create must enter the front step and not decline to the tree.
    let front = |name: &'static [u8], check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>| {
        let seen = Rc::new(RefCell::new((0, 0)));
        let observed = seen.clone();
        context::observer(Some(Box::new(move |event| match event {
            Event::Phase { op: "create", phase: "front-check", begin: true } => observed.borrow_mut().0 += 1,
            Event::FrontDeclined => observed.borrow_mut().1 += 1,
            _ => (),
        })));
        let result = fs.create_open(2, name, NodeKind::Regular, check,
            &mut |_| panic!("a read-only mount prepares nothing"));
        context::observer(None);
        let (entered, declined) = *seen.borrow();
        assert_eq!((entered, declined), (1, 0), "{}: the front step decides the result",
            core::str::from_utf8(name).unwrap());
        result
    };
    let existing = front(b"kept", &|_| panic!("an existing name is not checked"));
    assert_eq!(existing, Err(Errno(EEXIST)), "the name before EROFS");
    let absent = front(b"absent", &|_| Ok(attrs));
    assert_eq!(absent, Err(Errno(EROFS)), "an absent name is still refused");
}

/// DEV-316(3): the settle of a directory's front-end unlinks replays them
/// as batches, one tree walk per leaf group of their sorted keys rather than
/// five walks per unlink, and the tree they leave holds no name, entry or
/// index of the directory. DEV-329(2): the files are closed and hold no
/// data, so each unlink deletes its file's items itself; no orphan is left
/// for the next checkpoint to reclaim. DEV-332(3): the directory's rmdir
/// takes the front end and does not settle the list, so a mkdir's tree edit
/// is the settle here.
#[test]
fn a_settle_applies_front_end_unlinks_in_leaf_batches() {
    const FILES: usize = 300;
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 316_003_001);
    assert!(fs.inner.state.lock().files.front.is_some(), "a journalled writable mount has the front end");
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let names: Vec<Vec<u8>> = (0..FILES).map(|i| alloc::format!("f-{i:04}").into_bytes()).collect();
    let inos: Vec<u64> = names.iter().map(|name| fs.create(dir, name, NewNode::Regular { attrs }).unwrap()).collect();
    // Checkpointed, so the unlinks remove stored names.
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(dir).unwrap().attrs;
        fs.remove(dir, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    assert_eq!(fs.inner.state.lock().files.front_live(), FILES, "the front end did not take the unlinks");
    btree::measurement::take_changes();
    btree::measurement::take_publication();
    fs.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    assert_eq!(fs.inner.state.lock().files.front_live(), 0, "the mkdir did not settle the unlinks");
    let walks = btree::measurement::take_changes().len();
    // Stored items each unlink's replay found by point lookup: the name's
    // bucket, its DIR_INDEX item and the victim's inode, read once each
    // (rig check 14; the parent's inode comes from the staged edits).
    let found = btree::measurement::take_publication()[0][0];
    println!("REMOVAL_BATCH unlinks={FILES} settle_walks={walks} point_finds={found}");
    assert!(walks * 8 < FILES, "the settlement took {walks} tree walks for {FILES} unlinks");
    assert!(found <= 3 * FILES as u64 + 16, "the settlement found {found} stored items for {FILES} unlinks");
    let objects = |state: &Fs| -> std::collections::BTreeSet<(u64, u8)> {
        state.inner.state.lock().files.files.items().unwrap().into_iter()
            .map(|(key, _)| (key.object, key.item_type)).collect()
    };
    let held = objects(&fs);
    let left = inos.iter().filter(|&&ino| held.iter().any(|&(object, _)| object == ino)).count();
    let orphans = fs.inner.state.lock().files.orphans_held();
    println!("REMOVAL_DIRECT unlinks={FILES} files_left={left} orphans={orphans}");
    assert_eq!((left, orphans), (0, 0), "the settled unlinks of closed, empty files left (files, orphans)");
    let parent = fs.getattr(2).unwrap().attrs;
    fs.remove(2, b"d", Remove { directory: true, expected: dir, owner: 0, parent }).unwrap();
    assert_eq!(fs.lookup(2, b"d").err(), Some(Errno(ENOENT)));
    let visits = btree::measurement::orphan_visits();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    assert_eq!(btree::measurement::orphan_visits() - visits, 0, "the checkpoint visited an orphan");
    assert!(!objects(&fs).iter().any(|&(object, _)| object == dir), "the directory's items survived its rmdir");
    assert_eq!(fs.inner.state.lock().files.orphans_held(), 0);
}

/// DEV-332(3): an empty directory's rmdir after front-end unlinks of its
/// files takes the front end as well. It leaves the 300 deferred unlinks in
/// the list; the checkpoint applies them and the rmdir together, and before
/// that the journal alone recovers the removal. Defect caught: an rmdir that
/// settles the deferred list under the mount lock (about a third of the
/// rig's walk teardown), or a deferred rmdir the journal loses.
#[test]
fn rmdir_after_front_end_unlinks_defers_the_removal() {
    const FILES: usize = 300;
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 332_003_011);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let names: Vec<Vec<u8>> = (0..FILES).map(|i| alloc::format!("f-{i:04}").into_bytes()).collect();
    let inos: Vec<u64> = names.iter().map(|name| fs.create(dir, name, NewNode::Regular { attrs }).unwrap()).collect();
    let mut opened = None;
    fs.create_open(2, b"k", NodeKind::Regular, &|_| Ok(attrs), &mut |p| { opened = Some(p); Ok(()) }).unwrap();
    let k = opened.unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let root_links = fs.getattr(2).unwrap().nlink;
    for (name, &ino) in names.iter().zip(&inos) {
        let parent = fs.getattr(dir).unwrap().attrs;
        fs.remove(dir, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    let parent = fs.getattr(2).unwrap().attrs;
    fs.remove(2, b"d", Remove { directory: true, expected: dir, owner: 0, parent }).unwrap();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), FILES + 1, "the rmdir applied the deferred unlinks");
        assert!(state.files.files.inode(inos[0]).is_ok(), "the tree lost a file before the checkpoint");
    }
    assert_eq!(fs.lookup(2, b"d").err(), Some(Errno(ENOENT)));
    assert_eq!(fs.getattr(2).unwrap().nlink, root_links - 1, "the root kept the directory's link");
    // An fsync makes the journal's records durable in order; a crash now
    // recovers the removal from them.
    write(&fs, &k, b'K');
    fs.fsync(&k, false).unwrap();
    let crashed = BreenFs::mount_writable(Arc::new(Disk::new(disk.image())), Arc::new(BufferCache::new(YieldWait)),
        332_003_012, 1).unwrap();
    assert_eq!(crashed.lookup(2, b"d").err(), Some(Errno(ENOENT)), "recovery linked the directory again");
    assert_eq!(crashed.getattr(2).unwrap().nlink, root_links - 1, "recovery restored the root's link");
    drop(crashed);
    // The checkpoint applies the list: no item of the directory or its files
    // stays, and no orphan.
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let held: std::collections::BTreeSet<u64> = fs.inner.state.lock().files.files.items().unwrap().into_iter()
        .map(|(key, _)| key.object).collect();
    assert!(!held.contains(&dir), "the directory's items survived the checkpoint");
    assert!(!inos.iter().any(|ino| held.contains(ino)), "a file's items survived the checkpoint");
    assert_eq!(fs.inner.state.lock().files.orphans_held(), 0);
    drop(k);
    drop(fs);
    let fs = mount(disk, true, 332_003_013);
    assert_eq!(fs.lookup(2, b"d").err(), Some(Errno(ENOENT)));
    assert_eq!(fs.getattr(2).unwrap().nlink, root_links - 1);
}

/// DEV-318(2): front-end creates settle in batches of one tree walk per
/// leaf, each file under the inode number the front end gave it, and the
/// next inode number the tree hands out comes after all of them.
#[test]
fn front_end_creates_settle_in_leaf_batches() {
    const FILES: usize = 300;
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 318_002_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let names: Vec<Vec<u8>> = (0..FILES).map(|i| alloc::format!("f-{i:04}").into_bytes()).collect();
    // Each file's create, write and close fold into one deferred create.
    let inos: Vec<u64> = names.iter().map(|name| {
        let mut node = None;
        fs.create_open(dir, name, NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) })
            .unwrap();
        let node = node.unwrap();
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: true }, b"x")
            .unwrap().bytes, 1);
        node.ino
    }).collect();
    assert_eq!(fs.inner.state.lock().files.front_live(), FILES, "the front end did not take the creates");
    btree::measurement::take_changes();
    // A mkdir's tree edit settles the front end first.
    let e = fs.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let walks = btree::measurement::take_changes().len();
    println!("CREATE_BATCH creates={FILES} mkdir_walks={walks}");
    assert_eq!(fs.inner.state.lock().files.front_live(), 0, "the mkdir did not settle the creates");
    assert!(walks * 8 < FILES, "the creates' settlement took {walks} tree walks for {FILES} creates");
    assert!(inos.iter().all(|&ino| ino < e), "the mkdir reused an inode number a batch created");
    let check = |fs: &Fs| {
        let state = fs.inner.state.lock();
        for (name, &ino) in names.iter().zip(&inos) {
            assert_eq!(state.files.files.lookup(dir, name), Ok(ino));
            assert_eq!(state.files.files.inode(ino).map(|i| i.nlink), Ok(1));
        }
    };
    check(&fs);
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    drop(fs);
    let fs = mount(disk, true, 318_002_002);
    check(&fs);
    let f = fs.create(dir, b"after", NewNode::Regular { attrs }).unwrap();
    assert!(f > e, "a create after remount reused inode {f}");
}

/// Rig check 14: front-end creates of empty regular files (`Change::Create`,
/// no write to fold into a `Born`) settle in leaf batches too, each under
/// the inode number the front end gave it. The walk case's tree is such a
/// list; replayed one create per tree walk, its 10,000 creates cost the
/// rig's teardown about 70 ms whenever it had to apply them itself.
#[test]
fn plain_front_end_creates_settle_in_leaf_batches() {
    const FILES: usize = 300;
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 3_662_014_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    let names: Vec<Vec<u8>> = (0..FILES).map(|i| alloc::format!("p-{i:04}").into_bytes()).collect();
    // An open with O_CREAT and no write, as the walk's fixture makes them.
    let inos: Vec<u64> = names.iter().map(|name| {
        let mut node = None;
        fs.create_open(dir, name, NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) })
            .unwrap();
        node.unwrap().ino
    }).collect();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), FILES, "the front end did not take the creates");
        assert!(state.files.front_deferred.iter().all(|change| matches!(change, Change::Create { .. })),
            "the creates were not deferred as plain creates");
    }
    btree::measurement::take_changes();
    // A mkdir's tree edit settles the front end first.
    let e = fs.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let walks = btree::measurement::take_changes().len();
    println!("PLAIN_CREATE_BATCH creates={FILES} mkdir_walks={walks}");
    assert_eq!(fs.inner.state.lock().files.front_live(), 0, "the mkdir did not settle the creates");
    assert!(walks * 8 < FILES, "the creates' settlement took {walks} tree walks for {FILES} creates");
    assert!(inos.iter().all(|&ino| ino < e), "the mkdir reused an inode number a batch created");
    let check = |fs: &Fs| {
        let state = fs.inner.state.lock();
        for (name, &ino) in names.iter().zip(&inos) {
            assert_eq!(state.files.files.lookup(dir, name), Ok(ino));
            let inode = state.files.files.inode(ino).unwrap();
            assert_eq!((inode.nlink, inode.mode, inode.size), (1, 0o100644, 0));
        }
    };
    check(&fs);
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    drop(fs);
    let fs = mount(disk, true, 3_662_014_002);
    check(&fs);
}

/// #3661 review Minor 4, and #3671 review Minor: 64 deferred creates of
/// 255-byte names settle in the foreground while N is frozen, so N+1's replay
/// log takes each one. The foreground hands `Files::batches` at most one
/// replay page (`REPLAY_PAGE_RECORDS`, 15) at a time. `PREFILL` committed
/// long names leave the leaf the creates land in nearly full, so one
/// page's leaf group is full and the foreground itself halves that batch
/// (`btree::measurement::take_halvings` counts this thread's halvings; the
/// publisher's replay runs on its own thread). Then each name lands under
/// the inode number the front end gave it, the log holds the 64 creates in
/// order, the mount is not latched (a later create and checkpoint succeed),
/// and a remount finds each of the 64 names.
#[test]
fn deferred_creates_of_long_names_settle_in_halved_batches_and_log_in_order() {
    const FILES: usize = 64;
    let LongNameSettle { halvings, walks } = settle_long_names(LONG_NAME_PREFILL, FILES);
    println!("LONG_NAME_BATCH prefill={LONG_NAME_PREFILL} creates={FILES} mkdir_walks={walks} halvings={halvings}");
    assert!(halvings > 0, "no foreground page met a full leaf group: re-ground LONG_NAME_PREFILL");
    // Halved batches, not one create at a time after the first refusal.
    assert!(walks * 2 < FILES, "the creates' settlement took {walks} tree walks for {FILES} creates");
}

/// Committed long names in the creates' directory before the test freezes N
/// (`deferred_creates_of_long_names_settle_in_halved_batches_and_log_in_order`).
/// Of 61 prefills probed (0 to 60), 2 made the foreground halve a batch: 6
/// and 21. At 0, the earlier fixture, the foreground halved 0 batches and
/// the halving ran on the publisher's replay (#3671 review).
const LONG_NAME_PREFILL: usize = 6;

struct LongNameSettle {
    /// Batches the foreground settlement halved.
    halvings: u64,
    /// Tree walks the settlement made.
    walks: usize,
}

fn long_name(prefix: &str, i: usize) -> Vec<u8> {
    let mut name = alloc::format!("{prefix}{i:03}-").into_bytes();
    name.resize(255, b'n');
    name
}

/// `prefill` committed names, then `files` front-end creates (each with a
/// one-byte write) while N is frozen, settled by a mkdir on this thread.
fn settle_long_names(prefill: usize, files: usize) -> LongNameSettle {
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk.clone(), true, 3_661_004_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    for i in 0..prefill {
        fs.create(dir, &long_name("p", i), NewNode::Regular { attrs }).unwrap();
    }
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    // Something for N to hold, then N frozen and paused, so N+1 keeps a
    // replay log of each change it settles.
    fs.create(2, b"seed", NewNode::Regular { attrs }).unwrap();
    fs.inner.signal.requested.store(true, Ordering::Release);
    let publisher = start_publisher(&fs);
    let names: Vec<Vec<u8>> = (0..files).map(|i| long_name("c", i)).collect();
    let inos: Vec<u64> = names.iter().map(|name| {
        let mut node = None;
        fs.create_open(dir, name, NodeKind::Regular, &|_| Ok(attrs), &mut |opened| { node = Some(opened); Ok(()) })
            .unwrap();
        let node = node.unwrap();
        assert_eq!(fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: true }, b"x")
            .unwrap().bytes, 1);
        node.ino
    }).collect();
    let logged = {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), files, "the front end did not take the creates");
        state.files.log.as_ref().expect("N+1 keeps a replay log while N is frozen").len()
    };
    btree::measurement::take_changes();
    btree::measurement::take_halvings();
    // A mkdir's tree edit settles the front end first, on this thread.
    let e = fs.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let halvings = btree::measurement::take_halvings();
    let walks = btree::measurement::take_changes().len();
    {
        let state = fs.inner.state.lock();
        assert_eq!(state.files.front_live(), 0, "the mkdir did not settle the creates");
        let log = state.files.log.as_ref().unwrap();
        let born: Vec<(&[u8], u64)> = log.pages.iter().flatten().skip(logged)
            .filter_map(|change| match change {
                Change::Born { name, ino, .. } => Some((&name[..], *ino)),
                _ => None,
            })
            .collect();
        let expected: Vec<(&[u8], u64)> = names.iter().map(|name| &name[..]).zip(inos.iter().copied()).collect();
        assert_eq!(born, expected, "the replay log does not hold the creates in order");
        for (name, &ino) in names.iter().zip(&inos) {
            assert_eq!(state.files.files.lookup(dir, name), Ok(ino));
        }
    }
    publisher.paused.install();
    publisher.thread.join().unwrap();
    let after = fs.create(dir, b"after", NewNode::Regular { attrs }).unwrap();
    assert!(after > e, "a create after the settlement reused inode {after}");
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    drop(fs);
    let fs = mount(disk, true, 3_661_004_002);
    let state = fs.inner.state.lock();
    for (name, &ino) in names.iter().zip(&inos) {
        assert_eq!(state.files.files.lookup(dir, name), Ok(ino));
    }
    LongNameSettle { halvings, walks }
}

/// #3653 review Major: a batch's later removals look up their cookies
/// against the staged list. In a directory over the cookie cache's 512
/// names, that lookup must stream the index and stop at the name, as an
/// unbatched removal does, not copy the whole index per removal.
#[test]
fn a_removal_batch_in_a_large_directory_streams_its_cookie_lookups() {
    const FILES: usize = 600;
    const REMOVED: usize = 64;
    let disk = Arc::new(Disk::new(crate::test_image::image()));
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(disk, true, 3_653_000_001);
    let attrs = InodeAttrs::new(0o100644, 0, 0);
    let dir = fs.create(2, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let names: Vec<Vec<u8>> = (0..FILES).map(|i| alloc::format!("f-{i:04}").into_bytes()).collect();
    let inos: Vec<u64> = names.iter().map(|name| fs.create(dir, name, NewNode::Regular { attrs }).unwrap()).collect();
    assert_eq!(fs.commit_due(u64::MAX), Ok(true));
    for (name, &ino) in names.iter().zip(&inos).take(REMOVED) {
        let parent = fs.getattr(dir).unwrap().attrs;
        fs.remove(dir, name, Remove { directory: false, expected: ino, owner: 0, parent }).unwrap();
    }
    assert_eq!(fs.inner.state.lock().files.front_live(), REMOVED, "the front end did not take the unlinks");
    btree::measurement::take_publication();
    btree::measurement::take_changes();
    // A mkdir's tree edit settles the front end first.
    fs.create(2, b"e", NewNode::Directory { attrs: InodeAttrs::new(0o40755, 0, 0) }).unwrap();
    let copied = btree::measurement::take_publication()[0][0];
    let walks = btree::measurement::take_changes().len();
    println!("REMOVAL_BATCH_LOOKUP files={FILES} removed={REMOVED} copied={copied} walks={walks}");
    let state = fs.inner.state.lock();
    assert_eq!(state.files.front_live(), 0, "the mkdir did not settle the unlinks");
    assert!(walks * 4 < REMOVED, "the unlinks did not settle as a batch ({walks} walks)");
    assert!(copied < FILES as u64, "the batch's cookie lookups copied {copied} index records");
    for name in &names[..REMOVED] {
        assert!(state.files.files.lookup(dir, name).is_err(), "a removed name survived the batch");
    }
    assert!(state.files.files.lookup(dir, &names[REMOVED]).is_ok());
}
