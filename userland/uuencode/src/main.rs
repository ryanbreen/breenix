#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uuencode::main(std::env::args_os())
}
