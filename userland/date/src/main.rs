#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    date::main(std::env::args_os())
}
