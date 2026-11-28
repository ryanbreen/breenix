//! KCS watchdog feeder over its transport and scheduler boundary.
use super::*;

impl policy::Transport for Kcs {
    type State = [u8; 8];
    fn configured(timer: &Self::State) -> bool {
        timer[0] & 0x47 == 0x44 && timer[1] == 1 && timer[2] == 0 && timer[4..6] == TIMER[4..6]
    }
    fn get(&mut self) -> Result<[u8; 8], &'static str> { Kcs::get(self) }
    fn before_rearm(&mut self, timer: &Self::State) {
        let flags = timer[3];
        let running = u8::from(timer[0] & 0x40 != 0);
        let countdown = u16::from_le_bytes([timer[6], timer[7]]);
        // Set clears the SMS/OS expiry flag, so keep the raw Get state first.
        let event = if flags & TIMER[3] != 0 { "expired-before-rearm" } else { "state-before-rearm" };
        crate::serial_println!(
            "[watchdog] {} flags={:#04x} running={} countdown-ticks={}",
            event, flags, running, countdown,
        );
    }
    fn set(&mut self) -> Result<(), &'static str> { self.request(0x24, &TIMER).map(|_| ()) }
    fn reset(&mut self) -> Result<(), &'static str> {
        self.request(0x22, &[])?;
        #[cfg(not(test))]
        PROGRESS.fed(now());
        Ok(())
    }
}
pub(super) fn run(port: u32) -> Result<(), &'static str> {
    #[cfg(not(test))]
    {
        FEEDER_TID.store(crate::task::scheduler::current_thread_id().unwrap_or(0), Ordering::Relaxed);
        PROGRESS.start(now());
    }
    let mut kcs = Kcs::new(port);
    let mut identified = false;
    let mut announced = false;
    let mut rounds = 0u64;
    loop {
        let result = (|| {
            if !identified {
                let (_, length) = kcs.request(1, &[])?;
                if length < 14 { return Err("device ID length"); }
                let previous = kcs.get()?;
                crate::serial_println!("[watchdog] previous-expired={}", u8::from(previous[3] & 0x10 != 0));
                identified = true;
            }
            #[cfg(not(test))]
            PROGRESS.enter(Phase::RootLookup);
            policy::feed(&mut kcs, policy::health)
        })();
        match result {
            Ok(rearmed) => {
                if announced {
                    rounds += 1;
                    if rounds % 3 == 0 { crate::serial_println!("[watchdog] healthy feeds={}", rounds); }
                }
                if rearmed || !announced {
                    crate::serial_println!("[watchdog] armed seconds=120 action=hard-reset health=root-io,root-inode");
                    announced = true;
                }
            }
            Err(reason) => crate::serial_println!("[watchdog] round failed; retrying: {}", reason),
        }
        // Retry after the scheduler wait. A stalled feeder cannot keep an
        // armed timer alive.
        #[cfg(not(test))]
        PROGRESS.enter(Phase::Waiting);
        wait(PERIOD_MS)?;
    }
}
