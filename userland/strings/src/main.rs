#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    strings::main(std::env::args_os())
}
