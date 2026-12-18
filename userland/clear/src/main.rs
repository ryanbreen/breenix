#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    clear::main(std::env::args_os())
}
