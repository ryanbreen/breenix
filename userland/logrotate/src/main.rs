#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    logrotate::main(std::env::args_os())
}
