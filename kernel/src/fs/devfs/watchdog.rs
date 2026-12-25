//! watchdog(4) and The Linux Watchdog driver API, Magic Close and ioctls.
//! Serialize updates with the hardware feeder. User memory is touched
//! outside the lock. File is shared by dup, fork, and descriptor passing.
use super::watchdog_state::{
    boot_status, identity, info, Timer, WDIOC_GETBOOTSTATUS, WDIOC_GETSTATUS, WDIOC_GETSUPPORT, WDIOC_GETTIMELEFT,
};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::{errno, userptr};
use core::sync::atomic::{AtomicBool, Ordering};

// Watchdog API ioctl ABI, group 'W', int payload, requests 5 through 7.
// ioctl(2) encoding on both supported targets, read or read/write.
const WDIOC_KEEPALIVE: u64 = 0x8004_5705;
const WDIOC_SETTIMEOUT: u64 = 0xc004_5706;
const WDIOC_GETTIMEOUT: u64 = 0x8004_5707;

struct State {
    timer: Timer,
    hardware: Option<crate::drivers::i6300esb::Deadline>,
}

static STATE: IrqSafeMutex<State> = IrqSafeMutex::new(State {
    timer: Timer::new(),
    hardware: None,
});

/// Whether the 6300ESB's timeout status bit was set when the kernel took
/// the device: its timeout reset the machine before this boot (K63).
static RECORDED_RESET: AtomicBool = AtomicBool::new(false);

/// Record the 6300ESB's timeout status, read as the kernel takes the device.
pub(crate) fn record_boot_status(expired: bool) {
    RECORDED_RESET.store(expired, Ordering::Relaxed);
}

/// The watchdog's state for `/sys/class/watchdog/watchdog0` (K63). Reading
/// it leaves GETSTATUS's keepalive flag set. On x86 the
/// kernel looks for the 6300ESB at the first open, so until then this
/// describes the software timer.
pub fn report() -> crate::fs::procfs::sysfs::WatchdogFacts {
    let state = STATE.lock();
    let hardware = state.hardware.is_some();
    crate::fs::procfs::sysfs::WatchdogFacts {
        identity: identity(hardware),
        active: state.timer.active(),
        timeout: state.timer.timeout(),
        timeleft: state.timer.time_left(now_ms()),
        status: state.timer.status(),
        bootstatus: boot_status(hardware && RECORDED_RESET.load(Ordering::Relaxed)),
    }
}

fn now_ms() -> u64 {
    let (seconds, ns) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1000).saturating_add(ns / 1_000_000)
}

impl State {
    fn reload(&mut self) {
        if let Some(device) = &mut self.hardware {
            device.reload(self.timer.deadline, now_ms());
        }
    }
}

/// Only a successful kernel health round can extend the kernel deadline.
#[cfg(target_arch = "aarch64")]
pub(crate) fn feed(device: crate::drivers::i6300esb::Deadline) {
    let mut state = STATE.lock();
    state.hardware = Some(device);
    state.reload();
}

fn software() {
    loop {
        let expired = {
            let state = STATE.lock();
            if state.hardware.is_some() { return; }
            state.timer.expired(now_ms())
        };
        if expired {
            #[cfg(target_arch = "x86_64")]
            crate::arch_impl::x86_64::platform::reset();
            #[cfg(target_arch = "aarch64")]
            crate::arch_impl::aarch64::psci::system_reset();
        }
        if crate::drivers::watchdog_round::wait(100).is_err() { return; }
    }
}

#[derive(Debug)]
pub struct File {
    installed: AtomicBool,
}

impl File {
    pub fn new() -> Self { Self { installed: AtomicBool::new(false) } }

    // Start the worker outside PM. A failed spawn leaves the device unarmed.
    pub fn prepare() -> Result<(), u64> {
        static BACKEND: spin::Once<()> = spin::Once::new();
        BACKEND.try_call_once(|| {
            #[cfg(target_arch = "aarch64")]
            if STATE.lock().hardware.is_some() { return Ok(()); }
            #[cfg(target_arch = "x86_64")]
            {
                if let Some(timer) = crate::drivers::i6300esb::discover()? {
                    STATE.lock().hardware = Some(timer);
                    return Ok(());
                }
                if !crate::arch_impl::x86_64::platform::reset_available() {
                    return Err(errno::ENODEV as u64);
                }
            }
            crate::task::kthread::kthread_run(software, "dev-watchdog")
                .map(|_| ()).map_err(|_| errno::ENOMEM as u64)
        }).map(|_| ())
    }

    pub fn install(&self, publish: impl FnOnce() -> Result<i32, i32>) -> Result<i32, i32> {
        let mut state = STATE.lock();
        let previous = state.timer;
        if !state.timer.open(now_ms()) { return Err(errno::EBUSY); }
        match publish() {
            Ok(fd) => {
                self.installed.store(true, Ordering::Release);
                state.reload();
                Ok(fd)
            }
            Err(e) => { state.timer = previous; Err(e) }
        }
    }

    pub fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        // The backend's description, which no keepalive changes.
        if request == WDIOC_GETSUPPORT {
            let support = info(STATE.lock().hardware.is_some());
            userptr::copy_to_user(arg as *mut super::watchdog_state::Info, &support)?;
            return Ok(0);
        }
        if request == WDIOC_GETBOOTSTATUS {
            let hardware = STATE.lock().hardware.is_some();
            let status = boot_status(hardware && RECORDED_RESET.load(Ordering::Relaxed)) as i32;
            userptr::copy_to_user(arg as *mut i32, &status)?;
            return Ok(0);
        }
        let input = match request {
            WDIOC_SETTIMEOUT => Some(userptr::copy_from_user(arg as *const i32)?),
            WDIOC_KEEPALIVE | WDIOC_GETTIMEOUT | WDIOC_GETSTATUS | WDIOC_GETTIMELEFT => None,
            _ => return Err(errno::ENOTTY as u64),
        };
        let answer = {
            let mut state = STATE.lock();
            let now = now_ms();
            if state.timer.expired(now) { return Err(errno::EIO as u64); }
            match request {
                WDIOC_GETSTATUS => state.timer.take_status() as i32,
                WDIOC_GETTIMELEFT => state.timer.time_left(now),
                WDIOC_KEEPALIVE => {
                    state.timer.keepalive(now);
                    state.reload();
                    return Ok(0);
                }
                _ => {
                    if let Some(value) = input {
                        // The dedicated device uses the same 120-second preload
                        // ceiling as the kernel feeder. SET returns the actual value.
                        #[cfg(target_arch = "x86_64")]
                        let value = if state.hardware.is_some() { value.min(120) } else { value };
                        if !state.timer.set(value, now) { return Err(errno::EINVAL as u64); }
                        state.reload();
                    }
                    state.timer.timeout()
                }
            }
        };
        userptr::copy_to_user(arg as *mut i32, &answer)?;
        Ok(0)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        if self.installed.load(Ordering::Acquire) {
            let mut state = STATE.lock();
            if !state.timer.expired(now_ms()) {
                state.timer.close();
                state.reload();
            }
        }
    }
}

impl crate::ipc::object::IpcFile for File {
    fn takes_offset(&self) -> bool {
        true
    }
    fn as_any(&self) -> &dyn core::any::Any { self }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let dev = super::DeviceType::Watchdog;
        if let Some(node) = super::lookup_by_inode(dev.inode()) {
            crate::syscall::fs::fill_device_stat(st, dev.inode(), node.rdev(), dev.attrs());
        }
    }

    fn poll_events(&self) -> i16 { crate::ipc::poll::events::POLLOUT }

    fn changes(&self) -> Option<(u64, u64)> { Some((0, 0)) }

    fn write(&self, bytes: &[u8], _: bool) -> Result<u64, u64> {
        let mut state = STATE.lock();
        let now = now_ms();
        if state.timer.expired(now) { return Err(errno::EIO as u64); }
        state.timer.write(bytes, now);
        state.reload();
        Ok(bytes.len() as u64)
    }
}
