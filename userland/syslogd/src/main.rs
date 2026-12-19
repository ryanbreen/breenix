#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    syslogd::main(std::env::args_os())
}
