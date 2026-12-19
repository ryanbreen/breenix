#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    whoami::main(std::env::args_os())
}
