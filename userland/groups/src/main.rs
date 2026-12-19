#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    groups::main(std::env::args_os())
}
