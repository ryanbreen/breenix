#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    df::main(std::env::args_os())
}
