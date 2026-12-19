#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    whereis::main(std::env::args_os())
}
