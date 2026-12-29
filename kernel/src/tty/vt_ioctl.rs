//! The virtual-terminal and KD requests on a virtual terminal's descriptor
//! (`docs/console/contract.md` section 4.1). Numbers and layouts are the
//! ioctl_list(2) numbers and ioctl_console(2) layouts and the contract's extensions.
//!
//! "The descriptor's VT" is resolved before dispatch: VT *n* for `/dev/ttyN`,
//! tty1 for `/dev/console`, the foreground for `/dev/tty0`.

use crate::console::vt::{self, Source};
use crate::console::kbd::ioctl as keyboard;
use crate::console::kd_ioctl as kd;
use crate::console::font;
use crate::fs::devfs::DeviceType;
use crate::syscall::errno::{EFAULT, EINVAL, ENOTTY, ENXIO, EPERM, ESRCH};
use crate::syscall::multiplex::Waiters;
use crate::syscall::userptr::{copy_from_user, copy_to_user};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// Debian buster ioctl_list(2), ioctl_console(2) and contract 4.1.
pub const TIOCLINUX: u64 = 0x541C;
pub const TIOCCONS: u64 = 0x541D;
pub const VT_DISALLOCATE: u64 = 0x5608;
pub const VT_OPENQRY: u64 = 0x5600;
pub const VT_GETMODE: u64 = 0x5601;
pub const VT_SETMODE: u64 = 0x5602;
pub const VT_GETSTATE: u64 = 0x5603;
pub const VT_RELDISP: u64 = 0x5605;
pub const VT_ACTIVATE: u64 = 0x5606;
// console_ioctl(2), Breenix console contract section 4.1.
pub const VT_LOCKSWITCH: u64 = 0x560b;
pub const VT_UNLOCKSWITCH: u64 = 0x560c;
pub const VT_WAITACTIVE: u64 = 0x5607;
pub const KDSETMODE: u64 = 0x4B3A;
pub const KDGETMODE: u64 = 0x4B3B;
/// Breenix's own request: move the terminal's scrollback view (contract 1.6).
pub const VT_SCROLLVIEW: u64 = 0x56B0;

const KD_TEXT: u64 = 0;
const KD_GRAPHICS: u64 = 1;

/// TIOCCONS(2const) redirects only the two console aliases. Hold neither
/// the process manager nor the route lock over a potentially blocking write.
#[derive(Clone)]
enum Target {
    Screen(alloc::sync::Weak<super::TtyDevice>, u64),
    Slave(alloc::sync::Weak<super::pty::PtyPair>, u64),
}

impl Target {
    /// Whether a write that is sent here goes on without waiting, or None once output no
    /// longer goes here: to a revoked terminal, or one that has hung up.
    fn output_ready(&self) -> Option<bool> {
        match self {
            Target::Screen(tty, opened) => {
                let tty = tty.upgrade().filter(|tty| !super::revoke::vt_revoked_since(tty.vt(), *opened))?;
                Some(!tty.transmission_stopped())
            }
            Target::Slave(pair, opened) => {
                let pair = pair.upgrade().filter(|pair| !pair.master_closed() && !pair.revoked_since(*opened))?;
                Some(pair.output_ready())
            }
        }
    }

    /// The queue that such a write waits on, or that a poll for one does.
    fn writers(self) -> Option<Waiters> {
        Some(match self {
            Target::Screen(tty, _) => Waiters::Static(crate::ipc::stdin::input_queue(tty.upgrade()?.vt())),
            Target::Slave(pair, _) => Waiters::Terminal(pair.upgrade()?, |pair| &pair.slave_writers),
        })
    }
}

static REDIRECT: crate::sync::SpinLock<vt::Redirect<crate::ipc::fd::OpenFileDescription, Target>> =
    crate::sync::SpinLock::new(vt::Redirect::new());

/// How often TIOCCONS has set or reset the route: a poll that saw another number
/// before it was on its queues looks again.
static ROUTES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn routes() -> u64 { ROUTES.load(Ordering::SeqCst) }

/// The address of the open description that set the route, 0 without one: what each
/// last close compares, with no lock.
static ROUTE_OWNER: AtomicUsize = AtomicUsize::new(0);

/// The last descriptor of `description` is closed. If it set the route, that ends, and
/// who polls an alias for writing waits for the alias's own terminal again.
pub(crate) fn description_closed(description: &crate::ipc::fd::OpenFileDescription) {
    let address = core::ptr::from_ref(description).addr();
    if ROUTE_OWNER.load(Ordering::Acquire) == address
        && ROUTE_OWNER.compare_exchange(address, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    {
        route_changed();
    }
}

/// Have who polls an alias for writing look again. For a caller that may hold the
/// process manager.
fn route_changed() {
    ROUTES.fetch_add(1, Ordering::SeqCst);
    for number in [1, vt::foreground()] {
        crate::ipc::stdin::input_queue(number).notify_all_deferred();
    }
}

pub(crate) fn redirect(fd: i32) -> Result<i32, i32> {
    use crate::ipc::fd::FdKind;
    use crate::syscall::errno::{EBADF, EIO};
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let (_, row) = guard.as_ref().and_then(|pm| pm.find_process_by_thread(tid)).ok_or(ESRCH)?;
    let entry = row.fd_table.get_io(fd).ok_or(EBADF)?;
    let admin = row.cred.has(crate::process::capability::SYS_ADMIN, crate::process::user_ns::Over::First);
    if !admin { return Err(EPERM); }
    if entry.terminal_revoked() { return Err(EIO); }
    let owner = entry.open_description();
    let target = match &entry.kind {
        FdKind::Device(DeviceType::Console | DeviceType::Tty0) => None,
        FdKind::Device(DeviceType::Vt(n)) => {
            let tty = super::driver::vt(usize::from(*n)).ok_or(ENOTTY)?;
            Some((&owner, Target::Screen(alloc::sync::Arc::downgrade(&tty), entry.opened())))
        }
        FdKind::PtyMaster(p) | FdKind::PtySlave(p) =>
            Some((&owner, Target::Slave(alloc::sync::Arc::downgrade(p), entry.opened()))),
        _ => return Err(ENOTTY),
    };
    let setter = if target.is_some() { alloc::sync::Arc::as_ptr(&owner).addr() } else { 0 };
    {
        let mut route = REDIRECT.lock();
        route.set(admin, target)?;
        ROUTE_OWNER.store(setter, Ordering::Release);
    }
    // The aliases' own output may be stopped, and the target's is not.
    route_changed();
    Ok(0)
}

/// write(2) to a virtual terminal, or to /dev/console, on a description `opened` then.
/// /dev/tty0 is the terminal in the foreground now, and stays that one for the whole
/// write, as a read of it does (contract 4.1): job control, the wait for stopped output,
/// the revocation, and the bytes are all that terminal's.
pub(crate) fn write(device: DeviceType, bytes: &[u8], nonblocking: bool, opened: u64) -> crate::syscall::SyscallResult {
    use crate::syscall::SyscallResult;
    use super::{ctty::TtyRef, jobctl::{check, JobOp}};
    let Some(tty) = device.terminal().and_then(super::driver::vt) else {
        return SyscallResult::Err(ENXIO as u64);
    };
    if let Err(e) = check(&TtyRef::Vt(tty.clone()), JobOp::Write) {
        return SyscallResult::Err(e as u64);
    }
    if matches!(device, DeviceType::Console | DeviceType::Tty0) {
        if let Some(result) = redirected_write(bytes, nonblocking) {
            return result;
        }
    }
    match tty.write_opened(bytes, nonblocking, opened) {
        Ok(written) => {
            super::times::vt_was_written(tty.vt(), written);
            SyscallResult::Ok(written as u64)
        }
        Err(e) => SyscallResult::Err(e as u64),
    }
}

/// Where TIOCCONS sends the output of `device`, which it does for the console aliases.
fn route_of(device: DeviceType) -> Option<Target> {
    if matches!(device, DeviceType::Console | DeviceType::Tty0) { REDIRECT.lock().target() } else { None }
}

/// Whether `write` to `device` would go on without waiting: poll(2)'s POLLOUT. A console
/// alias that TIOCCONS redirects waits for the target, not for its own terminal.
pub(crate) fn output_ready(device: DeviceType) -> bool {
    route_of(device).and_then(|to| to.output_ready()).unwrap_or_else(|| {
        device.terminal().and_then(super::driver::vt).is_none_or(|tty| !tty.transmission_stopped())
    })
}

/// What wakes a poll of `device` for writing while TIOCCONS redirects it, besides
/// the queue of its own terminal.
pub(crate) fn redirected_writers(device: DeviceType) -> Option<Waiters> {
    route_of(device)?.writers()
}

pub(crate) fn redirected_write(bytes: &[u8], nonblocking: bool) -> Option<crate::syscall::SyscallResult> {
    use crate::syscall::SyscallResult;
    let (_owner, target) = REDIRECT.lock().acquire()?;
    // Contract 1.2 (D5): serial gets the attempted write before the target
    // can sleep, refuse it or accept a prefix. Return the target's result.
    match target {
        Target::Screen(tty, opened) => {
            let tty = tty.upgrade()?;
            if super::revoke::vt_revoked_since(tty.vt(), opened) { return None; }
            crate::fs::devfs::redirect_serial_write(bytes);
            Some(match tty.write_redirected(bytes, nonblocking, opened) {
                Ok(written) => {
                    super::times::vt_was_written(tty.vt(), written);
                    SyscallResult::Ok(written as u64)
                }
                Err(e) => SyscallResult::Err(e as u64),
            })
        }
        Target::Slave(pair, opened) => {
            let pair = pair.upgrade()?;
            if pair.master_closed() || pair.revoked_since(opened) { return None; }
            crate::fs::devfs::redirect_serial_write(bytes);
            Some(super::pty::io::write_slave(&pair, bytes, nonblocking, opened))
        }
    }
}

/// Whether `request` is one of this module's.
pub fn handles(request: u64) -> bool {
    #[cfg(target_arch = "aarch64")]
    if crate::sound::handles(request) {
        return true;
    }
    font::handles(request) || keyboard::handles(request) || kd::handles(request) || matches!(
        request,
        VT_LOCKSWITCH | VT_UNLOCKSWITCH | VT_DISALLOCATE | TIOCLINUX | VT_OPENQRY | VT_GETMODE | VT_SETMODE | VT_GETSTATE | VT_RELDISP | VT_ACTIVATE | VT_WAITACTIVE | KDSETMODE
            | KDGETMODE | VT_SCROLLVIEW
    )
}

/// The calling process as these requests see it.
struct Caller {
    /// Its process (the thread group's ID).
    pid: u64,
    root: bool,
    /// Its controlling terminal when that is a virtual terminal (1-based).
    ctty_vt: Option<usize>,
    /// Its command is `chvt`, which names its switches so.
    chvt: bool,
}

fn caller() -> Result<Caller, i32> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let pm = guard.as_ref().ok_or(ESRCH)?;
    let (pid, row) = pm.find_process_by_thread(tid).ok_or(ESRCH)?;
    let group = pm.thread_group_of(pid).unwrap_or(pid.as_u64());
    Ok(Caller {
        pid: group,
        root: row.cred.has(crate::process::capability::SYS_TTY_CONFIG, crate::process::user_ns::Over::First),
        ctty_vt: match row.ctty {
            Some(super::ctty::TtyId::Vt(n)) => Some(usize::from(n)),
            _ => None,
        },
        chvt: row.name.rsplit('/').next() == Some("chvt"),
    })
}

/// The changing requests need CAP_SYS_TTY_CONFIG or a virtual terminal as the controlling
/// terminal; with `own`, without the capability, that terminal must be `vt`.
fn permit(caller: &Caller, vt: usize, own: bool) -> Result<(), i32> {
    match caller.ctty_vt {
        _ if caller.root => Ok(()),
        Some(ctty) if !own || ctty == vt => Ok(()),
        _ => Err(EPERM),
    }
}


/// Run request `request` on virtual terminal `vt` (1-based).
pub fn ioctl(vt: usize, request: u64, arg: u64) -> Result<i32, i32> {
    match request {
        _ if font::handles(request) => {
            let root = if font::changes(request) {
                let caller = caller()?;
                permit(&caller, vt, true)?;
                caller.root
            } else {
                false
            };
            font::run(vt, request, arg, root)
        }
        _ if keyboard::handles(request) => {
            keyboard::run(vt, request, arg, || {
                let caller = caller()?;
                Ok((caller.root, caller.ctty_vt == Some(vt)))
            })
        }
        #[cfg(target_arch = "aarch64")]
        _ if crate::sound::handles(request) => {
            permit(&caller()?, vt, true)?;
            crate::sound::console_tone(request, arg).map(|()| 0)
        }
        _ if kd::handles(request) => {
            kd::run(vt, request, arg, || {
                let caller = caller()?;
                Ok((caller.root, caller.ctty_vt))
            })
        }
        TIOCLINUX => {
            // Breenix subcodes (contract 4.1). Only SET takes a second byte.
            let code = copy_from_user(arg as *const u8).map_err(|_| EFAULT)?;
            match code {
                // Blanking acts on the foreground terminal (TIOCLINUX(2const)):
                // root or a process on a virtual terminal, as for VT_ACTIVATE.
                // A graphics-mode foreground is not blanked (EBUSY).
                kd::TIOCL_BLANKSCREEN | kd::TIOCL_UNBLANKSCREEN => {
                    permit(&caller()?, vt, false)?;
                    vt::set_blank(code == kd::TIOCL_BLANKSCREEN).map(|()| 0)
                }
                kd::TIOCL_BLANKEDSCREEN => Ok(vt::blanked() as i32),
                11 => {
                    if !caller()?.root { return Err(EPERM); }
                    let bytes = copy_from_user(arg as *const [u8; 2]).map_err(|_| EFAULT)?;
                    let n = usize::from(bytes[1]);
                    let _guard = crate::process::manager();
                    if !vt::allocated(n) { return Err(crate::syscall::errno::ENXIO); }
                    crate::console::set_log_console(n);
                    Ok(0)
                }
                12 => Ok(vt::foreground() as i32),
                17 => Ok(crate::console::log_console() as i32),
                _ => Err(EINVAL),
            }
        }
        VT_DISALLOCATE => {
            permit(&caller()?, vt, false)?;
            if arg > vt::VT_COUNT as u64 { return Err(crate::syscall::errno::ENXIO); }
            let _guard = crate::process::manager();
            let open = crate::ipc::fd::vt_open_mask();
            for n in 1..=vt::VT_COUNT {
                if arg != 0 && arg != n as u64 { continue; }
                let busy = open & (1 << n) != 0 || crate::console::log_console() == n
                    || super::driver::vt(n).is_some_and(|t| t.get_session().is_some());
                let vt_was_allocated = vt::allocated(n);
                match vt::disallocate(n, busy) {
                    Err(_) if arg == 0 => continue,
                    Err(e) => return Err(e),
                    Ok(()) if n > vt::LOGIN_COUNT => {
                        if vt_was_allocated {
                            super::revoke::retire_and_wake(n);
                        }
                        super::driver::remove_spare(n);
                    }
                    // A login terminal's device stays, for the next session.
                    Ok(()) => {
                        if let Some(tty) = super::driver::vt(n) { tty.end_output(); }
                    }
                }
            }
            Ok(0)
        }
        VT_OPENQRY => {
            let open = crate::ipc::fd::vt_open_mask();
            let free = (1..=vt::VT_COUNT).find(|n| open & (1 << n) == 0).map_or(-1, |n| n as i32);
            copy_to_user(arg as *mut i32, &free).map_err(|_| EFAULT)?;
            Ok(0)
        }
        VT_GETSTATE => {
            let state = [vt::foreground() as u16, 0, crate::ipc::fd::vt_open_mask() & !1];
            copy_to_user(arg as *mut [u16; 3], &state).map_err(|_| EFAULT)?;
            Ok(0)
        }
        VT_GETMODE => {
            let (mode, relsig, acqsig) = vt::mode(vt);
            let mut bytes = [0u8; 8];
            bytes[0] = mode;
            bytes[2..4].copy_from_slice(&relsig.to_le_bytes());
            bytes[4..6].copy_from_slice(&acqsig.to_le_bytes());
            copy_to_user(arg as *mut [u8; 8], &bytes).map_err(|_| EFAULT)?;
            Ok(0)
        }
        VT_SETMODE => {
            let caller = caller()?;
            permit(&caller, vt, true)?;
            let bytes: [u8; 8] = copy_from_user(arg as *const [u8; 8]).map_err(|_| EFAULT)?;
            let relsig = i16::from_le_bytes([bytes[2], bytes[3]]);
            let acqsig = i16::from_le_bytes([bytes[4], bytes[5]]);
            vt::set_mode(vt, caller.pid, bytes[0], relsig, acqsig).map(|()| 0)
        }
        VT_RELDISP => vt::reldisp(vt, caller()?.pid, arg).map(|()| 0),
        VT_LOCKSWITCH | VT_UNLOCKSWITCH => vt::lock_switch(caller()?.root, request == VT_LOCKSWITCH).map(|()| 0),
        VT_ACTIVATE => {
            let caller = caller()?;
            permit(&caller, vt, false)?;
            let source = if caller.chvt { Source::Chvt } else { Source::Ioctl };
            vt::activate(arg, source).map(|()| 0)
        }
        VT_WAITACTIVE => vt::wait_active(arg).map(|()| 0),
        KDGETMODE => {
            let splash = vt == 1 && crate::console::splash::is_up() && crate::console::owns_screen();
            let mode = if splash || vt::kd_graphics(vt) { KD_GRAPHICS as i32 } else { KD_TEXT as i32 };
            copy_to_user(arg as *mut i32, &mode).map_err(|_| EFAULT)?;
            Ok(0)
        }
        KDSETMODE => {
            let caller = caller()?;
            permit(&caller, vt, true)?;
            let graphics = match arg {
                KD_TEXT => false,
                KD_GRAPHICS => true,
                _ => return Err(EINVAL),
            };
            // The display owner's own KD_TEXT gives the display back.
            if !graphics && vt::display_owner() == Some((caller.pid, vt)) {
                return match crate::syscall::handlers::sys_give_back_display() {
                    crate::syscall::SyscallResult::Ok(_) => Ok(0),
                    crate::syscall::SyscallResult::Err(errno) => Err(errno as i32),
                };
            }
            vt::set_kd(vt, caller.pid, graphics)?;
            // tty1's splash gives way to either mode (contract section 7).
            if vt == 1 {
                use crate::console::splash::{request, Reason};
                request(if graphics { Reason::DisplayTaken } else { Reason::KdText });
            }
            Ok(0)
        }
        VT_SCROLLVIEW => {
            let caller = caller()?;
            permit(&caller, vt, false)?;
            Ok(vt::scroll_view(vt, arg as i64 as isize) as i32)
        }
        _ => Err(ENOTTY),
    }
}
