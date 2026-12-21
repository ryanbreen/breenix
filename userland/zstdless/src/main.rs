#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zstdless::main(std::env::args_os())
}
