#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sort::main(std::env::args_os())
}
