#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    addgroup::main(std::env::args_os())
}
