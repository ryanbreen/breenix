#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tracepath::main(std::env::args_os())
}
