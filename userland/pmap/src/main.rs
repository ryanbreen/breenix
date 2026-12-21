#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pmap::main(std::env::args_os())
}
