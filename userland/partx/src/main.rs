#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    partx::main(std::env::args_os())
}
