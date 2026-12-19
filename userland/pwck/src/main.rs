#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pwck::main(std::env::args_os())
}
