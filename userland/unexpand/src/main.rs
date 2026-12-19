#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unexpand::main(std::env::args_os())
}
