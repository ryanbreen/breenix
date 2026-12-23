#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getino::main(std::env::args_os())
}
