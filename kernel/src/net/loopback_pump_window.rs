//! The judgment of the boot test `loopback_pump_does_not_busy_spin`: whether
//! a window of kloopbackd's pass count shows a pump that polls instead of
//! blocking.
//!
//! A pass is one turn of kloopbackd's loop (`net/loopback_pump.rs`). The
//! test counts the passes the pump makes while the test thread sleeps, and a
//! pump that polls makes passes with nothing to deliver.
//!
//! Dependency-free, so the host test
//! `tools/net-host-tests/tests/loopback_pump_window.rs` can check it.

/// The most passes a window may hold before it reads as polling.
pub const QUIET_PASS_LIMIT: u64 = 4;

/// The counters the test reads when a window opens and when it closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// kloopbackd's passes (`loopback_pump_passes`).
    pub passes: u64,
    /// NetRx softirq raises for loopback delivery (`loopback_softirq_raises`).
    pub raises: u64,
    /// Loopback packets queued or being delivered (`loopback_in_flight`).
    pub in_flight: usize,
}

/// What one window says about the pump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The window held no more passes than the limit.
    Quiet,
    /// The window held more passes than the limit.
    BusySpin,
}

impl Verdict {
    /// The token the boot test prints for this verdict.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::BusySpin => "busy_spin",
        }
    }
}

/// Judge one window from its opening and closing samples.
pub fn judge(opened: Sample, closed: Sample) -> Verdict {
    if closed.passes.wrapping_sub(opened.passes) > QUIET_PASS_LIMIT {
        Verdict::BusySpin
    } else {
        Verdict::Quiet
    }
}
