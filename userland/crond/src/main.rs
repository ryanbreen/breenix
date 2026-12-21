#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    crond::main(std::env::args_os())
}
