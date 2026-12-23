#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    newuidmap::main(std::env::args_os())
}
