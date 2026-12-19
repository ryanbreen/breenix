#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hostid::main(std::env::args_os())
}
