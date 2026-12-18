#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xzcat::main(std::env::args_os())
}
