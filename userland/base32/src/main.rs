#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    base32::main(std::env::args_os())
}
