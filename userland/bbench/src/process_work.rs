use crate::{Metrics, Phases};
use bu_sys::bench::{await_reclamation, fork_exec_wait, settle_reclamation, ReclaimObservation};
use std::io;
use std::path::Path;
use std::time::Instant;

/// Breenix's cumulative count of receipts pushed onto the deferred-reclaim
/// queue, from the `reclaim_queued` line of /proc/stat. Linux's /proc/stat
/// lacks that line.
fn reclaim_queued(stat: &str) -> Option<u64> {
    stat.lines()
        .find_map(|line| line.strip_prefix("reclaim_queued "))
        .and_then(|value| value.trim().parse().ok())
}

/// Whether the timed window must wait for the reclaim queue to drain: unless
/// the kernel shows that no receipt entered its queue between the two reads,
/// some of the children's reclamation may still be outstanding after the last
/// wait4.
fn reclamation_deferred(before: Option<u64>, after: Option<u64>) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => after != before,
        _ => true,
    }
}

/// The sample's headline. Without deferral it ends at the last wait4. With it,
/// the clock runs on from the mark to the end of the reclaim wait without a
/// gap: a drain on another CPU during the boundary's /proc/stat read is
/// reclamation the sample must still pay for.
fn headline_ns(fork_wait_ns: u64, boundary_read_ns: u64, reclaim_ns: u64, deferred: bool) -> u64 {
    if deferred {
        fork_wait_ns + boundary_read_ns + reclaim_ns
    } else {
        fork_wait_ns
    }
}

pub fn fork_exec(
    path: &Path,
    count: usize,
    metrics: &mut Metrics,
    phases: &mut Phases,
) -> io::Result<()> {
    // Keep debts from the SSH setup and earlier samples out of this sample.
    settle_reclamation()?;
    // The mark reads /proc/stat before its timestamp, so the first read of the
    // queued count is outside the timed window.
    let mut phase = Phases::mark();
    let queued_before = reclaim_queued(&phase.1);
    fork_exec_wait(path, count)?;
    // The boundary's /proc/stat read follows its timestamp. It is outside the
    // headline when the sample ends at the last wait4, and inside it when the
    // sample waits on reclamation (`headline_ns`); census_read_ns reports it.
    let fork_wait_ns = phases.advance("fork_wait", &mut phase);
    let queued_after = reclaim_queued(&phase.1);
    let read_start = phase.0;
    phase.0 = Instant::now();
    let census_read_ns = phase.0.duration_since(read_start).as_nanos() as u64;
    let deferred = reclamation_deferred(queued_before, queued_after);
    // When the count did not move, each child's spaces were retired in its own
    // exit or exec before wait4 could reap it (`retire_own_space` in the
    // kernel's process_task.rs), so the last wait4 ends the work. Otherwise
    // the window runs on until no receipt is outstanding, polled without a
    // sleep so it ends at the last settle (RIG.md, fork-exec).
    let (observation, reclaim_ns) = if deferred {
        let observation = await_reclamation()?;
        (observation, phases.advance("reclaim", &mut phase))
    } else {
        (ReclaimObservation::default(), 0)
    };
    metrics.extend([
        ("fork_exec_ns", headline_ns(fork_wait_ns, census_read_ns, reclaim_ns, deferred)),
        ("fork_wait_ns", fork_wait_ns),
        ("reclaim_ns", reclaim_ns),
        ("reclaim_polls", observation.polls),
        ("reclaim_read_ns", observation.read_ns),
        ("reclaim_deferred", u64::from(deferred)),
        ("census_read_ns", census_read_ns),
        ("children", count as u64),
    ]);
    if let (Some(before), Some(after)) = (queued_before, queued_after) {
        metrics.insert("reclaim_queued", after.wrapping_sub(before));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_ends_at_the_last_wait4_only_when_the_queued_count_did_not_move() {
        let stat = |queued: u64| format!("cpu0 1 2\nforks 7\nreclaim_queued {queued}\nexecs 3\n");
        assert_eq!(reclaim_queued(&stat(41)), Some(41));
        assert!(!reclamation_deferred(reclaim_queued(&stat(41)), reclaim_queued(&stat(41))));
        assert!(reclamation_deferred(reclaim_queued(&stat(41)), reclaim_queued(&stat(42))));
        // Linux has no such count: it keeps the timed wait, as before this field.
        let linux = "cpu  1 2 3\nprocs_running 1\n";
        assert_eq!(reclaim_queued(linux), None);
        assert!(reclamation_deferred(reclaim_queued(linux), reclaim_queued(linux)));
        assert!(reclamation_deferred(Some(1), None));
    }

    #[test]
    fn a_deferred_sample_times_the_boundary_read_between_its_phases() {
        // Review of #3667, sample 2 of wf-head-4fb1e6f8b: fork/wait, the boundary
        // read, and the reclaim wait, against the 9,690,625 ns continuous interval.
        assert_eq!(headline_ns(8_277_209, 16_083, 1_397_333, true), 9_690_625);
        // Without deferral the sample ends at the last wait4, before the read.
        assert_eq!(headline_ns(8_277_209, 16_083, 0, false), 8_277_209);
    }
}
