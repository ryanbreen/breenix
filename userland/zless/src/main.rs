#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zless::main(std::env::args_os())
}
