#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cron::main(std::env::args_os())
}
