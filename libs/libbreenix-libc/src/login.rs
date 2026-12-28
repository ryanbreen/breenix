//! getlogin and getlogin_r (POSIX.1-2024 XSH getlogin()): the user name that the
//! login records give for the caller's terminal. A record is `struct utmp` of
//! utmp(5), as login writes it to /run/utmp.

use core::ptr::null_mut;

use crate::pthread::{errno, set_errno};
use crate::pwd::Database;

const ENOENT: i32 = 2;
const ERANGE: i32 = 34;
/// The size of a record with 32-bit times, and with 64-bit ones.
const RECORDS: [usize; 2] = [384, 400];
const USER_PROCESS: i16 = 7;
/// ut_line and ut_user, each 32 bytes, padded with null bytes.
const LINE: usize = 8;
const USER: usize = 44;
const FIELD: usize = 32;
/// LOGIN_NAME_MAX of <limits.h>.
const NAME: usize = 256;

fn text(field: &[u8]) -> &[u8] {
    &field[..field.iter().position(|&b| b == 0).unwrap_or(field.len())]
}

/// The name of the user process on `line` in the login records `data`.
fn user<'a>(data: &'a [u8], line: &[u8]) -> Option<&'a [u8]> {
    // Every record of a file has one size, and a length that both sizes divide
    // is settled by where the types are plausible.
    let fits = |size: &usize| {
        data.len() % size == 0 && data.chunks_exact(*size).all(|r| (0..=9).contains(&i16::from_ne_bytes([r[0], r[1]])))
    };
    let size = *RECORDS.iter().find(|size| fits(size))?;
    data.chunks_exact(size)
        .find(|r| i16::from_ne_bytes([r[0], r[1]]) == USER_PROCESS && text(&r[LINE..LINE + FIELD]) == line)
        .map(|r| text(&r[USER..USER + FIELD]))
        .filter(|name| !name.is_empty())
}

/// The terminal of the caller's standard streams, without its /dev/.
unsafe fn terminal(path: &mut [u8; 256]) -> Result<&[u8], i32> {
    let mut error = 0;
    for fd in 0..3 {
        match crate::unistd::ttyname_r(fd, path.as_mut_ptr(), path.len()) {
            0 => {
                let path = text(path);
                return Ok(path.strip_prefix(b"/dev/").unwrap_or(path));
            }
            e if fd == 0 => error = e,
            _ => {}
        }
    }
    Err(error)
}

#[no_mangle]
pub unsafe extern "C" fn getlogin_r(name: *mut u8, len: usize) -> i32 {
    let saved = errno();
    let result = (|| {
        let mut path = [0; 256];
        let line = terminal(&mut path)?;
        let mut records = Database::open(b"/run/utmp\0")?;
        let status = match user(records.bytes(), line) {
            None => Err(ENOENT),
            Some(user) if user.len() >= len => Err(ERANGE),
            Some(user) => {
                core::ptr::copy_nonoverlapping(user.as_ptr(), name, user.len());
                *name.add(user.len()) = 0;
                Ok(())
            }
        };
        records.close();
        status
    })();
    set_errno(saved);
    result.err().unwrap_or(0)
}

static mut LOGIN: [u8; NAME] = [0; NAME];

#[no_mangle]
pub unsafe extern "C" fn getlogin() -> *mut u8 {
    let name = core::ptr::addr_of_mut!(LOGIN).cast();
    match getlogin_r(name, NAME) {
        0 => name,
        e => {
            set_errno(e);
            null_mut()
        }
    }
}
