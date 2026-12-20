#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzop::main(std::env::args_os())
}
