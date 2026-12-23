#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fsfreeze::main(std::env::args_os())
}
