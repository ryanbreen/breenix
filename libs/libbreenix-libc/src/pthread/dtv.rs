//! A thread's own copies of thread-local data, made when it first uses them:
//! the dynamic thread vector of the ELF TLS papers.

use crate::stdlib::malloc::{free, posix_memalign};
use crate::tls_module::{TlsModule, MAX_TLS_MODULES};
use core::ptr::{self, null_mut};
use core::sync::atomic::{compiler_fence, Ordering::Release};

/// The LP64 pair addressed by the local-dynamic GOT reference.
#[repr(C)]
pub(in crate) struct TlsIndex {
    pub module: usize,
    pub offset: usize,
}

/// One block for each module ID, from 1, or null. The AArch64 descriptor code
/// reads the slots itself.
#[repr(transparent)]
pub(in crate) struct Dtv {
    pub blocks: [*mut u8; MAX_TLS_MODULES],
}

impl Dtv {
    pub const fn new() -> Self {
        Self {
            blocks: [null_mut(); MAX_TLS_MODULES],
        }
    }

    /// Each template's initialized bytes remain readable for the process's life.
    pub unsafe fn get_addr(&mut self, modules: &[TlsModule], index: &TlsIndex) -> *mut u8 {
        let Some(slot) = index.module.checked_sub(1) else {
            return null_mut();
        };
        let Some((module, block)) = modules.get(slot).zip(self.blocks.get_mut(slot)) else {
            return null_mut();
        };
        if index.offset >= module.mem_size {
            return null_mut();
        }
        if block.is_null() {
            let mut fresh = null_mut();
            let align = module.align.max(core::mem::size_of::<usize>());
            // SAFETY: fresh is a writable pointer slot for the allocator.
            if unsafe { posix_memalign(&mut fresh, align, module.mem_size) } != 0 {
                return null_mut();
            }
            if module.file_size != 0 {
                // SAFETY: the relocated template is disjoint from this new block.
                unsafe { ptr::copy_nonoverlapping(module.image, fresh, module.file_size) };
            }
            // SAFETY: file_size <= mem_size, and the allocation holds mem_size bytes.
            let tbss = unsafe { fresh.add(module.file_size) };
            // SAFETY: the remainder of this allocation belongs to tbss.
            unsafe { tbss.write_bytes(0, module.mem_size - module.file_size) };
            // A signal handler of this thread finds no block, or a whole one.
            compiler_fence(Release);
            *block = fresh;
        }
        // SAFETY: offset is in bounds for the thread's live TLS allocation.
        unsafe { block.add(index.offset) }
    }
}

impl Drop for Dtv {
    fn drop(&mut self) {
        for &block in self.blocks.iter().filter(|block| !block.is_null()) {
            // SAFETY: this non-null slot owns its posix_memalign allocation.
            unsafe { free(block) };
        }
    }
}
