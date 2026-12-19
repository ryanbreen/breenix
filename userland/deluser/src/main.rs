#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    deluser::main(std::env::args_os())
}
