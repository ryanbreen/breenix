#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    resizepart::main(std::env::args_os())
}
