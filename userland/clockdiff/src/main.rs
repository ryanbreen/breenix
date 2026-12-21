#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    clockdiff::main(std::env::args_os())
}
