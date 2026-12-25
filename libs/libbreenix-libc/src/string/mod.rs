//! <string.h> and <strings.h> (ISO C17 7.24, POSIX.1-2024), plus the GNU and BSD
//! extensions BusyBox expects.
//!
//! These are strong definitions; compiler_builtins' weak copies of memcpy, memmove,
//! memset, memcmp, bcmp and strlen lose to them at link time. memcpy, memmove and memset
//! are assembly (mem_asm.rs) so the optimizer cannot recognise their loops as calls to
//! themselves. The remaining loops compare or search, which LLVM does not turn into calls.

mod errtext;
mod mem_asm;
#[cfg(feature = "e6")]
mod dispatch;
#[cfg(feature = "e6")]
pub(crate) use dispatch::initialize;

pub(crate) use errtext::error_text;
pub(crate) use mem_asm::memset;
#[cfg(not(feature = "e6"))]
pub(crate) use mem_asm::{memcpy, memmove};

#[cfg(feature = "e6")]
#[no_mangle]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    (dispatch::table().copy)(dst, src, n)
}

#[cfg(feature = "e6")]
#[no_mangle]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    (dispatch::table().move_bytes)(dst, src, n)
}

use core::ptr::null_mut;

#[inline]
unsafe fn byte(p: *const u8, i: usize) -> u8 {
    *p.add(i)
}

const WORD: usize = size_of::<usize>();
const BYTE_ONES: usize = usize::MAX / 255;
const BYTE_HIGHS: usize = BYTE_ONES << 7;

#[inline(always)]
unsafe fn load_word(p: *const u8) -> usize {
    let word: usize;
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!("mov {word}, [{p}]", p = in(reg) p, word = out(reg) word,
                     options(readonly, nostack, preserves_flags));
    #[cfg(target_arch = "aarch64")]
    core::arch::asm!("ldr {word}, [{p}]", p = in(reg) p, word = out(reg) word,
                     options(readonly, nostack, preserves_flags));
    usize::from_le(word)
}

#[inline]
fn zero_bytes(word: usize) -> usize {
    // The lowest marked byte is the first byte equal to 0. A borrow can mark
    // higher bytes above it; the first-match search reads only the lowest.
    word.wrapping_sub(BYTE_ONES) & !word & BYTE_HIGHS
}

fn lower(c: u8) -> u8 {
    if c.is_ascii_uppercase() { c + 32 } else { c }
}

// ----------------------------------------------------------------------------
// Memory blocks
// ----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    #[cfg(feature = "e6")]
    return (dispatch::table().compare)(a, b, n);
    #[cfg(not(feature = "e6"))]
    memcmp_scalar(a, b, n)
}

unsafe extern "C" fn memcmp_scalar(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while n - i >= WORD {
        let x = load_word(a.add(i));
        let y = load_word(b.add(i));
        let different = x ^ y;
        if different != 0 {
            let first = different.trailing_zeros() & !7;
            return ((x >> first) as u8) as i32 - ((y >> first) as u8) as i32;
        }
        i += WORD;
    }
    while i < n {
        let (x, y) = (byte(a, i), byte(b, i));
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}

#[no_mangle]
pub unsafe extern "C" fn memchr(s: *const u8, c: i32, n: usize) -> *mut u8 {
    #[cfg(feature = "e6")]
    return (dispatch::table().find)(s, c, n);
    #[cfg(not(feature = "e6"))]
    memchr_scalar(s, c, n)
}

unsafe extern "C" fn memchr_scalar(s: *const u8, c: i32, n: usize) -> *mut u8 {
    let c = c as u8;
    let mut i = 0;
    // memchr stops at the first match, and n may exceed the object. Step to a
    // word boundary first: an aligned word lies within one page, so the word
    // holding a match is in the page that holds the match.
    while i < n && s.wrapping_add(i).addr() % WORD != 0 {
        if byte(s, i) == c {
            return s.add(i).cast_mut();
        }
        i += 1;
    }
    let repeated = usize::from(c) * BYTE_ONES;
    while n - i >= WORD {
        let matches = zero_bytes(load_word(s.add(i)) ^ repeated);
        if matches != 0 {
            return s.add(i + matches.trailing_zeros() as usize / 8).cast_mut();
        }
        i += WORD;
    }
    while i < n {
        if byte(s, i) == c {
            return s.add(i) as *mut u8;
        }
        i += 1;
    }
    null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn memrchr(s: *const u8, c: i32, n: usize) -> *mut u8 {
    let c = c as u8;
    let mut i = n;
    while i > 0 {
        i -= 1;
        if byte(s, i) == c {
            return s.add(i) as *mut u8;
        }
    }
    null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn memccpy(dst: *mut u8, src: *const u8, c: i32, n: usize) -> *mut u8 {
    let c = c as u8;
    let mut i = 0;
    while i < n {
        let b = byte(src, i);
        *dst.add(i) = b;
        i += 1;
        if b == c {
            return dst.add(i);
        }
    }
    null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn mempcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    memcpy(dst, src, n).add(n)
}

#[no_mangle]
pub unsafe extern "C" fn memmem(h: *const u8, hn: usize, n: *const u8, nn: usize) -> *mut u8 {
    if nn == 0 {
        return h as *mut u8;
    }
    if nn > hn {
        return null_mut();
    }
    let mut i = 0;
    while i + nn <= hn {
        if byte(h, i) == byte(n, 0) && memcmp(h.add(i), n, nn) == 0 {
            return h.add(i) as *mut u8;
        }
        i += 1;
    }
    null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn bzero(s: *mut u8, n: usize) {
    mem_asm::memset(s, 0, n);
}

#[no_mangle]
pub unsafe extern "C" fn explicit_bzero(s: *mut u8, n: usize) {
    mem_asm::memset(s, 0, n);
    // The stores must happen even though nothing reads them afterwards.
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

#[no_mangle]
pub unsafe extern "C" fn bcopy(src: *const u8, dst: *mut u8, n: usize) {
    memmove(dst, src, n);
}

// ----------------------------------------------------------------------------
// Lengths, copies and concatenation
// ----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    #[cfg(feature = "e6")]
    return (dispatch::table().len)(s);
    #[cfg(not(feature = "e6"))]
    strlen_scalar(s)
}

unsafe extern "C" fn strlen_scalar(s: *const u8) -> usize {
    let mut i = 0;
    while s.wrapping_add(i).addr() % WORD != 0 {
        if byte(s, i) == 0 {
            return i;
        }
        i += 1;
    }
    // An aligned word lies within one page. Use a machine load so Rust
    // does not assume that the bytes past the terminator belong to the object.
    loop {
        let matches = zero_bytes(load_word(s.wrapping_add(i)));
        if matches != 0 {
            return i + matches.trailing_zeros() as usize / 8;
        }
        i += WORD;
    }
}

#[no_mangle]
pub unsafe extern "C" fn strnlen(s: *const u8, max: usize) -> usize {
    let mut i = 0;
    while i < max && byte(s, i) != 0 {
        i += 1;
    }
    i
}

#[no_mangle]
pub unsafe extern "C" fn stpcpy(dst: *mut u8, src: *const u8) -> *mut u8 {
    let n = strlen(src);
    memcpy(dst, src, n + 1);
    dst.add(n)
}

#[no_mangle]
pub unsafe extern "C" fn strcpy(dst: *mut u8, src: *const u8) -> *mut u8 {
    stpcpy(dst, src);
    dst
}

#[no_mangle]
pub unsafe extern "C" fn stpncpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let len = strnlen(src, n);
    memcpy(dst, src, len);
    mem_asm::memset(dst.add(len), 0, n - len);
    dst.add(len)
}

#[no_mangle]
pub unsafe extern "C" fn strncpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    stpncpy(dst, src, n);
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strcat(dst: *mut u8, src: *const u8) -> *mut u8 {
    stpcpy(dst.add(strlen(dst)), src);
    dst
}

#[no_mangle]
pub unsafe extern "C" fn strncat(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let end = dst.add(strlen(dst));
    let len = strnlen(src, n);
    memcpy(end, src, len);
    *end.add(len) = 0;
    dst
}

/// Copies at most size-1 bytes and always terminates when size > 0; returns strlen(src).
#[no_mangle]
pub unsafe extern "C" fn strlcpy(dst: *mut u8, src: *const u8, size: usize) -> usize {
    let len = strlen(src);
    if size > 0 {
        let n = len.min(size - 1);
        memcpy(dst, src, n);
        *dst.add(n) = 0;
    }
    len
}

/// Appends to a terminated dst of buffer size `size`; returns the length it tried to make.
#[no_mangle]
pub unsafe extern "C" fn strlcat(dst: *mut u8, src: *const u8, size: usize) -> usize {
    let dlen = strnlen(dst, size);
    if dlen == size {
        return size + strlen(src);
    }
    dlen + strlcpy(dst.add(dlen), src, size - dlen)
}

#[no_mangle]
pub unsafe extern "C" fn strdup(s: *const u8) -> *mut u8 {
    strndup(s, usize::MAX)
}

#[no_mangle]
pub unsafe extern "C" fn strndup(s: *const u8, n: usize) -> *mut u8 {
    let len = strnlen(s, n);
    let p = crate::stdlib::malloc::malloc(len + 1);
    if !p.is_null() {
        memcpy(p, s, len);
        *p.add(len) = 0;
    }
    p
}

// ----------------------------------------------------------------------------
// Comparison
// ----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn strcmp(a: *const u8, b: *const u8) -> i32 {
    strncmp(a, b, usize::MAX)
}

#[no_mangle]
pub unsafe extern "C" fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let (x, y) = (byte(a, i), byte(b, i));
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn strcasecmp(a: *const u8, b: *const u8) -> i32 {
    strncasecmp(a, b, usize::MAX)
}

#[no_mangle]
pub unsafe extern "C" fn strncasecmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let (x, y) = (lower(byte(a, i)), lower(byte(b, i)));
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

/// In the C and POSIX locales collation is byte order; in C.UTF-8 it is code point order,
/// which UTF-8 preserves under byte comparison. en_US.UTF-8 has code point order here too: the
/// order of a language is in the commands, not in this library.
#[no_mangle]
pub unsafe extern "C" fn strcoll(a: *const u8, b: *const u8) -> i32 {
    strcmp(a, b)
}

/// The transformed string is the string itself, since strcoll is strcmp.
#[no_mangle]
pub unsafe extern "C" fn strxfrm(dst: *mut u8, src: *const u8, n: usize) -> usize {
    let len = strlen(src);
    if len < n {
        memcpy(dst, src, len + 1);
    }
    len
}

// ----------------------------------------------------------------------------
// Search
// ----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn strchrnul(s: *const u8, c: i32) -> *mut u8 {
    let c = c as u8;
    let mut i = 0;
    loop {
        let b = byte(s, i);
        if b == c || b == 0 {
            return s.add(i) as *mut u8;
        }
        i += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn strchr(s: *const u8, c: i32) -> *mut u8 {
    let p = strchrnul(s, c);
    if *p == c as u8 { p } else { null_mut() }
}

#[no_mangle]
pub unsafe extern "C" fn strrchr(s: *const u8, c: i32) -> *mut u8 {
    memrchr(s, c, strlen(s) + 1)
}

#[no_mangle]
pub unsafe extern "C" fn index(s: *const u8, c: i32) -> *mut u8 {
    strchr(s, c)
}

#[no_mangle]
pub unsafe extern "C" fn rindex(s: *const u8, c: i32) -> *mut u8 {
    strrchr(s, c)
}

/// A 256-bit membership set of the bytes of a terminated string.
struct ByteSet([u64; 4]);

impl ByteSet {
    unsafe fn of(set: *const u8) -> Self {
        let mut bits = [0u64; 4];
        let mut i = 0;
        loop {
            let b = byte(set, i);
            if b == 0 {
                break;
            }
            bits[(b >> 6) as usize] |= 1 << (b & 63);
            i += 1;
        }
        ByteSet(bits)
    }
    fn has(&self, b: u8) -> bool {
        self.0[(b >> 6) as usize] & (1 << (b & 63)) != 0
    }
}

#[no_mangle]
pub unsafe extern "C" fn strspn(s: *const u8, accept: *const u8) -> usize {
    let set = ByteSet::of(accept);
    let mut i = 0;
    while byte(s, i) != 0 && set.has(byte(s, i)) {
        i += 1;
    }
    i
}

#[no_mangle]
pub unsafe extern "C" fn strcspn(s: *const u8, reject: *const u8) -> usize {
    let set = ByteSet::of(reject);
    let mut i = 0;
    while byte(s, i) != 0 && !set.has(byte(s, i)) {
        i += 1;
    }
    i
}

#[no_mangle]
pub unsafe extern "C" fn strpbrk(s: *const u8, accept: *const u8) -> *mut u8 {
    let p = s.add(strcspn(s, accept));
    if *p == 0 { null_mut() } else { p as *mut u8 }
}

#[no_mangle]
pub unsafe extern "C" fn strstr(h: *const u8, n: *const u8) -> *mut u8 {
    memmem(h, strlen(h), n, strlen(n))
}

#[no_mangle]
pub unsafe extern "C" fn strcasestr(h: *const u8, n: *const u8) -> *mut u8 {
    let nn = strlen(n);
    let mut p = h;
    loop {
        if strncasecmp(p, n, nn) == 0 {
            return p as *mut u8;
        }
        if *p == 0 {
            return null_mut();
        }
        p = p.add(1);
    }
}

#[no_mangle]
pub unsafe extern "C" fn strtok_r(s: *mut u8, delim: *const u8, save: *mut *mut u8) -> *mut u8 {
    let mut p = if s.is_null() { *save } else { s };
    if p.is_null() {
        return null_mut();
    }
    p = p.add(strspn(p, delim));
    if *p == 0 {
        *save = null_mut();
        return null_mut();
    }
    let end = p.add(strcspn(p, delim));
    if *end == 0 {
        *save = null_mut();
    } else {
        *end = 0;
        *save = end.add(1);
    }
    p
}

static mut STRTOK_SAVE: *mut u8 = null_mut();

#[no_mangle]
pub unsafe extern "C" fn strtok(s: *mut u8, delim: *const u8) -> *mut u8 {
    strtok_r(s, delim, core::ptr::addr_of_mut!(STRTOK_SAVE))
}

/// BSD strsep: splits at the first delimiter, which may leave empty tokens.
#[no_mangle]
pub unsafe extern "C" fn strsep(sp: *mut *mut u8, delim: *const u8) -> *mut u8 {
    let s = *sp;
    if s.is_null() {
        return null_mut();
    }
    let end = s.add(strcspn(s, delim));
    if *end == 0 {
        *sp = null_mut();
    } else {
        *end = 0;
        *sp = end.add(1);
    }
    s
}

// ----------------------------------------------------------------------------
// strings.h bit search
// ----------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn ffs(i: i32) -> i32 {
    ffsll(i as u32 as i64)
}

#[no_mangle]
pub extern "C" fn ffsl(i: i64) -> i32 {
    ffsll(i)
}

#[no_mangle]
pub extern "C" fn ffsll(i: i64) -> i32 {
    if i == 0 { 0 } else { i.trailing_zeros() as i32 + 1 }
}

// ----------------------------------------------------------------------------
// Error and signal text
// ----------------------------------------------------------------------------

/// Writes "Unknown error <n>" (or another prefix) into buf, terminated.
fn unknown_text(prefix: &[u8], n: i32, buf: &mut [u8; 32]) -> usize {
    let mut len = prefix.len();
    buf[..len].copy_from_slice(prefix);
    let mut digits = [0u8; 11];
    let mut d = 0;
    let mut v = (n as i64).unsigned_abs();
    loop {
        digits[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    if n < 0 {
        buf[len] = b'-';
        len += 1;
    }
    while d > 0 {
        d -= 1;
        buf[len] = digits[d];
        len += 1;
    }
    buf[len] = 0;
    len
}

static mut STRERROR_BUF: [u8; 32] = [0; 32];

#[no_mangle]
pub unsafe extern "C" fn strerror(errnum: i32) -> *mut u8 {
    match errtext::error_cstr(errnum) {
        Some(t) => t.as_ptr() as *mut u8,
        None => {
            let buf = &mut *core::ptr::addr_of_mut!(STRERROR_BUF);
            unknown_text(b"Unknown error ", errnum, buf);
            buf.as_mut_ptr()
        }
    }
}

/// XSI strerror_r: 0, EINVAL for an unknown number (the buffer still says so), or
/// ERANGE when the text does not fit (the buffer holds as much as fits, terminated).
#[no_mangle]
pub unsafe extern "C" fn strerror_r(errnum: i32, buf: *mut u8, len: usize) -> i32 {
    let mut tmp = [0u8; 32];
    let (text, status): (&[u8], i32) = match error_text(errnum) {
        Some(t) => (t.as_bytes(), 0),
        None => {
            let n = unknown_text(b"Unknown error ", errnum, &mut tmp);
            (&tmp[..n], super::stdlib::EINVAL)
        }
    };
    if len == 0 {
        return super::stdlib::ERANGE;
    }
    let n = text.len().min(len - 1);
    memcpy(buf, text.as_ptr(), n);
    *buf.add(n) = 0;
    if n < text.len() { super::stdlib::ERANGE } else { status }
}

/// The name glibc-targeted Rust std uses for the XSI strerror_r.
#[no_mangle]
pub unsafe extern "C" fn __xpg_strerror_r(errnum: i32, buf: *mut u8, len: usize) -> i32 {
    strerror_r(errnum, buf, len)
}

static mut STRSIGNAL_BUF: [u8; 32] = [0; 32];

#[no_mangle]
pub unsafe extern "C" fn strsignal(sig: i32) -> *mut u8 {
    match errtext::signal_text(sig) {
        Some(t) => t.as_ptr() as *mut u8,
        None => {
            let buf = &mut *core::ptr::addr_of_mut!(STRSIGNAL_BUF);
            unknown_text(b"Unknown signal ", sig, buf);
            buf.as_mut_ptr()
        }
    }
}

// ----------------------------------------------------------------------------
// The locale_t forms: every Breenix locale collates by code point, folds case only
// for ASCII, and reports errors in the same text, so the locale changes nothing.
// ----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn strcoll_l(a: *const u8, b: *const u8, _loc: *mut core::ffi::c_void) -> i32 {
    strcoll(a, b)
}

#[no_mangle]
pub unsafe extern "C" fn strxfrm_l(dst: *mut u8, src: *const u8, n: usize, _loc: *mut core::ffi::c_void) -> usize {
    strxfrm(dst, src, n)
}

#[no_mangle]
pub unsafe extern "C" fn strerror_l(errnum: i32, _loc: *mut core::ffi::c_void) -> *mut u8 {
    // POSIX permits EINVAL for an unknown number; immutable text avoids the
    // process-global scratch buffer used by strerror.
    match errtext::error_cstr(errnum) {
        Some(t) => t.as_ptr() as *mut u8,
        None => {
            crate::pthread::set_errno(crate::stdlib::EINVAL);
            b"Unknown error\0".as_ptr() as *mut u8
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn strcasecmp_l(a: *const u8, b: *const u8, _loc: *mut core::ffi::c_void) -> i32 {
    strcasecmp(a, b)
}

#[no_mangle]
pub unsafe extern "C" fn strncasecmp_l(a: *const u8, b: *const u8, n: usize, _loc: *mut core::ffi::c_void) -> i32 {
    strncasecmp(a, b, n)
}

// ----------------------------------------------------------------------------
// strverscmp (GNU): orders version strings, comparing digit runs by value, as the
// Linux strverscmp(3) page describes. A run longer than one digit that starts with 0
// reads as a fraction: such runs sort before plain numbers, more leading zeros sort
// first, and equal zeros compare the remaining digits as text. So
// 000 < 00 < 01 < 010 < 09 < 0 < 1 < 9 < 10.
// ----------------------------------------------------------------------------

unsafe fn digit_run(s: *const u8, from: usize) -> usize {
    let mut n = 0;
    while byte(s, from + n).is_ascii_digit() {
        n += 1;
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strverscmp(a: *const u8, b: *const u8) -> i32 {
    let mut i = 0;
    while byte(a, i) == byte(b, i) {
        if byte(a, i) == 0 {
            return 0;
        }
        i += 1;
    }
    let diff = byte(a, i) as i32 - byte(b, i) as i32;
    // The digit runs that contain, start at or end at the first difference.
    let mut j = i;
    while j > 0 && byte(a, j - 1).is_ascii_digit() {
        j -= 1;
    }
    let (na, nb) = (digit_run(a, j), digit_run(b, j));
    if na == 0 || nb == 0 {
        return diff;
    }
    let (ra, rb) = (core::slice::from_raw_parts(a.add(j), na), core::slice::from_raw_parts(b.add(j), nb));
    let fraction = |r: &[u8]| r.len() > 1 && r[0] == b'0';
    let order = match (fraction(ra), fraction(rb)) {
        (false, false) => na.cmp(&nb).then(ra.cmp(rb)),
        (true, false) => core::cmp::Ordering::Less,
        (false, true) => core::cmp::Ordering::Greater,
        (true, true) => {
            let zeros = |r: &[u8]| r.iter().take_while(|&&c| c == b'0').count();
            let (za, zb) = (zeros(ra), zeros(rb));
            zb.cmp(&za).then(ra[za..].cmp(&rb[zb..]))
        }
    };
    match order {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => diff,
    }
}
