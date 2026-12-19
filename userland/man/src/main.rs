#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    man::main(std::env::args_os())
}
