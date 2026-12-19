#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    host::main(std::env::args_os())
}
