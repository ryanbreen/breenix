//! The pathname copy-in that the path syscalls start with
//! (`kernel/src/syscall/user_path.rs`, called by
//! `userptr::copy_path_bytes_from_user`), driven over a model of user memory
//! that counts each read the copy makes (phase 3 gap plan section 20,
//! DEV-214(3b)).
//!
//! The model has 4 KiB pages, each mapped (readable) or not, and a legitimate
//! user range outside which `valid` refuses. Each case is checked against the
//! rules read byte by byte: the result is the bytes before the first NUL; it is
//! EFAULT when a byte up to and including that NUL is outside the range or
//! unmapped, and ENAMETOOLONG when the first `MAX` bytes hold no NUL.
extern crate alloc;

#[path = "../kernel/src/syscall/user_path.rs"]
mod user_path;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use user_path::{copy_path, copy_path_inline, UserSource, EFAULT, ENAMETOOLONG, ENOMEM};

/// The system allocator, except that while `GROWTH_REFUSED` is set on a thread,
/// that thread's allocations of more than `RUN` bytes fail: the kernel heap
/// under pressure, where the copy's first 256-byte reservation succeeds and
/// any growth of it does not.
struct Pressure;

thread_local! {
    static GROWTH_REFUSED: Cell<bool> = const { Cell::new(false) };
}

fn refused(size: usize) -> bool {
    size > user_path::RUN && GROWTH_REFUSED.with(Cell::get)
}

// SAFETY: each of the three methods forwards to `System` or returns null,
// which the `GlobalAlloc` contract allows as an allocation failure.
unsafe impl GlobalAlloc for Pressure {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if refused(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if refused(new_size) {
            return std::ptr::null_mut();
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Pressure = Pressure;

/// `copy_path` with growth past the first reservation refused.
fn copy_under_pressure(memory: &mut Memory, ptr: u64) -> Result<Vec<u8>, u64> {
    GROWTH_REFUSED.with(|refused| refused.set(true));
    let got = copy_path(memory, ptr, MAX);
    GROWTH_REFUSED.with(|refused| refused.set(false));
    got
}

const PAGE: u64 = 4096;
const MAX: usize = 4096;
const BASE: u64 = 0x4000_0000;

#[derive(Default)]
struct Memory {
    /// Mapped pages by page number; an absent page faults.
    pages: BTreeMap<u64, Vec<u8>>,
    /// The legitimate user range, `[start, end)`.
    range: (u64, u64),
    reads: usize,
    bytes_read: usize,
    /// The highest page any read touched.
    last_page: Option<u64>,
}

impl Memory {
    fn new(range: (u64, u64)) -> Self {
        Self { range, ..Self::default() }
    }

    fn map(&mut self, page: u64) {
        self.pages.insert(page, vec![b'x'; PAGE as usize]);
    }

    fn put(&mut self, addr: u64, bytes: &[u8]) {
        for (i, &byte) in bytes.iter().enumerate() {
            let at = addr + i as u64;
            let page = self.pages.get_mut(&(at / PAGE)).expect("put into a mapped page");
            page[(at % PAGE) as usize] = byte;
        }
    }

    fn byte(&self, addr: u64) -> Option<u8> {
        self.pages.get(&(addr / PAGE)).map(|page| page[(addr % PAGE) as usize])
    }

    /// The rules, byte by byte.
    fn expected(&self, ptr: u64) -> Result<Vec<u8>, u64> {
        let mut out = Vec::new();
        for offset in 0..MAX as u64 {
            let addr = ptr + offset;
            if ptr == 0 || addr < self.range.0 || addr >= self.range.1 {
                return Err(EFAULT);
            }
            match self.byte(addr) {
                None => return Err(EFAULT),
                Some(0) => return Ok(out),
                Some(byte) => out.push(byte),
            }
        }
        Err(ENAMETOOLONG)
    }
}

impl UserSource for Memory {
    fn valid(&self, addr: u64, len: usize) -> bool {
        let Some(last) = addr.checked_add(len as u64 - 1) else { return false };
        addr >= self.range.0 && last < self.range.1
    }

    unsafe fn read(&mut self, dst: *mut u8, addr: u64, len: usize) -> Result<(), u64> {
        self.reads += 1;
        for i in 0..len {
            let at = addr + i as u64;
            self.last_page = self.last_page.max(Some(at / PAGE));
            let byte = self.byte(at).ok_or(EFAULT)?;
            // SAFETY: the caller gives `len` writable bytes at `dst`.
            unsafe { dst.add(i).write(byte) };
            self.bytes_read += 1;
        }
        Ok(())
    }
}

fn check(memory: &mut Memory, ptr: u64) -> Result<Vec<u8>, u64> {
    let expected = memory.expected(ptr);
    let got = copy_path(memory, ptr, MAX);
    assert_eq!(got, expected, "pathname at {ptr:#x}");
    got
}

/// A pathname shaped like bbench's stat targets (69 bytes).
fn bench_path() -> Vec<u8> {
    let mut path = b"/home/bench/bbench/data/statfixed-20261203/s0001/0063/artifact-0063.o".to_vec();
    path.truncate(70);
    path
}

#[test]
fn a_path_inside_one_page_is_one_read() {
    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    memory.map(BASE / PAGE);
    let path = bench_path();
    let ptr = BASE + 0x100;
    memory.put(ptr, &path);
    memory.put(ptr + path.len() as u64, &[0]);
    assert_eq!(check(&mut memory, ptr).unwrap(), path);
    assert_eq!(memory.reads, 1, "one read for a {}-byte path in one page", path.len());
}

#[test]
fn a_path_across_a_page_boundary_is_one_read_per_page() {
    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    memory.map(BASE / PAGE);
    memory.map(BASE / PAGE + 1);
    let path = bench_path();
    let ptr = BASE + PAGE - 30;
    memory.put(ptr, &path);
    memory.put(ptr + path.len() as u64, &[0]);
    assert_eq!(check(&mut memory, ptr).unwrap(), path);
    assert_eq!(memory.reads, 2);
}

#[test]
fn inline_copy_returns_short_paths_and_continues_at_the_page_boundary() {
    use std::borrow::Cow;

    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    memory.map(BASE / PAGE);
    let path = bench_path();
    let ptr = BASE + PAGE - 1 - path.len() as u64;
    memory.put(ptr, &path);
    memory.put(BASE + PAGE - 1, &[0]);
    let mut inline = [0; user_path::RUN];
    let copied = copy_path_inline(&mut memory, ptr, MAX, &mut inline).unwrap();
    assert!(matches!(copied, Cow::Borrowed(bytes) if bytes == path));
    assert_eq!(memory.last_page, Some(BASE / PAGE));

    memory.put(BASE + PAGE - 1, b"x");
    assert_eq!(copy_path_inline(&mut memory, ptr, MAX, &mut inline), Err(EFAULT));
    memory.map(BASE / PAGE + 1);
    memory.put(BASE + PAGE, b"y\0");
    let copied = copy_path_inline(&mut memory, ptr, MAX, &mut inline).unwrap();
    let mut expected = path;
    expected.extend_from_slice(b"xy");
    assert!(matches!(copied, Cow::Owned(bytes) if bytes == expected));
}

#[test]
fn nothing_past_the_page_holding_the_nul_is_read() {
    // The NUL is the last byte of a mapped page and the next page is unmapped:
    // the copy succeeds and makes no read of the unmapped page.
    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    memory.map(BASE / PAGE);
    for len in [0usize, 1, 7, 63, 64, 255, 256, 300] {
        let nul = BASE + PAGE - 1;
        let ptr = nul - len as u64;
        memory.put(ptr, &vec![b'a'; len]);
        memory.put(nul, &[0]);
        memory.last_page = None;
        assert_eq!(check(&mut memory, ptr).unwrap().len(), len);
        assert_eq!(memory.last_page, Some(BASE / PAGE), "length {len}");
    }
}

#[test]
fn faults_and_range_ends_match_the_byte_rules() {
    // Start offsets 1 to 79 bytes before a page boundary, with the next page unmapped,
    // and then with the next page outside the legitimate range.
    for next_outside in [false, true] {
        let end = if next_outside { BASE + 2 * PAGE } else { BASE + 64 * PAGE };
        let mut memory = Memory::new((BASE, end));
        memory.map(BASE / PAGE);
        memory.map(BASE / PAGE + 1);
        if next_outside {
            memory.map(BASE / PAGE + 2);
        }
        let boundary = BASE + 2 * PAGE;
        for start_back in 1..80u64 {
            for nul_at in [None, Some(0u64), Some(start_back / 2), Some(start_back - 1)] {
                let ptr = boundary - start_back;
                memory.put(ptr, &vec![b'q'; start_back as usize]);
                if let Some(at) = nul_at {
                    memory.put(ptr + at, &[0]);
                }
                check(&mut memory, ptr).ok();
            }
        }
    }
}

#[test]
fn length_limit_and_bad_pointers() {
    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    for page in 0..4 {
        memory.map(BASE / PAGE + page);
    }
    let ptr = BASE + 10;
    memory.put(ptr, &vec![b'z'; MAX - 1]);
    memory.put(ptr + MAX as u64 - 1, &[0]);
    assert_eq!(check(&mut memory, ptr).unwrap().len(), MAX - 1);
    memory.put(ptr + MAX as u64 - 1, &[b'z']);
    memory.put(ptr + MAX as u64, &[0]);
    assert_eq!(check(&mut memory, ptr), Err(ENAMETOOLONG));
    assert!(memory.bytes_read <= 2 * MAX + 512);
    assert_eq!(copy_path(&mut memory, 0, MAX), Err(EFAULT));
    assert_eq!(copy_path(&mut memory, BASE - 1, MAX), Err(EFAULT));
    assert_eq!(copy_path(&mut memory, u64::MAX, MAX), Err(EFAULT));
    memory.put(BASE + 3 * PAGE, &[0]);
    assert_eq!(check(&mut memory, BASE + 3 * PAGE).unwrap(), Vec::<u8>::new());
}

#[test]
fn bytes_with_the_top_bit_set_or_value_one_are_not_taken_for_the_nul() {
    // The copy looks for the NUL eight bytes at a time; bytes 0x01 and 0x80
    // to 0xff are the ones a borrow or a top bit could confuse with it.
    let pattern = [0x80u8, 0x81, 0xff, 0x01, 0x7f, 0xfe, 0x01, 0x80, 0x01, 0x01];
    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    memory.map(BASE / PAGE);
    for align in 0..8u64 {
        for len in 0..40usize {
            let ptr = BASE + 0x200 + align;
            let path: Vec<u8> = pattern.iter().copied().cycle().skip(len % 10).take(len).collect();
            memory.put(ptr, &path);
            memory.put(ptr + len as u64, &[0, 0x01, 0x80]);
            assert_eq!(check(&mut memory, ptr).unwrap(), path);
        }
    }
}

#[test]
fn a_run_is_reserved_only_for_bytes_before_the_nul() {
    // A 128-byte pathname that ends at a page boundary, with the heap refusing
    // any growth past the first 256-byte reservation. Read byte by byte, the
    // copy needs no more room than that: it succeeds when the next page starts with
    // the NUL and is EFAULT when the next page is unmapped or outside the
    // range. Only a pathname longer than the reservation is ENOMEM.
    let boundary = BASE + 2 * PAGE;
    let ptr = boundary - 128;
    for next in ["nul", "unmapped", "outside"] {
        let end = if next == "outside" { boundary } else { BASE + 64 * PAGE };
        let mut memory = Memory::new((BASE, end));
        memory.map(BASE / PAGE + 1);
        memory.put(ptr, &[b'p'; 128]);
        if next == "nul" {
            memory.map(BASE / PAGE + 2);
            memory.put(boundary, &[0]);
        }
        let expected = memory.expected(ptr);
        assert_eq!(copy_under_pressure(&mut memory, ptr), expected, "next page {next}");
    }
    let mut memory = Memory::new((BASE, BASE + 64 * PAGE));
    memory.map(BASE / PAGE + 1);
    memory.map(BASE / PAGE + 2);
    memory.put(ptr, &[b'p'; 300]);
    memory.put(ptr + 300, &[0]);
    assert_eq!(copy_under_pressure(&mut memory, ptr), Err(ENOMEM));
}
