//! Pure validation for reboot(2), the protected power token, and the shutdown nonce.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Restart,
    PowerOff,
    Halt,
    /// What the Ctrl-Alt-Del keystroke does: restart at once (true) or send
    /// SIGINT to PID 1 (false).
    CtrlAltDel(bool),
}

/// reboot(2): `magic` is LINUX_REBOOT_MAGIC1 and `magic2` any of
/// LINUX_REBOOT_MAGIC2, 2A, 2B and 2C (rust-lang libc 0.2.191 values).
pub fn magic_ok(magic: u64, magic2: u64) -> bool {
    magic as u32 == 0xfee1dead && matches!(magic2 as u32, 672274793 | 85072278 | 369367448 | 537993216)
}

pub fn transition(command: u64, init: bool, others: bool) -> Result<Action, u64> {
    // reboot(2) RB_AUTOBOOT, RB_POWER_OFF, and RB_HALT_SYSTEM. RB_ENABLE_CAD
    // and RB_DISABLE_CAD change only the keystroke, so they need neither PID 1
    // nor an otherwise idle system.
    let action = match command as u32 {
        0x01234567 => Action::Restart,
        0x4321fedc => Action::PowerOff,
        0xcdef0123 => Action::Halt,
        0x89abcdef => return Ok(Action::CtrlAltDel(true)),
        0 => return Ok(Action::CtrlAltDel(false)),
        _ => return Err(22), // POSIX EINVAL
    };
    if !init { return Err(1); } // POSIX EPERM
    if others { return Err(16); } // POSIX EBUSY
    Ok(action)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Invalid { Absent, Metadata, Content }

pub enum Kind { Token, Nonce }

pub struct File<'a> {
    pub regular: bool,
    pub uid: u32,
    pub mode: u16,
    pub size: u64,
    pub data: &'a [u8],
}

pub fn validate(kind: Kind, file: Option<File<'_>>) -> Result<(), Invalid> {
    let file = file.ok_or(Invalid::Absent)?;
    let (size, mode_ok) = match kind {
        Kind::Token => (64, file.mode & 0o7777 == 0o400),
        Kind::Nonce => (65, file.mode & 0o022 == 0),
    };
    if !file.regular || file.uid != 0 || !mode_ok || file.size != size {
        return Err(Invalid::Metadata);
    }
    if file.data.len() != size as usize
        || !file.data[..64].iter().all(|b| b.is_ascii_hexdigit())
        || (matches!(kind, Kind::Nonce) && file.data[64] != b'\n') {
        return Err(Invalid::Content);
    }
    Ok(())
}
