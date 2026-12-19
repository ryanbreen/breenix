#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fold::main(std::env::args_os())
}
