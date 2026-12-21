#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mpstat::main(std::env::args_os())
}
