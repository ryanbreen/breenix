#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dig::main(std::env::args_os())
}
