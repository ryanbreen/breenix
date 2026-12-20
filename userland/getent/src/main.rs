#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getent::main(std::env::args_os())
}
