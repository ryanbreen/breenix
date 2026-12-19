#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    shred::main(std::env::args_os())
}
