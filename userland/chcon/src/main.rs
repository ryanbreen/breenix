#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chcon::main(std::env::args_os())
}
