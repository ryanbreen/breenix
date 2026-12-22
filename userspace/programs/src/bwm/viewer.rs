//! Whose windows bwm shows, and whose runtime directory it uses.
//!
//! In a desktop session bwm runs as the seat's owner. It then composes, focuses and
//! routes input to that account's windows and root's only: another account logged
//! in over SSH cannot put a window, a fake password prompt for example, on someone
//! else's screen. Run as root (the desktop init starts until the login screen
//! arrives, and the suites' own compositors) bwm shows any owner's window, as before.

/// Whether bwm, running with effective uid `viewer`, shows a window owned by `owner`.
pub fn shown(viewer: u32, owner: u32) -> bool {
    viewer == 0 || owner == 0 || owner == viewer
}

/// What `/run/bwm` is when bwm starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Missing,
    /// A directory (not a symbolic link) and its owner.
    Directory { owner: u32 },
    Other,
}

/// What bwm does with `/run/bwm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Make it, mode 0755: root's bwm, which may write `/run`.
    Create,
    /// Use it as it is: it is the caller's, made by bdm for a session (0700) or
    /// by an earlier bwm of the same account.
    Use,
    Refuse(&'static str),
}

pub fn runtime_plan(euid: u32, found: Found) -> Plan {
    match found {
        Found::Missing if euid == 0 => Plan::Create,
        Found::Missing => Plan::Refuse("/run/bwm is missing and only root makes it"),
        Found::Directory { owner } if owner == euid => Plan::Use,
        Found::Directory { .. } => Plan::Refuse("/run/bwm belongs to another account"),
        Found::Other => Plan::Refuse("/run/bwm is not a directory"),
    }
}
