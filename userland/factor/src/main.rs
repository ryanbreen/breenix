#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    factor::main(std::env::args_os())
}
