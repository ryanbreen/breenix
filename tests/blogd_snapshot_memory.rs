//! blogd's kernel log snapshot is read into the same resident pages however full
//! the ring is (DEV-144(2)(b), A4).
//!
//! blogd reads `/proc/kmsg-sequence` four times a second: a header and two hex
//! digits for each byte the kernel's 32 KiB log ring holds. Read into a new
//! String and decoded into a new Vec on each pass, its allocations grew with the
//! ring, so its resident pages climbed as the ring filled (34 to 42 and 50 user
//! pages across gui-apps), and a reading taken in the middle of a pass also
//! counted the pass's 64 KiB of text. A daemon that lives through both of a
//! suite's readings counts its growth as the suite's memory (DEV-141(3)).
//!
//! The ring is bounded, so its buffer is made resident once, at start, and each
//! pass reads into it. This drives the production `KmsgSnapshot` under an
//! allocator that gives each block above 32 KiB its own anonymous mapping, as
//! Breenix's libc does (its largest size class is 32 KiB), so a page of one is
//! resident only once written. The host kernel reports residency (`mincore`).

use libbreenix::service_logs::{KmsgSnapshot, KMSG_RING_BYTES};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

/// Blocks larger than this are their own mapping (Breenix libc's largest class).
const LARGEST_CLASS: usize = 32 << 10;
const SLOTS: usize = 32;
const PAGE: usize = 4096;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn mincore(addr: *mut u8, len: usize, vec: *mut u8) -> i32;
    fn getpagesize() -> i32;
}
const PROT_READ_WRITE: i32 = 1 | 2;
const MAP_PRIVATE: i32 = 2;
#[cfg(target_os = "macos")]
const MAP_ANON: i32 = 0x1000;
#[cfg(target_os = "linux")]
const MAP_ANON: i32 = 0x20;

/// The mapped blocks alive now: their addresses and lengths.
static LIVE: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static LENS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];

/// What this thread allocated while watched: mapped blocks, and the largest block.
#[derive(Clone, Copy, Default)]
struct Watch {
    mapped: usize,
    largest: usize,
}
thread_local! {
    static WATCH: Cell<Option<Watch>> = const { Cell::new(None) };
}

fn mapped(layout: Layout) -> bool {
    layout.size() > LARGEST_CLASS && layout.align() <= PAGE
}

struct Lazy;

unsafe impl GlobalAlloc for Lazy {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = WATCH.try_with(|watch| {
            if let Some(mut w) = watch.get() {
                w.largest = w.largest.max(layout.size());
                w.mapped += usize::from(mapped(layout));
                watch.set(Some(w));
            }
        });
        if !mapped(layout) {
            return unsafe { System.alloc(layout) };
        }
        let ptr = unsafe { mmap(null_mut(), layout.size(), PROT_READ_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0) };
        if ptr as isize == -1 {
            return null_mut();
        }
        let slot = LIVE.iter().position(|s| s.compare_exchange(0, ptr as usize, SeqCst, SeqCst).is_ok());
        LENS[slot.expect("more mapped blocks than the fixture tracks")].store(layout.size(), SeqCst);
        ptr
    }

    /// A fresh mapping is already zero, so a zeroed block of one is not written. Breenix's
    /// calloc writes only its 16-byte header there, so the block's other pages are not
    /// resident yet; this one writes no header, so none is.
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if mapped(layout) {
            unsafe { self.alloc(layout) }
        } else {
            let _ = WATCH.try_with(|watch| {
                if let Some(mut w) = watch.get() {
                    w.largest = w.largest.max(layout.size());
                    watch.set(Some(w));
                }
            });
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if !mapped(layout) {
            return unsafe { System.dealloc(ptr, layout) };
        }
        if let Some(slot) = LIVE.iter().position(|s| s.load(SeqCst) == ptr as usize) {
            LENS[slot].store(0, SeqCst);
            LIVE[slot].store(0, SeqCst);
        }
        unsafe { munmap(ptr, layout.size()) };
    }
}

#[global_allocator]
static ALLOCATOR: Lazy = Lazy;

/// The checks share the mapped-block table.
static SERIAL: Mutex<()> = Mutex::new(());

fn live_blocks() -> Vec<(usize, usize)> {
    (0..SLOTS)
        .map(|i| (LIVE[i].load(SeqCst), LENS[i].load(SeqCst)))
        .filter(|&(addr, len)| addr != 0 && len != 0)
        .collect()
}

/// Resident host pages of the block at `addr`, and its host pages (16 KiB on Apple
/// silicon, whose kernel reports one entry for each).
fn residency(addr: usize, len: usize) -> (usize, usize) {
    let pages = len.div_ceil(unsafe { getpagesize() } as usize);
    let mut vec = vec![0u8; pages];
    assert_eq!(unsafe { mincore(addr as *mut u8, len, vec.as_mut_ptr()) }, 0, "mincore");
    (vec.iter().filter(|&&page| page & 1 != 0).count(), pages)
}

/// What `f` allocated on this thread.
fn watched<T>(f: impl FnOnce() -> T) -> (T, Watch) {
    WATCH.with(|watch| watch.set(Some(Watch::default())));
    let result = f();
    let seen = WATCH.with(|watch| watch.take()).unwrap();
    (result, seen)
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("blogd-snapshot-{}-{name}", std::process::id())))
    }

    /// A snapshot as the kernel writes it, of `bytes` ending at `start + bytes.len()`.
    fn write(&self, start: u64, bytes: &[u8]) {
        let mut text = format!("BREENIX-KMSG 1 start={} end={}\n", start, start + bytes.len() as u64);
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        text.push('\n');
        std::fs::write(&self.0, text).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn ring_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

#[test]
fn the_snapshot_buffer_is_resident_from_start() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let before = live_blocks();
    let snapshot = KmsgSnapshot::new();
    let made: Vec<_> = live_blocks().into_iter().filter(|block| !before.contains(block)).collect();
    let full = made.iter().find(|&&(_, len)| len >= 2 * KMSG_RING_BYTES);
    let &(addr, len) = full.unwrap_or_else(|| {
        panic!("starting allocated no buffer for a full ring's snapshot ({} mapped blocks: {made:?})", made.len())
    });
    let (resident, pages) = residency(addr, len);
    assert_eq!(resident, pages, "{resident} of the snapshot buffer's {pages} pages are resident at start");
    drop(snapshot);
}

#[test]
fn a_filling_ring_is_read_into_the_same_pages() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::new("filling");
    let mut snapshot = KmsgSnapshot::new();
    let blocks = live_blocks();
    // The ring as it fills from boot, then full and wrapped far past its start.
    for (n, (start, len)) in [(0, 16), (0, 4096), (0, 16384), (0, KMSG_RING_BYTES), (1 << 40, KMSG_RING_BYTES)]
        .into_iter()
        .enumerate()
    {
        let bytes = ring_bytes(len, n as u8);
        fixture.write(start, &bytes);
        let mut applied = false;
        let (result, seen) = watched(|| {
            snapshot.read(&fixture.0, |s, e, data| {
                assert_eq!((s, e), (start, start + len as u64), "the offsets of a {len}-byte snapshot");
                assert!(data == bytes, "a {len}-byte snapshot decoded to different bytes");
                assert_eq!(live_blocks(), blocks, "a {len}-byte snapshot is held in new mapped blocks while applied");
                applied = true;
                Ok(())
            })
        });
        result.unwrap();
        assert!(applied, "a {len}-byte snapshot was not applied");
        assert_eq!(seen.mapped, 0, "reading a {len}-byte snapshot mapped {} new blocks", seen.mapped);
        assert!(seen.largest < PAGE, "reading a {len}-byte snapshot allocated a {}-byte block", seen.largest);
        assert_eq!(live_blocks(), blocks, "reading a {len}-byte snapshot left new mapped blocks");
    }
}

#[test]
fn a_malformed_or_oversized_snapshot_is_refused() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::new("malformed");
    let mut snapshot = KmsgSnapshot::new();
    let refuse = |snapshot: &mut KmsgSnapshot, text: &[u8], what: &str| {
        std::fs::write(&fixture.0, text).unwrap();
        let result = snapshot.read(&fixture.0, |_, _, _| panic!("{what} was applied"));
        assert_eq!(result.map_err(|e| e.kind()), Err(ErrorKind::InvalidData), "{what}");
    };
    refuse(&mut snapshot, b"BREENIX-KMSG 2 start=0 end=1\n41\n", "a snapshot of another version");
    refuse(&mut snapshot, b"BREENIX-KMSG 1 start=0 end=2\n414\n", "an odd count of hex digits");
    refuse(&mut snapshot, b"BREENIX-KMSG 1 start=0 end=1\n4g\n", "a byte that is not hex");
    refuse(&mut snapshot, b"BREENIX-KMSG 1 start=0 end=2\n41\n", "a length that does not match its offsets");
    refuse(&mut snapshot, b"", "an empty snapshot (a busy ring)");
    let oversized = ring_bytes(KMSG_RING_BYTES + 1, 7);
    fixture.write(0, &oversized);
    let result = snapshot.read(&fixture.0, |_, _, _| panic!("a snapshot longer than the ring was applied"));
    assert_eq!(result.map_err(|e| e.kind()), Err(ErrorKind::InvalidData), "a snapshot longer than the ring");
    // The buffer still reads a full ring after refusing.
    let full = ring_bytes(KMSG_RING_BYTES, 9);
    fixture.write(5, &full);
    snapshot.read(&fixture.0, |_, _, data| {
        assert!(data == full, "a full ring after a refusal decoded to different bytes");
        Ok(())
    }).unwrap();
}

/// The buffer is sized from the kernel's ring: a larger ring would make each snapshot
/// one blogd refuses.
#[test]
fn the_ring_size_is_the_kernels() {
    let source = include_str!("../kernel/src/log_buffer.rs");
    let size = source
        .lines()
        .find_map(|line| line.trim().strip_prefix("const LOG_BUFFER_SIZE: usize = ")?.strip_suffix(';'))
        .expect("kernel/src/log_buffer.rs declares LOG_BUFFER_SIZE");
    let bytes: usize = size.split('*').map(|factor| factor.trim().parse::<usize>().expect("a product of integers")).product();
    assert_eq!(KMSG_RING_BYTES, bytes - 1, "KMSG_RING_BYTES is not the kernel ring's payload ({size} less 1)");
}
