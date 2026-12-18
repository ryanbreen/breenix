//! Run on the main thread so SIGCHLD cannot escape to a test harness thread.
#[cfg(target_os = "freebsd")]
fn main() -> std::io::Result<()> {
    use bu_sys::{launch, signal::*, SignalSet};
    use std::{process::Command, time::Duration};

    let before = SignalSet::current()?;
    let mut cmd = Command::new("/usr/bin/true");
    let mask = sigmask(SIGCHLD);
    let restore = launch::monitor(&mut cmd, mask, true)?;
    let mut child = cmd.spawn()?;
    let pending = launch::wait_signal(mask, Some(Duration::from_secs(2)));
    assert!(child.wait()?.success());
    restore();
    assert_eq!(pending?, Some(SIGCHLD));
    assert_eq!(SignalSet::current()?, before);
    bu_sys::default_sigchld()?;
    let mut child = None::<std::process::Child>;
    let status = bu_sys::wait_for_child(|| {
        if let Some(child) = &mut child {
            return child.try_wait();
        }
        child = Some(Command::new("/usr/bin/true").spawn()?);
        Ok(None)
    })?;
    assert!(status.success());
    assert_eq!(SignalSet::current()?, before);
    Ok(())
}

#[cfg(not(target_os = "freebsd"))]
fn main() {}
