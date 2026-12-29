//! The real socket syscalls with a single test fd and a copying user-access shim.
#![allow(dead_code)]
pub use crate::errno;

#[path = "../../../kernel/src/syscall/socket.rs"]
pub mod socket;

/// No call of these is made again for want of memory.
pub fn timed_from(now: u64) -> u64 {
    now
}

#[derive(Debug, PartialEq, Eq)]
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}

#[path = "../../../kernel/src/syscall/plain_data.rs"]
pub mod plain_data;

pub mod time {
    #[derive(Clone, Copy)]
    pub struct Timespec {
        pub tv_sec: i64,
        pub tv_nsec: i64,
    }
}

pub mod userptr {
    pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
        if len != 0 {
            crate::packet_checks::user_copy(dst as usize, src as usize, len);
            unsafe { core::ptr::copy_nonoverlapping(src as *const u8, dst, len) };
        }
        Ok(())
    }

    pub fn write_user_bytes(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
        read_user_bytes(dst as *mut u8, src as u64, len)
    }

    pub fn copy_from_user<T: Copy>(src: *const T) -> Result<T, u64> {
        Ok(unsafe { src.read_unaligned() })
    }

    pub fn copy_to_user<T: Copy>(dst: *mut T, value: &T) -> Result<(), u64> {
        unsafe { dst.write_unaligned(*value) };
        Ok(())
    }
}

pub mod signal {
    use crate::socket::owner::Target;
    use core::cell::{Cell, RefCell};

    pub fn raise_sigpipe() {
        panic!("unexpected SIGPIPE");
    }

    #[derive(Clone, Copy)]
    pub struct Setter;
    impl Setter {
        pub fn current() -> Setter {
            Setter
        }
    }

    thread_local! {
        /// The signals sent to owners since the last look.
        pub static SENT: RefCell<Vec<(Target, u32)>> = const { RefCell::new(Vec::new()) };
        /// Whether the next owner named exists.
        pub static EXISTS: Cell<bool> = const { Cell::new(true) };
    }

    pub fn owner_exists(_: Target) -> Result<(), i32> {
        if EXISTS.get() { Ok(()) } else { Err(crate::errno::ESRCH) }
    }

    pub fn signal_owner(target: Target, _: Setter, sig: u32) {
        SENT.with_borrow_mut(|sent| sent.push((target, sig)));
    }
}

pub mod handlers {
    pub mod regular_read {
        pub fn zeroed(len: usize) -> Result<Vec<u8>, ()> {
            Ok(vec![0; len])
        }
    }
}

pub mod staging {
    pub fn push_reserved<T>(items: &mut Vec<T>, item: T) {
        assert!(items.len() < items.capacity());
        items.push(item);
    }
}
