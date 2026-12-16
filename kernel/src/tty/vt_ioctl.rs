//! The virtual-terminal and KD requests on a virtual terminal's descriptor
//! (`docs/console/contract.md` section 4.1). Numbers and layouts are the
//! ioctl_list(2) numbers and ioctl_console(2) layouts and the contract's extensions.
//!
//! "The descriptor's VT" is resolved before dispatch: VT *n* for `/dev/ttyN`,
//! tty1 for `/dev/console`, the foreground for `/dev/tty0`.

use crate::console::vt::{self, Source};
use crate::syscall::errno::{EFAULT, EINVAL, ENOTTY, EPERM, ESRCH};
use crate::syscall::userptr::{copy_from_user, copy_to_user};

// ioctl_list(2), ioctl_console(2) and contract 4.1.
pub const TIOCLINUX: u64 = 0x541C;
pub const TIOCCONS: u64 = 0x541D;
pub const VT_DISALLOCATE: u64 = 0x5608;
pub const VT_OPENQRY: u64 = 0x5600;
pub const VT_GETMODE: u64 = 0x5601;
pub const VT_SETMODE: u64 = 0x5602;
pub const VT_GETSTATE: u64 = 0x5603;
pub const VT_RELDISP: u64 = 0x5605;
pub const VT_ACTIVATE: u64 = 0x5606;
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

static REDIRECT: crate::sync::SpinLock<vt::Redirect<crate::ipc::fd::OpenFileDescription, Target>> =
    crate::sync::SpinLock::new(vt::Redirect::new());

pub(crate) fn redirect(fd: i32) -> Result<i32, i32> {
    use crate::fs::devfs::DeviceType;
    use crate::ipc::fd::FdKind;
    use crate::syscall::errno::{EBADF, EIO};
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let (_, row) = guard.as_ref().and_then(|pm| pm.find_process_by_thread(tid)).ok_or(ESRCH)?;
    let entry = row.fd_table.get_io(fd).ok_or(EBADF)?;
    if row.cred.euid != 0 { return Err(EPERM); }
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
    REDIRECT.lock().set(row.cred.euid == 0, target)?;
    Ok(0)
}

pub(crate) fn redirected_write(bytes: &[u8], nonblocking: bool) -> Option<crate::syscall::SyscallResult> {
    use crate::syscall::SyscallResult;
    let target = REDIRECT.lock().target()?;
    match target {
        Target::Screen(tty, opened) => {
            let tty = tty.upgrade()?;
            if super::revoke::vt_revoked_since(tty.vt(), opened) { return None; }
            if tty.vt() != 1 { let _ = crate::fs::devfs::console_serial_write(bytes); }
            tty.write_bytes(bytes);
            Some(SyscallResult::Ok(bytes.len() as u64))
        }
        Target::Slave(pair, opened) => {
            let pair = pair.upgrade()?;
            if pair.master_closed() || pair.revoked_since(opened) { return None; }
            // A short write leaves the suffix with the caller. Mirror only
            // accepted bytes, so an interrupted writer can retry the rest.
            let result = super::pty::io::write_slave(&pair, bytes, nonblocking, opened);
            if let SyscallResult::Ok(n) = result {
                let _ = crate::fs::devfs::console_serial_write(&bytes[..n as usize]);
            } else if pair.master_closed() || pair.revoked_since(opened) {
                return None;
            }
            Some(result)
        }
    }
}

/// Whether `request` is one of this module's.
pub fn handles(request: u64) -> bool {
    matches!(
        request,
        VT_DISALLOCATE | TIOCLINUX | VT_OPENQRY | VT_GETMODE | VT_SETMODE | VT_GETSTATE | VT_RELDISP | VT_ACTIVATE | VT_WAITACTIVE | KDSETMODE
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
        root: row.cred.euid == 0,
        ctty_vt: match row.ctty {
            Some(super::ctty::TtyId::Vt(n)) => Some(usize::from(n)),
            _ => None,
        },
        chvt: row.name.rsplit('/').next() == Some("chvt"),
    })
}

/// The changing requests need root or a virtual terminal as the controlling
/// terminal; with `own`, without root, that terminal must be `vt`.
fn permit(caller: &Caller, vt: usize, own: bool) -> Result<(), i32> {
    match caller.ctty_vt {
        _ if caller.root => Ok(()),
        Some(ctty) if !own || ctty == vt => Ok(()),
        _ => Err(EPERM),
    }
}

/// The terminals some process has open: bit *n* for VT *n*. A descriptor for
/// `/dev/ttyN`, for `/dev/console` (or the console's standard streams) or for
/// `/dev/tty` resolved to a terminal counts; `/dev/tty0` and the screens do not.
fn open_terminals() -> u16 {
    crate::process::manager().as_ref().map_or(0, open_mask)
}

fn open_mask(pm: &crate::process::ProcessManager) -> u16 {
    use crate::fs::devfs::DeviceType;
    use crate::ipc::fd::FdKind;
    let mut open = 0u16;
    for (_, row) in pm.iter_processes() {
        for kind in row.fd_table.kinds() {
            match kind {
                FdKind::Device(DeviceType::Console | DeviceType::Tty) | FdKind::StdIo(_) => open |= 1 << 1,
                FdKind::Device(DeviceType::Vt(n)) => open |= 1 << n,
                _ => {}
            }
        }
    }
    open
}

/// Run request `request` on virtual terminal `vt` (1-based).
pub fn ioctl(vt: usize, request: u64, arg: u64) -> Result<i32, i32> {
    match request {
        TIOCLINUX => {
            // ioctl_console(2): subcode byte, then the target for SET only.
            let code = copy_from_user(arg as *const u8).map_err(|_| EFAULT)?;
            match code {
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
            let guard = crate::process::manager();
            let open = open_mask(guard.as_ref().ok_or(ESRCH)?);
            for n in 1..=vt::VT_COUNT {
                if arg != 0 && arg != n as u64 { continue; }
                let busy = open & (1 << n) != 0 || super::driver::vt(n).is_some_and(|t| t.get_session().is_some());
                match vt::disallocate(n, busy) {
                    Err(_) if arg == 0 => continue,
                    Err(e) => return Err(e),
                    Ok(()) if n > vt::LOGIN_COUNT => {
                        if crate::console::log_console() == n { crate::console::set_log_console(1); }
                        super::driver::remove_spare(n);
                    }
                    Ok(()) => {}
                }
            }
            Ok(0)
        }
        VT_OPENQRY => {
            let open = open_terminals();
            let free = (1..=vt::VT_COUNT).find(|n| open & (1 << n) == 0).map_or(-1, |n| n as i32);
            copy_to_user(arg as *mut i32, &free).map_err(|_| EFAULT)?;
            Ok(0)
        }
        VT_GETSTATE => {
            let state = [vt::foreground() as u16, 0, open_terminals() & !1];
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
