#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pr::main(std::env::args_os())
}
