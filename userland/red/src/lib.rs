//! GNU ed restricted invocation. Supply the restriction before any user options.
#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    ed::run(
        "red",
        env!("CARGO_PKG_VERSION"),
        [std::ffi::OsString::from("red"), "-r".into()]
            .into_iter()
            .chain(argv.skip(1)),
    )
}
