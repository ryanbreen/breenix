#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    reset::main(std::env::args_os())
}
