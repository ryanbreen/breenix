//! Static executable enumeration, from LSB Core 5.0 and the ELF gABI.
#![deny(unsafe_op_in_unsafe_fn)]

use core::ffi::{c_char, c_int, c_ulonglong, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering::{AcqRel, Acquire}};

use crate::pthread;

// ELF gABI, Program Header and Thread-Local Storage.
const PT_TLS: u32 = 7;
// System V AMD64 psABI, Auxiliary Vector (also used by Breenix on AArch64).
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;

#[repr(C)]
pub(crate) struct Elf64Phdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

// LSB Core 5.0, Generic Part dl_iterate_phdr and AMD64 §10.3.20.
#[repr(C)]
pub(crate) struct DlPhdrInfo {
    pub dlpi_addr: u64,
    pub dlpi_name: *const c_char,
    pub dlpi_phdr: *const Elf64Phdr,
    pub dlpi_phnum: u16,
    pub dlpi_adds: c_ulonglong,
    pub dlpi_subs: c_ulonglong,
    pub dlpi_tls_modid: usize,
    pub dlpi_tls_data: *mut c_void,
}

/// The message for a program that asks a static executable for more objects.
const STATIC: &core::ffi::CStr = c"this program is statically linked, and cannot load or search a shared object";

/// Marks the threads whose last failure dlerror has not told yet. The key is made by the first
/// failure, so that a program that opens nothing pays nothing for it.
static UNTOLD: AtomicU32 = AtomicU32::new(NO_KEY);
const NO_KEY: u32 = u32::MAX;

/// Fail, with the message for dlerror.
fn refuse() {
    let mut key = UNTOLD.load(Acquire);
    if key == NO_KEY {
        // SAFETY: the key's place is a live local, and nothing else has a new key yet.
        unsafe {
            if pthread::pthread_key_create(&mut key, None) != 0 {
                return;
            }
            if let Err(first) = UNTOLD.compare_exchange(NO_KEY, key, AcqRel, Acquire) {
                pthread::pthread_key_delete(key);
                key = first;
            }
        }
    }
    // SAFETY: the key is live, and its value is only compared with null.
    unsafe { pthread::pthread_setspecific(key, STATIC.as_ptr().cast_mut().cast()) };
}

/// POSIX.1-2024 dlopen(). A program linked with this library has no dynamic
/// linker and no table of its own symbols, so there is nothing to open, not
/// even the program itself (a null name).
#[cfg_attr(not(test), no_mangle)]
pub(crate) extern "C" fn dlopen(_name: *const c_char, _mode: c_int) -> *mut c_void {
    refuse();
    ptr::null_mut()
}

#[cfg_attr(not(test), no_mangle)]
pub(crate) extern "C" fn dlsym(_handle: *mut c_void, _name: *const c_char) -> *mut c_void {
    refuse();
    ptr::null_mut()
}

#[cfg_attr(not(test), no_mangle)]
pub(crate) extern "C" fn dlclose(_handle: *mut c_void) -> c_int {
    refuse();
    -1
}

/// The thread's last failure, once.
#[cfg_attr(not(test), no_mangle)]
pub(crate) extern "C" fn dlerror() -> *mut c_char {
    let key = UNTOLD.load(Acquire);
    // SAFETY: a key other than NO_KEY is live, and a thread's value for it is null or STATIC.
    unsafe {
        if key == NO_KEY || pthread::pthread_getspecific(key).is_null() {
            return ptr::null_mut();
        }
        pthread::pthread_setspecific(key, ptr::null_mut());
    }
    STATIC.as_ptr().cast_mut()
}

type Callback = unsafe extern "C" fn(*mut DlPhdrInfo, usize, *mut c_void) -> c_int;

/// Visit the main executable of a statically linked process.
///
/// # Safety
///
/// The callback must be callable with the supplied context. Its record pointer
/// is valid for the duration of the callback.
#[cfg_attr(not(test), no_mangle)]
pub(crate) unsafe extern "C" fn dl_iterate_phdr(callback: Callback, data: *mut c_void) -> c_int {
    let (Some(address), Some(count)) = (
        crate::crt::auxv_entry(AT_PHDR),
        crate::crt::auxv_entry(AT_PHNUM),
    ) else {
        return 0;
    };
    let Ok(count) = u16::try_from(count) else {
        return 0;
    };
    let phdr = address as *const Elf64Phdr;
    if phdr.is_null()
        || !phdr.is_aligned()
        || count == 0
        || crate::crt::auxv_entry(AT_PHENT)
            .is_some_and(|size| size != size_of::<Elf64Phdr>() as u64)
    {
        return 0;
    }

    // SAFETY: the executable's auxiliary vector gives the address and element
    // count of its mapped ELF64 program header table.
    let headers = unsafe { core::slice::from_raw_parts(phdr, usize::from(count)) };
    let has_tls = headers.iter().any(|header| header.p_type == PT_TLS);
    let mut info = DlPhdrInfo {
        dlpi_addr: 0,
        dlpi_name: c"".as_ptr(),
        dlpi_phdr: phdr,
        dlpi_phnum: count,
        dlpi_adds: 1,
        dlpi_subs: 0,
        dlpi_tls_modid: usize::from(has_tls),
        dlpi_tls_data: if has_tls {
            crate::pthread::static_tls_data()
        } else {
            ptr::null_mut()
        },
    };
    // SAFETY: the caller supplies the callback and context, and info is live.
    unsafe { callback(&mut info, size_of::<DlPhdrInfo>(), data) }
}
