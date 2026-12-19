#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    echo::main(std::env::args_os())
}
