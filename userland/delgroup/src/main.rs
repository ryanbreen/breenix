#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    delgroup::main(std::env::args_os())
}
