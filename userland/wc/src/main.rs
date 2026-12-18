#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    wc::main(std::env::args_os())
}
