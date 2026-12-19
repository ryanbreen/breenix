//! The documented watchdog API, in monotonic milliseconds. One open
//! description owns the device. A non-magic last close leaves it running.
#[derive(Clone, Copy)]
pub(super) struct Timer {
    opened: bool,
    magic: bool,
    seconds: i32,
    pub(super) deadline: Option<u64>,
}

impl Timer {
    pub(super) const fn new() -> Self {
        // Breenix default, matching the kernel health watchdog.
        Self { opened: false, magic: false, seconds: 120, deadline: None }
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
}
