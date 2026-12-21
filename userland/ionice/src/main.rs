#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ionice::main(std::env::args_os())
}
