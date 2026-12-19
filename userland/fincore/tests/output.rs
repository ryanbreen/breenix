#![forbid(unsafe_code)]
use std::process::Command;

#[test]
fn dirty_partial_page_is_resident() {
    use std::io::Write;
    let path = std::env::temp_dir().join(format!("fincore-{}", std::process::id()));
    let (scratch, mut writer) = bu_sys::ScratchFile::create(path).unwrap();
    writer.write_all(b"x").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fincore"))
        .args(["-bnro", "PAGES"])
        .arg(scratch.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"1\n");
}
