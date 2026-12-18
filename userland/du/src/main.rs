#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    du::main(std::env::args_os())
}
