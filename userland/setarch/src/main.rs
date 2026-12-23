#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setarch::main(std::env::args_os())
}
