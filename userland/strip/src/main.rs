#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    strip::main(std::env::args_os())
}
