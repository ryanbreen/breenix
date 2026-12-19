#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ptx::main(std::env::args_os())
}
