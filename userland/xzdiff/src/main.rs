#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xzdiff::main(std::env::args_os())
}
