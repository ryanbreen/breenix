#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzdiff::main(std::env::args_os())
}
