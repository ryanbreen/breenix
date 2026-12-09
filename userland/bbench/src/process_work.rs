use crate::{Metrics, Phases};
use bu_sys::bench::{fork_exec_wait, settle_reclamation};
use std::io;
use std::path::Path;

pub fn fork_exec(
    path: &Path,
    count: usize,
    metrics: &mut Metrics,
    phases: &mut Phases,
) -> io::Result<()> {
    // Keep debts from the SSH setup and earlier samples out of this sample.
    settle_reclamation()?;
    let mut phase = Phases::mark();
    let start = phase.0;
    fork_exec_wait(path, count)?;
    let fork_wait_ns = phases.advance("fork_wait", &mut phase);
    let observation = settle_reclamation()?;
    let reclaim_ns = phases.advance("reclaim", &mut phase);
    metrics.extend([
        (
            "fork_exec_ns",
            phase.0.duration_since(start).as_nanos() as u64,
        ),
        ("fork_wait_ns", fork_wait_ns),
        ("reclaim_ns", reclaim_ns),
        ("reclaim_polls", observation.polls),
        ("reclaim_read_ns", observation.read_ns),
        ("children", count as u64),
    ]);
    Ok(())
}
