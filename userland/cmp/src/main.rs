#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cmp::main(std::env::args_os())
}
