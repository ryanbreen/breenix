#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xargs::main(std::env::args_os())
}
