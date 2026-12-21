#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsfd::main(std::env::args_os())
}
