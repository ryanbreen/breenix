#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    prtstat::main(std::env::args_os())
}
