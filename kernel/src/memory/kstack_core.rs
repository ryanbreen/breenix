//! Kernel-stack slots (E1 plan 1.3, PR E1-10), with no kernel dependencies, so
//! `tools/kmem-host-tests` compiles this file as is.
//!
//! ARM64's kernel-stack pool, extracted unchanged from `kernel_stack.rs`: a
//! fixed 32 MiB physical pool of 64 KiB stacks, each with a 4 KiB guard below
//! it, and a bitmap of its slots. `kernel_stack.rs` keeps the pool's place in
//! the direct map and the lock.

/// Size of the ARM64 kernel-stack pool.
pub const POOL_BYTES: u64 = 32 * 1024 * 1024;

/// Stack size for ARM64 (64KB per stack)
pub const STACK_BYTES: u64 = 64 * 1024;

/// Guard page size (4KB)
pub const GUARD_BYTES: u64 = 4 * 1024;

/// Total slot size (stack + guard)
pub const SLOT_BYTES: u64 = STACK_BYTES + GUARD_BYTES;

/// Slots the pool holds.
pub const MAX_STACKS: usize = (POOL_BYTES / SLOT_BYTES) as usize;
const BITMAP_WORDS: usize = (MAX_STACKS + 63) / 64;

/// The pool's slot bitmap: bit `i` set while slot `i` is allocated.
pub struct Pool {
    bitmap: [u64; BITMAP_WORDS],
}

impl Pool {
    pub const fn new() -> Self {
        Pool { bitmap: [0; BITMAP_WORDS] }
    }

    /// Claim the lowest free slot: its index, or `None` when every slot is
    /// allocated.
    pub fn allocate(&mut self) -> Option<usize> {
        let mut slot_index = None;
        for (word_idx, word) in self.bitmap.iter_mut().enumerate() {
            if *word == u64::MAX {
                continue;
            }

            for bit_idx in 0..64 {
                let global_idx = word_idx * 64 + bit_idx;
                if global_idx >= MAX_STACKS {
                    break;
                }

                if (*word & (1u64 << bit_idx)) == 0 {
                    *word |= 1u64 << bit_idx;
                    slot_index = Some(global_idx);
                    break;
                }
            }

            if slot_index.is_some() {
                break;
            }
        }
        slot_index
    }

    /// Release slot `index`. An index past the pool is ignored.
    pub fn free(&mut self, index: usize) {
        if index >= MAX_STACKS {
            return;
        }
        let word_index = index / 64;
        let bit_index = index % 64;
        self.bitmap[word_index] &= !(1u64 << bit_index);
    }
}
