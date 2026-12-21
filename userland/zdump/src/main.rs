#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zdump::main(std::env::args_os())
}
