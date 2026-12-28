//! Thread-local data of the hosted AArch64 shared libc: static templates for
//! the initial load set, and blocks made on first use for what dlopen adds.

#![deny(unsafe_op_in_unsafe_fn)]

use super::{descriptor_from_tp, Thread, RUNTIME_READY};
use crate::tls_module::{TlsModule, LATE_MODULE_SHIFT, MAX_TLS_MODULES};
use crate::tls_variant_i::StaticTls;
use core::ffi::{c_void, CStr};
use core::mem::{offset_of, MaybeUninit};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering::{Acquire, Release}};

#[path = "dtv.rs"]
mod dtv;
pub(super) use dtv::Dtv;
use dtv::TlsIndex;

static mut TEMPLATES: [MaybeUninit<TlsModule>; MAX_TLS_MODULES] =
    [MaybeUninit::uninit(); MAX_TLS_MODULES];
/// Where each static module lies from the thread pointer.
static mut OFFSETS: [usize; MAX_TLS_MODULES] = [0; MAX_TLS_MODULES];
static mut LAYOUT: StaticTls = StaticTls::new();
/// The modules of the initial load set, which come first in the table.
static STATIC_COUNT: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// Append templates in the order of their module IDs. The interpreter does so
/// once before the first thread is allocated, for the initial load set. It does
/// so again for each dlopen that brings some, under its lock and before their
/// objects are published.
#[no_mangle]
pub unsafe extern "C" fn __breenix_libc_register_tls(
    modules: *const TlsModule,
    count: usize,
) -> i32 {
    let start = COUNT.load(Acquire);
    let late = RUNTIME_READY.load(Acquire);
    if modules.is_null() || count == 0 || count > MAX_TLS_MODULES - start || (!late && start != 0) {
        return crate::EINVAL;
    }
    // SAFETY: the loader supplies count initialized templates.
    let templates = unsafe { core::slice::from_raw_parts(modules, count) };
    let mut layout = StaticTls::new();
    for (index, &template) in templates.iter().enumerate() {
        if template.file_size > template.mem_size
            || (template.file_size != 0 && template.image.is_null())
            || template.mem_size >> LATE_MODULE_SHIFT != 0
            || !template.align.is_power_of_two()
        {
            return crate::EINVAL;
        }
        if !late {
            let Some(offset) = layout.push(template) else {
                return crate::EINVAL;
            };
            // SAFETY: no thread exists yet, and index is below the table's length.
            unsafe { OFFSETS[index] = offset };
        }
    }
    // SAFETY: count fits in the uninitialized suffix after start.
    let table = unsafe { ptr::addr_of_mut!(TEMPLATES).cast::<TlsModule>().add(start) };
    // SAFETY: the interpreter is the sole writer to this unpublished suffix.
    unsafe { ptr::copy_nonoverlapping(modules, table, count) };
    if !late {
        // SAFETY: this registration runs before any thread exists.
        unsafe { LAYOUT = layout };
        STATIC_COUNT.store(count, Release);
    }
    COUNT.store(start + count, Release);
    0
}

pub(super) fn layout() -> Option<StaticTls> {
    if STATIC_COUNT.load(Acquire) == 0 {
        return None;
    }
    // SAFETY: the initial registration published this immutable layout.
    Some(unsafe { LAYOUT })
}

fn templates() -> &'static [TlsModule] {
    let count = COUNT.load(Acquire);
    // SAFETY: the interpreter published exactly count immutable entries.
    unsafe { core::slice::from_raw_parts(ptr::addr_of!(TEMPLATES).cast(), count) }
}

/// The offset of module `index`, from 0, if it is a static one.
fn static_offset(index: usize) -> Option<usize> {
    // SAFETY: the offsets of static modules do not change once they are published.
    (index < STATIC_COUNT.load(Acquire)).then(|| unsafe { OFFSETS[index] })
}

/// The calling thread's control area is writable and starts zero-filled.
pub(super) unsafe fn initialize(tp: *mut u8) {
    for (index, template) in templates().iter().enumerate() {
        let Some(offset) = static_offset(index) else {
            break;
        };
        if template.file_size != 0 {
            // SAFETY: the shared layout placed this template within the control area.
            let destination = unsafe { tp.add(offset) };
            // SAFETY: the relocated tdata mapping is readable and disjoint from the thread.
            unsafe { ptr::copy_nonoverlapping(template.image, destination, template.file_size) };
        }
    }
}

/// The calling thread's descriptor, or null before the runtime starts.
fn thread() -> *mut Thread {
    if !RUNTIME_READY.load(Acquire) {
        return ptr::null_mut();
    }
    // SAFETY: each initialized thread has its own libc descriptor.
    unsafe { descriptor_from_tp() }
}

/// The thread's copy, or null for a late module that it has not used.
pub(crate) fn tls_data(module: usize) -> *mut c_void {
    let thread = thread();
    let Some(index) = module.checked_sub(1).filter(|_| !thread.is_null()) else {
        return ptr::null_mut();
    };
    if let Some(offset) = static_offset(index) {
        // SAFETY: the live descriptor holds this thread's ABI thread pointer.
        return (unsafe { (*thread).tp } + offset) as *mut c_void;
    }
    // SAFETY: only this thread accesses its DTV slots.
    let dtv = unsafe { &(*thread).dtv };
    dtv.blocks.get(index).copied().unwrap_or(ptr::null_mut()).cast()
}

const DTV: usize = offset_of!(Thread, dtv);
// One MOVZ holds the offset.
const _: () = assert!(DTV <= 0xffff);

/// The resolver of a TLS descriptor (AAELF64 §5.7.11) for a module that dlopen
/// added. The descriptor's second word has the module's index, from 0, above
/// LATE_MODULE_SHIFT, and the offset of the variable below. The answer in x0 is
/// the variable's distance from TPIDR_EL0. The caller expects every other
/// register as it was.
#[no_mangle]
#[unsafe(naked)]
pub unsafe extern "C" fn __breenix_libc_tlsdesc(descriptor: *const usize) -> usize {
    core::arch::naked_asm!(
        "stp x1, x2, [sp, #-32]!",
        "stp x3, x4, [sp, #16]",
        "mrs x1, tpidr_el0",
        // The thread's descriptor is in the first word of its control block.
        "ldr x2, [x1]",
        "cbz x2, 2f",
        "mov x4, #{dtv}",
        "add x2, x2, x4",
        "ldr x3, [x0, #8]",
        "lsr x4, x3, #{shift}",
        "ldr x2, [x2, x4, lsl #3]",
        "cbz x2, 2f",
        "and x3, x3, #{offset}",
        "add x2, x2, x3",
        "sub x0, x2, x1",
        "ldp x3, x4, [sp, #16]",
        "ldp x1, x2, [sp], #32",
        "ret",
        // This thread's first use. A Rust function changes the registers that
        // a call may change, so they are kept here: x1 to x18, the link
        // register, the flags, the floating-point status, and all of q0 to
        // q31, whose upper halves no function keeps.
        "2:",
        "ldp x3, x4, [sp, #16]",
        "ldp x1, x2, [sp], #32",
        "sub sp, sp, #688",
        "stp x29, x30, [sp]",
        "mov x29, sp",
        "stp x1, x2, [sp, #16]",
        "stp x3, x4, [sp, #32]",
        "stp x5, x6, [sp, #48]",
        "stp x7, x8, [sp, #64]",
        "stp x9, x10, [sp, #80]",
        "stp x11, x12, [sp, #96]",
        "stp x13, x14, [sp, #112]",
        "stp x15, x16, [sp, #128]",
        "stp x17, x18, [sp, #144]",
        "mrs x1, nzcv",
        "mrs x2, fpsr",
        "stp x1, x2, [sp, #160]",
        "stp q0, q1, [sp, #176]",
        "stp q2, q3, [sp, #208]",
        "stp q4, q5, [sp, #240]",
        "stp q6, q7, [sp, #272]",
        "stp q8, q9, [sp, #304]",
        "stp q10, q11, [sp, #336]",
        "stp q12, q13, [sp, #368]",
        "stp q14, q15, [sp, #400]",
        "stp q16, q17, [sp, #432]",
        "stp q18, q19, [sp, #464]",
        "stp q20, q21, [sp, #496]",
        "stp q22, q23, [sp, #528]",
        "stp q24, q25, [sp, #560]",
        "stp q26, q27, [sp, #592]",
        "stp q28, q29, [sp, #624]",
        "stp q30, q31, [sp, #656]",
        "bl {first_use}",
        "ldp q0, q1, [sp, #176]",
        "ldp q2, q3, [sp, #208]",
        "ldp q4, q5, [sp, #240]",
        "ldp q6, q7, [sp, #272]",
        "ldp q8, q9, [sp, #304]",
        "ldp q10, q11, [sp, #336]",
        "ldp q12, q13, [sp, #368]",
        "ldp q14, q15, [sp, #400]",
        "ldp q16, q17, [sp, #432]",
        "ldp q18, q19, [sp, #464]",
        "ldp q20, q21, [sp, #496]",
        "ldp q22, q23, [sp, #528]",
        "ldp q24, q25, [sp, #560]",
        "ldp q26, q27, [sp, #592]",
        "ldp q28, q29, [sp, #624]",
        "ldp q30, q31, [sp, #656]",
        "ldp x1, x2, [sp, #160]",
        "msr nzcv, x1",
        "msr fpsr, x2",
        "ldp x1, x2, [sp, #16]",
        "ldp x3, x4, [sp, #32]",
        "ldp x5, x6, [sp, #48]",
        "ldp x7, x8, [sp, #64]",
        "ldp x9, x10, [sp, #80]",
        "ldp x11, x12, [sp, #96]",
        "ldp x13, x14, [sp, #112]",
        "ldp x15, x16, [sp, #128]",
        "ldp x17, x18, [sp, #144]",
        "ldp x29, x30, [sp]",
        "add sp, sp, #688",
        "ret",
        dtv = const DTV,
        shift = const LATE_MODULE_SHIFT,
        offset = const (1usize << LATE_MODULE_SHIFT) - 1,
        first_use = sym first_use,
    )
}

/// Make this thread's block. As on x86-64, the process ends when there is no
/// memory for it: the caller has no way to hear of an error.
unsafe extern "C" fn first_use(descriptor: *const usize) -> usize {
    // SAFETY: the loader wrote both words of this descriptor.
    let word = unsafe { descriptor.add(1).read() };
    let index = TlsIndex {
        module: (word >> LATE_MODULE_SHIFT) + 1,
        offset: word & ((1 << LATE_MODULE_SHIFT) - 1),
    };
    let thread = thread();
    if thread.is_null() {
        crate::exit_group(127);
    }
    // SAFETY: the current thread owns its DTV.
    let dtv = unsafe { &mut (*thread).dtv };
    // SAFETY: the registered images remain mapped for the process lifetime.
    let address = unsafe { dtv.get_addr(templates(), &index) };
    if address.is_null() {
        crate::exit_group(127);
    }
    // SAFETY: the live descriptor holds this thread's ABI thread pointer.
    address.addr().wrapping_sub(unsafe { (*thread).tp })
}

pub(crate) fn replace_dl_error(message: Option<&'static CStr>) -> Option<&'static CStr> {
    let thread = thread();
    if thread.is_null() {
        return None;
    }
    // SAFETY: only the current thread accesses its error cell.
    unsafe { (*thread).dl_error.replace(message) }
}
