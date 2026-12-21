use std::{fs, process::Command};

#[test]
fn redirected_input_survives_an_output_alias() {
    let dir = std::env::temp_dir().join(format!("iconv-output-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let input = dir.join("source");
    let alias = dir.join("result");
    fs::write(&input, b"keep this").unwrap();
    fs::hard_link(&input, &alias).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_iconv"))
        .args(["-f", "ASCII", "-t", "UTF-8", "-o"])
        .arg(&alias)
        .stdin(fs::File::open(&input).unwrap())
        .output()
        .unwrap();
    let remaining = fs::read(&input).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(remaining, b"keep this");
    assert!(!result.status.success());
}
