#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cksum::main(std::env::args_os())
}
