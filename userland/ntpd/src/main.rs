#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ntpd::main(std::env::args_os())
}
