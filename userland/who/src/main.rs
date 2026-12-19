#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    who::main(std::env::args_os())
}
