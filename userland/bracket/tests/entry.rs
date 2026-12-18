use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::process::ExitCode;

#[test]
fn supplied_expression_preserves_distinct_non_utf8_operands() {
    let status = bracket::main(
        [
            OsString::from("["),
            OsString::from_vec(vec![0xfe]),
            OsString::from("!="),
            OsString::from_vec(vec![0xff]),
            OsString::from("]"),
        ]
        .into_iter(),
    );
    assert_eq!(status, ExitCode::SUCCESS);
}
