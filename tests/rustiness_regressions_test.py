"""Run the affected production Rust whole, standing in only for the calls it makes out of its file.

DEV-359(4)(b): no case compiles a slice of production source. Each case builds one
production file through `#[path]` and supplies the calls that file makes to the
rest of the kernel or to its device:

- audio partial writes: kernel/src/syscall/audio.rs, whose user-memory access
  is `handlers::copy_from_user` and whose device is the VirtIO sound driver;
- frame storage: kernel/src/block/cache_storage.rs under Miri, with the host
  branch of its own `frames::Block`;
- ELF headers: kernel/src/elf_headers.rs under Miri's alignment check, the reads
  both x86 loaders in kernel/src/elf.rs make;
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
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "target/rustiness-host"
TASKPOLICY = ["taskpolicy", "-b"] if sys.platform == "darwin" else []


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
            run = subprocess.run(TASKPOLICY + ["cargo", "miri", "test", "--lib", *([name] if name else []),
                                               "--", *(["--exact"] if name else [])],
                                 cwd=path, env=env, check=True, timeout=55, capture_output=True, text=True)
        else:
            subprocess.run(
                TASKPOLICY + ["rustc", "--edition=2021", "--test", "-Dwarnings",
                              "regression.rs", "-o", "regression"],
                cwd=path, check=True, timeout=25,
            )
            run = subprocess.run([str(path / "regression")] + test_filter,
                                 cwd=path, check=True, timeout=25, capture_output=True, text=True)
        summary = f"test result: ok. {expected} passed; 0 failed; 0 ignored;"
        if summary not in run.stdout:
            raise AssertionError(f"expected {expected} passing test(s):\n{run.stdout}")


AUDIO = r"""
#![allow(dead_code)]
extern crate alloc;
use std::cell::{Cell, RefCell};

thread_local! {
    /// The mapped user range, as (base, length).
    static MAPPED: Cell<(u64, usize)> = const { Cell::new((0, 0)) };
    /// The lengths the handler asked copy_from_user for.
    static REQUESTS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static REFUSE: Cell<Option<u64>> = const { Cell::new(None) };
    static DEVICE_FAILS: Cell<bool> = const { Cell::new(false) };
}

pub mod syscall {
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult { Ok(u64), Err(u64) }
    pub enum ErrorCode { IoError = 5 }

    #[path = "@ROOT@/kernel/src/syscall/audio.rs"]
    pub mod audio;

    pub mod handlers {
        /// The handler's user-memory access: a copy of a range the process maps,
        /// and EFAULT (14) for a null pointer or a range with an unmapped byte,
        /// as kernel/src/syscall/handlers.rs's copy_from_user returns them.
        pub fn copy_from_user(user_ptr: u64, len: usize) -> Result<Vec<u8>, u64> {
            if user_ptr == 0 {
                return Err(14);
            }
            crate::REQUESTS.with_borrow_mut(|requests| requests.push(len));
            if len == 0 {
                return Ok(Vec::new());
            }
            let (base, size) = crate::MAPPED.get();
            let end = user_ptr.checked_add(len as u64).ok_or(14u64)?;
            if user_ptr < base || end > base + size as u64 {
                return Err(14);
            }
            // SAFETY: the range lies in the test's own mapped buffer.
            Ok(unsafe { core::slice::from_raw_parts(user_ptr as *const u8, len) }.to_vec())
        }
    }
}

pub mod process {
    pub mod privilege {
        pub enum Operation { Audio }
        impl Operation {
            pub fn errno(&self) -> u64 { crate::REFUSE.get().unwrap_or(1) }
        }
    }
}

/// The console seat admits the caller unless the test refuses it; no
/// assignment happens while a test runs, so every admission holds.
pub mod fs {
    pub mod devfs {
        pub mod seat {
            pub struct Admission;
            impl Admission {
                pub fn holds(&self) -> bool { true }
            }
            pub fn admit_current() -> Option<Admission> {
                crate::REFUSE.get().map_or(Some(Admission), |_| None)
            }
            pub fn stop_sound() { unreachable!("no assignment happens in these tests") }
        }
    }
}

pub mod drivers {
    pub mod virtio {
        pub mod pcm {
            pub fn setup_stream() -> Result<(), &'static str> { Ok(()) }
            pub fn write_pcm(data: &[u8]) -> Result<usize, &'static str> {
                assert!(data.iter().all(|&byte| byte == 0x42), "the device got bytes the caller did not write");
                if crate::DEVICE_FAILS.get() { Err("device error") } else { Ok(data.len()) }
            }
        }
        #[cfg(target_arch = "x86_64")]
        pub use pcm as sound;
        #[cfg(target_arch = "aarch64")]
        pub use pcm as sound_mmio;
    }
}

use syscall::{audio::sys_audio_write as write, SyscallResult};

fn requested() -> Vec<usize> {
    REQUESTS.with_borrow_mut(std::mem::take)
}

#[test]
fn audio_reads_only_mapped_pcm() {
    let valid = [0x42u8; 16 * 1024 + 1];
    let elsewhere = [0x42u8; 4];
    let valid_addr = valid.as_ptr() as u64;

    MAPPED.set((valid_addr, 4));
    assert_eq!(write(valid_addr, 4), SyscallResult::Ok(4));
    assert_eq!(write(elsewhere.as_ptr() as u64, 4), SyscallResult::Err(14));
    assert_eq!(write(valid_addr, 5), SyscallResult::Err(14));
    assert_eq!(write(0, 4), SyscallResult::Err(14));
    assert_eq!(requested(), [4, 4, 5]);
}

#[test]
fn audio_short_write_copies_only_the_pcm_prefix() {
    // One byte past the device's 16 KiB write is unmapped: the handler asks
    // for the prefix it submits and no more.
    let valid = [0x42u8; 16 * 1024 + 1];
    let addr = valid.as_ptr() as u64;
    MAPPED.set((addr, 16 * 1024));
    assert_eq!(write(addr, valid.len() as u64), SyscallResult::Ok(16 * 1024));
    assert_eq!(requested(), [16 * 1024]);
}

#[test]
fn audio_empty_pcm_ignores_slice_address() {
    let empty = Vec::<u8>::new();
    MAPPED.set((0, 0));
    assert_eq!(write(empty.as_ptr() as u64, 0), SyscallResult::Ok(0));
}

#[test]
fn audio_refusals_copy_nothing_and_device_errors_are_eio() {
    let valid = [0x42u8; 8];
    let addr = valid.as_ptr() as u64;
    MAPPED.set((addr, valid.len()));
    REFUSE.set(Some(1));
    assert_eq!(write(addr, 8), SyscallResult::Err(1));
    REFUSE.set(None);
    assert_eq!(requested(), [] as [usize; 0]);
    DEVICE_FAILS.set(true);
    assert_eq!(write(addr, 8), SyscallResult::Err(5));
    DEVICE_FAILS.set(false);
}
"""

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
use elf_headers::{read_header, read_program_header};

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
    def test_audio_write(self):
        run_test(AUDIO, expected=4)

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

    def test_strptime_of_an_unset_time(self):
        # A C program need not set its struct tm. A read of such a field is undefined
        # behaviour that a native run survives.
        run_test('include!("@ROOT@/tests/libc_locale.rs");',
                 "locale::tests::strptime_leaves_alone_what_the_format_does_not_give", miri=True)

    def test_framebuffer_pixels(self):
        run_test(FRAMEBUFFER, "framebuffer_writes_bpp_bytes_per_pixel")


if __name__ == "__main__":
    unittest.main()
