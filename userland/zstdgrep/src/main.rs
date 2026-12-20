#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zstdgrep::main(std::env::args_os())
}
