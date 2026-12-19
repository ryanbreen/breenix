#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ln::main(std::env::args_os())
}
