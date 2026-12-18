#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sha1sum::main(std::env::args_os())
}
