use std::{fs, process::Command};

#[test]
fn linux_records_exact_image_and_preserves_native_environment() {
    let suite = tempfile::tempdir().unwrap();
    fs::write(
        suite.path().join("manifest.json"),
        r#"{"format":1,"program":"printenv","binary":"printenv","cases":[
        {"id":"native","source":"gnu","argv":["VALUE"],"env":{"VALUE":{"hex":"ff0a"}}}]}"#,
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--linux")
        .arg(suite.path())
        .status()
        .unwrap()
        .success());
    let golden = suite.path().join("golden");
    assert_eq!(fs::read(golden.join("native.out")).unwrap(), b"\xff\n\n");
    let image = Command::new("docker")
        .args([
            "image",
            "inspect",
            "--format",
            "{{.Id}}",
            "breenix-bcapture-linux",
        ])
        .output()
        .unwrap();
    assert!(image.status.success());
    let id = String::from_utf8(image.stdout).unwrap();
    let record = fs::read_to_string(golden.join("ORACLE")).unwrap();
    let prefix = format!("native\t{} printenv\tcoreutils ", id.trim());
    assert!(record
        .strip_prefix(&prefix)
        .unwrap()
        .starts_with(|c: char| c.is_ascii_digit()));
}
