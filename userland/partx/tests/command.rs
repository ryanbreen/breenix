use std::process::Command;

// partx(8) documents --list-types as the table types partx reads, and the
// reader takes only DOS and GPT tables.
#[test]
fn list_types_names_only_the_tables_partx_reads() {
    let out = Command::new(env!("CARGO_BIN_EXE_partx")).arg("--list-types").output().unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "dos\ngpt\n");
}
