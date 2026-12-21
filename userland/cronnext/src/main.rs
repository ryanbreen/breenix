#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cronnext::main(std::env::args_os())
}
