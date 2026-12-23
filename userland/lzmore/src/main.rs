#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzmore::main(std::env::args_os())
}
