#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    basename::main(std::env::args_os())
}
