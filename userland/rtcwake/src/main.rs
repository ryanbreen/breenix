#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    rtcwake::main(std::env::args_os())
}
