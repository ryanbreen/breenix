//! `memory::address_space_core` (E2.8, docs/plans/e2-sleepable-contexts.md
//! §5.1): the address-space object's mapping lock, page-table lock and row
//! count, driven on the host with real threads.
//!
//! - A fault holding its reference and the mapping lock shared across a
//!   munmap and an exec teardown: neither frees a frame until the fault ends.
//! - A fork copy holds the mapping lock exclusive: a parent fault during the
//!   copy does not sleep, installs no entry and refaults until the copy ends.
//! - Two shared-mode faults on one page: the page-table lock's recheck
//!   installs one frame and hands the other back.
//! - A writer parked behind a reader does not hold off a kernel-mode fault,
//!   which may not be able to yield the CPU the writer is queued on; a
//!   user-mode fault still stands aside for it and refaults.
//! - The exclusive try, taken under PROCESS_MANAGER, releases without waking
//!   a parked contender directly.
use crate::memory::address_space_core::{
    install_absent, AddressSpaceCore, Installed, PageInstall, FAULT_LOCK_TRIES,
};
use crate::sync::lock_core::{Class, LockCpu};
use crate::sync::validator::Kind;
use core::panic::Location;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

/// A CPU with no preemption depth or interrupt mask to model: these checks
/// are about the order of the locks, not the depth.
pub struct HostCpu;

impl LockCpu for HostCpu {
    type Mask = ();
    fn depth_ready() -> bool {
        false
    }
    fn raise() {}
    fn lower() {}
    fn lower_masked() {}
    fn mask() {}
    fn restore(_mask: &()) {}
    fn acquired(_class: &Class, _kind: Kind, _site: &'static Location<'static>) {}
    fn released(_class: &Class, _kind: Kind) {}
}

/// The frames a model address space's VMAs and page table hold, and the ones
/// returned to the allocator, in order.
#[derive(Default)]
struct Ledger {
    freed: Mutex<Vec<u64>>,
}

impl Ledger {
    fn free(&self, frame: u64) {
        self.freed.lock().unwrap().push(frame);
    }
    fn freed(&self) -> Vec<u64> {
        self.freed.lock().unwrap().clone()
    }
}

/// The mapping metadata the mapping lock covers: VMA ranges by start.
#[derive(Default)]
struct Vmas(BTreeMap<u64, u64>);

impl Vmas {
    fn covers(&self, address: u64) -> bool {
        self.0.range(..=address).next_back().is_some_and(|(_, &end)| address < end)
    }
}

/// A page table: one leaf frame per page.
struct Table {
    leaves: BTreeMap<u64, u64>,
    ledger: Arc<Ledger>,
}

impl Table {
    fn new(ledger: Arc<Ledger>) -> Self {
        Self { leaves: BTreeMap::new(), ledger }
    }

    fn unmap(&mut self, start: u64, end: u64) {
        let pages: Vec<u64> = self.leaves.range(start..end).map(|(&page, _)| page).collect();
        for page in pages {
            let frame = self.leaves.remove(&page).unwrap();
            self.ledger.free(frame);
        }
    }

    fn teardown(&mut self) {
        let leaves = core::mem::take(&mut self.leaves);
        for frame in leaves.into_values() {
            self.ledger.free(frame);
        }
    }
}

impl PageInstall for Table {
    type Frame = u64;
    fn mapped(&self, address: u64) -> bool {
        self.leaves.contains_key(&(address & !0xfff))
    }
    fn install(&mut self, address: u64, frame: u64) -> Result<(), u64> {
        self.leaves.insert(address & !0xfff, frame);
        Ok(())
    }
}

/// `Option<Table>`: exec's teardown takes the table out.
type Space = AddressSpaceCore<Vmas, Option<Table>, HostCpu>;

fn space(ledger: &Arc<Ledger>, vmas: &[(u64, u64)]) -> Arc<Space> {
    let mut map = Vmas::default();
    for &(start, end) in vmas {
        map.0.insert(start, end);
    }
    Arc::new(Space::new(1, map, Some(Table::new(ledger.clone()))))
}

/// Resolve an anonymous first touch the way the kernel's fault path does:
/// the mapping lock shared without sleeping, the frame prepared outside the
/// page-table lock, and installed under it only if the page is still absent.
/// `between` runs with the mapping lock held, before the install.
fn fault(space: &Space, address: u64, frame: u64, between: impl FnOnce()) -> Fault {
    let Some(mapping) = space.fault_mapping() else {
        return Fault::Refault;
    };
    if !mapping.covers(address) {
        return Fault::Segv;
    }
    between();
    let mut tables = space.tables();
    let Some(table) = tables.as_mut() else {
        return Fault::Segv;
    };
    match install_absent(table, address, frame) {
        Installed::Installed => Fault::Installed,
        Installed::AlreadyMapped(frame) | Installed::Failed(frame) => Fault::Raced(frame),
    }
}

/// `may_have_mapped` never misses an object that was mapped, and tells most
/// others apart: the word of a futex in one of those cannot be this space's.
#[test]
fn a_space_knows_the_objects_it_mapped() {
    let space = space(&Arc::new(Ledger::default()), &[]);
    let others = |space: &Space| (0..64_000u64).filter(|object| space.may_have_mapped(object * 0x40)).count();
    assert_eq!(others(&space), 0);
    for object in [0, 1234, 0xffff_8000_1234_5680] {
        space.note_shared(object);
        assert!(space.may_have_mapped(0) && space.may_have_mapped(object));
    }
    assert!(others(&space) < 64_000 / 16);
}

#[derive(Debug, PartialEq, Eq)]
enum Fault {
    Installed,
    Raced(u64),
    Refault,
    Segv,
}

const PAGE: u64 = 0x1000;
const VMA: (u64, u64) = (0x10_0000, 0x10_0000 + 16 * PAGE);

#[test]
fn a_fault_holding_its_reference_delays_munmap_and_exec_teardown() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    // Two pages already mapped, which the munmap and the teardown release.
    {
        let mut tables = space.tables();
        let table = tables.as_mut().unwrap();
        table.install(VMA.0, 100).unwrap();
        table.install(VMA.0 + PAGE, 101).unwrap();
    }

    let (in_fault, fault_entered) = mpsc::channel();
    let (release_fault, fault_released) = mpsc::channel::<()>();
    let faulting = {
        // The fault's own reference, taken from its thread before it starts.
        let space = space.clone();
        thread::spawn(move || {
            fault(&space, VMA.0 + 2 * PAGE, 200, || {
                in_fault.send(()).unwrap();
                fault_released.recv().unwrap();
            })
        })
    };
    fault_entered.recv().unwrap();

    let munmap_done = Arc::new(AtomicBool::new(false));
    let munmap = {
        let space = space.clone();
        let done = munmap_done.clone();
        thread::spawn(move || {
            let mut mapping = space.write();
            mapping.0.clear();
            // The teardown may have taken the table out first.
            if let Some(table) = space.tables().as_mut() {
                table.unmap(VMA.0, VMA.1);
            }
            done.store(true, Ordering::SeqCst);
        })
    };
    // Exec replaces the thread's address space and drops the row's reference:
    // the last row's teardown takes the table out under the mapping lock.
    let teardown_done = Arc::new(AtomicBool::new(false));
    let teardown = {
        let row = space.clone();
        let done = teardown_done.clone();
        thread::spawn(move || {
            assert!(row.leave_row(), "the exec'ing row was the only row");
            let _mapping = row.write();
            let mut table = row.tables().take().expect("the table is still installed");
            table.teardown();
            done.store(true, Ordering::SeqCst);
        })
    };

    thread::sleep(Duration::from_millis(100));
    assert!(!munmap_done.load(Ordering::SeqCst), "munmap ran while a fault held the mapping lock");
    assert!(!teardown_done.load(Ordering::SeqCst), "the teardown ran while a fault held the mapping lock");
    assert!(ledger.freed().is_empty(), "a frame was freed while a fault held its reference");

    release_fault.send(()).unwrap();
    assert_eq!(faulting.join().unwrap(), Fault::Installed);
    munmap.join().unwrap();
    teardown.join().unwrap();

    let freed: BTreeSet<u64> = ledger.freed().into_iter().collect();
    assert_eq!(freed, BTreeSet::from([100, 101, 200]), "every frame is freed once");
    assert_eq!(ledger.freed().len(), 3);
    assert!(space.tables().is_none());
    assert_eq!(space.rows(), 0);
}

#[test]
fn a_parent_fault_during_the_fork_copy_refaults_without_sleeping_or_installing() {
    let ledger = Arc::new(Ledger::default());
    let parent = space(&ledger, &[VMA]);
    let copy = parent.write();

    let parks_before = parent.mapping_parks();
    let attempts = Arc::new(AtomicUsize::new(0));
    let faulting = {
        let parent = parent.clone();
        let attempts = attempts.clone();
        thread::spawn(move || loop {
            attempts.fetch_add(1, Ordering::SeqCst);
            match fault(&parent, VMA.0, 300, || {}) {
                Fault::Refault => thread::yield_now(),
                other => return other,
            }
        })
    };
    while attempts.load(Ordering::SeqCst) < 3 {
        thread::yield_now();
    }
    assert!(parent.tables().as_ref().unwrap().leaves.is_empty(), "a fault installed an entry during the copy");
    assert_eq!(parent.mapping_parks(), parks_before, "a fault slept on the mapping lock");
    drop(copy);

    assert_eq!(faulting.join().unwrap(), Fault::Installed);
    assert!(attempts.load(Ordering::SeqCst) >= 3);
    assert_eq!(parent.mapping_parks(), parks_before, "a fault slept on the mapping lock");
    assert_eq!(parent.tables().as_ref().unwrap().leaves.get(&VMA.0), Some(&300));
}

#[test]
fn the_fault_try_is_bounded() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    let _writer = space.write();
    assert!(FAULT_LOCK_TRIES > 0);
    assert!(space.fault_mapping().is_none());
    assert_eq!(space.mapping_parks(), 0);
}

/// Hold the mapping lock shared and park a writer behind it; returns the
/// held guard and the writer, which runs once the guard is released.
fn park_a_writer(space: &Arc<Space>) -> (impl Drop + '_, thread::JoinHandle<()>) {
    let reader = space.read();
    let parks_before = space.mapping_parks();
    let writer = {
        let space = space.clone();
        thread::spawn(move || {
            let mut mapping = space.write();
            mapping.0.clear();
        })
    };
    // The writer counts itself waiting before its first park.
    while space.mapping_parks() == parks_before {
        thread::yield_now();
    }
    (reader, writer)
}

/// A kernel-mode fault (a syscall's user copy) runs with preemption held and
/// cannot yield its CPU, where the parked writer may be queued. Only a
/// holder, which runs at a raised depth until it releases, may hold it off.
#[test]
fn a_parked_writer_does_not_hold_off_a_kernel_fault() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    let (reader, writer) = park_a_writer(&space);
    let parks = space.mapping_parks();
    let fault = space.fault_mapping();
    assert!(fault.is_some(), "a kernel-mode fault waited for a parked writer, which may never run");
    assert_eq!(space.mapping_parks(), parks, "the fault parked");
    drop(fault);
    drop(reader);
    writer.join().unwrap();
    assert!(space.fault_mapping().unwrap().0.is_empty(), "the writer ran once the holders released");
}

/// A user-mode fault still stands aside for the waiting writer, without
/// parking: its refault returns to user mode, where the CPU can switch to
/// the writer, and new readers cannot starve it.
#[test]
fn a_user_fault_stands_aside_for_a_parked_writer() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    let (reader, writer) = park_a_writer(&space);
    let parks = space.mapping_parks();
    assert!(space.fault_mapping_or_yield().is_none(), "a user-mode fault went ahead of the waiting writer");
    assert_eq!(space.mapping_parks(), parks, "the fault parked");
    drop(reader);
    writer.join().unwrap();
    assert!(space.fault_mapping_or_yield().is_some());
}

/// The exclusive try is the acquisition for a holder of PROCESS_MANAGER (the
/// last row's `retire_tables`, the in-kernel fork fixtures). A parked
/// contender (a /proc reader on the dying pid, `shmem::invalidate_object`)
/// must not be woken from that release directly: the wake takes the
/// scheduler lock, which comes before PROCESS_MANAGER. It still gets the lock.
#[test]
fn the_exclusive_try_releases_without_a_direct_wake() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    let held = space.try_write().expect("the lock is free");
    let parks_before = space.mapping_parks();
    let reader = {
        let space = space.clone();
        thread::spawn(move || space.read().0.len())
    };
    while space.mapping_parks() == parks_before {
        thread::yield_now();
    }
    let direct = space.mapping_direct_wakes();
    let deferred = space.mapping_deferred_wakes();
    drop(held);
    assert_eq!(
        space.mapping_direct_wakes(),
        direct,
        "the release under PROCESS_MANAGER woke a contender directly, through the scheduler lock"
    );
    assert_eq!(space.mapping_deferred_wakes(), deferred + 1, "the parked reader was woken deferred");
    assert_eq!(reader.join().unwrap(), 1, "the parked reader got the lock");
}

#[test]
fn two_shared_faults_on_one_page_install_one_frame() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    let (first_in, first_entered) = mpsc::channel();
    let (go, first_go) = mpsc::channel::<()>();
    let first = {
        let space = space.clone();
        thread::spawn(move || {
            fault(&space, VMA.0 + 3 * PAGE, 400, || {
                first_in.send(()).unwrap();
                first_go.recv().unwrap();
            })
        })
    };
    first_entered.recv().unwrap();
    // The second fault takes the mapping lock shared while the first holds it,
    // and installs first.
    assert_eq!(fault(&space, VMA.0 + 3 * PAGE + 8, 401, || {}), Fault::Installed);
    go.send(()).unwrap();
    assert_eq!(first.join().unwrap(), Fault::Raced(400), "the losing fault gets its frame back");
    let tables = space.tables();
    let leaves = &tables.as_ref().unwrap().leaves;
    assert_eq!(leaves.len(), 1);
    assert_eq!(leaves.get(&(VMA.0 + 3 * PAGE)), Some(&401));
}

#[test]
fn a_clone_vm_row_keeps_the_space_until_the_last_row_leaves() {
    let ledger = Arc::new(Ledger::default());
    let space = space(&ledger, &[VMA]);
    assert!(!space.ever_shared(), "a new space has one row");
    space.add_row();
    assert_eq!(space.rows(), 2);
    assert!(!space.leave_row(), "a sibling row still runs on the space");
    assert!(space.ever_shared(), "a row that left still counts: its CPU may hold the root");
    assert!(space.leave_row(), "the last row retires the space");
    assert!(space.ever_shared(), "sharing is not forgotten when the rows leave");
}
