#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzfgrep::main(std::env::args_os())
}
