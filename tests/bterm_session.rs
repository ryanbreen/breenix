#[allow(dead_code)] // The fake drives the same close algorithm as the POSIX adapter.
#[path = "../userspace/programs/src/bterm/session.rs"]
mod session;

use std::{
    io,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Signal(i32, i32),
    Close(i32),
    Reap(i32),
}

struct Fake {
    calls: Vec<Call>,
    now: Instant,
    group_exists: bool,
    polls_before_exit: usize,
}

impl session::SessionOps for Fake {
    fn signal(&mut self, target: i32, signal: i32) -> io::Result<()> {
        self.calls.push(Call::Signal(target, signal));
        if target < 0 && !self.group_exists {
            return Err(io::Error::from_raw_os_error(3));
        }
        Ok(())
    }

    fn close_master(&mut self, fd: i32) -> io::Result<()> {
        self.calls.push(Call::Close(fd));
        Ok(())
    }

    fn reap(&mut self, child: i32) -> io::Result<Option<i32>> {
        self.calls.push(Call::Reap(child));
        if self.polls_before_exit == 0 {
            return Ok(Some(73 << 8));
        }
        self.polls_before_exit -= 1;
        Ok(None)
    }

    fn now(&self) -> Instant {
        self.now
    }
}

#[test]
fn closing_a_tab_hangs_up_its_group_and_reaps_the_shell() {
    let mut fake = Fake {
        calls: Vec::new(),
        now: Instant::now(),
        group_exists: true,
        polls_before_exit: 0,
    };
    let mut closing = session::Closing::start(&mut fake, 42, Some(42), 5);
    assert!(matches!(closing.step(&mut fake), Some(Ok(()))));
    assert_eq!(
        fake.calls,
        [Call::Signal(-42, 1), Call::Close(5), Call::Reap(42)]
    );
}

#[test]
fn closing_before_setsid_signals_the_child_and_forces_cleanup_after_grace() {
    let mut fake = Fake {
        calls: Vec::new(),
        now: Instant::now(),
        group_exists: false,
        polls_before_exit: 2,
    };
    let mut closing = session::Closing::start(&mut fake, 42, Some(42), 5);
    // Each step comes back at once, so the window goes on while a program takes its time.
    assert!(closing.step(&mut fake).is_none());
    fake.now += Duration::from_secs(10);
    assert!(closing.step(&mut fake).is_none());
    assert!(matches!(closing.step(&mut fake), Some(Ok(()))));
    assert_eq!(
        fake.calls,
        [
            Call::Signal(-42, 1),
            Call::Signal(42, 1),
            Call::Close(5),
            Call::Reap(42),
            Call::Reap(42),
            Call::Signal(-42, 9),
            Call::Signal(42, 9),
            Call::Reap(42),
        ]
    );
}
