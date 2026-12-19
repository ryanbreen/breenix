#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    adduser::main(std::env::args_os())
}
