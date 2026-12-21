#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    start_stop_daemon::main(std::env::args_os())
}
