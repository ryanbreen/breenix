#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zstdmt::main(std::env::args_os())
}
