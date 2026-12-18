#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    timeout::main(std::env::args_os())
}
