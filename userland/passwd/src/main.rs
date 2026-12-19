#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    passwd::main(std::env::args_os())
}
