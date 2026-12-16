//! Safe owner for Breenix libc's POSIX basic regular expression ABI.
use std::{ffi::CString, io, mem::MaybeUninit, ops::Range};

#[repr(C)]
pub struct BasicPattern {
    groups: usize,
    program: *mut std::ffi::c_void,
    flags: i32,
}
#[repr(C)]
struct Match {
    start: isize,
    end: isize,
}
extern "C" {
    fn regcomp(re: *mut BasicPattern, pattern: *const u8, flags: i32) -> i32;
    fn regexec(
        re: *const BasicPattern,
        text: *const u8,
        count: usize,
        result: *mut Match,
        flags: i32,
    ) -> i32;
    fn regfree(re: *mut BasicPattern);
}
impl BasicPattern {
    pub fn compile(s: impl AsRef<[u8]>) -> io::Result<Self> {
        let pattern = CString::new(s.as_ref())?;
        let mut re = MaybeUninit::uninit();
        // SAFETY: the pattern is terminated and success initializes the C object.
        unsafe {
            if regcomp(re.as_mut_ptr(), pattern.as_ptr().cast(), 0) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid regular expression",
                ));
            }
            Ok(re.assume_init())
        }
    }
    pub fn find(&self, text: &[u8], from: usize) -> io::Result<Option<Range<usize>>> {
        if from > text.len() {
            return Ok(None);
        }
        let mut bounds = Match {
            start: from as isize,
            end: text.len() as isize,
        };
        const REG_STARTEND: i32 = 4;
        // SAFETY: STARTEND bounds the input slice. One writable match is supplied.
        match unsafe { regexec(self, text.as_ptr(), 1, &mut bounds, REG_STARTEND) } {
            0 => Ok(Some(bounds.start as usize..bounds.end as usize)),
            1 => Ok(None),
            _ => Err(io::Error::other("regular expression match failed")),
        }
    }
}
impl Drop for BasicPattern {
    fn drop(&mut self) {
        // SAFETY: this value uniquely owns a successful compilation.
        unsafe { regfree(self) }
    }
}
