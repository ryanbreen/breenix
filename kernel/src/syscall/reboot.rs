//! Final power transition, after PID 1 has stopped services and ended users.
//! The ABI uses the published reboot magic words and command values.
use super::SyscallResult;
#[path = "power_token_validation.rs"]
mod power_token_validation;
use crate::process::privilege::{self, Operation};
use core::sync::atomic::{AtomicBool, Ordering};
use power_token_validation::{transition, Action};

static HALTING: AtomicBool = AtomicBool::new(false);

/// reboot(2) LINUX_REBOOT_CMD_CAD_ON (true) and CAD_OFF (false); proc(5)'s
/// /proc/sys/kernel/ctrl-alt-del shows it as 1 and 0. Off at boot, so the
/// keystroke goes to PID 1 until something turns the immediate restart on.
static CTRL_ALT_DEL_RESTARTS: AtomicBool = AtomicBool::new(false);
/// A Ctrl-Alt-Del keystroke the console's render thread has not acted on.
static CTRL_ALT_DEL_PENDING: AtomicBool = AtomicBool::new(false);

/// /proc/sys/kernel/ctrl-alt-del (proc(5)).
pub fn ctrl_alt_del_restarts() -> bool {
    CTRL_ALT_DEL_RESTARTS.load(Ordering::Acquire)
}

/// Writing /proc/sys/kernel/ctrl-alt-del: as reboot(2) CAD_ON or CAD_OFF.
pub fn set_ctrl_alt_del_restarts(restart: bool) {
    CTRL_ALT_DEL_RESTARTS.store(restart, Ordering::Release);
}

/// The keystroke, from the console's key path in interrupt context: no lock,
/// no allocation. The render thread acts on it (`take_ctrl_alt_del`).
pub fn ctrl_alt_del_pressed() {
    CTRL_ALT_DEL_PENDING.store(true, Ordering::Release);
    crate::console::nudge();
}

/// Act on a Ctrl-Alt-Del keystroke, from the console's render thread.
/// reboot(2): with CAD on, the keystroke causes "the action associated with
/// LINUX_REBOOT_CMD_RESTART" at once; with it off, "a SIGINT signal to be sent
/// to init (process 1)". This kernel's restart first makes the filesystems
/// read-only, as its reboot(2) restart does.
pub fn take_ctrl_alt_del() {
    if !CTRL_ALT_DEL_PENDING.swap(false, Ordering::AcqRel) {
        return;
    }
    if ctrl_alt_del_restarts() {
        crate::serial_println!("[shutdown] ctrl-alt-del restart");
        let _ = crate::fs::vfs::shutdown();
        #[cfg(target_arch = "x86_64")]
        {
            crate::serial::flush_log();
            crate::arch_impl::x86_64::platform::reset();
        }
        #[cfg(target_arch = "aarch64")]
        {
            crate::serial::drain_output();
            crate::arch_impl::aarch64::psci::system_reset();
            // The firmware refused; the filesystems are already read-only.
            crate::hlt_loop();
        }
    }
    let init = crate::process::manager().as_ref().and_then(|manager| manager.designated_init());
    if let Some(init) = init {
        crate::syscall::signal::signal_process_from_kernel(init, crate::signal::constants::SIGINT);
    }
}

/// No locks or device accesses after a peer starts parking.
pub(crate) fn park_if_halting() {
    if HALTING.load(Ordering::Acquire) {
        // SAFETY: shutdown is complete and this CPU will never return.
        unsafe { crate::arch_disable_interrupts() };
        crate::hlt_loop();
    }
}

fn halt() -> ! {
    #[cfg(target_arch = "x86_64")]
    use crate::arch_impl::PerCpuOps;
    #[cfg(target_arch = "x86_64")]
    use crate::arch_impl::x86_64::{apic, smp, X86PerCpu as Local};
    #[cfg(target_arch = "aarch64")]
    use crate::arch_impl::aarch64::{constants, gic, smp, Aarch64PerCpu as Local};
    crate::arch_without_interrupts(|| {
        let me = Local::cpu_id() as usize;
        HALTING.store(true, Ordering::Release);
        for cpu in 0..crate::task::scheduler::MAX_CPUS {
            if cpu == me || !smp::is_cpu_online(cpu) { continue; }
            #[cfg(target_arch = "x86_64")]
            if let Some(id) = smp::cpu_apic_id(cpu) {
                let _ = apic::send_ipi(id, apic::Ipi::Nmi);
            }
            #[cfg(target_arch = "aarch64")]
            gic::send_sgi(constants::SGI_WAKE as u8, cpu as u8);
        }
        crate::hlt_loop()
    })
}

/// reboot(2) of a caller in the created PID namespace `pids`: that ends, and the machine
/// goes on.
fn end_namespace(pids: &crate::process::pid_ns::PidNs, magic: u64, magic2: u64, command: u64) -> Result<(), u64> {
    use crate::signal::constants::{SIGHUP, SIGINT};
    privilege::require_over(Operation::Reboot, &pids.owner())?;
    // LINUX_REBOOT_CMD_RESTART2, which restarts with a command that nobody reads here.
    const RESTART2: u32 = 0xa1b2_c3d4;
    let sig = match transition(command, true, false) {
        _ if !power_token_validation::magic_ok(magic, magic2) => return Err(super::errno::EINVAL as u64),
        Ok(Action::Restart) => SIGHUP,
        Err(_) if command as u32 == RESTART2 => SIGHUP,
        Ok(Action::Halt | Action::PowerOff) => SIGINT,
        _ => return Err(super::errno::EINVAL as u64),
    };
    super::signal::end_namespace(pids, sig);
    Ok(())
}

pub fn sys_reboot(magic: u64, magic2: u64, command: u64) -> SyscallResult {
    let pids = crate::task::thread::current_pid_ns();
    if !pids.is_first() {
        return end_namespace(&pids, magic, magic2, command).map_or_else(SyscallResult::Err, |()| SyscallResult::Ok(0));
    }
    if let Err(errno) = privilege::require(Operation::Reboot) {
        return SyscallResult::Err(errno);
    }
    if !power_token_validation::magic_ok(magic, magic2) {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if let Ok(Action::CtrlAltDel(restart)) = transition(command, false, false) {
        CTRL_ALT_DEL_RESTARTS.store(restart, Ordering::Release);
        return SyscallResult::Ok(0);
    }
    // The service supervisor owns shutdown ordering; root's CLI asks it over
    // the credential-checked control socket rather than bypassing it.
    let caller = match crate::syscall::leaf::sys_getpid() {
        SyscallResult::Ok(pid) => crate::process::ProcessId::new(pid),
        SyscallResult::Err(errno) => return SyscallResult::Err(errno),
    };
    let (action, others): (Action, bool) = {
        let manager = crate::process::manager();
        let Some(manager) = manager.as_ref() else {
            return SyscallResult::Err(super::errno::EPERM as u64);
        };
        let Some(init) = manager.designated_init() else {
            return SyscallResult::Err(super::errno::EPERM as u64);
        };
        // One that is ending already (SIGKILL, or an exit) and has not ended is stuck in the
        // kernel. It runs no more user code, and waiting for it would keep the machine up.
        let others = manager.iter_processes().any(|(pid, process)| {
            pid != init && !process.is_terminated() && process.group_end_status.is_none()
        });
        match transition(command, caller == init, false) {
            Ok(action) => (action, others),
            Err(errno) => return SyscallResult::Err(errno),
        }
    };
    // Halt never delegates a power transition or emits a host receipt.
    let token = match if action == Action::Halt { Ok(None) } else { power_token() } {
        Ok(token) => token,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // A machine with a token is turned off by the host that gave it. Any other must be
    // ready to turn itself off before its file systems are made read-only.
    #[cfg(target_arch = "x86_64")]
    if action == Action::PowerOff && token.is_none() && !crate::arch_impl::x86_64::platform::prepare_power_off() {
        return SyscallResult::Err(super::errno::ENODEV as u64);
    }
    // Last of the refusals: PID 1 asks while its services still run, and EBUSY then says that
    // nothing else is in the way.
    if let Err(errno) = transition(command, true, others) {
        return SyscallResult::Err(errno);
    }
    if crate::fs::vfs::shutdown().is_err() {
        return SyscallResult::Err(super::errno::EIO as u64);
    }
    if action == Action::Halt {
        crate::serial_println!("System halted.");
        #[cfg(target_arch = "x86_64")]
        crate::serial::flush_log();
        #[cfg(target_arch = "aarch64")]
        crate::serial::drain_output();
        halt();
    }
    let action = if action == Action::Restart { "reboot" } else { "poweroff" };
    if let Some(token) = token {
        crate::serial_println!("[shutdown] requested {} token={}", action, core::str::from_utf8(&token).unwrap());
    } else {
        crate::serial_println!("[shutdown] requested {}", action);
    }
    #[cfg(target_arch = "x86_64")]
    crate::serial::flush_log();
    #[cfg(target_arch = "x86_64")]
    {
        if command == 0x01234567 {
            crate::arch_impl::x86_64::platform::reset();
        }
        if token.is_none() {
            crate::arch_impl::x86_64::platform::power_off();
        }
        // The server plan delegates S5 to the leased lab driver. It acts only on
        // the receipt above.
        x86_64::instructions::interrupts::disable();
        loop { x86_64::instructions::hlt(); }
    }
    #[cfg(target_arch = "aarch64")]
    {
        crate::serial::drain_output();
        if command == 0x01234567 {
            crate::arch_impl::aarch64::psci::system_reset();
        } else {
            crate::arch_impl::aarch64::psci::system_off();
        }
        crate::hlt_loop();
    }
}

/// Read the protected host capability before making the filesystems read-only.
fn power_token() -> Result<Option<[u8; 64]>, u64> {
    use power_token_validation::{validate, File, Invalid, Kind};
    let read = |path: &str, kind: Kind| -> Result<alloc::vec::Vec<u8>, u64> {
        let found = crate::fs::namei::resolve_file(path)?;
        let node = &found.node;
        let inode = node.filesystem.getattr(node.ino).map_err(|e| e.0 as u64)?;
        // Reject untrusted metadata before reading its contents.
        let metadata = File { regular: inode.kind == crate::fs::vfs::NodeKind::Regular,
            uid: inode.attrs.uid.number(), mode: inode.attrs.mode as u16, size: inode.size, data: &[] };
        if validate(kind_ref(&kind), Some(metadata)) == Err(Invalid::Metadata) {
            return Err(super::errno::EACCES as u64);
        }
        let bytes = crate::fs::vfs::read_config_node(node, 65).map_err(|e| e.0 as u64)?;
        let file = File { regular: inode.kind == crate::fs::vfs::NodeKind::Regular,
            uid: inode.attrs.uid.number(), mode: inode.attrs.mode as u16, size: inode.size, data: &bytes };
        validate(kind, Some(file)).map_err(|_| {
            #[cfg(target_arch = "x86_64")]
            { super::errno::EINVAL as u64 }
            #[cfg(target_arch = "aarch64")]
            { super::errno::EACCES as u64 }
        })?;
        Ok(bytes)
    };
    fn kind_ref(kind: &Kind) -> Kind {
        match kind { Kind::Token => Kind::Token, Kind::Nonce => Kind::Nonce }
    }
    let bytes = match read("/etc/breenix/power-token", Kind::Token) {
        Ok(bytes) => bytes,
        Err(errno) if errno == super::errno::ENOENT as u64 => return Ok(None),
        Err(errno) => return Err(errno),
    };
    let challenge = read("/run/breenix/shutdown-nonce", Kind::Nonce)?;
    let mut hash = crate::console::sha256::Sha256::new();
    hash.update(&bytes);
    hash.update(&challenge[..64]);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut token = [0; 64];
    for (pair, byte) in token.chunks_exact_mut(2).zip(hash.finalize()) {
        pair[0] = HEX[(byte >> 4) as usize];
        pair[1] = HEX[(byte & 15) as usize];
    }
    Ok(Some(token))
}
