"""Run the affected production Rust whole, standing in only for the calls it makes out of its file.

DEV-359(4)(b): no case compiles a slice of production source. Each case builds one
production file through `#[path]` and supplies the calls that file makes to the
rest of the kernel or to its device:

- audio partial writes: kernel/src/syscall/audio.rs, whose user-memory access
  is `handlers::copy_from_user` and whose device is the VirtIO sound driver;
- frame storage: kernel/src/block/cache_storage.rs under Miri, with the host
  branch of its own `frames::Block`;
- ELF headers: kernel/src/elf_headers.rs under Miri's alignment check, the reads
  that the loaders in kernel/src/elf.rs and arch_impl/aarch64/elf.rs make;
- images in memory: kernel/src/arch_impl/aarch64/elf.rs, up to its first mapping;
- strptime: libs/libbreenix-libc/src/locale under Miri, through tests/libc_locale.rs;
- pixel guards: libs/libbreenix/src/graphics_framebuffer.rs over a host byte
  buffer, with the framebuffer syscalls standing in.

The sigpending and CoW-statistics output cases are retired. Their handlers live in
signal.rs and handlers.rs, which do not build on the host, and hardware drives them:
signals masks/sigpending (sys_sigpending's copy_to_user of the pending set) and the
testing kernel's cow_sole_owner_test (sys_cow_stats), with time clocks/efault driving
copy_to_user's EFAULT for an unmapped output on every target.
"""
from pathlib import Path
import os
import platform
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "target/rustiness-host"
# Miri interprets a test itself: a runner that is set for the host's own programs has no part in it.
MIRI_TARGET = "aarch64-unknown-linux-gnu"


def run_test(fixture, name=None, *, expected=1, miri=False, miriflags="-Zmiri-symbolic-alignment-check"):
    """Build `fixture` as a test crate and run it, or only its test `name`.

    The run must report `expected` tests passed: an `--exact` name that matches no
    test exits 0 after running none, which would pass a renamed case vacuously.
    """
    fixture = fixture.replace("@ROOT@", str(ROOT))
    test_filter = ["--exact", name] if name is not None else []
    BUILD.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=BUILD) as tmp:
        path = Path(tmp)
        (path / "regression.rs").write_text(fixture)
        if miri:
            (path / "Cargo.toml").write_text(
                '[package]\nname = "rustiness-regression"\nversion = "0.0.0"\n'
                'edition = "2021"\n[lib]\npath = "regression.rs"\n[workspace]\n'
            )
            env = dict(os.environ, MIRIFLAGS=miriflags, RUSTFLAGS="-Dwarnings")
            run = subprocess.run(["cargo", "miri", "test", "--target", MIRI_TARGET, "--lib", *([name] if name else []),
                                               "--", *(["--exact"] if name else [])],
                                 cwd=path, env=env, check=True, timeout=55, capture_output=True, text=True)
        else:
            subprocess.run(
                ["rustc", "--edition=2021", "--test", "-Dwarnings",
                              "regression.rs", "-o", "regression"],
                cwd=path, check=True, timeout=25,
            )
            run = subprocess.run([str(path / "regression")] + test_filter,
                                 cwd=path, check=True, timeout=25, capture_output=True, text=True)
        summary = f"test result: ok. {expected} passed; 0 failed; 0 ignored;"
        if summary not in run.stdout:
            raise AssertionError(f"expected {expected} passing test(s):\n{run.stdout}")


FRAME_STORAGE = r"""
#![allow(dead_code, unexpected_cfgs)]
extern crate alloc;

#[derive(Debug)]
pub enum BlockError { OutOfMemory }

#[path = "@ROOT@/kernel/src/block/cache_storage.rs"]
mod cache_storage;
use cache_storage::Storage;

#[test]
fn a_frame_snapshot_views_only_bytes_it_wrote() {
    // One frame, an order-2 node, and a buffer whose order-1 block has a tail.
    for len in [4096usize, 16384, 4096 + 512] {
        let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let mut storage = Storage::try_copy(&bytes).unwrap();
        assert!(storage.as_slice() == &bytes[..], "a {len}-byte snapshot");
        storage.as_mut_slice()[0] = 7;
        assert_eq!(storage.as_slice()[0], 7);
    }
}
"""

ELF_HEADERS = r"""
#![allow(dead_code)]

#[path = "@ROOT@/kernel/src/elf_headers.rs"]
mod elf_headers;
use elf_headers::{read_header, read_program_header, segment_bytes};

#[test]
fn elf_headers_from_misaligned_bytes() {
    #[repr(align(8))]
    struct Storage([u8; 121]);

    let mut storage = Storage([0; 121]);
    let data = &mut storage.0[1..];
    assert_eq!(data.as_ptr().align_offset(8), 7);
    data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    data[24..32].copy_from_slice(&0x0123_4567u64.to_le_bytes());
    data[32..40].copy_from_slice(&64u64.to_le_bytes());
    data[54..56].copy_from_slice(&56u16.to_le_bytes());
    data[56..58].copy_from_slice(&1u16.to_le_bytes());
    data[64..68].copy_from_slice(&6u32.to_le_bytes());
    data[80..88].copy_from_slice(&0x0123_4000u64.to_le_bytes());
    let data = &data[..];

    let header = read_header(data).expect("a 120-byte file holds a header");
    let ph = read_program_header(data, &header, 0).expect("program header 0");
    assert_eq!((header.entry, ph.p_type, ph.p_vaddr), (0x0123_4567, 6, 0x0123_4000));
    assert!(read_header(&data[..63]).is_none());
    assert_eq!(read_program_header(&data[..119], &header, 0).err(), Some("Program header out of bounds"));

    let segment = |p_offset, p_filesz, p_memsz| {
        segment_bytes(data, &elf_headers::Elf64ProgramHeader { p_offset, p_filesz, p_memsz, ..ph })
    };
    assert_eq!(segment(1, 3, 9), Ok(&b"ELF"[..]));
    // The end of this one wraps around to 64, which is inside the file.
    assert_eq!(segment(u64::MAX - 63, 128, 128), Err("Segment file range overflow"));
    assert_eq!(segment(119, 2, 2), Err("Segment data out of bounds"));
    assert_eq!(segment(0, 2, 1), Err("Segment file size exceeds memory size"));
    // Nothing is read from the file for these, so their offset is not looked at.
    assert_eq!(segment(121, 0, 0), Ok(&b""[..]));
    assert_eq!(segment(u64::MAX, 0, 4096), Ok(&b""[..]));
}
"""

ARM64_LOADER = r"""
#![allow(dead_code)]
#![feature(allocator_api)]
extern crate alloc;

extern crate self as log;
#[macro_export]
macro_rules! debug { ($($arg:tt)*) => { { let _ = format_args!($($arg)*); } }; }
#[macro_export]
macro_rules! trace { ($($arg:tt)*) => { { let _ = format_args!($($arg)*); } }; }

mod syscall { pub mod errno { pub const ENOEXEC: i32 = 8; pub const ENOMEM: i32 = 12; } }
mod exec_elf {
    pub struct HeaderTable;
    impl HeaderTable {
        pub fn new(_: u64, _: u16) -> Option<Self> { Some(Self) }
        pub fn note(&mut self, _: u32, _: u64, _: u64, _: u64) {}
        pub fn address(&self, _: u64) -> Option<u64> { None }
    }
}
mod memory {
    use arch_stub::{Page, PageTableFlags, PhysAddr, PhysFrame, VirtAddr};
    pub mod layout { pub const USER_STACK_REGION_END: u64 = 1 << 48; }
    pub mod address_space {
        #[derive(Debug)]
        pub struct Segment { pub start: u64, pub bytes: u64, pub flags: u32, pub offset: u64 }
    }
    pub mod arch_stub {
        #[derive(Clone, Copy)]
        pub struct VirtAddr(u64);
        impl VirtAddr { pub fn new(at: u64) -> Self { Self(at) } pub fn as_u64(self) -> u64 { self.0 } }
        pub type PhysAddr = VirtAddr;
        #[derive(Clone, Copy)]
        pub struct Size4KiB;
        #[derive(Clone, Copy)]
        pub struct Page<S = Size4KiB>(u64, core::marker::PhantomData<S>);
        impl<S> Page<S> {
            pub fn containing_address(at: VirtAddr) -> Self { Self(at.0 & !4095, core::marker::PhantomData) }
            pub fn start_address(&self) -> VirtAddr { VirtAddr(self.0) }
            pub fn range_inclusive(from: Self, to: Self) -> impl Iterator<Item = Self> {
                (from.0..=to.0).step_by(4096).map(|at| Self(at, core::marker::PhantomData))
            }
        }
        #[derive(Clone, Copy)]
        pub struct PhysFrame(u64);
        impl PhysFrame {
            pub fn containing_address(at: PhysAddr) -> Self { Self(at.0 & !4095) }
            pub fn start_address(&self) -> PhysAddr { VirtAddr(self.0) }
        }
        pub struct PageTableFlags;
        impl PageTableFlags {
            pub const PRESENT: Self = Self;
            pub const USER_ACCESSIBLE: Self = Self;
            pub const WRITABLE: Self = Self;
            pub const NO_EXECUTE: Self = Self;
        }
        impl core::ops::BitOr for PageTableFlags { type Output = Self; fn bitor(self, _: Self) -> Self { self } }
        impl core::ops::BitOrAssign for PageTableFlags { fn bitor_assign(&mut self, _: Self) {} }
    }
    // Every case is settled before the first page is mapped.
    pub mod process_memory {
        use super::*;
        pub struct ProcessPageTable;
        impl ProcessPageTable {
            pub fn translate_page(&self, _: VirtAddr) -> Option<PhysAddr> { unreachable!() }
            pub fn owns_image_page(&self, _: u64) -> bool { unreachable!() }
            pub fn map_page(&mut self, _: Page, _: PhysFrame, _: PageTableFlags) -> Result<(), ()> { unreachable!() }
        }
    }
    pub mod frame_allocator {
        use super::PhysFrame;
        pub fn allocate_frame() -> Option<PhysFrame> { unreachable!() }
        pub fn deallocate_leaf_frame(_: PhysFrame) -> bool { unreachable!() }
    }
    pub fn physical_memory_offset() -> VirtAddr { unreachable!() }
}

#[path = "@ROOT@/kernel/src/arch_impl/aarch64/elf.rs"]
mod elf;

/// What the loader says of a file that has these segments: p_offset, p_vaddr, p_filesz, p_memsz.
fn load(entry: u64, segments: &[[u64; 4]]) -> Option<&'static str> {
    let mut file = vec![0; 64];
    file[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    file[16] = 2;
    file[18] = 0xB7;
    file[24..32].copy_from_slice(&entry.to_le_bytes());
    file[32] = 64;
    file[54] = 56;
    file[56] = segments.len() as u8;
    for [offset, address, in_file, in_memory] in segments {
        for word in [5 << 32 | 1, *offset, *address, 0, *in_file, *in_memory, 4096] {
            file.extend(word.to_le_bytes());
        }
    }
    elf::load_elf_into_page_table(&file, &mut memory::process_memory::ProcessPageTable).err()
}

#[test]
fn an_image_is_refused_only_for_what_it_uses() {
    const END: u64 = memory::layout::USER_STACK_REGION_END;
    const OUTSIDE: Option<&str> = Some("ELF address outside userspace");
    // The segment that ends each load here, so that it stops before a mapping.
    const LAST: [u64; 4] = [0, 0x40_0000, 2, 1];
    const REACHED: Option<&str> = Some("Segment file size exceeds memory size");

    assert_eq!(load(0x40_0000, &[LAST]), REACHED);
    assert_eq!(load(END - 4, &[LAST]), REACHED);
    assert_eq!(load(END, &[LAST]), OUTSIDE);
    assert_eq!(load(0xFFFF_0000_4008_0000, &[LAST]), OUTSIDE);
    assert_eq!(load(0x40_0000, &[[0, END - 4096, 0, 4097], LAST]), OUTSIDE);
    // An empty segment is passed over, wherever in the file it says that it is.
    assert_eq!(load(0x40_0000, &[[1 << 20, 0x40_0000, 0, 0], LAST]), REACHED);
}
"""

FRAMEBUFFER = r"""
#![allow(dead_code)]
use std::cell::Cell;

pub mod error { pub struct Error; }
use error::Error;

thread_local! {
    /// The pane fb_mmap_pane hands out: its bytes, width, height and bytes per pixel.
    static PANE: Cell<(*mut u8, u64, u64, u64)> = const { Cell::new((core::ptr::null_mut(), 0, 0, 0)) };
}

pub struct FbInfo { pub height: u64, pub bytes_per_pixel: u64, pub pixel_format: u64 }
impl FbInfo { pub fn is_bgr(&self) -> bool { self.pixel_format == 1 } }
pub fn fbinfo() -> Result<FbInfo, Error> {
    let (_, _, height, bytes_per_pixel) = PANE.get();
    Ok(FbInfo { height, bytes_per_pixel, pixel_format: 0 })
}
pub fn fb_mmap_pane() -> Result<(*mut u8, u64), Error> {
    let (ptr, width, _, _) = PANE.get();
    Ok((ptr, width))
}
pub fn fb_flush() -> Result<(), Error> { Ok(()) }
pub fn fb_flush_rect(_: i32, _: i32, _: i32, _: i32) -> Result<(), Error> { Ok(()) }

#[path = "@ROOT@/libs/libbreenix/src/graphics_framebuffer.rs"]
mod graphics_framebuffer;
use graphics_framebuffer::Framebuffer;

const GUARD: u8 = 0xAA;

fn draw(bpp: u32) -> Vec<u8> {
    const WIDTH: u32 = 4;
    const HEIGHT: u32 = 2;
    let stride = WIDTH * bpp;
    // One guard byte past the last row.
    let mut bytes = vec![GUARD; (stride * HEIGHT) as usize + 1];
    PANE.set((bytes.as_mut_ptr(), u64::from(WIDTH), u64::from(HEIGHT), u64::from(bpp)));
    let Ok(mut fb) = Framebuffer::new() else { panic!("the production constructor refused the pane") };
    assert_eq!((fb.width(), fb.height(), fb.stride(), fb.bpp()), (WIDTH, HEIGHT, stride, bpp));
    fb.set_pixel(WIDTH - 1, 0, 0x4433_2211);
    fb.fill_rect(WIDTH - 1, 1, 1, 1, 0x8877_6655);
    bytes
}

#[test]
fn framebuffer_writes_bpp_bytes_per_pixel() {
    let bytes = draw(3);
    // Last column of row 0, then the first byte of row 1 stays untouched.
    assert_eq!(bytes[9..13], [0x11, 0x22, 0x33, GUARD]);
    // Last column of the last row, then the guard byte past the buffer.
    assert_eq!(bytes[21..25], [0x55, 0x66, 0x77, GUARD]);

    let bytes = draw(4);
    assert_eq!(bytes[12..17], [0x11, 0x22, 0x33, 0x44, GUARD]);
    assert_eq!(bytes[28..33], [0x55, 0x66, 0x77, 0x88, GUARD]);
}
"""


class RustinessRegressions(unittest.TestCase):
    def test_block_cache_frame_storage(self):
        # A reference to uninitialized bytes is undefined behaviour that a
        # native run survives; Miri's recursive validation reports it where
        # the reference is made (#3392 review).
        run_test(FRAME_STORAGE, "a_frame_snapshot_views_only_bytes_it_wrote", miri=True,
                 miriflags="-Zmiri-recursive-validation")

    def test_elf_headers(self):
        # A misaligned reference is undefined behaviour that a native run can
        # survive, so only Miri's alignment check makes this test fail on it.
        run_test(ELF_HEADERS, "elf_headers_from_misaligned_bytes", miri=True)

    @unittest.skipUnless(platform.machine() in ("arm64", "aarch64"), "the loader holds ARM64 instructions")
    def test_arm64_image_in_memory(self):
        run_test(ARM64_LOADER, "an_image_is_refused_only_for_what_it_uses")

    def test_strptime_of_an_unset_time(self):
        # A C program need not set its struct tm. A read of such a field is undefined
        # behaviour that a native run survives.
        run_test('include!("@ROOT@/tests/libc_locale.rs");',
                 "locale::tests::strptime_leaves_alone_what_the_format_does_not_give", miri=True)

    def test_framebuffer_pixels(self):
        run_test(FRAMEBUFFER, "framebuffer_writes_bpp_bytes_per_pixel")


if __name__ == "__main__":
    unittest.main()
