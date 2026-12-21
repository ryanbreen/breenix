#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    battery::main(std::env::args_os())
}
