//! Trace output and visualization module.
//!
//! This module provides functions for dumping trace buffers, counters, and events
//! to serial output for post-mortem analysis. It is designed to work safely in
//! panic contexts and is optimized for GDB inspection.
//!
//! # Design Principles
//!
//! 1. **Lock-free output**: Uses raw serial writes to avoid deadlocks in panic
//! 2. **Parseable format**: Output is designed for grep/awk processing
//! 3. **GDB-friendly**: Provides helper functions and documentation for GDB use
//! 4. **Compact output**: Minimizes serial bandwidth while remaining readable
//!
//! # Output Format
//!
//! Trace events are output in a line-oriented format:
//!
//! ```text
//! [TRACE] CPU0 idx=42 ts=1234567890 type=0x0300 SYSCALL_ENTRY syscall=1
//! [TRACE] CPU0 idx=43 ts=1234567900 type=0x0301 SYSCALL_EXIT result=0
//! [COUNTER] SYSCALL_TOTAL: 12345
//! [COUNTER] TIMER_TICK_TOTAL: 98765
//! ```
//!
//! # GDB Inspection
//!
//! ## Quick Start
//!
//! ```gdb
//! # Check if tracing is enabled
//! print TRACE_ENABLED
//!
//! # View CPU 0 write index (how many events recorded)
//! print TRACE_CPU0_WRITE_IDX
//!
//! # Call dump function (requires stopped execution)
//! call trace_dump()
//! ```
//!
//! ## Inspecting Raw Buffers
//!
//! ```gdb
//! # Get pointer to CPU 0's buffer
//! set $buf = &TRACE_BUFFERS[0]
//!
//! # View the write index
//! print $buf.write_idx
//!
//! # View entry 0 (16 bytes: timestamp, event_type, cpu_id, flags, payload)
//! x/2xg &($buf.entries[0])
//!
//! # Decode an entry manually:
//! # First 8 bytes = timestamp
//! # Bytes 8-9 = event_type (u16)
//! # Byte 10 = cpu_id
//! # Byte 11 = flags
//! # Bytes 12-15 = payload (u32)
//!
//! # View 10 entries starting from index 0
//! x/20xg &($buf.entries[0])
//!
//! # View most recent entry (if write_idx > 0)
//! set $last_idx = ($buf.write_idx.v.value - 1) & 0x3FF
//! x/2xg &($buf.entries[$last_idx])
//! ```
//!
//! ## Inspecting Counters
//!
//! ```gdb
//! # View syscall counter
//! print SYSCALL_TOTAL
//!
//! # View per-CPU values
//! print SYSCALL_TOTAL.per_cpu[0].value
//! print SYSCALL_TOTAL.per_cpu[1].value
//!
//! # Sum all CPUs manually (for 4 CPUs)
//! print SYSCALL_TOTAL.per_cpu[0].value.v.value + \
//!       SYSCALL_TOTAL.per_cpu[1].value.v.value + \
//!       SYSCALL_TOTAL.per_cpu[2].value.v.value + \
//!       SYSCALL_TOTAL.per_cpu[3].value.v.value
//! ```
//!
//! ## Inspecting Providers
//!
//! ```gdb
//! # Check if syscall provider is enabled
//! print SYSCALL_PROVIDER.enabled
//!
//! # View all providers
//! print TRACE_PROVIDERS
//!
//! # Enable a provider from GDB
//! set SYSCALL_PROVIDER.enabled.v.value = 0xFFFFFFFFFFFFFFFF
//! ```
//!
//! # Example Analysis Session
//!
//! 1. Start GDB session and hit a breakpoint or panic
//! 2. Check trace state: `print TRACE_ENABLED`, `print TRACE_CPU0_WRITE_IDX`
//! 3. If events exist, examine the last few:
//!    ```gdb
//!    set $idx = (TRACE_CPU0_WRITE_IDX.v.value - 5) & 0x3FF
//!    x/10xg &(TRACE_BUFFERS[0].entries[$idx])
//!    ```
//! 4. Decode event types using the constants in TraceEventType
//! 5. For detailed analysis, use `call trace_dump()` if the kernel is stopped

use super::buffer::TRACE_BUFFER_SIZE;
use super::core::{TraceEvent, TraceEventType, MAX_CPUS, TRACE_BUFFERS, TRACE_ENABLED};
use super::counter::{list_counters, CounterIterator, TRACE_COUNTERS, TRACE_COUNTER_COUNT};
use super::provider::{TRACE_PROVIDERS, TRACE_PROVIDER_COUNT};
use super::providers::virtgpu;
use super::timestamp::timestamp_frequency_hz;
use core::sync::atomic::Ordering;

// =============================================================================
// GDB Helper Symbols
// =============================================================================

/// GDB-visible flag indicating a trace dump is in progress.
/// Set to 1 during dump, 0 otherwise.
///
/// GDB: `print TRACE_DUMP_IN_PROGRESS`
#[no_mangle]
pub static mut TRACE_DUMP_IN_PROGRESS: u64 = 0;

/// GDB-visible pointer to the most recently dumped event.
/// Updated during dump for inspection.
///
/// GDB: `print *TRACE_LAST_DUMPED_EVENT`
#[no_mangle]
pub static mut TRACE_LAST_DUMPED_EVENT: *const TraceEvent = core::ptr::null();

/// GDB-visible counter of total events dumped.
///
/// GDB: `print TRACE_DUMP_COUNT`
#[no_mangle]
pub static mut TRACE_DUMP_COUNT: u64 = 0;

// =============================================================================
// Raw Serial Output (Lock-Free)
// =============================================================================

/// Write a single character to serial output without any locks.
///
/// This is safe to call from panic handlers and interrupt contexts.
/// Uses direct x86 port I/O with at most 1024 transmit-ready polls. Returns
/// false without a data write if the UART remains busy; no lock is taken.
#[inline(always)]
#[cfg(target_arch = "x86_64")]
pub(crate) fn raw_serial_char(c: u8) -> bool {
    // 16550 LSR bit 5 (THRE) permits a new byte. Unpaced port writes lose
    // bytes on a finite hardware FIFO even when an emulator accepts them.
    unsafe {
        use x86_64::instructions::port::Port;
        let mut status: Port<u8> = Port::new(0x3FD);
        let mut data: Port<u8> = Port::new(0x3F8);
        for _ in 0..1024 {
            if status.read() & 0x20 != 0 {
                x86_64::instructions::interrupts::without_interrupts(|| {
                    crate::panic_serial::write(|| data.write(c));
                });
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

/// Write a string to serial output without any locks.
#[inline(never)]
#[cfg(target_arch = "x86_64")]
pub(crate) fn raw_serial_str(s: &str) {
    for c in s.bytes() {
        raw_serial_char(c);
    }
}

/// Write a newline to serial output.
#[inline(always)]
#[cfg(target_arch = "x86_64")]
pub(crate) fn raw_serial_newline() {
    raw_serial_char(b'\r');
    raw_serial_char(b'\n');
}

/// Write a u64 value in hexadecimal to serial output.
#[cfg(target_arch = "x86_64")]
fn raw_serial_hex(value: u64) {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    raw_serial_str("0x");

    // Handle zero specially
    if value == 0 {
        raw_serial_char(b'0');
        return;
    }

    // Find the highest non-zero nibble
    let mut started = false;
    for i in (0..16).rev() {
        let nibble = ((value >> (i * 4)) & 0xF) as usize;
        if nibble != 0 || started {
            raw_serial_char(HEX_CHARS[nibble]);
            started = true;
        }
    }
}

/// Write a u64 value in decimal to serial output.
#[cfg(target_arch = "x86_64")]
pub(crate) fn raw_serial_dec(mut value: u64) {
    if value == 0 {
        raw_serial_char(b'0');
        return;
    }

    // Buffer for digits (max 20 digits for u64)
    let mut buf = [0u8; 20];
    let mut i = 20;

    while value > 0 {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }

    for j in i..20 {
        raw_serial_char(buf[j]);
    }
}

/// Write a u16 value in hexadecimal with 4 digits (zero-padded).
#[cfg(target_arch = "x86_64")]
fn raw_serial_hex16(value: u16) {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    raw_serial_str("0x");
    raw_serial_char(HEX_CHARS[((value >> 12) & 0xF) as usize]);
    raw_serial_char(HEX_CHARS[((value >> 8) & 0xF) as usize]);
    raw_serial_char(HEX_CHARS[((value >> 4) & 0xF) as usize]);
    raw_serial_char(HEX_CHARS[(value & 0xF) as usize]);
}

// =============================================================================
// Event Type Names
// =============================================================================

/// Convert an event type to a human-readable name.
///
/// Returns a static string slice describing the event type.
/// Unknown event types return "UNKNOWN".
///
/// # Parameters
///
/// - `event_type`: The 16-bit event type code
///
/// # Returns
///
/// A static string describing the event type.
#[inline]
pub fn event_type_name(event_type: u16) -> &'static str {
    match event_type {
        // Context switch events (0x00xx)
        TraceEventType::CTX_SWITCH_ENTRY => "CTX_SWITCH_ENTRY",
        TraceEventType::CTX_SWITCH_EXIT => "CTX_SWITCH_EXIT",
        TraceEventType::CTX_SWITCH_TO_USER => "CTX_SWITCH_TO_USER",
        TraceEventType::CTX_SWITCH_TO_KERNEL => "CTX_SWITCH_TO_KERNEL",
        TraceEventType::CTX_SWITCH_TO_IDLE => "CTX_SWITCH_TO_IDLE",

        // Interrupt events (0x01xx)
        TraceEventType::IRQ_ENTRY => "IRQ_ENTRY",
        TraceEventType::IRQ_EXIT => "IRQ_EXIT",
        TraceEventType::TIMER_TICK => "TIMER_TICK",

        // Scheduler events (0x02xx)
        TraceEventType::SCHED_PICK => "SCHED_PICK",
        TraceEventType::SCHED_RESCHED => "SCHED_RESCHED",
        TraceEventType::SCHED_PREEMPT => "SCHED_PREEMPT",
        TraceEventType::SCHED_WAKE_CURRENT => "SCHED_WAKE_CURRENT",
        TraceEventType::SCHED_RESCHED_IPI_SEND => "SCHED_RESCHED_IPI_SEND",
        TraceEventType::SCHED_RESCHED_IPI_RECV => "SCHED_RESCHED_IPI_RECV",

        // Syscall events (0x03xx)
        TraceEventType::SYSCALL_ENTRY => "SYSCALL_ENTRY",
        TraceEventType::SYSCALL_EXIT => "SYSCALL_EXIT",

        // Memory events (0x04xx)
        TraceEventType::PAGE_FAULT => "PAGE_FAULT",
        TraceEventType::TLB_FLUSH => "TLB_FLUSH",
        TraceEventType::CR3_SWITCH => "CR3_SWITCH",

        // Lock events (0x05xx)
        TraceEventType::LOCK_ACQUIRE => "LOCK_ACQUIRE",
        TraceEventType::LOCK_RELEASE => "LOCK_RELEASE",
        TraceEventType::LOCK_CONTEND => "LOCK_CONTEND",

        // Process events (0x06xx)
        TraceEventType::FORK_ENTRY => "FORK_ENTRY",
        TraceEventType::FORK_EXIT => "FORK_EXIT",
        TraceEventType::EXEC_ENTRY => "EXEC_ENTRY",
        TraceEventType::EXEC_EXIT => "EXEC_EXIT",
        TraceEventType::COW_FAULT => "COW_FAULT",
        TraceEventType::COW_COPY => "COW_COPY",
        TraceEventType::STACK_MAP => "STACK_MAP",
        TraceEventType::DATA_ABORT => "DATA_ABORT",
        TraceEventType::PROCESS_EXIT => "PROCESS_EXIT",
        TraceEventType::COW_LOCK_FAIL => "COW_LOCK_FAIL",

        // VirtIO GPU PCI events (0x07xx)
        virtgpu::VIRTGPU_CMD_SUBMIT => "VIRTGPU_CMD_SUBMIT",
        virtgpu::VIRTGPU_CMD_RESOURCE => "VIRTGPU_CMD_RESOURCE",
        virtgpu::VIRTGPU_Q_NOTIFY => "VIRTGPU_Q_NOTIFY",
        virtgpu::VIRTGPU_Q_COMPLETE => "VIRTGPU_Q_COMPLETE",
        virtgpu::VIRTGPU_RESPONSE => "VIRTGPU_RESPONSE",
        virtgpu::VIRTGPU_STALE_DRAIN => "VIRTGPU_STALE_DRAIN",
        virtgpu::VIRTGPU_FLUSH_CONSTRUCT => "VIRTGPU_FLUSH_CONSTRUCT",
        virtgpu::VIRTGPU_FLUSH_BUFFER_PRE_NOTIFY => "VIRTGPU_FLUSH_BUFFER_PRE_NOTIFY",
        virtgpu::VIRTGPU_FLUSH_READBACK_MISMATCH => "VIRTGPU_FLUSH_READBACK_MISMATCH",
        virtgpu::VIRTGPU_WAIT_TIMEOUT => "VIRTGPU_WAIT_TIMEOUT",
        virtgpu::BWM_COMPOSITE_FRAME_ENTER => "BWM_COMPOSITE_FRAME_ENTER",
        virtgpu::BWM_COMPOSITE_FRAME_EXIT => "BWM_COMPOSITE_FRAME_EXIT",
        virtgpu::VIRTGPU_FLUSH_ENTER => "VIRTGPU_FLUSH_ENTER",
        virtgpu::VIRTGPU_FLUSH_EXIT => "VIRTGPU_FLUSH_EXIT",
        virtgpu::VIRTGPU_SUBMIT_3D_ENTER => "VIRTGPU_SUBMIT_3D_ENTER",
        virtgpu::VIRTGPU_SUBMIT_3D_EXIT => "VIRTGPU_SUBMIT_3D_EXIT",
        virtgpu::VIRTGPU_WAIT_COMPLETION_ENTER => "VIRTGPU_WAIT_COMPLETION_ENTER",
        virtgpu::VIRTGPU_WAIT_COMPLETION_EXIT => "VIRTGPU_WAIT_COMPLETION_EXIT",

        // Debug markers (0xFFxx)
        TraceEventType::MARKER_A => "MARKER_A",
        TraceEventType::MARKER_B => "MARKER_B",
        TraceEventType::MARKER_C => "MARKER_C",
        TraceEventType::MARKER_D => "MARKER_D",
        TraceEventType::WAIT_TIMEOUT_STAGE => "WAIT_TIMEOUT_STAGE",
        TraceEventType::WAIT_TIMEOUT_SP => "WAIT_TIMEOUT_SP",
        TraceEventType::WAIT_TIMEOUT_X30 => "WAIT_TIMEOUT_X30",
        TraceEventType::EL1_INLINE_ABORT => "EL1_INLINE_ABORT",
        TraceEventType::EINTR_CHECK_STAGE => "EINTR_CHECK_STAGE",
        TraceEventType::EINTR_CHECK_X30 => "EINTR_CHECK_X30",
        TraceEventType::RET_DISPATCH_SP => "RET_DISPATCH_SP",
        TraceEventType::RET_DISPATCH_LR => "RET_DISPATCH_LR",
        TraceEventType::ERET_DISPATCH_STAGE => "ERET_DISPATCH_STAGE",
        TraceEventType::ERET_DISPATCH_ELR => "ERET_DISPATCH_ELR",
        TraceEventType::ERET_DISPATCH_X30 => "ERET_DISPATCH_X30",
        TraceEventType::ERET_DISPATCH_SPSR => "ERET_DISPATCH_SPSR",
        TraceEventType::CTX_PUBLISH_STAGE => "CTX_PUBLISH_STAGE",
        TraceEventType::CTX_PUBLISH_SP => "CTX_PUBLISH_SP",
        TraceEventType::CTX_PUBLISH_ELR => "CTX_PUBLISH_ELR",
        TraceEventType::CTX_PUBLISH_X30 => "CTX_PUBLISH_X30",
        TraceEventType::CTX_PUBLISH_FLAGS => "CTX_PUBLISH_FLAGS",
        TraceEventType::CTX_PUBLISH_AUX => "CTX_PUBLISH_AUX",
        TraceEventType::DISPATCH_REDIRECT => "DISPATCH_REDIRECT",
        TraceEventType::PM_LOCK_BUSY_CONTEXT => "PM_LOCK_BUSY_CONTEXT",
        TraceEventType::PM_LOCK_BUSY_OWNER => "PM_LOCK_BUSY_OWNER",
        TraceEventType::SCHEDULE_RESUME_STAGE => "SCHEDULE_RESUME_STAGE",
        TraceEventType::SCHEDULE_RESUME_SP => "SCHEDULE_RESUME_SP",
        TraceEventType::SCHEDULE_RESUME_X30 => "SCHEDULE_RESUME_X30",
        TraceEventType::WAIT_TIMEOUT_SLOT20 => "WAIT_TIMEOUT_SLOT20",
        TraceEventType::ERET_RESUME_INFO => "ERET_RESUME_INFO",
        TraceEventType::ERET_RESUME_SP => "ERET_RESUME_SP",
        TraceEventType::ERET_RESUME_SLOT20 => "ERET_RESUME_SLOT20",
        TraceEventType::KERNEL_RESUME_IRQ_INFO => "KERNEL_RESUME_IRQ_INFO",
        TraceEventType::KERNEL_RESUME_IRQ_ELR => "KERNEL_RESUME_IRQ_ELR",
        TraceEventType::KERNEL_RESUME_IRQ_X29 => "KERNEL_RESUME_IRQ_X29",
        TraceEventType::KERNEL_RESUME_IRQ_X30 => "KERNEL_RESUME_IRQ_X30",
        TraceEventType::KERNEL_RESUME_IRQ_SLOTX30 => "KERNEL_RESUME_IRQ_SLOTX30",
        TraceEventType::RESCHED_TAIL_STAGE => "RESCHED_TAIL_STAGE",
        TraceEventType::RESCHED_TAIL_SP => "RESCHED_TAIL_SP",
        TraceEventType::RESCHED_TAIL_X30 => "RESCHED_TAIL_X30",
        TraceEventType::RESCHED_TAIL_SLOTX30 => "RESCHED_TAIL_SLOTX30",
        TraceEventType::CPU0_USER_DISPATCH_STAGE => "CPU0_USER_DISPATCH_STAGE",
        TraceEventType::CPU0_USER_DISPATCH_ELR => "CPU0_USER_DISPATCH_ELR",
        TraceEventType::CPU0_USER_DISPATCH_SPSR => "CPU0_USER_DISPATCH_SPSR",
        TraceEventType::CPU0_USER_DISPATCH_TTBR0 => "CPU0_USER_DISPATCH_TTBR0",
        TraceEventType::DEFER_REQUEUE_STAGE => "DEFER_REQUEUE_STAGE",
        TraceEventType::DEFER_REQUEUE_SP => "DEFER_REQUEUE_SP",
        TraceEventType::DEFER_REQUEUE_ELR => "DEFER_REQUEUE_ELR",
        TraceEventType::DEFER_REQUEUE_X30 => "DEFER_REQUEUE_X30",
        TraceEventType::DEFER_REQUEUE_FLAGS => "DEFER_REQUEUE_FLAGS",
        TraceEventType::CTX_DIAG_STAGE => "CTX_DIAG_STAGE",
        TraceEventType::CTX_DIAG_TID_PAIR => "CTX_DIAG_TID_PAIR",
        TraceEventType::CTX_DIAG_FRAME_ELR => "CTX_DIAG_FRAME_ELR",
        TraceEventType::CTX_DIAG_FRAME_X30 => "CTX_DIAG_FRAME_X30",
        TraceEventType::CTX_DIAG_THREAD_ELR => "CTX_DIAG_THREAD_ELR",
        TraceEventType::CTX_DIAG_THREAD_X30 => "CTX_DIAG_THREAD_X30",
        TraceEventType::CTX_DIAG_SP => "CTX_DIAG_SP",
        TraceEventType::CTX_DIAG_FLAGS => "CTX_DIAG_FLAGS",
        TraceEventType::SCHED_DIAG_STAGE => "SCHED_DIAG_STAGE",
        TraceEventType::SCHED_DIAG_TID_PAIR => "SCHED_DIAG_TID_PAIR",
        TraceEventType::SCHED_DIAG_FLAGS => "SCHED_DIAG_FLAGS",
        TraceEventType::FATAL_CPU_TRACE_MARKER => "FATAL_CPU_TRACE_MARKER",

        _ => "UNKNOWN",
    }
}

/// Get the payload description for an event type.
///
/// Returns a hint about what the payload field contains.
fn payload_description(event_type: u16) -> &'static str {
    match event_type {
        TraceEventType::CTX_SWITCH_ENTRY => "old_tid<<16|new_tid",
        TraceEventType::CTX_SWITCH_EXIT => "new_tid",
        TraceEventType::CTX_SWITCH_TO_USER => "tid",
        TraceEventType::CTX_SWITCH_TO_KERNEL => "tid",
        TraceEventType::CTX_SWITCH_TO_IDLE => "0",
        TraceEventType::IRQ_ENTRY => "vector",
        TraceEventType::IRQ_EXIT => "vector",
        TraceEventType::TIMER_TICK => "tick_count",
        TraceEventType::SCHED_PICK => "tid",
        TraceEventType::SCHED_RESCHED => "0",
        TraceEventType::SCHED_PREEMPT => "0",
        TraceEventType::SCHED_WAKE_CURRENT => "target_cpu<<16|tid",
        TraceEventType::SCHED_RESCHED_IPI_SEND => "target_cpu<<16|source_cpu",
        TraceEventType::SCHED_RESCHED_IPI_RECV => "irq_id",
        TraceEventType::SYSCALL_ENTRY => "syscall_nr",
        TraceEventType::SYSCALL_EXIT => "result",
        TraceEventType::PAGE_FAULT => "error_code",
        TraceEventType::TLB_FLUSH => "0",
        TraceEventType::CR3_SWITCH => "0",
        TraceEventType::LOCK_ACQUIRE => "lock_id",
        TraceEventType::LOCK_RELEASE => "lock_id",
        TraceEventType::LOCK_CONTEND => "lock_id",
        TraceEventType::FORK_ENTRY => "parent_pid",
        TraceEventType::FORK_EXIT => "child_pid",
        TraceEventType::EXEC_ENTRY => "pid",
        TraceEventType::EXEC_EXIT => "pid",
        TraceEventType::COW_FAULT => "pid<<16|page_idx",
        TraceEventType::COW_COPY => "pid<<16|page_idx",
        TraceEventType::STACK_MAP => "pid",
        TraceEventType::DATA_ABORT => "pid<<16|dfsc",
        TraceEventType::PROCESS_EXIT => "pid<<16|exit_code",
        TraceEventType::COW_LOCK_FAIL => "pid",
        virtgpu::VIRTGPU_CMD_SUBMIT => "seq<<16|cmd_type",
        virtgpu::VIRTGPU_CMD_RESOURCE => "resource_id",
        virtgpu::VIRTGPU_Q_NOTIFY => "used_idx_before<<16|head_desc_idx",
        virtgpu::VIRTGPU_Q_COMPLETE => "used_idx_after<<16|head_desc_idx",
        virtgpu::VIRTGPU_RESPONSE => "resp_type",
        virtgpu::VIRTGPU_STALE_DRAIN => "last_used_idx_after<<16|entries_drained",
        virtgpu::VIRTGPU_FLUSH_CONSTRUCT => "resource_id_arg<<16|helper_id<<8|caller_tag",
        virtgpu::VIRTGPU_FLUSH_BUFFER_PRE_NOTIFY => "resource_id_on_wire",
        virtgpu::VIRTGPU_FLUSH_READBACK_MISMATCH => "readback<<16|expected",
        virtgpu::VIRTGPU_WAIT_TIMEOUT => "resource_id<<16|cmd_type",
        virtgpu::BWM_COMPOSITE_FRAME_ENTER => "width<<16|height",
        virtgpu::BWM_COMPOSITE_FRAME_EXIT => "status",
        virtgpu::VIRTGPU_FLUSH_ENTER => "resource_id<<16|helper_id<<8|caller_tag",
        virtgpu::VIRTGPU_FLUSH_EXIT => "resource_id<<16|helper_id<<8|caller_tag",
        virtgpu::VIRTGPU_SUBMIT_3D_ENTER => "submit_id<<16|dwords",
        virtgpu::VIRTGPU_SUBMIT_3D_EXIT => "submit_id<<16|resp_type",
        virtgpu::VIRTGPU_WAIT_COMPLETION_ENTER => "resource_id<<16|cmd_type",
        virtgpu::VIRTGPU_WAIT_COMPLETION_EXIT => "resource_id<<16|cmd_type",
        TraceEventType::MARKER_A => "user_data",
        TraceEventType::MARKER_B => "user_data",
        TraceEventType::MARKER_C => "user_data",
        TraceEventType::MARKER_D => "user_data",
        TraceEventType::WAIT_TIMEOUT_STAGE => "stage<<16|tid",
        TraceEventType::WAIT_TIMEOUT_SP => "sp_low32",
        TraceEventType::WAIT_TIMEOUT_X30 => "x30_low32",
        TraceEventType::EL1_INLINE_ABORT => "x30_low32",
        TraceEventType::EINTR_CHECK_STAGE => "stage<<16|tid",
        TraceEventType::EINTR_CHECK_X30 => "x30_low32",
        TraceEventType::RET_DISPATCH_SP => "sp_low32",
        TraceEventType::RET_DISPATCH_LR => "slot20_low32",
        TraceEventType::ERET_DISPATCH_STAGE => "stage<<16|tid",
        TraceEventType::ERET_DISPATCH_ELR => "elr_low32",
        TraceEventType::ERET_DISPATCH_X30 => "x30_low32",
        TraceEventType::ERET_DISPATCH_SPSR => "spsr_low32",
        TraceEventType::CTX_PUBLISH_STAGE => "stage<<16|tid",
        TraceEventType::CTX_PUBLISH_SP => "sp_low32",
        TraceEventType::CTX_PUBLISH_ELR => "elr_low32",
        TraceEventType::CTX_PUBLISH_X30 => "x30_low32",
        TraceEventType::CTX_PUBLISH_FLAGS => "flags",
        TraceEventType::CTX_PUBLISH_AUX => "aux_low32",
        TraceEventType::DISPATCH_REDIRECT => "reason<<16|tid",
        TraceEventType::PM_LOCK_BUSY_CONTEXT => "owner_cpu<<16|req_tid",
        TraceEventType::PM_LOCK_BUSY_OWNER => "owner_tid_low32",
        TraceEventType::SCHEDULE_RESUME_STAGE => "stage<<16|tid",
        TraceEventType::SCHEDULE_RESUME_SP => "sp_low32",
        TraceEventType::SCHEDULE_RESUME_X30 => "x30_low32",
        TraceEventType::WAIT_TIMEOUT_SLOT20 => "slot20_low32",
        TraceEventType::ERET_RESUME_INFO => "tid",
        TraceEventType::ERET_RESUME_SP => "sp_low32",
        TraceEventType::ERET_RESUME_SLOT20 => "slot20_low32",
        TraceEventType::KERNEL_RESUME_IRQ_INFO => "kind<<16|tid",
        TraceEventType::KERNEL_RESUME_IRQ_ELR => "elr_low32",
        TraceEventType::KERNEL_RESUME_IRQ_X29 => "x29_low32",
        TraceEventType::KERNEL_RESUME_IRQ_X30 => "x30_low32",
        TraceEventType::KERNEL_RESUME_IRQ_SLOTX30 => "slot_x30_low32",
        TraceEventType::RESCHED_TAIL_STAGE => "stage<<16|tid",
        TraceEventType::RESCHED_TAIL_SP => "sp_low32",
        TraceEventType::RESCHED_TAIL_X30 => "x30_low32",
        TraceEventType::RESCHED_TAIL_SLOTX30 => "slot_x30_low32",
        TraceEventType::CPU0_USER_DISPATCH_STAGE => "stage<<16|tid",
        TraceEventType::CPU0_USER_DISPATCH_ELR => "elr_low32",
        TraceEventType::CPU0_USER_DISPATCH_SPSR => "spsr_low32",
        TraceEventType::CPU0_USER_DISPATCH_TTBR0 => "ttbr0_low32",
        TraceEventType::DEFER_REQUEUE_STAGE => "stage<<16|tid",
        TraceEventType::DEFER_REQUEUE_SP => "sp_low32",
        TraceEventType::DEFER_REQUEUE_ELR => "elr_low32",
        TraceEventType::DEFER_REQUEUE_X30 => "x30_low32",
        TraceEventType::DEFER_REQUEUE_FLAGS => "aux_tid<<16|flags",
        TraceEventType::CTX_DIAG_STAGE => "stage<<16|tid",
        TraceEventType::CTX_DIAG_TID_PAIR => "old_tid<<16|new_tid",
        TraceEventType::CTX_DIAG_FRAME_ELR => "frame_elr_low32",
        TraceEventType::CTX_DIAG_FRAME_X30 => "frame_x30_low32",
        TraceEventType::CTX_DIAG_THREAD_ELR => "thread_context_elr_low32",
        TraceEventType::CTX_DIAG_THREAD_X30 => "thread_context_x30_low32",
        TraceEventType::CTX_DIAG_SP => "sp_low32",
        TraceEventType::CTX_DIAG_FLAGS => "previous_tid<<16|flags",
        TraceEventType::SCHED_DIAG_STAGE => "stage<<16|tid",
        TraceEventType::SCHED_DIAG_TID_PAIR => "old_tid<<16|new_tid",
        TraceEventType::SCHED_DIAG_FLAGS => "flags",
        TraceEventType::FATAL_CPU_TRACE_MARKER => "kind",
        _ => "payload",
    }
}

// =============================================================================
// Event Formatting
// =============================================================================

/// Format a trace event to serial output.
///
/// Output format:
/// ```text
/// [TRACE] CPU0 idx=42 ts=1234567890 type=0x0300 SYSCALL_ENTRY syscall_nr=1
/// ```
///
/// # Parameters
///
/// - `event`: The trace event to format
/// - `index`: The index in the ring buffer
fn format_event_to_serial(event: &TraceEvent, index: usize) {
    let mut line = Line::new();
    line.text("[TRACE] CPU");
    line.dec(event.cpu_id as u64);
    line.text(" idx=");
    line.dec(index as u64);
    line.text(" ts=");
    line.dec(event.timestamp);
    line.text(" type=");
    line.hex16(event.event_type);
    line.char(b' ');
    line.text(event_type_name(event.event_type));
    line.char(b' ');
    line.text(payload_description(event.event_type));
    line.char(b'=');
    line.dec(event.payload as u64);
    if event.flags != 0 {
        line.text(" flags=");
        line.hex(event.flags as u64);
    }
    line.newline();
}

// =============================================================================
// Buffer Dump Functions
// =============================================================================

/// Dump a single CPU's trace buffer to serial output.
///
/// This function is lock-free and safe to call from panic handlers.
/// Events are output in chronological order (oldest to newest).
///
/// # Parameters
///
/// - `cpu_id`: The CPU ID (0 to MAX_CPUS-1)
///
/// # Safety
///
/// This function accesses static mutable data (TRACE_BUFFERS).
/// It should only be called when tracing is disabled or during panic.
pub fn dump_buffer(cpu_id: usize) {
    let mut line = Line::new();
    if cpu_id >= MAX_CPUS {
        line.text("[TRACE] Invalid CPU ID: ");
        line.dec(cpu_id as u64);
        line.newline();
        return;
    }

    // Access the buffer
    let buffer = unsafe {
        let buffers_ptr = core::ptr::addr_of!(TRACE_BUFFERS);
        &(*buffers_ptr)[cpu_id]
    };

    let write_idx = buffer.write_index();
    let count = core::cmp::min(write_idx, TRACE_BUFFER_SIZE);
    let dropped = buffer.dropped_count();

    // Header
    line.text("[TRACE] === CPU ");
    line.dec(cpu_id as u64);
    line.text(" Buffer ===");
    line.newline();
    line.text("[TRACE] Events: ");
    line.dec(count as u64);
    line.text(" (write_idx=");
    line.dec(write_idx as u64);
    line.text(", dropped=");
    line.dec(dropped);
    line.char(b')');
    line.newline();

    if count == 0 {
        line.text("[TRACE] (empty)");
        line.newline();
        return;
    }

    // Calculate start index for chronological order
    let start = if write_idx > TRACE_BUFFER_SIZE {
        write_idx & (TRACE_BUFFER_SIZE - 1)
    } else {
        0
    };

    // Dump events in chronological order
    unsafe {
        let dump_progress_ptr = core::ptr::addr_of_mut!(TRACE_DUMP_IN_PROGRESS);
        let dump_count_ptr = core::ptr::addr_of_mut!(TRACE_DUMP_COUNT);
        let last_event_ptr = core::ptr::addr_of_mut!(TRACE_LAST_DUMPED_EVENT);

        *dump_progress_ptr = 1;
        *dump_count_ptr = 0;

        for i in 0..count {
            let idx = (start + i) & (TRACE_BUFFER_SIZE - 1);
            if let Some(event) = buffer.get_event(idx) {
                format_event_to_serial(event, idx);
                *last_event_ptr = event as *const TraceEvent;
                *dump_count_ptr += 1;
            }
        }

        *dump_progress_ptr = 0;
    }
}

/// Dump all CPU trace buffers to serial output.
///
/// This function iterates over all CPU buffers and dumps them in order.
/// It is lock-free and safe to call from panic handlers.
pub fn dump_all_buffers() {
    let mut line = Line::new();
    line.text("[TRACE] ====== TRACE BUFFER DUMP ======");
    line.newline();
    line.text("[TRACE] Tracing enabled: ");
    line.text(if TRACE_ENABLED.load(Ordering::Relaxed) != 0 {
        "yes"
    } else {
        "no"
    });
    line.newline();

    // Output timestamp frequency for offline conversion
    let freq = timestamp_frequency_hz();
    if freq != 0 {
        line.text("[TRACE] Timestamp frequency: ");
        line.dec(freq);
        line.text(" Hz");
        line.newline();
    }

    for cpu in 0..MAX_CPUS {
        dump_buffer(cpu);
    }

    line.text("[TRACE] ====== END TRACE DUMP ======");
    line.newline();
}

/// Dump the most recent N events across all CPUs.
///
/// Events are merged by timestamp to show a unified view.
/// This is useful for seeing what happened immediately before a panic.
///
/// # Parameters
///
/// - `n`: Maximum number of events to dump (across all CPUs)
pub fn dump_latest_events(n: usize) {
    let mut line = Line::new();
    line.text("[TRACE] === Latest ");
    line.dec(n as u64);
    line.text(" Events ===");
    line.newline();

    // Collect the most recent event from each CPU
    // We use a simple O(n*CPUs) algorithm since n is typically small
    let mut remaining = n;

    // For each iteration, find the most recent event we haven't output yet
    // Track the last timestamp we output to avoid duplicates
    let mut max_ts_seen = u64::MAX;

    while remaining > 0 {
        let mut best_event: Option<(&TraceEvent, usize, usize)> = None; // (event, cpu, idx)
        let mut best_ts = 0u64;

        // Find the most recent event (highest timestamp) that's less than max_ts_seen
        for cpu in 0..MAX_CPUS {
            let buffer = unsafe {
                let buffers_ptr = core::ptr::addr_of!(TRACE_BUFFERS);
                &(*buffers_ptr)[cpu]
            };

            let write_idx = buffer.write_index();
            if write_idx == 0 {
                continue;
            }

            let count = core::cmp::min(write_idx, TRACE_BUFFER_SIZE);
            let start = if write_idx > TRACE_BUFFER_SIZE {
                write_idx & (TRACE_BUFFER_SIZE - 1)
            } else {
                0
            };

            // Scan this CPU's buffer for the best candidate
            for i in 0..count {
                let idx = (start + i) & (TRACE_BUFFER_SIZE - 1);
                if let Some(event) = buffer.get_event(idx) {
                    if event.timestamp < max_ts_seen && event.timestamp > best_ts {
                        best_ts = event.timestamp;
                        best_event = Some((event, cpu, idx));
                    }
                }
            }
        }

        match best_event {
            Some((event, _cpu, idx)) => {
                format_event_to_serial(event, idx);
                max_ts_seen = event.timestamp;
                remaining -= 1;
            }
            None => break, // No more events
        }
    }

    line.text("[TRACE] === End Latest Events ===");
    line.newline();
}

// =============================================================================
// Counter Dump Functions
// =============================================================================

/// Dump all counter values to serial output.
///
/// Output format:
/// ```text
/// [COUNTER] SYSCALL_TOTAL: 12345
/// [COUNTER] IRQ_TOTAL: 98765
/// ```
pub fn dump_counters() {
    let mut line = Line::new();
    line.text("[COUNTER] ====== COUNTER DUMP ======");
    line.newline();

    let count = TRACE_COUNTER_COUNT.load(Ordering::Relaxed);
    line.text("[COUNTER] Registered counters: ");
    line.dec(count);
    line.newline();

    for counter in list_counters() {
        line.text("[COUNTER] ");
        line.text(counter.name);
        line.text(": ");
        line.dec(counter.aggregate());

        // Show per-CPU breakdown for non-zero values
        let mut has_percpu = false;
        for cpu in 0..MAX_CPUS {
            let val = counter.get_cpu(cpu);
            if val > 0 {
                if !has_percpu {
                    line.text(" (");
                    has_percpu = true;
                } else {
                    line.text(", ");
                }
                line.text("cpu");
                line.dec(cpu as u64);
                line.char(b'=');
                line.dec(val);
            }
        }
        if has_percpu {
            line.char(b')');
        }
        line.newline();
    }

    line.text("[COUNTER] ====== END COUNTERS ======");
    line.newline();
}

// =============================================================================
// Provider Dump Functions
// =============================================================================

/// Dump all registered providers and their enable state.
pub fn dump_providers() {
    let mut line = Line::new();
    line.text("[PROVIDER] ====== PROVIDER DUMP ======");
    line.newline();

    let count = TRACE_PROVIDER_COUNT.load(Ordering::Relaxed);
    line.text("[PROVIDER] Registered providers: ");
    line.dec(count);
    line.newline();

    unsafe {
        let providers_ptr = core::ptr::addr_of!(TRACE_PROVIDERS);
        for i in 0..super::provider::MAX_PROVIDERS {
            if let Some(provider) = (*providers_ptr)[i] {
                line.text("[PROVIDER] ");
                line.text(provider.name);
                line.text(" (id=");
                line.hex(provider.id as u64);
                line.text("): enabled=");
                line.hex(provider.enabled.load(Ordering::Relaxed));
                line.newline();
            }
        }
    }

    line.text("[PROVIDER] ====== END PROVIDERS ======");
    line.newline();
}

// =============================================================================
// Event Analysis Functions
// =============================================================================

/// Count events by type across all CPUs.
///
/// Returns an array of counts indexed by event type category (upper byte).
/// For example, index 0x03 contains the count of all syscall events (0x03xx).
///
/// # Returns
///
/// An array of 256 u64 values, where index i is the count of events
/// with event_type in the range [i<<8, (i+1)<<8).
pub fn count_events_by_category() -> [u64; 256] {
    let mut counts = [0u64; 256];

    for cpu in 0..MAX_CPUS {
        let buffer = unsafe {
            let buffers_ptr = core::ptr::addr_of!(TRACE_BUFFERS);
            &(*buffers_ptr)[cpu]
        };

        let write_idx = buffer.write_index();
        let count = core::cmp::min(write_idx, TRACE_BUFFER_SIZE);
        let start = if write_idx > TRACE_BUFFER_SIZE {
            write_idx & (TRACE_BUFFER_SIZE - 1)
        } else {
            0
        };

        for i in 0..count {
            let idx = (start + i) & (TRACE_BUFFER_SIZE - 1);
            if let Some(event) = buffer.get_event(idx) {
                let category = (event.event_type >> 8) as usize;
                counts[category] = counts[category].saturating_add(1);
            }
        }
    }

    counts
}

/// Count events in a timestamp range across all CPUs.
///
/// # Parameters
///
/// - `start_ts`: Start timestamp (inclusive)
/// - `end_ts`: End timestamp (inclusive)
///
/// # Returns
///
/// The number of events with timestamps in [start_ts, end_ts].
pub fn count_events_in_range(start_ts: u64, end_ts: u64) -> u64 {
    let mut count = 0u64;

    for cpu in 0..MAX_CPUS {
        let buffer = unsafe {
            let buffers_ptr = core::ptr::addr_of!(TRACE_BUFFERS);
            &(*buffers_ptr)[cpu]
        };

        for event in buffer.iter_events() {
            if event.timestamp >= start_ts && event.timestamp <= end_ts {
                count = count.saturating_add(1);
            }
        }
    }

    count
}

/// Print a summary of event counts by category.
pub fn dump_event_summary() {
    let mut line = Line::new();
    line.text("[SUMMARY] ====== EVENT SUMMARY ======");
    line.newline();

    let counts = count_events_by_category();

    // Only print non-zero categories
    let categories = [
        (0x00, "Context Switch"),
        (0x01, "Interrupt"),
        (0x02, "Scheduler"),
        (0x03, "Syscall"),
        (0x04, "Memory"),
        (0x05, "Lock"),
        (0x06, "Process"),
        (0x07, "VirtIO GPU"),
        (0xFF, "Marker/Debug"),
    ];

    for (cat, name) in categories.iter() {
        let count = counts[*cat as usize];
        if count > 0 {
            line.text("[SUMMARY] ");
            line.text(name);
            line.text(": ");
            line.dec(count);
            line.newline();
        }
    }

    // Total events
    let total: u64 = counts.iter().sum();
    line.text("[SUMMARY] Total events: ");
    line.dec(total);
    line.newline();

    line.text("[SUMMARY] ====== END SUMMARY ======");
    line.newline();
}

// =============================================================================
// GDB Callable Functions
// =============================================================================

/// Dump all trace data (buffers, counters, providers).
///
/// This function is designed to be called from GDB:
/// ```gdb
/// call trace_dump()
/// ```
///
/// It outputs a complete trace dump to serial, which can be captured
/// in the serial log file.
#[no_mangle]
pub extern "C" fn trace_dump() {
    dump_all_buffers();
    dump_counters();
    dump_providers();
    dump_event_summary();
}

/// Dump just the latest N events (GDB callable).
///
/// ```gdb
/// call trace_dump_latest(20)
/// ```
#[no_mangle]
pub extern "C" fn trace_dump_latest(n: usize) {
    dump_latest_events(n);
}

/// Dump a specific CPU's buffer (GDB callable).
///
/// ```gdb
/// call trace_dump_cpu(0)
/// ```
#[no_mangle]
pub extern "C" fn trace_dump_cpu(cpu_id: usize) {
    dump_buffer(cpu_id);
}

/// Dump all counters (GDB callable).
///
/// ```gdb
/// call trace_dump_counters()
/// ```
#[no_mangle]
pub extern "C" fn trace_dump_counters() {
    dump_counters();
}

// =============================================================================
// Panic Handler Integration
// =============================================================================

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn test_event_type_name() {
        assert_eq!(
            event_type_name(TraceEventType::SYSCALL_ENTRY),
            "SYSCALL_ENTRY"
        );
        assert_eq!(
            event_type_name(TraceEventType::SYSCALL_EXIT),
            "SYSCALL_EXIT"
        );
        assert_eq!(event_type_name(TraceEventType::TIMER_TICK), "TIMER_TICK");
        assert_eq!(event_type_name(0xFFFF), "UNKNOWN");
    }

    #[test_case]
    fn test_payload_description() {
        assert_eq!(
            payload_description(TraceEventType::SYSCALL_ENTRY),
            "syscall_nr"
        );
        assert_eq!(
            payload_description(TraceEventType::CTX_SWITCH_ENTRY),
            "old_tid<<16|new_tid"
        );
    }
}

#[cfg(target_arch = "aarch64")]
pub(crate) use crate::serial_line::Line;

/// A record written from a running system, whole, so another CPU's output
/// cannot split it. The x86_64 `Line` below writes each byte to the port as
/// it comes, for the dumps here, which GDB calls with the other CPUs stopped.
#[cfg(target_arch = "aarch64")]
pub(crate) use crate::serial_line::Line as Record;
#[cfg(target_arch = "x86_64")]
pub(crate) use crate::serial::Line as Record;

#[cfg(target_arch = "x86_64")]
pub(crate) struct Line;
#[cfg(target_arch = "x86_64")]
impl Line {
    pub(crate) fn new() -> Self {
        Self
    }
    pub(crate) fn text(&mut self, s: &str) {
        raw_serial_str(s);
    }
    pub(crate) fn dec(&mut self, n: u64) {
        raw_serial_dec(n);
    }
    fn hex(&mut self, n: u64) {
        raw_serial_hex(n);
    }
    fn hex16(&mut self, n: u16) {
        raw_serial_hex16(n);
    }
    pub(crate) fn newline(&mut self) {
        raw_serial_newline();
    }
    fn char(&mut self, c: u8) {
        raw_serial_char(c);
    }
}
