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
    assert_eq!(transition(0, true, false), Err(22));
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
