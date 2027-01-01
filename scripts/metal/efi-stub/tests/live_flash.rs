use std::format;
use std::string::{String, ToString};
use crate::live_flash::Manifest;

fn manifest(token: char, digest: &str, size: usize) -> String {
    format!("BREENIX-FLASH 1\n{}\n{}\n{size}\n{digest}\nba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n", token.to_string().repeat(32), "a".repeat(40))
}

#[test]
fn stage_must_be_complete_and_checksum_verified() {
    let text = manifest('1', "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", 3);
    let staged = Manifest::parse(text.as_bytes()).unwrap();
    assert!(staged.verifies(b"abc"));
    assert!(!staged.verifies(b"abd"));
    assert!(!staged.verifies(b"ab"));
    assert!(Manifest::parse(&text.as_bytes()[..text.len() - 1]).is_none());
    assert!(Manifest::parse(format!("{text}extra\n").as_bytes()).is_none());
    assert!(Manifest::parse(manifest('g', &"a".repeat(64), 3).as_bytes()).is_none());
    assert!(Manifest::parse(manifest('1', &"a".repeat(64), 0).as_bytes()).is_none());
}

#[test]
fn an_armed_trial_names_the_exact_base_slot_note() {
    let text = manifest('1', &"a".repeat(64), 3);
    let staged = Manifest::parse(text.as_bytes()).unwrap();
    assert!(staged.matches_base(b"abc"));
    assert!(!staged.matches_base(b"abd"));
}
