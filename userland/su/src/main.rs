#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    su::main(std::env::args_os())
}
