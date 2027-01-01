//! The judgment of the boot test `loopback_pump_does_not_busy_spin`: whether
//! a window of kloopbackd's pass count shows a pump that polls instead of
//! blocking.
//!
//! A pass is one turn of kloopbackd's loop (`net/loopback_pump.rs`). The
//! test counts the passes the pump makes while the test thread sleeps. A pump
//! that polls makes passes when no packet is queued.
//!
//! Traffic makes passes too. A loopback packet whose sender does not deliver it
//! itself wakes the pump from `enqueue_local_packet`, and one that its sender
//! leaves behind wakes it from the scheduler (`Scheduler::schedule`, `rq.rs`, and
//! `rq/arm64.rs`, by `loopback_delivery_is_due_here`), so how many passes a packet costs
//! depends on how long it waits. A window therefore tells polling from
//! traffic only when no loopback work existed in it: no packet in flight when
//! it opened or when it closed, no packet queued during it, and no softirq
//! raise during it. An enqueue raises the softirq (`kick_loopback_delivery`),
//! and so does a drain that leaves work behind (`rearm_if_work_remains`);
//! those are its 2 callers. The raise is not enough on its own: the enqueue
//! raises only after it drops the queue lock, so on SMP a packet can be
//! published, make passes and even be delivered by another CPU before its
//! raise. The queued total moves under the lock, before the packet is
//! published. Such a window is judged against the limit. A window with
//! traffic is not judged, and the test takes another.
//!
//! A pass the closing read counts is ordered after the queued count of the
//! packet that caused it: the producer counts it before its release store of
//! the queue depth, whatever woke the pump read that depth with acquire (or
//! is the producer), and the pump's release increment of its pass count pairs
//! with the test's acquire read of it.
//!
//! Dependency-free, so the host test
//! `tools/net-host-tests/tests/loopback_pump_window.rs` can check it.

/// The most passes a window without traffic may hold before it reads as
/// polling. Wakes queued before the window opened can still be pending
/// when it does, and each runs one pass that delivers no packet.
pub const QUIET_PASS_LIMIT: u64 = 4;

/// The counters the test reads when a window opens and when it closes.
///
/// At the opening, `raises` and `queued` are read before `in_flight`: a
/// packet queued between the reads is then in flight at the last, and the
/// window is not quiet. At the closing, `passes` is read before `raises`,
/// `queued` and `in_flight`, so a packet queued before the last pass counted
/// is in `queued`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// kloopbackd's passes (`loopback_pump_passes`).
    pub passes: u64,
    /// NetRx softirq raises for loopback delivery (`loopback_softirq_raises`).
    pub raises: u64,
    /// Loopback packets ever queued (`loopback_work_queued_total`). It moves
    /// under the queue lock, before the packet is published; the enqueue's
    /// raise comes only after the lock drops.
    pub queued: u64,
    /// Loopback packets queued or being delivered (`loopback_in_flight`).
    pub in_flight: usize,
}

/// What one window says about the pump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// No traffic, and no more passes than the limit.
    Quiet,
    /// No traffic, and more passes than the limit.
    BusySpin,
    /// Loopback work existed in the window, so its passes cannot tell
    /// polling from traffic. The test takes another window.
    Traffic,
}

impl Verdict {
    /// The token the boot test prints for this verdict.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::BusySpin => "busy_spin",
            Self::Traffic => "traffic",
        }
    }
}

/// Judge one window from its opening and closing samples.
pub fn judge(opened: Sample, closed: Sample) -> Verdict {
    if opened.in_flight != 0
        || closed.in_flight != 0
        || closed.queued != opened.queued
        || closed.raises != opened.raises
    {
        return Verdict::Traffic;
    }
    if closed.passes.wrapping_sub(opened.passes) > QUIET_PASS_LIMIT {
        Verdict::BusySpin
    } else {
        Verdict::Quiet
    }
}
