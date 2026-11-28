//! Wait policy shared by the PCI and MMIO block transports.

#[derive(Debug, PartialEq, Eq)]
pub enum WaitError {
    Refused,
    DeviceFailed,
    BootstrapDeadline,
}

/// Each wait slice may finish the request or leave it in flight. A sleepable
/// caller can continue while the device is healthy. The early-boot polling
/// path uses a fixed deadline so it cannot monopolize the boot CPU.
pub fn wait_for_request(
    sleepable: bool,
    bootstrap_limit_ns: u64,
    now_ns: impl Fn() -> u64,
    mut wait_slice: impl FnMut() -> Result<bool, i32>,
    device_failed: impl Fn() -> bool,
    mut report_slow: impl FnMut(u64),
) -> Result<(), WaitError> {
    let started_ns = now_ns();
    loop {
        match wait_slice() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(_) => return Err(WaitError::Refused),
        }
        if device_failed() {
            return Err(WaitError::DeviceFailed);
        }
        let waited_ns = now_ns().saturating_sub(started_ns);
        if !sleepable && waited_ns >= bootstrap_limit_ns {
            return Err(WaitError::BootstrapDeadline);
        }
        report_slow(waited_ns);
    }
}
