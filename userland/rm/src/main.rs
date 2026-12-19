#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    rm::main(std::env::args_os())
}
