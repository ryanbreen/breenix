#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unshare::main(std::env::args_os())
}
