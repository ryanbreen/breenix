#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    waitpid::main(std::env::args_os())
}
