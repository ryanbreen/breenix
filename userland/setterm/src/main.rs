#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setterm::main(std::env::args_os())
}
