//! brk and sbrk over the kernel's program-break call.

/// Change the program break (heap end). The kernel returns the new break,
/// which is `addr` exactly, or the unchanged break when it refuses.
#[no_mangle]
pub unsafe extern "C" fn brk(addr: *mut u8) -> i32 {
    let result = libbreenix::memory::brk(addr as u64);

    if result != addr as u64 && !addr.is_null() {
        crate::pthread::set_errno(libbreenix::Errno::ENOMEM as i32);
        -1
    } else {
        0
    }
}

/// Allocate memory by moving the program break.
#[no_mangle]
pub unsafe extern "C" fn sbrk(increment: isize) -> *mut u8 {
    if increment == 0 {
        return libbreenix::memory::get_brk() as *mut u8;
    }

    if increment < 0 {
        crate::pthread::set_errno(libbreenix::Errno::EINVAL as i32);
        return usize::MAX as *mut u8;
    }

    let result = libbreenix::memory::sbrk(increment as usize);

    if result.is_null() {
        crate::pthread::set_errno(libbreenix::Errno::ENOMEM as i32);
        usize::MAX as *mut u8
    } else {
        result
    }
}
