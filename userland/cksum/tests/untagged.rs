use std::process::Command;

#[test]
fn untagged_clears_the_binary_marker_set_by_tag() {
    let out = Command::new(env!("CARGO_BIN_EXE_cksum"))
        .args(["-a", "md5", "--tag", "--untagged"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"d41d8cd98f00b204e9800998ecf8427e  -\n");
}
