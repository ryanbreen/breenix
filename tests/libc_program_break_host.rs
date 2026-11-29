//! Compile the production brk and sbrk wrappers against a scripted kernel
//! program break. The kernel call returns the new break on success and the
//! unchanged break on refusal (brk(2), C library/kernel differences).
extern crate self as libbreenix;
use std::cell::Cell;
#[path = "../libs/libbreenix-libc/src/program_break.rs"]
mod program_break;
thread_local! {
    static ERRNO: Cell<i32> = const { Cell::new(0) };
    static BREAK: Cell<u64> = const { Cell::new(0x1000_0000) };
    static LIMIT: Cell<u64> = const { Cell::new(0x1000_8000) };
}
mod pthread {
    pub fn set_errno(e: i32) {
        crate::ERRNO.with(|v| v.set(e));
    }
}
#[allow(dead_code)]
pub enum Errno {
    EINVAL = 22,
    ENOMEM = 12,
}
pub mod memory {
    /// The kernel's brk: a request at or below the limit moves the break,
    /// any other leaves it, and the call returns the break as it stands.
    pub fn brk(addr: u64) -> u64 {
        if addr != 0 && addr <= crate::LIMIT.with(|v| v.get()) {
            crate::BREAK.with(|v| v.set(addr));
        }
        crate::BREAK.with(|v| v.get())
    }
    pub fn get_brk() -> u64 {
        brk(0)
    }
    pub fn sbrk(size: usize) -> *mut u8 {
        let current = get_brk();
        if brk(current + size as u64) >= current + size as u64 {
            current as *mut u8
        } else {
            core::ptr::null_mut()
        }
    }
}

#[test]
fn brk_reports_a_refused_break_as_enomem() {
    unsafe {
        ERRNO.with(|v| v.set(0));
        assert_eq!(program_break::brk(0x1000_4000 as *mut u8), 0);
        assert_eq!(BREAK.with(|v| v.get()), 0x1000_4000);
        // Past the limit the kernel returns the old, nonzero break.
        assert_eq!(program_break::brk(0x1001_0000 as *mut u8), -1);
        assert_eq!(ERRNO.with(|v| v.get()), 12);
        assert_eq!(BREAK.with(|v| v.get()), 0x1000_4000);
    }
}

