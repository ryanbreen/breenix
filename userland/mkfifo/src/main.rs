#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mkfifo::main(std::env::args_os())
}
