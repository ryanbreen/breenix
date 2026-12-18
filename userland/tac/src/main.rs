#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tac::main(std::env::args_os())
}
