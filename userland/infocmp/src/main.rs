#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    infocmp::main(std::env::args_os())
}
