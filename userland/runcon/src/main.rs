#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    runcon::main(std::env::args_os())
}
