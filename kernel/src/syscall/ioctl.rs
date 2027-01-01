//! ioctl syscall implementation
//!
//! The ioctl (I/O control) syscall provides a mechanism for device-specific
//! operations that don't fit into the standard read/write model.
//!
//! Supports:
//! - TTY-related ioctls for terminal control
//! - PTY-specific ioctls for pseudo-terminal devices

use super::SyscallResult;
use crate::fs::attrs::inode_flags::{FS_IOC32_SETFLAGS, FS_IOC_FSSETXATTR, FS_IOC_SETFLAGS};
use crate::fs::vfs::freeze::{FIFREEZE, FITHAW};
use crate::ipc::fd::{FdKind, FdTable};
use crate::process::privilege::{require, Operation};

/// POSIX error codes
pub(crate) const EBADF: u64 = 9; // Bad file descriptor
pub(crate) const ENOTTY: u64 = 25; // Inappropriate ioctl for device
const EIO: u64 = super::errno::EIO as u64;

/// sys_ioctl - Perform I/O control operation on a file descriptor
///
/// # Arguments
/// * `fd` - File descriptor
/// * `request` - The ioctl request code
/// * `arg` - Request-specific argument (typically a pointer)
///
/// # Returns
/// * `SyscallResult::Ok(0)` on success
/// * `SyscallResult::Err(errno)` on failure
///
/// # Supported Requests
/// For TTY devices (fd 0, 1, 2):
/// - TCGETS (0x5401): Get terminal attributes
/// - TCSETS (0x5402): Set terminal attributes immediately
/// - TCSETSW (0x5403): Set terminal attributes after output drain
/// - TCSETSF (0x5404): Set terminal attributes after flush
/// - TIOCGPGRP (0x540F): Get foreground process group
/// - TIOCSPGRP (0x5410): Set foreground process group
/// - TIOCGWINSZ (0x5413): Get window size
///
/// For PTY devices:
/// - All TTY ioctls above, plus:
/// - TIOCSWINSZ (0x5414): Set window size
/// - TIOCSCTTY (0x540E): Set controlling terminal
/// - TIOCNOTTY (0x5422): Release controlling terminal
/// - TIOCGPTN (0x80045430): Get PTY number
/// - TIOCSPTLCK (0x40045431): Lock/unlock PTY slave
/// - TIOCGPTLCK (0x80045439): Get PTY lock status
pub fn sys_ioctl(fd: u64, request: u64, arg: u64) -> SyscallResult {
    // Ints, whose upper halves the caller leaves undefined: a C library may
    // pass 0x80045430 sign-extended.
    let fd = u64::from(fd as u32);
    let request = u64::from(request as u32);
    log::debug!(
        "sys_ioctl: fd={}, request={:#x}, arg={:#x}",
        fd,
        request,
        arg
    );

    #[cfg(feature = "testing")]
    if request == super::handlers::PIPE_WAKE_HOLD {
        return super::handlers::arm_pipe_wake_hold(arg);
    }

    #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
    if request == crate::drivers::xhci::replay::POINTER_REPLAY {
        return crate::drivers::xhci::replay::ioctl(arg);
    }

    #[cfg(feature = "boot_tests")]
    if request == super::blocking_io_oracle::QUERY
        || request == super::blocking_io_oracle::FIFO_FIXTURE
        || request == super::blocking_io_oracle::INPUT_QUERY
        || request == super::blocking_io_oracle::INPUT_INJECT
    {
        return super::blocking_io_oracle::dispatch(fd, request, arg);
    }

    if fd > i32::MAX as u64 { return SyscallResult::Err(EBADF); }

    if request == crate::tty::vt_ioctl::TIOCCONS {
        return match crate::tty::vt_ioctl::redirect(fd as i32) {
            Ok(n) => SyscallResult::Ok(n as u64),
            Err(e) => SyscallResult::Err(e as u64),
        };
    }
    let (kind, revoked, readable) = match get_fd_state(fd as i32) {
        Ok(state) => state, Err(error) => return SyscallResult::Err(error),
    };
    if matches!(request, 0x5450 | 0x5451 | 0x5421 | 0x5452) {
        let Some(tid) = crate::task::scheduler::current_thread_id() else { return SyscallResult::Err(EBADF); };
        let mut manager = crate::process::manager();
        let Some(pm) = manager.as_mut() else { return SyscallResult::Err(EBADF); };
        let Some((_, process)) = pm.find_process_by_thread_mut(tid) else { return SyscallResult::Err(EBADF); };
        return descriptor_ioctl(&mut process.fd_table, fd as i32, request, arg);
    }
    // A terminal revoked from this description takes no more controls.
    if revoked {
        return SyscallResult::Err(EIO);
    }
    // Flags are metadata: a read-only mount refuses them for what has none as well, such as a device.
    if matches!(request, FS_IOC_SETFLAGS | FS_IOC32_SETFLAGS | FS_IOC_FSSETXATTR) {
        if let Err(error) = super::metadata::descriptor_entry(fd as i32).and_then(|entry| entry.may_change()) {
            return SyscallResult::Err(error);
        }
    }
    if matches!(request, FIFREEZE | FITHAW) {
        return super::file_ioctl::freeze(fd as i32, request == FIFREEZE);
    }
    if request == 0x541b { // FIONREAD / TIOCINQ
        let count = match &kind {
            FdKind::PtyMaster(p) => Some(p.slave_to_master.lock().available()),
            FdKind::PtySlave(p) => Some(p.ldisc.lock().bytes_available()),
            FdKind::StdIo(_) | FdKind::Device(crate::fs::devfs::DeviceType::Tty | crate::fs::devfs::DeviceType::Console) => Some(crate::ipc::stdin::available()),
            FdKind::Device(device @ (crate::fs::devfs::DeviceType::Tty0 | crate::fs::devfs::DeviceType::Vt(_))) => {
                device.terminal().and_then(crate::tty::driver::vt).map(|tty| tty.input_available())
            }
            FdKind::PipeRead(p) | FdKind::PipeWrite(p) | FdKind::FifoRead(_, p, _) | FdKind::FifoWrite(_, p, _) => Some(p.lock().available()),
            FdKind::Ipc(object) => super::inotify::unread(object.as_ref()),
            _ => None,
        };
        return match count {
            Some(n) => match super::userptr::copy_to_user(arg as *mut i32, &(n.min(i32::MAX as usize) as i32)) {
                Ok(()) => SyscallResult::Ok(0), Err(e) => SyscallResult::Err(e),
            },
            None => SyscallResult::Err(ENOTTY),
        };
    }
    if matches!(kind, FdKind::Device(crate::fs::devfs::DeviceType::Rtc)) {
        if matches!(request, 0x7003 | 0x7004) { // RTC_UIE_ON and RTC_UIE_OFF
            return rtc_ticks(fd as i32, request == 0x7003);
        }
        return rtc_ioctl(request, arg);
    }
    if matches!(kind, FdKind::Device(crate::fs::devfs::DeviceType::Seat)) {
        return match crate::fs::devfs::seat::ioctl(request, arg) {
            Ok(n) => SyscallResult::Ok(n),
            Err(e) => SyscallResult::Err(e),
        };
    }
    if matches!(kind, FdKind::Device(crate::fs::devfs::DeviceType::LoopControl)) {
        return match crate::fs::devfs::loop_ioctl::control(request, arg) {
            Ok(n) => SyscallResult::Ok(n),
            Err(e) => SyscallResult::Err(e),
        };
    }
    if let FdKind::Ipc(object) = &kind {
        if let Some(file) = object.as_any().downcast_ref::<crate::fs::devfs::watchdog::File>() {
            return match file.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            };
        }
        if let Some(disk) = object.as_any().downcast_ref::<crate::fs::devfs::disk_file::DiskFile>() {
            return match disk.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            };
        }
        if let Some(file) = object.as_any().downcast_ref::<crate::drivers::hidraw::File>() {
            return match file.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            };
        }
        if let Some(file) = object.as_any().downcast_ref::<crate::drivers::usbfs::File>() {
            return match file.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(errno) => SyscallResult::Err(errno as u64),
            };
        }
        if let Some(file) = object.as_any().downcast_ref::<crate::net::tunnel::File>() {
            return match file.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            };
        }
        if let Some(file) = object.as_any().downcast_ref::<super::namespace::NamespaceFile>() {
            return match file.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            };
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(sound) = object.as_any().downcast_ref::<crate::sound::File>() {
            return match sound.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n),
                Err(e) => SyscallResult::Err(e),
            };
        }
        if let Some(input) = object.as_any().downcast_ref::<crate::input::stream::InputFile>() {
            return match input.ioctl(request, arg) {
                Ok(n) => SyscallResult::Ok(n), Err(e) => SyscallResult::Err(e),
            };
        }
    }
    if let FdKind::Socket(socket) = &kind {
        return super::net_ioctl::dispatch(socket, request, arg);
    }
    let node = match &kind {
        FdKind::RegularFile(file) => Some(file.open.node.clone()),
        FdKind::Directory(file) => Some(file.lock().open.node.clone()),
        _ => None,
    };
    if let Some(node) = node {
        if let Some(result) = super::file_ioctl::dispatch(&node, request, arg) {
            return result;
        }
        use crate::fs::breenfs::abi::{SCRUB_START, SCRUB_CANCEL, SNAPSHOT_CREATE, SNAPSHOT_DELETE, SNAPSHOT_RENAME, SNAPSHOT_NEXT};
        const EPERM: u64 = super::errno::EPERM as u64;
        if matches!(request, SCRUB_START | SCRUB_CANCEL | SNAPSHOT_CREATE | SNAPSHOT_DELETE | SNAPSHOT_RENAME | SNAPSHOT_NEXT)
            && require(Operation::Administer).is_err() {
            return SyscallResult::Err(EPERM);
        }
        return match node.filesystem.ioctl(&node, request, arg) {
            Ok(value) => SyscallResult::Ok(value),
            Err(error) => SyscallResult::Err(error.0 as u64),
        };
    }
    let resolved = resolve_terminal(kind);
    let (tty, side) = match resolved {
        Ok(resolved) => resolved,
        Err(result) => return result,
    };

    let result = if request == crate::tty::ioctl::TIOCSCTTY {
        crate::tty::ctty::take(&tty, side, arg, readable)
    } else { crate::tty::ioctl::dispatch(&tty, side, request, arg) };
    match result {
        Ok(ret) => SyscallResult::Ok(ret as u64),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

/// Resolve an open descriptor after generic controls and fd validation.
fn resolve_terminal(kind: FdKind) -> Result<(crate::tty::ctty::TtyRef, crate::tty::ioctl::Side), SyscallResult> {
    use crate::tty::ctty::TtyRef;
    use crate::tty::ioctl::Side;
    match kind {
        FdKind::PtyMaster(pair) => Ok((TtyRef::Pty(pair), Side::Master)),
        FdKind::PtySlave(pair) => Ok((TtyRef::Pty(pair), Side::Slave)),
        FdKind::Device(crate::fs::devfs::DeviceType::Console | crate::fs::devfs::DeviceType::Tty)
            | FdKind::StdIo(_) => console().map(|tty| (tty, Side::Console)),
        // A virtual terminal; /dev/tty0 is the foreground one at this call.
        FdKind::Device(device @ (crate::fs::devfs::DeviceType::Tty0 | crate::fs::devfs::DeviceType::Vt(_))) => {
            match device.terminal().and_then(crate::tty::driver::vt) {
                Some(tty) => Ok((TtyRef::Vt(tty), Side::Console)),
                None => Err(SyscallResult::Err(ENOTTY)),
            }
        }
        _ => Err(SyscallResult::Err(ENOTTY)),
    }
}

/// Descriptor-wide ioctls apply to open descriptors before driver dispatch.
fn descriptor_ioctl(table: &mut FdTable, fd: i32, request: u64, arg: u64) -> SyscallResult {
    use crate::ipc::fd::{flags::FD_CLOEXEC, status_flags::{O_ASYNC, O_NONBLOCK}};
    let Some(entry) = table.get_io(fd) else { return SyscallResult::Err(EBADF); };
    match request {
        0x5421 => { // FIONBIO: status belongs to the shared open description.
            let enabled: i32 = match super::userptr::copy_from_user(arg as *const i32) {
                Ok(v) => v, Err(e) => return SyscallResult::Err(e),
            };
            entry.update_status_flags(O_NONBLOCK, if enabled != 0 { O_NONBLOCK } else { 0 });
            SyscallResult::Ok(0)
        }
        0x5450 | 0x5451 => { // FIONCLEX / FIOCLEX are per-descriptor.
            let flags = if request == 0x5451 { entry.flags | FD_CLOEXEC } else { entry.flags & !FD_CLOEXEC };
            match table.set_fd_flags(fd, flags) {
                Ok(()) => SyscallResult::Ok(0), Err(e) => SyscallResult::Err(e as u64),
            }
        }
        // FIOASYNC. Do not accept a subscription whose promised notifications
        // cannot be delivered: SIGIO tells of Unix-domain sockets alone.
        0x5452 if entry.set_async(entry.status_flags() & O_ASYNC != 0) => {
            match super::userptr::copy_from_user(arg as *const i32) {
                Ok(on) => {
                    entry.set_async(on != 0);
                    SyscallResult::Ok(0)
                }
                Err(e) => SyscallResult::Err(e),
            }
        }
        _ => SyscallResult::Err(ENOTTY),
    }
}

/// The descriptor's kind, whether it is a terminal revoked from it, and whether
/// it is open for reading: all of one descriptor, whatever dup2 puts there next.
fn fd_state(table: &crate::ipc::fd::FdTableInner, fd: u64) -> Result<(FdKind, bool, bool), u64> {
    if fd > i32::MAX as u64 { return Err(EBADF); }
    let entry = table.get_io(fd as i32).ok_or(EBADF)?;
    let kind = entry.kind.try_snapshot().map_err(|error| error as u64)?;
    Ok((kind, entry.terminal_revoked(), entry.readable()))
}

/// The console terminal.
fn console() -> Result<crate::tty::ctty::TtyRef, SyscallResult> {
    match crate::tty::console() {
        Some(tty) => Ok(crate::tty::ctty::TtyRef::Vt(tty)),
        None => {
            log::warn!("sys_ioctl: TTY subsystem not initialized");
            Err(SyscallResult::Err(EBADF))
        }
    }
}

/// Serializes the RTC's alarm requests and RTC_SET_TIME. A setter checks,
/// programs, and checks again under it, so another setter cannot land in
/// between or be undone by this one's rollback, and a reader sees an alarm
/// before or after a change, not during one. Arguments are copied in before
/// it is taken and results copied out after it is released.
fn rtc_lock() -> crate::sync::SleepGuard<'static, ()> {
    static SETTER: spin::Once<crate::sync::SleepLock<()>> = spin::Once::new();
    SETTER.call_once(|| crate::sync::SleepLock::new(())).lock()
}

/// The clock's time, its alarm, and the alarm's time as struct rtc_time,
/// read under the RTC lock so no setter's change is seen halfway. `pending`
/// asks whether the alarm has matched (`rtc::read_alarm`).
pub(crate) fn rtc_alarm_state(pending: bool) -> Result<(u64, crate::time::rtc::Alarm, crate::time::rtc_alarm::Tm), u64> {
    use crate::time::{rtc::{self, AlarmAt}, rtc_alarm as alarm};
    let _reader = rtc_lock();
    let now = rtc::read_rtc_time().map_err(|_| EIO)?;
    let state = rtc::read_alarm(pending).map_err(|_| EIO)?;
    let time = match state.at {
        AlarmAt::Daily { raw, status_b, qualified } => alarm::daily_tm(raw, status_b, qualified, now),
        AlarmAt::Counter(at) => alarm::tm(u64::from(at)),
    };
    Ok((now, state, time))
}

/// rtc(4)'s alarm requests (need K62); `time::rtc_alarm` holds the rules.
/// Only root changes the alarm (EPERM, as for RTC_SET_TIME); a clock with no
/// alarm Breenix drives refuses the six alarm requests with EINVAL. The
/// argument is copied in before the clock is read, RTC_AIE_ON and RTC_AIE_OFF
/// do not read the clock at all, and an enabled alarm is checked again against
/// the clock once programmed: one now out of reach (its time passed, or the
/// PC RTC's day was exceeded) is turned off and refused (EINVAL), and a clock
/// that cannot be read then turns it off with EIO.
fn rtc_alarm_ioctl(request: u64, arg: u64) -> Result<(), u64> {
    use crate::time::rtc::{self, AlarmTime};
    use crate::time::rtc_alarm::{self as alarm, Kind, Tm, WkAlrm};
    let einval = super::errno::EINVAL as u64;
    let kind = rtc::alarm_kind().ok_or(einval)?;
    let reads = matches!(request, alarm::RTC_ALM_READ | alarm::RTC_WKALM_RD);
    if !reads {
        require(Operation::Clock)?;
    }
    let now = || rtc::read_rtc_time().map_err(|_| EIO);
    match request {
        alarm::RTC_AIE_ON | alarm::RTC_AIE_OFF => {
            let _setter = rtc_lock();
            rtc::write_alarm(None, Some(request == alarm::RTC_AIE_ON)).map_err(|_| EIO)
        }
        alarm::RTC_ALM_SET => {
            let tm: Tm = super::userptr::copy_from_user(arg as *const Tm)?;
            let _setter = rtc_lock();
            let time = match kind {
                Kind::Daily => AlarmTime::Daily(alarm::daily_fields(&tm, true).ok_or(einval)?),
                Kind::Counter => {
                    let of_day = alarm::clock(&tm).ok_or(einval)?;
                    let now = now()?;
                    let at = alarm::next_after(now, of_day);
                    alarm::accept(kind, now, at, false).map_err(|e| e as u64)?;
                    AlarmTime::Counter(at as u32)
                }
            };
            rtc::write_alarm(Some(time), None).map_err(|_| EIO)
        }
        alarm::RTC_WKALM_SET => {
            let wake: WkAlrm = super::userptr::copy_from_user(arg as *const WkAlrm)?;
            let at = alarm::calendar(&wake.time).ok_or(einval)?;
            let time = match kind {
                Kind::Daily => AlarmTime::Daily(alarm::daily_fields(&wake.time, false).ok_or(einval)?),
                Kind::Counter => AlarmTime::Counter(at as u32),
            };
            let enabled = wake.enabled != 0;
            let _setter = rtc_lock();
            alarm::accept(kind, now()?, at, enabled).map_err(|e| e as u64)?;
            rtc::write_alarm(Some(time), Some(enabled)).map_err(|_| EIO)?;
            if !enabled {
                return Ok(());
            }
            // A match that passed while the alarm was programmed would come a
            // day late on the PC RTC; the PL031 counter would not match again.
            let refused = match now() {
                Ok(after) => alarm::accept(kind, after, at, true).err().map(|e| e as u64),
                Err(e) => Some(e),
            };
            match refused {
                None => Ok(()),
                Some(e) => {
                    rtc::write_alarm(None, Some(false)).map_err(|_| EIO)?;
                    Err(e)
                }
            }
        }
        _ => {
            // The RTC lock is released before the copy out.
            let (_, state, time) = rtc_alarm_state(request == alarm::RTC_WKALM_RD)?;
            if request == alarm::RTC_ALM_READ {
                return super::userptr::copy_to_user(arg as *mut Tm, &time);
            }
            let wake = WkAlrm { enabled: u8::from(state.enabled), pending: u8::from(state.pending), pad: [0; 2], time };
            super::userptr::copy_to_user(arg as *mut WkAlrm, &wake)
        }
    }
}

/// Count the clock's seconds for this open of it, or stop (`time::rtc_tick`).
/// EINVAL for a clock that is read through the firmware, which has no such interrupt.
fn rtc_ticks(fd: i32, on: bool) -> SyscallResult {
    use crate::time::{rtc, rtc_tick};
    if rtc::alarm_kind().is_none() {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    // Hold the open clock itself. Its number can lead to another file by the time
    // that an update has been waited out, which is done without the manager's lock.
    let clock = {
        let Some(tid) = crate::task::scheduler::current_thread_id() else { return SyscallResult::Err(EBADF); };
        let guard = crate::process::manager();
        let entry = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid))
            .and_then(|(_, process)| process.fd_table.get_io(fd));
        match entry {
            Some(entry) if matches!(entry.kind, FdKind::Device(crate::fs::devfs::DeviceType::Rtc)) => entry.open_description(),
            Some(_) => return SyscallResult::Err(ENOTTY),
            None => return SyscallResult::Err(EBADF),
        }
    };
    if !on {
        rtc_tick::stop(&clock.stream_cursor);
    } else if rtc::between_updates(|| rtc_tick::start(&clock.stream_cursor)).is_none() {
        return SyscallResult::Err(EIO);
    }
    SyscallResult::Ok(0)
}

/// What `hwclock --param-get` asks: the clock's features, by the bits of linux/rtc.h. It has
/// no other parameter, and this one cannot be set.
fn rtc_parameter(request: u64, arg: u64) -> Result<(), u64> {
    use crate::time::rtc_alarm as alarm;
    const FEATURES: u64 = 0;
    const ALARM: u64 = 1 << 0;
    const UPDATE_INTERRUPT: u64 = 1 << 4;
    // struct rtc_param: the parameter, its value, and an index with four bytes after it.
    let [parameter, _, index] = super::userptr::copy_from_user(arg as *const [u64; 3])?;
    if request != alarm::RTC_PARAM_GET || parameter != FEATURES || index as u32 != 0 {
        return Err(super::errno::EINVAL as u64);
    }
    let features = if crate::time::rtc::alarm_kind().is_some() { ALARM } else { 0 } | UPDATE_INTERRUPT;
    super::userptr::copy_to_user(arg as *mut [u64; 3], &[parameter, features, index])
}

/// rtc(4) on /dev/rtc0: RTC_RD_TIME, root's RTC_SET_TIME, and the alarm requests.
fn rtc_ioctl(request: u64, arg: u64) -> SyscallResult {
    use crate::time::rtc_alarm as alarm;
    if matches!(request, alarm::RTC_AIE_ON | alarm::RTC_AIE_OFF | alarm::RTC_ALM_SET | alarm::RTC_ALM_READ
        | alarm::RTC_WKALM_SET | alarm::RTC_WKALM_RD) {
        return match rtc_alarm_ioctl(request, arg) {
            Ok(()) => SyscallResult::Ok(0),
            Err(e) => SyscallResult::Err(e),
        };
    }
    if request == 0x4024_700a { // RTC_SET_TIME: UTC calendar, root only.
        if let Err(errno) = require(Operation::Clock) {
            return SyscallResult::Err(errno);
        }
        let tm: [i32; 9] = match super::userptr::copy_from_user(arg as *const [i32; 9]) {
            Ok(tm) => tm, Err(e) => return SyscallResult::Err(e),
        };
        if !(100..=199).contains(&tm[5]) || !(0..=11).contains(&tm[4])
            || !(1..=31).contains(&tm[3]) || !(0..=23).contains(&tm[2])
            || !(0..=59).contains(&tm[1]) || !(0..=59).contains(&tm[0]) {
            return SyscallResult::Err(22);
        }
        let dt = crate::time::DateTime { year: (tm[5] + 1900) as u16,
            month: (tm[4] + 1) as u8, day: tm[3] as u8,
            hour: tm[2] as u8, minute: tm[1] as u8, second: tm[0] as u8 };
        if dt.day > crate::time::rtc::days_in_month(dt.month, dt.year) { return SyscallResult::Err(22); }
        let _setter = rtc_lock();
        return match crate::time::rtc::write_rtc_time(dt) {
            Ok(()) => SyscallResult::Ok(0), Err(_) => SyscallResult::Err(5),
        };
    }
    if matches!(request, alarm::RTC_PARAM_GET | alarm::RTC_PARAM_SET) {
        return match rtc_parameter(request, arg) {
            Ok(()) => SyscallResult::Ok(0),
            Err(e) => SyscallResult::Err(e),
        };
    }
    if request != 0x8024_7009 { return SyscallResult::Err(ENOTTY); }
    let stamp = match crate::time::rtc::read_rtc_time() {
        Ok(stamp) => stamp,
        Err(_) => return SyscallResult::Err(5),
    };
    let dt = crate::time::DateTime::from_unix_timestamp(stamp);
    let jan1 = crate::time::DateTime { year: dt.year, month: 1, day: 1, hour: 0, minute: 0, second: 0 }.to_unix_timestamp();
    // Linux struct rtc_time, with struct tm's month/year origins.
    let tm = [i32::from(dt.second), i32::from(dt.minute), i32::from(dt.hour),
        i32::from(dt.day), i32::from(dt.month) - 1, i32::from(dt.year) - 1900,
        ((stamp / 86400 + 4) % 7) as i32, ((stamp - jan1) / 86400) as i32, 0];
    match super::userptr::copy_to_user(arg as *mut [i32; 9], &tm) {
        Ok(()) => SyscallResult::Ok(0), Err(e) => SyscallResult::Err(e),
    }
}

/// `fd_state` of the caller's descriptor `fd`; EBADF if it is not open.
/// x86_64: from the table the caller's row publishes to it, without
/// PROCESS_MANAGER (#1650), unless a hold of that lock is changing it.
fn get_fd_state(fd: i32) -> Result<(FdKind, bool, bool), u64> {
    #[cfg(target_arch = "x86_64")]
    if let Some(state) = super::handlers::current_fd_table()
        .and_then(|table| table.try_read_lockless(|inner| fd_state(inner, fd as u64)))
    {
        return state;
    }
    let thread_id = crate::task::scheduler::current_thread_id().ok_or(EBADF)?;
    let manager_guard = crate::process::manager();
    let manager = manager_guard.as_ref().ok_or(EBADF)?;
    let (_, process) = manager.find_process_by_thread(thread_id).ok_or(EBADF)?;
    fd_state(&process.fd_table, fd as u64)
}

crate::syscall::plain_data::plain_data! {
    crate::time::rtc_alarm::WkAlrm { enabled, pending, pad, time }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::fd::{flags::FD_CLOEXEC, status_flags::O_NONBLOCK};

    #[test]
    fn closed_standard_descriptors_are_ebadf() {
        let mut table = FdTable::new();
        for fd in 0..=2 {
            assert!(fd_state(&table, fd).is_ok());
            table.close(fd as i32).unwrap();
            assert!(matches!(fd_state(&table, fd), Err(EBADF)));
            assert_eq!(descriptor_ioctl(&mut table, fd as i32, 0x5451, 0), SyscallResult::Err(EBADF));
        }
    }

    #[test]
    fn fd_lookup_distinguishes_open_nonterminal_from_closed_and_out_of_range() {
        let mut table = FdTable::empty();
        let fd = table.alloc(FdKind::Device(crate::fs::devfs::DeviceType::Null)).unwrap();
        assert!(matches!(fd_state(&table, fd as u64), Ok((FdKind::Device(crate::fs::devfs::DeviceType::Null), false, _))));
        assert!(matches!(resolve_terminal(fd_state(&table, fd as u64).unwrap().0),
            Err(SyscallResult::Err(ENOTTY))));
        assert!(matches!(fd_state(&table, i32::MAX as u64 + 1), Err(EBADF)));
        assert!(matches!(fd_state(&table, u64::MAX), Err(EBADF)));
        table.close(fd).unwrap();
        assert!(matches!(fd_state(&table, fd as u64), Err(EBADF)));
    }

    #[test]
    fn descriptor_controls_preserve_independent_flags_and_validate_user_copy() {
        let mut table = FdTable::new();
        let one = 1i32;
        assert_eq!(descriptor_ioctl(&mut table, 0, 0x5421, &one as *const i32 as u64), SyscallResult::Ok(0));
        assert_eq!(table.get(0).unwrap().status_flags() & O_NONBLOCK, O_NONBLOCK);
        assert_eq!(descriptor_ioctl(&mut table, 0, 0x5451, 0), SyscallResult::Ok(0));
        assert_eq!(table.get(0).unwrap().flags & FD_CLOEXEC, FD_CLOEXEC);
        assert_eq!(descriptor_ioctl(&mut table, 0, 0x5450, 0), SyscallResult::Ok(0));
        assert_eq!(table.get(0).unwrap().flags & FD_CLOEXEC, 0);
        assert_eq!(table.get(0).unwrap().status_flags() & O_NONBLOCK, O_NONBLOCK);
        assert_eq!(descriptor_ioctl(&mut table, 0, 0x5421, 0), SyscallResult::Err(14));
        assert_eq!(descriptor_ioctl(&mut table, 0, 0x5452, 0), SyscallResult::Err(ENOTTY));
    }
}
