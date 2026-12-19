#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    diff::main(std::env::args_os())
}
