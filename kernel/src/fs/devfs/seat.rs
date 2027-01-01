//! `/dev/seat0`, the console seat (`docs/users/design.md`, section 2).
//!
//! The display, the first mode set, the compositor claim, the input event
//! reader, sound, `/dev/hidraw<N>`, and the USB node of a reader for smart
//! cards (`drivers::usbfs`) admit root, and a caller that may
//! read and write this node under its current owner and mode. Only root
//! changes the owner and mode, as for a virtual terminal. `input_abi::seat::ASSIGN`
//! gives the seat to an account and, in the same call, takes back the rights
//! non-root processes hold through it: the compositor claim ends, each
//! non-root display owner is popped, each input reader opened before it
//! reads end of file, each `/dev/sound` opened before it falls silent, and each
//! `/dev/hidraw<N>` and USB node opened before it gives ENODEV.
//!
//! A right is checked when it is taken, and checked again once it is held
//! (`Admission::holds`): an assignment raises the generation before it takes
//! anything back, so a caller admitted before the assignment either is found
//! by the revocation or finds the new generation and gives the right up.

use crate::fs::permissions::Credentials;
use crate::fs::{attrs::{Kgid, Kuid}, vfs::attributes::{AttributeChange, Metadata}};
use crate::process::{capability::{CHOWN, FOWNER}, user_ns::Over};
use crate::process::privilege::{allowed, Operation};
use crate::syscall::errno::{EINVAL, EPERM};
use core::sync::atomic::{AtomicU64, Ordering};
use crate::sync::SpinLock;

/// The seat's owner, group and permission bits: root's at 0600 until root
/// assigns it.
static METADATA: SpinLock<Metadata> = SpinLock::new((Kuid::ROOT, Kgid::ROOT, 0o600));

/// Raised by each change of owner, before the revocation runs.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The generation of a right that the seat did not give.
const BY_MODE: u64 = u64::MAX;

/// What the seat granted a caller when it took a right.
#[derive(Clone, Copy, Debug)]
pub struct Admission {
    root: bool,
    generation: u64,
}

impl Admission {
    /// Whether the right is still the caller's: root's stays root's, and the
    /// seat owner's lasts until the seat changes hands.
    pub fn holds(&self) -> bool {
        self.root || self.generation == BY_MODE || GENERATION.load(Ordering::SeqCst) == self.generation
    }

    /// Whether root granted it.
    pub fn root(&self) -> bool {
        self.root
    }
}

/// The node's attributes, which open, stat and access checks read.
pub fn attrs() -> crate::fs::attrs::InodeAttrs {
    let (uid, gid, mode) = *METADATA.lock();
    crate::fs::attrs::InodeAttrs::of(0o020000 | mode, uid, gid)
}

/// Whether `cred` may use the seat's devices: root, or a caller that may read
/// and write `/dev/seat0`.
pub fn admit(cred: &Credentials) -> Option<Admission> {
    let metadata = METADATA.lock();
    let generation = GENERATION.load(Ordering::SeqCst);
    let (uid, gid, mode) = *metadata;
    let attrs = crate::fs::attrs::InodeAttrs::of(0o020000 | mode, uid, gid);
    if allowed(cred, Operation::Administer) {
        Some(Admission { root: true, generation })
    } else if cred.may(attrs, 6) {
        Some(Admission { root: false, generation })
    } else {
        None
    }
}

/// Who may open a device of the seat for `wanted`. Once root has given its node another owner or mode, these say it, as
/// for any device, and an assignment of the seat takes nothing back.
pub fn admit_to(device: super::DeviceType, cred: &Credentials, wanted: u32) -> Option<Admission> {
    if super::changed::owner(device).is_none() {
        return admit(cred);
    }
    cred.may(device.attrs(), wanted).then(|| Admission { root: allowed(cred, Operation::Administer), generation: BY_MODE })
}

/// `admit` for the calling process's effective credentials.
pub fn admit_current() -> Option<Admission> {
    Credentials::current(false).ok().and_then(|cred| admit(&cred))
}

/// chmod and chown on the seat: root only. A change of owner or group takes
/// back what the seat granted, as `ASSIGN` does; a change of mode decides who
/// may take a right next.
pub fn change_metadata(change: AttributeChange, cred: &Credentials) -> Result<(), u64> {
    // The seat is root's and its session's, but only root changes who has it.
    let capability = if matches!(change, AttributeChange::Mode(_)) { FOWNER } else { CHOWN };
    if !cred.has(capability, Over::First) {
        return Err(EPERM as u64);
    }
    match change {
        AttributeChange::Mode(mode) => {
            METADATA.lock().2 = mode & 0o7777;
            crate::tty::times::SEAT.was_changed();
        }
        AttributeChange::Owner(uid, gid) => {
            let (old_uid, old_gid, mode) = *METADATA.lock();
            let (uid, gid) = (uid.unwrap_or(old_uid), gid.unwrap_or(old_gid));
            if (uid, gid) != (old_uid, old_gid) {
                reassign(uid, gid, mode);
            }
        }
    }
    Ok(())
}

/// ioctl on `/dev/seat0`.
pub fn ioctl(request: u64, arg: u64) -> Result<u64, u64> {
    if request != input_abi::seat::ASSIGN {
        return Err(crate::syscall::errno::ENOTTY as u64);
    }
    let cred = Credentials::current(false)?;
    if !allowed(&cred, Operation::Administer) {
        return Err(EPERM as u64);
    }
    let assign: input_abi::seat::Assign = crate::syscall::userptr::copy_from_user(arg as *const _)?;
    let (Some(uid), Some(gid)) = (cred.user_ns.user(assign.uid), cred.user_ns.group(assign.gid)) else {
        return Err(EINVAL as u64);
    };
    reassign(uid, gid, 0o600);
    Ok(0)
}

/// Give the seat to `uid` and `gid` at `mode`, then take back the rights
/// non-root processes hold through it.
fn reassign(uid: Kuid, gid: Kgid, mode: u32) {
    {
        let mut metadata = METADATA.lock();
        *metadata = (uid, gid, mode);
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
    crate::tty::times::SEAT.begin();
    crate::window::ops::seat_revoked();
    revoke_display();
    crate::input::stream::seat_revoked();
    crate::drivers::hidraw::seat_revoked();
    crate::drivers::usbfs::seat_revoked();
    // Whoever waits for the host's clipboard finds its port ended.
    #[cfg(target_arch = "aarch64")]
    if let Some(waits) = crate::drivers::virtio::serial_mmio::wake() {
        waits.notify_all();
    }
    // `crate::sound` asks each voice's admission before every period it mixes.
}

/// Pop each display owner whose thread group is not root's, as if it had
/// exited; the display returns to the next owner or to the console.
fn revoke_display() {
    let mut groups = [0u64; 16];
    loop {
        let count = crate::gpu::display_groups(&mut groups);
        let mut revoked = 0;
        for &group in &groups[..count] {
            if !group_is_root(group) {
                revoke_display_of(group);
                revoked += 1;
            }
        }
        // A full list may have left owners out; a revoked owner is no longer listed.
        if count < groups.len() || revoked == 0 {
            break;
        }
    }
}

/// Take the display from thread group `group`, which keeps its other GPU objects.
pub fn revoke_display_of(group: u64) {
    crate::gpu::display_revoked(group);
    crate::syscall::handlers::console_owner_exited(group);
    crate::process::with_process_manager(|manager| {
        for (pid, process) in manager.iter_processes_mut() {
            if process.thread_group_id.unwrap_or(pid.as_u64()) == group {
                process.has_display_ownership = false;
            }
        }
    });
}

/// Whether thread group `group` has a live member that `admit` lets in as root.
/// Credential changes commit for the whole group.
pub fn group_is_root(group: u64) -> bool {
    crate::process::with_process_manager(|manager| {
        manager.iter_processes().any(|(pid, process)| {
            process.thread_group_id.unwrap_or(pid.as_u64()) == group
                && !process.is_terminated()
                && process.cred.has(Operation::Administer.capability(), Over::First)
        })
    })
    .unwrap_or(false)
}

crate::syscall::plain_data::plain_data! {
    input_abi::seat::Assign { uid, gid }
}
