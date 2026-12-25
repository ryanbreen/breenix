//! The layout of the per-CPU context count, the one word that says what this
//! CPU is in the middle of. It is 0 exactly when the CPU may switch threads.
//!
//! | bits    | field            | counts                                        |
//! |---------|------------------|-----------------------------------------------|
//! | 0 - 15  | preemption holds | locks, system calls, and kernel sections      |
//! | 16 - 21 | deferred holds   | sections that keep deferred work off this CPU |
//! | 22      | deferred work    | a flag: this CPU is running it                |
//! | 23      | NMI              | a flag: an NMI is being handled               |
//! | 24 - 30 | interrupts       | device interrupts being handled               |
//! | 31      | return window    | a flag: a return is loading its registers     |
//!
//! Why this layout:
//!
//! * What a thread does is in the low half and what is done to it is in the
//!   high half, so one mask tells a thread that only holds something from a
//!   CPU that serves an interrupt.
//! * Preemption holds have 16 bits. They are the only field without a natural
//!   bound: each lock a path nests adds one.
//! * Deferred holds nest only as deep as the network locks that take them, a
//!   handful, so 63 is ample.
//! * Deferred work does not nest: `run_deferred` refuses to start inside
//!   itself. An NMI does not nest either, because the processor blocks a second
//!   one until IRET (Intel SDM volume 3, "Handling Multiple NMIs"). Each is
//!   one bit.
//! * Interrupts nest on ARM64 when priority drop and deactivation are split:
//!   the handler of one runs while another is taken. Each level is a different
//!   interrupt that is active, and one that is active is not signaled again
//!   (Arm IHI 0069, "Interrupt handling state machine"). Breenix enables a few
//!   dozen, so 127 levels cannot be reached.
//! * The return window is the top bit, which the entry code of both processors
//!   tests as a sign and clears with one immediate.
//!
//! The assembly that touches the word (`syscall/entry.asm`,
//! `aarch64/syscall_entry.S`, and `aarch64/boot.S`) writes the return window's
//! bit as 31 or 0x80000000.

/// One preemption hold.
pub const PREEMPTION_ONE: u32 = 1;
/// The preemption holds.
pub const PREEMPTION_MASK: u32 = 0x0000_ffff;

/// One hold on deferred work.
pub const DEFERRED_HOLD_ONE: u32 = 1 << 16;
/// The holds on deferred work.
pub const DEFERRED_HOLD_MASK: u32 = 0x003f_0000;

/// This CPU is running deferred work.
pub const DEFERRED_RUNNING: u32 = 1 << 22;

/// This CPU is handling an NMI.
pub const NMI: u32 = 1 << 23;

/// One device interrupt.
pub const INTERRUPT_ONE: u32 = 1 << 24;
/// The device interrupts being handled.
pub const INTERRUPT_MASK: u32 = 0x7f00_0000;

/// A return is loading its target's registers.
pub const RETURN_WINDOW: u32 = 1 << 31;

/// The fields that make this CPU's code interrupt context: it runs on top of a
/// thread and not as one.
pub const INTERRUPT_CONTEXT: u32 = INTERRUPT_MASK | NMI | DEFERRED_RUNNING;

/// The fields that keep deferred work from starting. A preemption hold is not
/// one of them: whether it does depends on the locks of each processor's code.
pub const BARS_DEFERRED: u32 = INTERRUPT_CONTEXT | DEFERRED_HOLD_MASK | RETURN_WINDOW;

const _: () = {
    // Each field starts where the one below it ends, and they fill the word.
    assert!(PREEMPTION_MASK + PREEMPTION_ONE == DEFERRED_HOLD_ONE);
    assert!(DEFERRED_HOLD_MASK + DEFERRED_HOLD_ONE == DEFERRED_RUNNING);
    assert!(DEFERRED_RUNNING << 1 == NMI);
    assert!(NMI << 1 == INTERRUPT_ONE);
    assert!(INTERRUPT_MASK + INTERRUPT_ONE == RETURN_WINDOW);
    assert!(RETURN_WINDOW == 0x8000_0000, "the assembly writes this bit out");
};
