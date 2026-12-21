#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    crontab::main(std::env::args_os())
}
