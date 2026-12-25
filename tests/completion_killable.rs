//! Pin the killable completion's signal checks and sleep publication.
const COMPLETION: &str = include_str!("../kernel/src/task/completion.rs");
const SYSCALL: &str = include_str!("../kernel/src/syscall/mod.rs");

#[test]
fn killable_wait_checks_fatal_signal_at_each_syscall_wait_boundary() {
    assert!(COMPLETION.contains("pub fn wait_timeout_killable("));
    let inner = COMPLETION.split("fn sleep(").nth(1).unwrap()
        .split("pub fn complete(").next().unwrap();
    assert_eq!(inner.matches("wait_mode.signal_pending()").count(), 3);
    let after_store = inner.find("// Fast check after waiter store").unwrap();
    let enable = inner.find("let released = crate::task::park::release_baseline()").unwrap();
    let block = inner.find("let already_done =").unwrap();
    let wake = inner.find("// Clear BlockedOnIO state after wake").unwrap();
    let checks: Vec<_> = inner.match_indices("wait_mode.signal_pending()").map(|(i, _)| i).collect();
    assert!(after_store < checks[0] && checks[0] < enable);
    // In the lock hold that publishes the block, so a sender cannot come between.
    let publish = inner.find("sched.block_current_for_io_with_timeout(").unwrap();
    assert!(enable < block && block < checks[1] && checks[1] < publish);
    assert!(wake < checks[2]);
    assert!(inner.contains("thread.uninterruptible_io = wait_mode == WaitMode::Uninterruptible"));
    assert!(COMPLETION.contains("WaitMode::Killable => crate::syscall::fatal_signal_pending()"));
    assert!(SYSCALL.contains("pub fn fatal_signal_pending()"));
    assert!(SYSCALL.contains("signals.mirror.pending() & crate::signal::constants::sig_mask(crate::signal::constants::SIGKILL) != 0"));
}

#[test]
fn arm64_completion_saves_the_blocked_continuation_before_reclamation() {
    let sleep = COMPLETION.split_once("fn sleep(").unwrap().1
        .split_once("fn poll_early_boot(").unwrap().0;
    let release = sleep.find("crate::task::park::release_baseline()").unwrap();
    let publish = sleep.find("sched.block_current_for_io_with_timeout(").unwrap();
    let switch = sleep.find("context_switch::schedule_from_kernel()").unwrap();
    assert!(release < publish && publish < switch);
    assert!(
        !sleep[publish..switch].contains("run_deferred_reclamation("),
        "reclamation can acquire locks after BlockedOnIO is published"
    );
}
