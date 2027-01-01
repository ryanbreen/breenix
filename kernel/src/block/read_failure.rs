//! Typed block read failures (E24 coordinator ledger 520(r) and 734(i1)).
use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AhciReadError {
    Range,
    BufferSize,
    /// The caller's context may neither park nor poll (design §6): a
    /// receipt, and EIO.
    NotSleepable,
    /// Early boot polls its own commands, so a port another thread owns
    /// there is a contract violation, not a wait.
    EarlyBootPortOwned,
    /// No completion source will complete a sleeping caller's command on
    /// this CPU: the controller has no interrupt and this CPU no poller.
    CompletionNotReady,
    Interrupted,
    WaitPublication,
    AdmissionTimeout,
    ControllerAbsent,
    Setup(&'static str),
    Issue(&'static str),
    Wait(&'static str),
    Finish(&'static str),
}

impl AhciReadError {
    pub fn phase(self) -> &'static str {
        match self {
            Self::ControllerAbsent | Self::Setup(_) => "setup",
            Self::Issue(_) => "issue",
            Self::Wait(_) => "wait",
            Self::Finish(_) => "finish",
            _ => "admission",
        }
    }

    /// A failure before submission cannot establish a failure of the sector.
    pub fn pre_issue(self) -> bool {
        !matches!(self, Self::Wait(_) | Self::Finish(_))
    }

    /// The caller, or its wait for its turn, ended the request before the
    /// device took it. A disk that did not come back, or a request that is
    /// wrong, is no such thing.
    pub fn refused(self) -> bool {
        matches!(self, Self::NotSleepable | Self::EarlyBootPortOwned | Self::CompletionNotReady
            | Self::Interrupted | Self::WaitPublication | Self::AdmissionTimeout)
    }
}

impl fmt::Display for AhciReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ahci_phase={} ahci_error={self:?}", self.phase())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtioReadFailure {
    pub reason: &'static str,
    pub stage: &'static str,
    pub device: usize,
    pub sector: u64,
    pub bytes: usize,
    pub thread: Option<u64>,
    pub context_count: u32,
    pub kill_custody: Option<u64>,
    pub in_irq_context: bool,
    pub interrupts_enabled: bool,
    pub timer_ready: bool,
    pub gate_locked: bool,
    pub gate_wedged: bool,
    pub pending_token: u32,
    pub completed_token: u32,
    pub waiter_thread: u64,
    pub completed_desc: u32,
    pub completed_status: u32,
    pub used_idx: u32,
    pub last_used_idx: u32,
    pub device_status: u32,
}
/// The VirtIO read gate's reason when a read's waiter could not be allocated,
/// for its range or for a chain slot, before any of the read was issued.
pub const WAITER_NO_MEMORY: &str = "Block MMIO request waiter could not be allocated";

/// A block driver's reason when a kill ended a request's wait for its turn:
/// the calling thread's own state, not an answer from the device
/// (`BlockError::KillClaimed`).
pub const KILLED_ERROR: &str = "Block request ended by a kill while it waited for its turn";

/// A block driver's reason when there was no memory to wait for the request's
/// turn (`BlockError::OutOfMemory`).
pub const NO_WAITER_ERROR: &str = "Block request waiter publication refused";

impl VirtioReadFailure {
    /// A kill refused the request, at its admission or at its wait for a chain
    /// slot.
    pub fn context_refused(self) -> bool {
        matches!(self.stage, "gate-publish-refused" | "gate-kill-claimed") || self.reason == KILLED_ERROR
    }

    /// The read was refused before issue because its waiter could not be
    /// allocated: a memory refusal, which the caller retries once memory frees.
    pub fn memory_refused(self) -> bool {
        self.reason == WAITER_NO_MEMORY
    }

    /// The request was refused before it was issued, so it establishes no
    /// failure of the sector: a kill, or the block I/O caller rule (design
    /// §6), which refuses a context that may not sleep with EIO, or a device
    /// with no armed completion source (`irq-unavailable`), which
    /// `read_sectors` refuses before `transfer` issues anything.
    pub fn pre_issue(self) -> bool {
        self.context_refused()
            || self.memory_refused()
            || matches!(self.stage, "gate-not-sleepable" | "gate-early-boot-busy" | "irq-unavailable")
    }
}
impl fmt::Display for VirtioReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "virtio_reason={:?} virtio_stage={} virtio_device={} virtio_sector={} virtio_bytes={} virtio_thread={:?} virtio_preempt_count={} virtio_kill_custody={:?} virtio_in_interrupt={} virtio_irqs={} virtio_timer={} virtio_gate_locked={} virtio_gate_wedged={} virtio_pending_token={} virtio_completed_token={} virtio_waiter_thread={} virtio_completed_desc={} virtio_completed_status={} virtio_used_idx={} virtio_last_used_idx={} virtio_device_status={:#x}",
            self.reason, self.stage, self.device, self.sector, self.bytes, self.thread,
            self.context_count, self.kill_custody, u8::from(self.in_irq_context), u8::from(self.interrupts_enabled),
            u8::from(self.timer_ready), u8::from(self.gate_locked), u8::from(self.gate_wedged),
            self.pending_token, self.completed_token, self.waiter_thread, self.completed_desc, self.completed_status,
            self.used_idx, self.last_used_idx, self.device_status)
    }
}
