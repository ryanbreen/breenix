use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

#[test]
fn arguments_and_environment_keep_distinct_bytes() {
    let result = Command::new(env!("CARGO_BIN_EXE_gawk"))
        .env(OsStr::from_bytes(b"K\xfd"), OsStr::from_bytes(b"\xfe"))
        .arg(OsStr::from_bytes(b"-vx=\xff"))
        .arg(OsStr::from_bytes(
            b"BEGIN{print x,ARGV[1],ENVIRON[\"K\xfd\"];exit}",
        ))
        .arg(OsStr::from_bytes(b"\x80"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, b"\xff \x80 \xfe\n");
}

#[test]
fn character_offsets_and_format_precision_share_unit_boundaries() {
    let result = Command::new(env!("CARGO_BIN_EXE_gawk"))
        .arg(
            r#"BEGIN {
            s="\303\251\377z"
            print length(s),substr(s,2,1),index(s,"z"),toupper(s)
            printf "[%4.2s]\n",s
            print match(s,/\377/),RLENGTH
            gsub(/\377/,"!",s); print s
        }"#,
        )
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(
        result.stdout,
        b"3 \xff 3 \xc3\x89\xffZ\n[  \xc3\xa9\xff]\n2 1\n\xc3\xa9!z\n"
    );
}
