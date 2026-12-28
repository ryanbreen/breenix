//! /dev/kmsg record boundaries, overwrite recovery and seek errors follow
//! https://www.kernel.org/doc/Documentation/ABI/testing/dev-kmsg.
//! The ring owns the wire format and the syslog(2) clear position.
use crate::log_buffer;
use crate::syscall::{
    errno::{EINVAL, ESPIPE},
    fs::{SEEK_END, SEEK_SET},
};
use core::sync::atomic::{AtomicU64, Ordering};

// Breenix audit contract (suite_users_accounts). Credentials::may grants
// root read/write and denies both to non-root users, including group 0.
pub(crate) const MODE: u32 = 0o200;

// Linux lseek(2), numeric ABI from rust-lang libc 0.2.191 linux/mod.rs.
const SEEK_DATA: i32 = 3;

pub(crate) fn open(cursor: &AtomicU64) {
    cursor.store(log_buffer::oldest_cursor(), Ordering::Release);
}

pub(crate) fn ready(cursor: &AtomicU64) -> bool {
    log_buffer::record_ready(cursor.load(Ordering::Acquire))
}

pub(crate) fn seek(cursor: &AtomicU64, offset: i64, whence: i32) -> Result<u64, i32> {
    if offset != 0 {
        return Err(ESPIPE);
    }
    let position = match whence {
        SEEK_SET => log_buffer::oldest_cursor(),
        SEEK_END => log_buffer::end_cursor(),
        SEEK_DATA => log_buffer::clear_cursor(),
        _ => return Err(EINVAL),
    };
    cursor.store(position, Ordering::Release);
    // Records may be there to read again, for whoever waits on a dup(2) of it.
    log_buffer::wake_readers();
    Ok(0)
}

pub(crate) fn read(cursor: &AtomicU64, dst: &mut [u8]) -> Result<usize, i32> {
    // Stage privately. Only the winner consumes this record or reports this
    // overrun. A concurrent dup(2) reader or seek can change our starting point.
    loop {
        let start = cursor.load(Ordering::Acquire);
        let mut next = start;
        let result = log_buffer::read_record(&mut next, dst);
        if cursor
            .compare_exchange(start, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return result;
        }
    }
}

pub(crate) fn read_with_status(
    cursor: &AtomicU64,
    dst: &mut [u8],
    nonblocking: bool,
    mut wait: impl FnMut() -> Result<(), u64>,
) -> Result<usize, u64> {
    loop {
        match read(cursor, dst) {
            Err(crate::syscall::errno::EAGAIN) if !nonblocking => wait()?,
            result => return result.map_err(|error| error as u64),
        }
    }
}

// Keep the existing bounded, single-line audit policy and echo in one
// place. A separate log::info! here would publish the same message twice.
pub(crate) use crate::log_buffer::write_user as write;
