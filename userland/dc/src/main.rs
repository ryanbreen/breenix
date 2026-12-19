#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dc::main(std::env::args_os())
}
