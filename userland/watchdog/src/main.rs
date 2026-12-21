#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    watchdog::main(std::env::args_os())
}
