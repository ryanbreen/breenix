#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    beep::main(std::env::args_os())
}
