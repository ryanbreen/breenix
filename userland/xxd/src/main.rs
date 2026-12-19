#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xxd::main(std::env::args_os())
}
