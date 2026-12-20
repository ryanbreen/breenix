#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nano::main(std::env::args_os())
}
