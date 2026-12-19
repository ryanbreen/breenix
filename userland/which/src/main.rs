#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    which::main(std::env::args_os())
}
