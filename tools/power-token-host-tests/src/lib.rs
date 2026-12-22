#![cfg(test)]
#[path = "../../../kernel/src/syscall/power_token_validation.rs"]
mod power_token_validation;
use power_token_validation::{validate, File, Kind, Invalid};

fn file<'a>(data: &'a [u8], mode: u16) -> File<'a> {
    File { regular: true, uid: 0, mode, size: data.len() as u64, data }
}

#[test]
fn ks2_halt_parks_only_for_init_after_reaping() {
    use power_token_validation::{transition, Action};
    // reboot(2) RB_HALT_SYSTEM, RB_POWER_OFF, and RB_AUTOBOOT.
    assert_eq!(transition(0xcdef0123, false, false), Err(1));
    assert_eq!(transition(0xcdef0123, true, true), Err(16));
    assert_eq!(transition(0xcdef0123, true, false), Ok(Action::Halt));
    assert_eq!(transition(0x4321fedc, true, false), Ok(Action::PowerOff));
    assert_eq!(transition(0x01234567, true, false), Ok(Action::Restart));
    // Command 0 is LINUX_REBOOT_CMD_CAD_OFF (k61 below); this one is no command.
    assert_eq!(transition(0x12345678, true, false), Err(22));
}

/// reboot(2) LINUX_REBOOT_CMD_CAD_ON and CAD_OFF change only what the
/// keystroke does, so any privileged caller may give them while other
/// processes run; the power commands keep PID 1's ordering.
#[test]
fn k61_ctrl_alt_del_commands_need_neither_init_nor_an_idle_system() {
    use power_token_validation::{transition, Action};
    assert_eq!(transition(0x89abcdef, false, true), Ok(Action::CtrlAltDel(true)));
    assert_eq!(transition(0, false, true), Ok(Action::CtrlAltDel(false)));
    assert_eq!(transition(0x01234567, false, true), Err(1));
}

/// reboot(2): magic must be LINUX_REBOOT_MAGIC1 and magic2 any of
/// LINUX_REBOOT_MAGIC2, 2A, 2B and 2C (rust-lang libc 0.2.191 values).
#[test]
fn k61_reboot_accepts_each_documented_second_magic() {
    use power_token_validation::magic_ok;
    for magic2 in [672274793, 85072278, 369367448, 537993216] {
        assert!(magic_ok(0xfee1dead, magic2));
    }
    assert!(!magic_ok(0xfee1dead, 1));
    assert!(!magic_ok(0xfee1deae, 672274793));
}

#[test]
fn validates_token_and_nonce() {
    let token = [b'a'; 64];
    let mut nonce = [b'b'; 65];
    nonce[64] = b'\n';
    assert_eq!(validate(Kind::Token, Some(file(&token, 0o400))), Ok(()));
    assert_eq!(validate(Kind::Nonce, Some(file(&nonce, 0o600))), Ok(()));
    assert_eq!(validate(Kind::Token, None), Err(Invalid::Absent));
    assert_eq!(validate(Kind::Token, Some(file(&token, 0o600))), Err(Invalid::Metadata));
    let mut bad = token;
    bad[0] = b'z';
    assert_eq!(validate(Kind::Token, Some(file(&bad, 0o400))), Err(Invalid::Content));
    nonce[64] = b'x';
    assert_eq!(validate(Kind::Nonce, Some(file(&nonce, 0o600))), Err(Invalid::Content));
    let mut wrong = file(&token, 0o400);
    wrong.uid = 1;
    assert_eq!(validate(Kind::Token, Some(wrong)), Err(Invalid::Metadata));
    assert_eq!(validate(Kind::Token, Some(file(&token[..63], 0o400))), Err(Invalid::Metadata));
}
