#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    addpart::main(std::env::args_os())
}
