#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzdiff::main(std::env::args_os())
}
