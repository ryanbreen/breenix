#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    md5sum::main(std::env::args_os())
}
