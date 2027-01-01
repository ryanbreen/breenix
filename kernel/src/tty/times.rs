//! When a terminal was last read and written, which stat(2) gives as its access and
//! modification times, and by which w(1) and who(1) tell how long a user has been idle.
//!
//! A read by the terminal's user moves the access time, and a write to the terminal
//! moves the modification time. Echo, kernel messages, and what the other end of a
//! pseudo-terminal does move neither. A write is a change of the status too, so it
//! moves that time as well (POSIX write). The times are whole seconds, and a second is
//! stored once, so a busy terminal writes this memory once a second.
use crate::console::vt::VT_COUNT;
use core::sync::atomic::{AtomicI64, Ordering::Relaxed};

/// `UNUSED` stands for a terminal that nobody has used since the boot.
pub struct Times {
    read: AtomicI64,
    written: AtomicI64,
    changed: AtomicI64,
}

const UNUSED: i64 = i64::MIN;

/// What stat(2) shows: st_atime, st_mtime, and st_ctime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub accessed: i64,
    pub modified: i64,
    pub changed: i64,
}

/// The virtual terminals, tty1 first.
static VTS: [Times; VT_COUNT] = [const { Times::unused() }; VT_COUNT];

/// `/dev/seat0`. Its reads are those of the input events that it gives.
pub static SEAT: Times = Times::unused();

/// Virtual terminal `number`, counted from 1.
pub fn vt(number: usize) -> Option<&'static Times> {
    VTS.get(number.checked_sub(1)?)
}

/// A read of virtual terminal `number` took bytes or an end of file.
pub fn vt_was_read(number: usize) {
    if let Some(times) = vt(number) {
        times.was_read();
    }
}

/// A write put `bytes` bytes on virtual terminal `number`.
pub fn vt_was_written(number: usize, bytes: usize) {
    if let Some(times) = vt(number).filter(|_| bytes != 0) {
        times.was_written();
    }
}

fn stamp(time: &AtomicI64) {
    let now = crate::time::current_unix_time_coarse();
    if time.load(Relaxed) != now {
        time.store(now, Relaxed);
    }
}

/// A device that keeps no times: it came with the boot.
pub fn since_boot() -> Shown {
    let boot = crate::time::rtc::get_boot_wall_time() as i64;
    Shown { accessed: boot, modified: boot, changed: boot }
}

impl Times {
    const fn unused() -> Self {
        Self { read: AtomicI64::new(UNUSED), written: AtomicI64::new(UNUSED), changed: AtomicI64::new(UNUSED) }
    }

    /// A terminal that begins now.
    pub fn begun() -> Self {
        let times = Self::unused();
        times.begin();
        times
    }

    /// The terminal is somebody's from now on.
    pub fn begin(&self) {
        self.was_read();
        self.was_written();
    }

    pub fn was_read(&self) {
        stamp(&self.read);
    }

    pub fn was_written(&self) {
        stamp(&self.written);
        self.was_changed();
    }

    /// The owner, group, or mode is another one, or the terminal was written.
    pub fn was_changed(&self) {
        stamp(&self.changed);
    }

    /// utimensat(2), with the seconds of each time that it sets.
    pub fn set(&self, read: Option<i64>, written: Option<i64>) {
        for (time, second) in [(&self.read, read), (&self.written, written)] {
            if let Some(second) = second {
                time.store(second, Relaxed);
            }
        }
        self.was_changed();
    }

    pub fn shown(&self) -> Shown {
        let boot = since_boot();
        let or_boot = |time: &AtomicI64, boot| match time.load(Relaxed) {
            UNUSED => boot,
            time => time,
        };
        Shown {
            accessed: or_boot(&self.read, boot.accessed),
            modified: or_boot(&self.written, boot.modified),
            changed: or_boot(&self.changed, boot.changed),
        }
    }
}
