#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tty::main(std::env::args_os())
}
