#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chrt::main(std::env::args_os())
}
