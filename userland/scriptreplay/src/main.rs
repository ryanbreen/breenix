#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    scriptreplay::main(std::env::args_os())
}
