#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sha512sum::main(std::env::args_os())
}
