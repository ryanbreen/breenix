#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzegrep::main(std::env::args_os())
}
