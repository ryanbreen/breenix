//! Device identities and their stable devfs inode numbers.

use crate::syscall::errno::{EBADF, EINVAL, ESPIPE};

/// Device types supported by devfs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceType {
    /// /dev/null - discards writes, reads return EOF
    Null,
    Random,
    Urandom,
    Watchdog,
    /// /dev/disk<N>
    Disk(u8),
    /// /dev/disk<N>p<M>: partition M, from 1, of disk N
    Partition(u8, u8),
    /// /dev/loop<N>: a file as a disk (loop(4))
    Loop(u8),
    /// /dev/loop<N>p<M>: partition M, from 1, of the file loop device N has
    LoopPartition(u8, u8),
    /// /dev/loop-control: adds, finds, and removes loop devices
    LoopControl,
    /// E18 input endpoints, instantiated as shared open descriptions.
    InputEvents,
    Uinput,
    /// User filesystem daemon endpoint; each open starts unbound.
    Ufs,
    /// /dev/kmsg - root-only kernel log records and bounded audit writes
    Kmsg,
    /// Root-only suite records sent solely to the evidence UART.
    ScreenEvidence,
    /// /dev/console-serial - root-only, write-only: the console's serial line
    /// without its screen, for diagnostics and harness receipts (ruling DEV-235).
    ConsoleSerial,
    /// /dev/zero - discards writes, reads return zero bytes
    /// claim-lint:ok: kernel/src/fs/devfs/mod.rs device_read fills the buffer with 0.
    Zero,
    /// /dev/full - reads give `\0` characters, writes fail with ENOSPC (full(4))
    Full,
    /// /dev/console - system console (serial port)
    Console,
    /// /dev/tty - controlling terminal
    Tty,
    /// /dev/rtc0 - read-only platform real-time clock
    Rtc,
    /// /dev/net/tun - a program's end of a tunnel device (`crate::net::tunnel`)
    Tunnel,
    /// /dev/hidraw<N> - a USB HID device's own reports (`crate::drivers::hidraw`)
    HidRaw(u8),
    /// /dev/seat0 - the console seat, whose owner the display, the input
    /// event reader and sound admit (`seat`)
    Seat,
    /// /dev/sound - samples to play, mixed with every other program's
    /// (`crate::sound`)
    Sound,
    /// /dev/host-clipboard - bytes to and from the host, for its clipboard
    /// (`host_clipboard`)
    HostClipboard,
    /// /dev/ptmx - pseudo-terminal multiplexor: each open makes a new master
    Ptmx,
    /// /dev/tty0 - the foreground virtual terminal at each operation
    Tty0,
    /// /dev/tty1 .. /dev/tty8 - a virtual terminal (1-based)
    Vt(u8),
    /// /dev/vcs, /dev/vcs1 .. 8 - a terminal's screen text (0: the foreground)
    Vcs(u8),
    /// /dev/vcsa, /dev/vcsa1 .. 8 - the screen with attributes (0: the foreground)
    Vcsa(u8),
}

impl DeviceType {
    /// A terminal, by any of its names. Its input arrives in order, so it has
    /// no offsets: lseek(2) gives ESPIPE, as it does for a pipe or a socket.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Console | Self::Tty | Self::Tty0 | Self::Vt(_))
    }

    /// Whether pread(2) or pwrite(2) at `offset` may go ahead, on a descriptor
    /// opened for that direction if `permitted`. A device that is not a
    /// terminal has no position (null(4), full(4), random(4)), so the offset
    /// is ignored once it is valid.
    pub fn positional_access(self, offset: i64, permitted: bool) -> Result<(), i32> {
        if offset < 0 {
            return Err(EINVAL);
        }
        if self.is_terminal() {
            return Err(ESPIPE);
        }
        if permitted { Ok(()) } else { Err(EBADF) }
    }

    /// lseek(2) on a device without its own cursor. full(4) says that
    /// seeks succeed. There is no position to move, so it stays 0.
    pub fn seek(self, whence: i32) -> Result<u64, i32> {
        // SEEK_SET, SEEK_CUR, SEEK_END, SEEK_DATA, and SEEK_HOLE.
        if !(0..=4).contains(&whence) {
            return Err(EINVAL);
        }
        if self.is_terminal() { Err(ESPIPE) } else { Ok(0) }
    }

    /// random(4), maximum bytes returned by one read.
    pub fn random_limit(self, count: u64) -> Option<u64> {
        match self {
            Self::Random => Some(count.min(512)),
            Self::Urandom => Some(count.min(32 * 1024 * 1024)),
            _ => None,
        }
    }

    /// Get the inode number for this device
    /// Using fixed inode numbers for devices
    pub fn inode(&self) -> u64 {
        match self {
            DeviceType::Disk(n) => super::disks::DISK_INODES + u64::from(*n),
            DeviceType::Partition(n, m) => super::disks::PARTITION_INODES + (u64::from(*n) << 8 | u64::from(*m)),
            DeviceType::Loop(n) => super::disks::LOOP_INODES + u64::from(*n),
            DeviceType::LoopPartition(n, m) => super::disks::LOOP_PARTITION_INODES + (u64::from(*n) << 8 | u64::from(*m)),
            DeviceType::LoopControl => 54,
            DeviceType::Null => 2,
            DeviceType::Random => 46,
            DeviceType::Urandom => 47,
            DeviceType::Watchdog => 48,
            DeviceType::InputEvents => 41,
            DeviceType::Uinput => 42,
            DeviceType::Ufs => 44,
            DeviceType::Kmsg => 9,
            DeviceType::ScreenEvidence => 40,
            DeviceType::ConsoleSerial => 45,
            DeviceType::Zero => 3,
            DeviceType::Full => 49,
            DeviceType::Console => 4,
            DeviceType::Tty => 5,
            DeviceType::Rtc => 6,
            DeviceType::Seat => 53,
            DeviceType::Sound => 55,
            DeviceType::HostClipboard => 56,
            DeviceType::Tunnel => 57,
            DeviceType::HidRaw(n) => 60 + *n as u64,
            DeviceType::Ptmx => 7,
            DeviceType::Tty0 => 8,
            DeviceType::Vt(n) => 10 + *n as u64,
            DeviceType::Vcs(n) => 20 + *n as u64,
            DeviceType::Vcsa(n) => 30 + *n as u64,
        }
    }
}
