#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dos2unix::main(std::env::args_os())
}
