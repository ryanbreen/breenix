#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    paste::main(std::env::args_os())
}
