//! The documented watchdog API, in monotonic milliseconds. One open
//! description owns the device. A non-magic last close leaves it running.
//!
//! Status requests (need K63), from watchdog(4) and the kernel's watchdog
//! API documentation ("The Linux Watchdog driver API"): GETSUPPORT fills
//! struct watchdog_info (options, firmware_version, and a 32-byte identity),
//! and GETSTATUS, GETBOOTSTATUS, and GETTIMELEFT each fill an int. The
//! request numbers ('W' 0, 1, 2, and 10) and the WDIOF_* values are interface
//! facts from the published ABI header linux/watchdog.h, which the rust-lang
//! libc crate does not bind; ioctl(2) gives the encoding.

/// _IOR('W', 0, struct watchdog_info), then _IOR('W', n, int).
pub(super) const WDIOC_GETSUPPORT: u64 = 0x8028_5700;
pub(super) const WDIOC_GETSTATUS: u64 = 0x8004_5701;
pub(super) const WDIOC_GETBOOTSTATUS: u64 = 0x8004_5702;
pub(super) const WDIOC_GETTIMELEFT: u64 = 0x8004_570a;

/// The card was reset by the watchdog last time.
pub(super) const WDIOF_CARDRESET: u32 = 0x0020;
/// The timeout can be set and read.
pub(super) const WDIOF_SETTIMEOUT: u32 = 0x0080;
/// A write of 'V' before the last close stops the timer.
pub(super) const WDIOF_MAGICCLOSE: u32 = 0x0100;
/// A keepalive arrived since the status was last asked for.
pub(super) const WDIOF_KEEPALIVEPING: u32 = 0x8000;

/// struct watchdog_info.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Info {
    pub(super) options: u32,
    pub(super) firmware_version: u32,
    pub(super) identity: [u8; 32],
}

/// The backend's name: the Intel 6300ESB's timer, or the kernel's own timer
/// that resets the machine when it runs out.
pub(super) fn identity(hardware: bool) -> &'static str {
    if hardware { "Intel 6300ESB timer" } else { "Breenix software timer" }
}

/// What the backend can report. Only the 6300ESB records that it reset the
/// machine (its timeout status bit survives the reset), so only it offers
/// WDIOF_CARDRESET; neither has temperature, fan, or power sensors.
pub(super) fn info(hardware: bool) -> Info {
    let mut info = Info {
        options: WDIOF_SETTIMEOUT | WDIOF_MAGICCLOSE | WDIOF_KEEPALIVEPING,
        firmware_version: 0,
        identity: [0; 32],
    };
    if hardware {
        info.options |= WDIOF_CARDRESET;
    }
    let name = identity(hardware).as_bytes();
    info.identity[..name.len()].copy_from_slice(name);
    info
}

/// GETBOOTSTATUS: WDIOF_CARDRESET when the hardware recorded that its
/// timeout reset the machine before this boot.
pub(super) fn boot_status(recorded_reset: bool) -> u32 {
    if recorded_reset { WDIOF_CARDRESET } else { 0 }
}

#[derive(Clone, Copy)]
pub(super) struct Timer {
    opened: bool,
    magic: bool,
    pinged: bool,
    seconds: i32,
    pub(super) deadline: Option<u64>,
}

impl Timer {
    pub(super) const fn new() -> Self {
        // Breenix default, matching the kernel health watchdog.
        Self { opened: false, magic: false, pinged: false, seconds: 120, deadline: None }
    }

    pub(super) fn open(&mut self, now: u64) -> bool {
        if self.opened || self.expired(now) { return false; }
        self.opened = true;
        self.magic = false;
        self.keepalive(now);
        true
    }

    pub(super) fn timeout(&self) -> i32 { self.seconds }

    pub(super) fn set(&mut self, seconds: i32, now: u64) -> bool {
        if seconds < 1 { return false; }
        self.seconds = seconds;
        self.keepalive(now);
        true
    }

    pub(super) fn keepalive(&mut self, now: u64) {
        self.pinged = true;
        self.deadline = Some(now.saturating_add(self.seconds as u64 * 1000));
    }

    pub(super) fn write(&mut self, bytes: &[u8], now: u64) {
        if !bytes.is_empty() {
            self.magic = bytes.contains(&b'V');
            self.keepalive(now);
        }
    }

    pub(super) fn close(&mut self) {
        self.opened = false;
        if self.magic { self.deadline = None; }
    }

    pub(super) fn expired(&self, now: u64) -> bool {
        self.deadline.is_some_and(|deadline| now >= deadline)
    }

    /// Whether the /dev/watchdog deadline is running.
    pub(super) fn active(&self) -> bool { self.deadline.is_some() }

    /// The status flags, as the sysfs `status` file reads them.
    pub(super) fn status(&self) -> u32 {
        if self.pinged { WDIOF_KEEPALIVEPING } else { 0 }
    }

    /// GETSTATUS: the status flags, after which a keepalive is reported
    /// again only when another arrives.
    pub(super) fn take_status(&mut self) -> u32 {
        let status = self.status();
        self.pinged = false;
        status
    }

    /// Whole seconds left on the /dev/watchdog deadline, rounded down; 0 while it is stopped.
    pub(super) fn time_left(&self, now: u64) -> i32 {
        self.deadline.map_or(0, |deadline| (deadline.saturating_sub(now) / 1000).min(i32::MAX as u64) as i32)
    }
}
