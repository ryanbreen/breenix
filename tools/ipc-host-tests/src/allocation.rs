use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
std::thread_local! { static LEFT: Cell<Option<usize>> = const { Cell::new(None) }; }
struct TestAllocator;
fn allowed() -> bool {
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
fn with_budget<T>(n: usize, call: impl FnOnce() -> T) -> T {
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
    use crate::task::waitqueue::WaitQueueHead;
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
        let result = with_budget(budget, || crate::fifo::open_fifo_readwrite(&entry));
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
    let mut pipe = crate::pipe::PipeBuffer::try_new_zero_refs().unwrap();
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
fn cache_read_finish_oom_leaves_no_snapshot_and_can_retry() {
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
        assert_eq!(result, Err(BlockError::OutOfMemory), "budget {budget}");
        assert!(cache.status(&disk, 0).is_none());
        assert_eq!(cache.resident_bytes(), 0);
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
    assert!(with_budget(0, || crate::ext2::dir::is_directory_empty(
        &data
    )));
}
