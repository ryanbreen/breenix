#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    diff3::main(std::env::args_os())
}
