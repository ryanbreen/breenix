#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzless::main(std::env::args_os())
}
