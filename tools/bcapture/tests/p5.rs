use std::{fs, path::Path, process::Command};

fn capture(root: &Path, manifest: &str, args: &[&str]) -> bool {
    fs::write(root.join("manifest.json"), manifest).unwrap();
    Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--linux")
        .args(args)
        .arg(root)
        .status()
        .unwrap()
        .success()
}

#[test]
fn linux_tree_records_native_names_and_bytes_inside_tmpfs() {
    let suite = tempfile::tempdir().unwrap();
    let root = suite.path();
    fs::create_dir(root.join("fixtures")).unwrap();
    fs::write(
        root.join("fixtures/data.json"),
        r#"{"entries":[{"kind":"file","path":"in","text":"abc","mtime":12345,"mode":"0640"}]}"#,
    )
    .unwrap();
    assert!(capture(
        root,
        r#"{"format":1,"program":"cp","binary":"cp","cases":[
        {"id":"copy","source":"gnu","fixture":"data","argv":["-p","in",{"hex":"ff0a"}],
        "tree":[{"path":{"hex":"ff0a"},"mtime":true},"invisible"]}]}"#,
        &[]
    ));
    let golden = root.join("golden");
    assert_eq!(fs::read_to_string(golden.join("copy.tree")).unwrap(),
        "696e76697369626c65 missing\nff0a file 0640 self:self 3 - 12345 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n");
    assert_eq!(fs::read(golden.join("copy.out")).unwrap(), b"");
}

#[test]
fn cross_decode_admits_only_the_original_bytes() {
    let suite = tempfile::tempdir().unwrap();
    let root = suite.path();
    fs::create_dir(root.join("inputs")).unwrap();
    fs::write(root.join("inputs/encode.in"), b"abc\xff").unwrap();
    let manifest = r#"{"format":1,"program":"base64","binary":"base64","cases":[
        {"id":"encode","source":"gnu","argv":[],"cross_decode":true}]}"#;
    let args = ["--cross-decode", "base64"];
    assert!(capture(root, manifest, &args));
    let golden = root.join("golden");
    let record = fs::read_to_string(golden.join("ORACLE")).unwrap();
    assert!(record.contains("base64") && record.contains("coreutils") && record.contains("musl"));
    // A valid stream for the wrong input must fail even though decoding succeeds.
    fs::write(root.join("inputs/encode.in"), b"YWJj\n").unwrap();
    assert!(!capture(
        root,
        &manifest.replace(
            "\"program\":\"base64\",\"binary\":\"base64\"",
            "\"program\":\"cat\",\"binary\":\"cat\""
        ),
        &args
    ));
    assert_eq!(fs::read(golden.join("encode.out")).unwrap(), b"YWJj/w==\n");
    assert_eq!(fs::read_to_string(golden.join("ORACLE")).unwrap(), record);
}
