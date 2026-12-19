#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    wall::main(std::env::args_os())
}
