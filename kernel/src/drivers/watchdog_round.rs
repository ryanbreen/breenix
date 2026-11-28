//! Feed after the caller's health check. Readback detects lost configuration
//! before the next reset command.
pub trait Transport {
    type State;
    fn configured(state: &Self::State) -> bool;
    fn get(&mut self) -> Result<Self::State, &'static str>;
    fn before_rearm(&mut self, _state: &Self::State) {}
    fn set(&mut self) -> Result<(), &'static str>;
    fn reset(&mut self) -> Result<(), &'static str>;
}
pub fn feed<T: Transport>(transport: &mut T, health: impl FnOnce() -> Result<(), &'static str>) -> Result<bool, &'static str> {
    health()?;
    let state = transport.get()?;
    let rearm = !T::configured(&state);
    if rearm {
        transport.before_rearm(&state);
        transport.set()?;
    }
    transport.reset()?;
    if !T::configured(&transport.get()?) { return Err("watchdog settings readback"); }
    Ok(rearm)
}

/// If the probe starved at admission, another completed command on the
/// same device proves progress for this round.
#[cfg(any(test, target_arch = "x86_64"))]
pub fn allow_progress_on_admission_timeout<E: PartialEq>(
    result: Result<(), E>,
    timeout: E,
    progressed: impl FnOnce() -> bool,
) -> Result<(), E> {
    if result == Err(timeout) && progressed() { Ok(()) } else { result }
}

#[cfg(not(test))]
pub fn wait(ms: u64) -> Result<(), &'static str> {
    use crate::task::{scheduler, thread::ThreadState};
    let tid = scheduler::current_thread_id().ok_or("watchdog has no thread context")?;
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let until = seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
        .saturating_add(ms.saturating_mul(1_000_000));
    scheduler::with_current(|scheduler| scheduler.block_current_for_timer(until));
    #[cfg(target_arch = "x86_64")]
    scheduler::yield_current();
    loop {
        #[cfg(target_arch = "x86_64")]
        crate::arch_halt_with_interrupts();
        #[cfg(target_arch = "aarch64")]
        {
            let _ = scheduler::check_and_clear_need_resched();
            scheduler::schedule();
        }
        match scheduler::thread_state(tid) {
            Some(ThreadState::BlockedOnTimer) => {},
            Some(_) => return Ok(()),
            None => return Err("watchdog thread disappeared"),
        }
    }
}
#[cfg(not(test))]
pub fn health() -> Result<(), &'static str> {
    // ARM retains a preemption level around the health check. Register it
    // as the thread's sleepable baseline so disk I/O can release it to park.
    #[cfg(target_arch = "aarch64")]
    let _io_context = crate::task::park::Braked::new();
    crate::fs::vfs::root_filesystem()
        .and_then(|fs| fs.check_live()).map_err(|_| "root metadata invalid")
}
