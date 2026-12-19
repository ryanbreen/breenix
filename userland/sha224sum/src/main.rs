#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sha224sum::main(std::env::args_os())
}
