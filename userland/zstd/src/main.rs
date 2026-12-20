#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zstd::main(std::env::args_os())
}
