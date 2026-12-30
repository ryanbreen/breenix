//! AArch64 (ARM64) architecture implementation.
//!
//! This module provides the AArch64 Hardware Abstraction Layer (HAL) for
//! Breenix.

#![allow(dead_code)]

// Boot assembly - must be included to link _start and exception vectors
pub mod boot;

pub mod asid;

// HAL modules define complete APIs - not all items are used yet
#[allow(unused_imports)]
pub mod constants;
pub mod cache;
pub mod context;
pub mod context_switch;
pub mod cpu;
pub mod cpuinfo;
pub mod debug;
pub mod elf;
pub mod exception;
pub mod exception_frame;
pub mod fpsimd;
pub mod gic;
pub mod irq_mask_account;
pub mod mem_routines;
pub mod mmu;
pub mod mmio;
pub mod paging;
pub mod percpu;
pub mod percpu_custody;
pub mod preempt_window;
pub mod privilege;
pub mod psci;
pub mod return_work;
pub mod smp;
pub mod slab_window;
pub mod sp_frame_slot;
#[cfg(feature = "boot_tests")]
pub mod sync_return_probe;
pub mod switch_save;
#[cfg(feature = "boot_tests")]
pub mod user_space_probe;
pub mod syscall_entry;
pub mod timer;
pub mod timer_interrupt;
pub mod trace;
pub mod ttbr0;
pub mod user_cpu;

// Re-export commonly used items
// These re-exports are part of the complete HAL API
#[allow(unused_imports)]
pub use constants::*;
#[allow(unused_imports)]
pub use context_switch::{
    check_need_resched_and_switch_arm64, create_saved_regs_from_frame, idle_loop_arm64,
};
#[allow(unused_imports)]
pub use cpu::Aarch64Cpu;
#[allow(unused_imports)]
pub use exception_frame::Aarch64ExceptionFrame;
#[allow(unused_imports)]
pub use gic::Gicv2;
#[allow(unused_imports)]
pub use paging::{Aarch64PageFlags, Aarch64PageTableOps};
#[allow(unused_imports)]
pub use percpu::Aarch64PerCpu;
#[allow(unused_imports)]
pub use privilege::Aarch64PrivilegeLevel;
#[allow(unused_imports)]
pub use syscall_entry::is_el0_confirmed;
#[allow(unused_imports)]
pub use timer::Aarch64Timer;
pub type Timer = timer::Aarch64Timer;
pub use ttbr0::{
    is_ttbr0_root_live, kernel_ttbr0, quiesce_ttbr0_for_exit, switch_ttbr0_to_kernel,
};

// Re-export interrupt control functions for convenient access
// These provide the ARM64 equivalent of x86_64::instructions::interrupts::*
#[allow(unused_imports)]
pub use cpu::{disable_interrupts, enable_interrupts, interrupts_enabled, without_interrupts};
