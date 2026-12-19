#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fmt::main(std::env::args_os())
}
