use crate::fs::attrs::{Kgid, Kuid};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
std::thread_local! { static LEFT: Cell<Option<usize>> = const { Cell::new(None) }; }
std::thread_local! {
    static FD_COPY_SOURCE: Cell<Option<(
        *const spin::Mutex<crate::fifo::FifoEntry>,
        *const std::sync::Weak<crate::fd::OpenFileDescription>,
    )>> = const { Cell::new(None) };
    static FD_COPY_EARLY_REFERENCE: Cell<bool> = const { Cell::new(false) };
}
struct TestAllocator;
fn allowed() -> bool {
    let _ = FD_COPY_SOURCE.try_with(|source| {
        if let Some((fifo, description)) = source.get() {
            // SAFETY: the sweep keeps both values live until it clears this
            // thread's pointers, including on unwind.
            let (fifo, description) = unsafe { (&*fifo, &*description) };
            let state = fifo.lock();
            if (state.readers, state.writers) != (1, 1) || description.strong_count() != 1 {
                FD_COPY_EARLY_REFERENCE.set(true);
            }
        }
    });
    LEFT.try_with(|left| match left.get() {
        None => true,
        Some(0) => false,
        Some(n) => {
            left.set(Some(n - 1));
            true
        }
    })
    .unwrap_or(true)
}
unsafe impl GlobalAlloc for TestAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if allowed() {
            System.alloc(layout)
        } else {
            core::ptr::null_mut()
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if allowed() {
            System.realloc(ptr, layout, size)
        } else {
            core::ptr::null_mut()
        }
    }
}
#[global_allocator]
static ALLOCATOR: TestAllocator = TestAllocator;
pub(super) fn with_budget<T>(n: usize, call: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            LEFT.set(None)
        }
    }
    LEFT.set(Some(n));
    let reset = Reset;
    let result = call();
    drop(reset);
    result
}

mod flock_registry {
    use super::{with_budget, LEFT};
    use crate::syscall::errno;
    use crate::task::waitqueue::WaitQueue;
    use spin::Mutex;
    use std::marker::PhantomData;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Weak};

    struct IrqSafeMutex<T>(Mutex<T>);

    impl<T> IrqSafeMutex<T> {
        const fn new(value: T) -> Self {
            Self(Mutex::new(value))
        }

        fn lock(&self) -> spin::MutexGuard<'_, T> {
            self.0.try_lock().unwrap_or_else(|| {
                // Permit panic reporting after the injected allocation failure.
                LEFT.set(None);
                panic!("flock registry lock reentered after allocation failure");
            })
        }
    }

    #[derive(PartialEq, Eq)]
    struct FileKey(u64);

    struct OpenFileDescription;
    struct LockTable<T>(PhantomData<T>);

    impl<T> LockTable<T> {
        fn new() -> Self {
            Self(PhantomData)
        }
    }

    // The waiter fields belong to the production methods outside this fixture.
    #[allow(dead_code)]
    mod production {
        use super::*;
        include!(concat!(env!("OUT_DIR"), "/flock_registry.rs"));

        #[test]
        fn flock_registry_arc_oom_returns_enolck_and_allows_retry() {
            let result = with_budget(1, || FileLocks::for_key(Some(FileKey(1))));
            assert_eq!(result.err(), Some(errno::ENOLCK));
            assert!(FILES.lock().is_empty());

            let first = FileLocks::for_key(Some(FileKey(1))).unwrap();
            let second = FileLocks::for_key(Some(FileKey(1))).unwrap();
            assert!(Arc::ptr_eq(&first, &second));
            drop((first, second));
            assert!(FILES.lock().is_empty());
        }
    }
}

#[test]
fn fifo_open_oom_returns_enomem_without_endpoint_or_buffer_leaks() {
    for budget in 0..3 {
        let entry = alloc::sync::Arc::new(spin::Mutex::new(crate::fifo::FifoEntry::new()));
        let result = with_budget(budget, || crate::fifo::open_fifo_readwrite(&entry, crate::pipe::PipeUser::KERNEL));
        assert!(matches!(result, crate::fifo::FifoOpenResult::Error(12)));
        let entry = entry.lock();
        assert_eq!((entry.readers, entry.writers), (0, 0));
        assert!(entry.buffer.is_none());
    }
}
#[test]
fn fifo_runtime_table_oom_returns_enomem_and_releases_inode_pin() {
    for budget in 0..2 {
        let registry = crate::fifo::FifoRegistry::new();
        let handle = crate::handle(11, 1);
        let pin = alloc::sync::Arc::downgrade(&handle);
        let result = with_budget(budget, || registry.get_or_create(handle));
        assert!(matches!(result, Err(12)));
        assert!(pin.upgrade().is_none());
    }
}
#[test]
fn read_waiter_oom_returns_enomem_without_publishing_a_waiter() {
    let mut pipe = crate::pipe::PipeBuffer::try_new_zero_refs(crate::pipe::PipeUser::KERNEL).unwrap();
    assert_eq!(with_budget(0, || pipe.try_add_read_waiter(20)), Err(12));
    assert_eq!(pipe.try_add_read_waiter(20), Ok(()));
}

#[test]
fn ext2_fifo_oom_precedes_disk_changes() {
    // Every allocation a creation makes comes before its first disk write:
    // whichever one fails, the creation reports it and the disk is as it was.
    let mut budget = 0;
    loop {
        let (mut fs, bytes) = crate::fifo_disk::fixture();
        let before = bytes.lock().unwrap().clone();
        match with_budget(budget, || fs.create_node(2, "fifo", 0o010600, 0, 0, 0)) {
            Ok(_) => break,
            Err(error) => assert!(error.starts_with("No memory"), "budget {budget}: {error}"),
        }
        assert!(*bytes.lock().unwrap() == before, "budget {budget} changed the disk");
        budget += 1;
        assert!(budget < 64, "creation never succeeded");
    }
    assert!(budget > 2, "creation made only {budget} allocations");
}

#[test]
fn cache_read_without_memory_for_a_copy_gives_the_bytes_and_keeps_none() {
    use crate::block::{cache::BufferCache, cache::Wait, BlockDevice, BlockError};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NoWait;
    impl Wait for NoWait {
        fn generation(&self) -> u64 { 0 }
        fn wait(&self, _: u64) { panic!("a single reader must not wait"); }
        fn wake_all(&self) {}
    }

    struct Disk(AtomicUsize);
    impl BlockDevice for Disk {
        fn read_block(&self, _: u64, out: &mut [u8]) -> Result<(), BlockError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            out.fill(42);
            Ok(())
        }
        fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
            panic!("a cache refill must not write");
        }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { 1 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) { LEFT.set(self.0); }
    }

    for budget in 0..2 {
        let cache = BufferCache::new(NoWait);
        let disk = Disk(AtomicUsize::new(0));
        let mut bytes = [0; 512];
        // Start the limit only after admission, device I/O and verification.
        let reset = Cell::new(None);
        let result = cache.read_verified(&disk, 0, &mut bytes, |bytes| {
            assert_eq!(bytes, &[42; 512]);
            reset.set(Some(Reset(LEFT.replace(Some(budget)))));
            true
        });
        drop(reset);
        // The device gave the bytes, and a copy of them is optional.
        assert_eq!(result, Ok(()), "budget {budget}");
        assert_eq!(bytes, [42; 512]);
        assert!(cache.status(&disk, 0).is_none());
        assert_eq!(cache.resident_bytes(), 0);
        bytes.fill(0);
        assert!(cache.read(&disk, 0, &mut bytes).is_ok());
        assert_eq!(bytes, [42; 512]);
        assert_eq!(disk.0.load(Ordering::Relaxed), 2);
        assert_eq!(&**cache.pin(&disk, 0).unwrap(), &bytes);
    }
}
#[test]
fn inode_index_oom_preserves_existing_identity() {
    let mut index = crate::inode_index::InodeIndex::new();
    assert_eq!(
        with_budget(0, || index.insert(11, 20)),
        Err("No memory for ext2 inode index")
    );
    assert!(index.get(&11).is_none());
    index.insert(11, 20).unwrap();
    assert_eq!(index.get(&11), Some(&20));
}
#[test]
fn namespace_image_oom_is_reported_without_a_partial_copy() {
    assert_eq!(
        with_budget(0, || crate::namespace_alloc::copy_image(b"directory")),
        Err("No memory for namespace image")
    );
}
#[test]
fn namespace_record_mutation_does_not_allocate_names() {
    let (mut fs, _) = crate::fifo_disk::fixture();
    let ino = fs.create_node(2, "fifo", 0o010600, 0, 0, 0).unwrap();
    let mut data = fs.read_directory(&fs.read_inode(2).unwrap()).unwrap();
    assert_eq!(
        with_budget(0, || crate::ext2::dir::remove_entry(
            &mut data, "fifo", 4096
        )),
        Ok(ino)
    );
    assert_eq!(with_budget(0, || crate::ext2::dir::is_directory_empty(&data)), Ok(true));
}

#[test]
fn fd_snapshot_allocation_sweep() {
    const CHILD: &str = "BREENIX_FD_SNAPSHOT_SWEEP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "allocation::fd_snapshot_allocation_sweep",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "snapshot sweep exited with {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    use crate::fd::{FdKind, FdTable};
    use crate::fifo::{open_fifo_readwrite, FifoEntry, FifoOpenResult};
    use std::sync::Arc;

    // The pre-conversion method returns () or aborts on allocation failure.
    // Accept its successful return shape so this check runs against both trees.
    trait CopyResult {
        fn result(self) -> Result<(), i32>;
    }
    impl CopyResult for () {
        fn result(self) -> Result<(), i32> {
            Ok(())
        }
    }
    impl CopyResult for Result<(), i32> {
        fn result(self) -> Result<(), i32> {
            self
        }
    }

    // Exercise both initial slots and a table that grew to a higher fd.
    for high_fd in [false, true] {
        let fifo = Arc::new(spin::Mutex::new(FifoEntry::new()));
        let FifoOpenResult::Ready(pipe) = open_fifo_readwrite(&fifo, crate::pipe::PipeUser::KERNEL) else {
            panic!("could not open FIFO");
        };
        let mut original = FdTable::empty();
        let path = "/tmp/snapshot-fifo";
        let first = original
            .alloc(FdKind::FifoReadWrite(path.into(), pipe, fifo.clone()))
            .unwrap();
        if high_fd {
            original.set_limit(1024);
        }
        let dir = original
            .alloc_at_least(
                if high_fd { 300 } else { 1 },
                FdKind::ProcfsDirectory {
                    path: "/proc/trace".into(),
                    inode: 100,
                    owner: (Kuid::stored(1), Kgid::stored(2)),
                },
            )
            .unwrap();
        let description = original.get(first).unwrap().description_ref();
        let counts = || {
            let state = fifo.lock();
            (state.readers, state.writers)
        };

        let mut failures = 0;
        loop {
            assert!(failures < 16, "snapshot never completed");
            let mut copy = original.share();
            struct StopObserving;
            impl Drop for StopObserving {
                fn drop(&mut self) {
                    FD_COPY_SOURCE.set(None);
                }
            }
            FD_COPY_SOURCE.set(Some((Arc::as_ptr(&fifo), &description)));
            let observation = StopObserving;
            let answer = with_budget(failures, || copy.unshare()).result();
            drop(observation);
            assert!(
                !FD_COPY_EARLY_REFERENCE.replace(false),
                "allocation followed reference acquisition"
            );
            assert_eq!(original.open_fd_count(), 2);
            assert!(original.get(first).unwrap().refers_to(&description));
            match answer {
                Err(12) => {
                    assert!(copy.is_same_table(&original));
                    assert_eq!(counts(), (1, 1));
                    assert_eq!(description.strong_count(), 1);
                    failures += 1;
                }
                Ok(()) => {
                    assert!(!copy.is_same_table(&original));
                    assert_eq!(copy.open_fd_count(), 2);
                    let first = copy.get(first).unwrap();
                    assert!(first.refers_to(&description));
                    assert!(matches!(&first.kind, FdKind::FifoReadWrite(name, ..) if name == path));
                    assert!(matches!(
                        &copy.get(dir).unwrap().kind,
                        FdKind::ProcfsDirectory { path, inode: 100, owner }
                            if *owner == (Kuid::stored(1), Kgid::stored(2)) && path == "/proc/trace"
                    ));
                    assert_eq!(counts(), (2, 2));
                    drop(copy);
                    assert_eq!(counts(), (1, 1));
                    assert_eq!(description.strong_count(), 1);
                    break;
                }
                Err(error) => panic!("unexpected snapshot error {error}"),
            }
        }
        assert!(
            failures >= 4,
            "expected table, handle and both path allocations"
        );
        eprintln!("exercised {failures} allocation failures (grown table: {high_fd})");
        drop(original);
        assert_eq!(counts(), (0, 0));
    }
}


#[test]
fn pipe_creation_reserves_both_ends_before_returning_them() {
    let create = || crate::pipe::create_pipe(crate::pipe::PipeUser::KERNEL);
    // A user's first pipe also makes the row that their pipes are counted in.
    let _first = create().unwrap();
    for budget in 0..4 {
        assert!(matches!(with_budget(budget, create), Err(12)));
    }
    let (read, write) = with_budget(4, create).unwrap();
    assert!(std::sync::Arc::ptr_eq(&read, &write));
}

/// A vfork child, or a fork child made with CLONE_FILES, has limits of its own
/// and its creator's table: each is held to its own RLIMIT_NOFILE.
#[test]
fn a_shared_table_holds_each_process_to_its_own_limit() {
    use crate::fd::{FdKind, FdTable};
    let mut parent = FdTable::new();
    parent.set_limit(64);
    let mut child = parent.share();
    child.set_limit(3);
    assert_eq!(child.alloc(FdKind::StdIo(0)).err(), Some(24));
    assert_eq!(parent.alloc(FdKind::StdIo(0)), Ok(3));
    assert_eq!(child.alloc(FdKind::StdIo(0)).err(), Some(24));
    assert_eq!(child.dup2(0, 5, 0).err(), Some(9));
    assert!(parent.dup2(0, 5, 0).is_ok());
    // Its own table, at its exec, keeps its limit.
    child.unshare().unwrap();
    assert_eq!(child.alloc(FdKind::StdIo(0)).err(), Some(24));
    drop(child);
    assert_eq!(parent.alloc(FdKind::StdIo(0)), Ok(4));
}

/// An exit cannot be refused, so a thread lets go of its descriptors with no
/// memory: a table of its own gives up its entries, and one shared with
/// CLONE_FILES is changed for the closed table.
#[test]
fn an_exit_takes_its_descriptors_with_no_memory() {
    use crate::fd::{FdKind, FdTable};
    let _ = FdTable::closed();
    let mut table = FdTable::new();
    table.set_limit(1024);
    table.alloc_at_least(300, FdKind::StdIo(1)).unwrap();
    let taken = with_budget(0, || table.take_all());
    assert_eq!(taken.map(|(fd, _)| fd).collect::<Vec<_>>(), [0, 1, 2, 300]);
    for mut table in [table, with_budget(0, FdTable::closed)] {
        // A sibling's setrlimit(2) reaches the row until it is reaped.
        table.set_limit(1024);
        assert_eq!(table.open_fd_count(), 0);
        assert!(table.alloc(FdKind::StdIo(0)).is_err());
    }
}

/// #3371 second review, Majors 2 and 4, DEV-101(5): once exec's kill has
/// marked a thread of the process, that thread cannot add to the
/// descriptor table. Exec's unshare room, checked at the kill, then still
/// covers the table at the commit, whose top-up needs no memory. The
/// interleaving is fixed: a sharer outside the process keeps the table
/// shared, and a thread of the process holds a slot for an open it
/// entered before the kill. Exec prepares its room and checks it at the
/// kill, and the kill marks that thread. The thread then tries to finish
/// its open with a path-owning descriptor, to take a slot past the
/// table's end, and to dup2 past it. Exec tops up its room with no memory
/// to give.
#[test]
fn a_marked_thread_cannot_grow_the_table_past_execs_room() {
    use crate::fd::{ExecFdRoom, FdKind, FdTable, FileDescriptor};
    use crate::syscall_errno::EINTR;
    use crate::task::thread::set_exec_victim;
    struct Unmark;
    impl Drop for Unmark {
        fn drop(&mut self) {
            set_exec_victim(false);
        }
    }
    let directory = |path: &str| FdKind::ProcfsDirectory {
        path: path.into(), inode: 0, owner: (Kuid::stored(1), Kgid::stored(1)),
    };

    let mut exec = FdTable::new();
    exec.set_limit(1024);
    let outside = exec.share();
    let mut peer = exec.share();
    let held = peer.try_reserve_slot().expect("the open's slot, held before the kill");
    let mut room = ExecFdRoom::try_prepare(&exec).expect("exec's room, before the kill");
    room.cover(&exec).expect("exec's room, checked at the kill");

    // The kill marks the peer; its caller does not see what it does next.
    let mut failures = Vec::new();
    set_exec_victim(true);
    let unmark = Unmark;
    if peer.install_held(held, FileDescriptor::new(directory("/proc/1/fd"))).is_ok() {
        failures.push("a marked thread installed a path-owning descriptor into its held slot".to_string());
    }
    match peer.alloc_at_least(600, directory("/proc/2")) {
        Err(EINTR) => {}
        Ok(fd) => failures.push(format!("a marked thread took slot {fd}, past the table's end")),
        Err(error) => failures.push(format!("a marked thread's open gave {error}, not EINTR")),
    }
    match peer.dup2(0, 700, 0) {
        Err(EINTR) => {}
        Ok((fd, _)) => failures.push(format!("a marked thread's dup2 grew the table to slot {fd}")),
        Err(error) => failures.push(format!("a marked thread's dup2 gave {error}, not EINTR")),
    }
    drop(unmark);

    // Exec's commit: the top-up, then the unshare, with no memory.
    match with_budget(0, || room.cover(&exec)) {
        Ok(()) => {
            with_budget(0, || exec.unshare_into(room));
            assert!(!exec.is_same_table(&outside));
            if exec.open_fd_count() != 3 {
                failures.push(format!("exec's private table has {} descriptors, not 3", exec.open_fd_count()));
            }
        }
        Err(error) => failures.push(format!("exec's top-up past the kill asked for memory and was refused ({error})")),
    }
    // The refused install gave its slot back: it is the lowest free one.
    match peer.try_reserve_slot() {
        Ok(fd) if fd == held => {}
        other => failures.push(format!("the lowest free slot is {other:?}, not the refused install's {held}")),
    }
    assert!(failures.is_empty(), "past exec's kill:\n{}", failures.join("\n"));
}

/// DEV-138: the table init starts with (`FdTable::try_for_new_program`
/// with no parent table) holds descriptors 0, 1 and 2 on the console, the
/// same entries `FdTable::new` makes, and no other. Short of memory at any
/// of its allocations, it refuses with ENOMEM instead of stopping the
/// kernel.
#[test]
fn a_table_with_no_parent_starts_with_the_console_descriptors() {
    use crate::fd::{FdKind, FdTable};
    use crate::syscall_errno::ENOMEM;
    let mut refusals = 0;
    let table = loop {
        match with_budget(refusals, || FdTable::try_for_new_program(None)) {
            Ok(table) => break table,
            Err(error) => {
                assert_eq!(error, ENOMEM, "refusal {refusals} gave {error}, not ENOMEM");
                refusals += 1;
                assert!(refusals < 32, "the constructor never completed");
            }
        }
    };
    // Three open file descriptions and the shared table, at least.
    assert!(refusals >= 4, "only {refusals} allocations were refused before the table was built");
    let boot = FdTable::new();
    assert_eq!(table.open_fd_count(), 3, "the table holds {} descriptors, not 3", table.open_fd_count());
    for fd in 0..3 {
        let (made, expected) = (table.get(fd).expect("a console descriptor"), boot.get(fd).unwrap());
        assert!(matches!(made.kind, FdKind::StdIo(n) if n == fd), "fd {fd} is {:?}, not StdIo({fd})", made.kind);
        assert_eq!(
            (made.flags, made.status_flags(), made.readable(), made.writable()),
            (expected.flags, expected.status_flags(), expected.readable(), expected.writable()),
            "fd {fd}'s flags or access differ from FdTable::new's"
        );
    }
    assert!(table.get(3).is_none(), "the table holds a descriptor past stderr");
}

/// #3420 review, Critical: a spawned child's table (`FdTable::try_for_new_program`
/// given the parent's table) holds only the parent's descriptors 0, 1 and 2
/// that neither `FD_CLOEXEC` nor `FD_CLOFORK` closes, on the parent's own open
/// file descriptions, and not a console descriptor of its own. A parent
/// whose fd 0 is a FIFO, fd 1 close-on-exec, fd 2 close-on-fork and fd 3 open
/// gives a child with only that FIFO, at fd 0, counted as one more reader and
/// writer. Short of memory, the copy refuses with ENOMEM and adds no count.
#[test]
fn a_spawned_table_holds_only_the_parents_kept_stdio() {
    use crate::fd::{FdKind, FdTable};
    use crate::fd_flags::{FD_CLOEXEC, FD_CLOFORK};
    use crate::fifo::{open_fifo_readwrite, FifoEntry, FifoOpenResult};
    use crate::syscall_errno::ENOMEM;
    use std::sync::Arc;

    let fifo = Arc::new(spin::Mutex::new(FifoEntry::new()));
    let FifoOpenResult::Ready(pipe) = open_fifo_readwrite(&fifo, crate::pipe::PipeUser::KERNEL) else {
        panic!("could not open FIFO");
    };
    let mut parent = FdTable::empty();
    let fds = [
        parent.alloc(FdKind::FifoReadWrite("/tmp/spawn-stdio".into(), pipe, fifo.clone())).unwrap(),
        parent.alloc(FdKind::StdIo(1)).unwrap(),
        parent.alloc(FdKind::StdIo(2)).unwrap(),
        parent.alloc(FdKind::StdIo(1)).unwrap(),
    ];
    assert_eq!(fds, [0, 1, 2, 3]);
    parent.get_mut(1).unwrap().flags = FD_CLOEXEC;
    parent.get_mut(2).unwrap().flags = FD_CLOFORK;
    let counts = || {
        let state = fifo.lock();
        (state.readers, state.writers)
    };
    let before = counts();

    let mut refusals = 0;
    let child = loop {
        match with_budget(refusals, || FdTable::try_for_new_program(Some(&parent))) {
            Ok(table) => break table,
            Err(error) => {
                assert_eq!(error, ENOMEM, "refusal {refusals} gave {error}, not ENOMEM");
                assert_eq!(counts(), before, "refusal {refusals} left a FIFO count behind");
                refusals += 1;
                assert!(refusals < 32, "the copy never completed");
            }
        }
    };
    assert!(refusals >= 1, "the copy made no allocation that could be refused");
    assert_eq!(child.open_fd_count(), 1, "the child holds {} descriptors, not 1", child.open_fd_count());
    let inherited = child.get(0).expect("the parent's fd 0");
    assert!(
        inherited.refers_to(&parent.get(0).unwrap().description_ref()),
        "the child's fd 0 is {:?}, not the parent's open file description",
        inherited.kind
    );
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "the child's FIFO entry is not counted");
    for fd in 1..4 {
        assert!(child.get(fd).is_none(), "the child holds fd {fd}: {:?}", child.get(fd).map(|e| &e.kind));
    }
    drop(child);
    assert_eq!(counts(), before, "dropping the child's table left a FIFO count behind");
}
