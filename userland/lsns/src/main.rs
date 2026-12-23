#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsns::main(std::env::args_os())
}
