//! Bounded receive draining with a shared request and claim.

/// Result of a bounded network RX poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollOutcome {
    Drained,
    BudgetExhausted,
    InProgress,
}

/// Take frames from the `ports` ports in turn, at most `turn` from one before the
/// next, until none has any and nobody has asked again, or `budget` is spent.
/// `receive` takes at most so many frames from a port, and returns how many it had.
///
/// `requested` says that some port may have a new frame, not which. Whoever takes it
/// back looks at all of them again, since the one it was set for may have had its turn.
///
/// Returns what is left of the budget, and whether somebody asked. That may have been
/// a card's interrupt, which turned further ones off and leaves it to the deferred
/// work to turn them on, so a drain that is not itself that work has to raise it.
#[cfg(any(target_arch = "aarch64", test))]
pub fn rounds(
    requested: &core::sync::atomic::AtomicBool,
    ports: usize,
    budget: u32,
    turn: u32,
    mut receive: impl FnMut(usize, u32) -> u32,
) -> (u32, bool) {
    let mut remaining = budget;
    let mut asked = false;
    loop {
        let mut more = false;
        for port in 0..ports {
            let most = turn.min(remaining);
            let taken = receive(port, most);
            remaining -= taken;
            more |= taken == most;
        }
        if remaining == 0 {
            return (remaining, asked);
        }
        let again = requested.swap(false, core::sync::atomic::Ordering::SeqCst);
        asked |= again;
        if !(more || again) {
            return (remaining, asked);
        }
    }
}

#[cfg(any(target_arch = "x86_64", test))]
pub fn drain(
    requested: &core::sync::atomic::AtomicBool,
    draining: &core::sync::atomic::AtomicBool,
    budget: u32,
    mut receive: impl FnMut(&mut [u8]) -> Option<usize>,
    mut deliver: impl FnMut(&[u8]),
) -> PollOutcome {
    use core::sync::atomic::Ordering::SeqCst;

    // Request, then claim. The holder releases, then reads the request, so
    // with sequentially consistent ordering one of the two always sees the
    // other: either this claim succeeds or the holder drains again.
    // claim-lint:ok: SeqCst orders both flag operations; tests/net_rx_claim.rs exercises the request during a drain.
    requested.store(true, SeqCst);
    let mut buffer = [0u8; 2048];
    let mut remaining = budget;
    loop {
        if draining
            .compare_exchange(false, true, SeqCst, SeqCst)
            .is_err()
        {
            return PollOutcome::InProgress;
        }
        requested.store(false, SeqCst);

        while remaining > 0 {
            let Some(len) = receive(&mut buffer) else {
                break;
            };
            deliver(&buffer[..len]);
            remaining -= 1;
        }

        draining.store(false, SeqCst);
        if remaining == 0 {
            crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
            return PollOutcome::BudgetExhausted;
        }
        if !requested.load(SeqCst) {
            return PollOutcome::Drained;
        }
    }
}
