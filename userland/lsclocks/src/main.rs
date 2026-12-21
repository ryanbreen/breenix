#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsclocks::main(std::env::args_os())
}
