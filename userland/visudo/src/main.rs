#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    visudo::main(std::env::args_os())
}
