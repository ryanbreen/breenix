#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    badblocks::main(std::env::args_os())
}
