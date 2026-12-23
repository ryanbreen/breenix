//! The answer to a wrong number of operands, which bcapture does not record.
//! The reference shows the name it was run by inside the quotation marks.
use std::process::Command;

#[test]
fn wrong_operands_get_the_usage() {
    for args in [&[][..], &["a.bz2", "b.bz2"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_bzip2recover"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, b"");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "bzip2recover 1.0.8: extracts blocks from damaged .bz2 files.\n\
             bzip2recover: usage is `bzip2recover damaged_file_name'.\n\
             \trestrictions on size of recovered file: None\n"
        );
    }
}
