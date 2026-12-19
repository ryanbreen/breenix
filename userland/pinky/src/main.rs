#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pinky::main(std::env::args_os())
}
