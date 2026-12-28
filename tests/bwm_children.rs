#[path = "../userspace/programs/src/bwm/children.rs"]
mod children;

use children::{Children, Composed, LaunchError, Shown, Wait};

#[test]
fn reaps_all_exits_and_reports_the_launches_that_failed() {
    let mut children = Children::default();
    for (pid, path) in [(11, "/bin/crashes"), (12, "/bin/refuses"), (13, "/bin/done")] { children.track(pid, path.as_bytes()); }
    // 99 is not a launch: it had its window, or bwm did not start it.
    let mut exits = vec![(13, 0), (11, 11), (99, 1 << 8), (12, 3 << 8)];
    let mut interrupted = true;
    let failed = children.reap(|| {
        if std::mem::take(&mut interrupted) { return Wait::Interrupted; }
        exits.pop().map_or(Wait::Empty, |(pid, status)| Wait::Exited(pid, status))
    });
    assert_eq!(failed, [(b"/bin/refuses".to_vec(), LaunchError::Ended(3 << 8)), (b"/bin/crashes".to_vec(), LaunchError::Ended(11))]);
    assert!(exits.is_empty() && children.is_empty());
}

#[test]
fn acknowledges_composed_first_commit_for_its_owner() {
    let mut children = Children::default();
    children.track(42, b"/bin/slow");
    assert!(children.awaits([7, 42].into_iter()) && !children.awaits([7].into_iter()));
    let frame = [Composed { id: 7, commit: 1, pixels: 1 }];
    assert!(children.acknowledge(&[Shown { id: 7, owner: 99 }], &frame).is_empty());
    assert!(children.acknowledge(&[Shown { id: 7, owner: 42 }], &[Composed { id: 7, commit: 0, pixels: 0 }]).is_empty());
    assert_eq!(children.acknowledge(&[Shown { id: 7, owner: 42 }], &frame), vec![42]);
    assert!(children.acknowledge(&[Shown { id: 7, owner: 42 }], &frame).is_empty());
    assert!(children.is_empty());
    // What it does after its window is its own affair.
    let mut ended = Some(Wait::Exited(42, 11));
    assert!(children.reap(|| ended.take().unwrap_or(Wait::Empty)).is_empty());
}

#[test]
fn a_failed_launch_says_why() {
    for (error, reason) in [
        (LaunchError::from_errno(2), "There is no program at /bin/x."),
        (LaunchError::from_errno(12), "There is not enough memory to start /bin/x, or too many programs are running."),
        (LaunchError::from_errno(13), "/bin/x could not be started: Permission denied."),
        (LaunchError::Ended(3 << 8), "/bin/x ended with status 3 before it opened a window."),
        (LaunchError::Ended(0x80 | 11), "/bin/x crashed with signal 11 before it opened a window."),
        (LaunchError::Ended(9), "/bin/x was stopped by signal 9 before it opened a window."),
    ] {
        assert_eq!(error.reason("/bin/x"), reason);
    }
}
