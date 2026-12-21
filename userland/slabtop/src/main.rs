#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    slabtop::main(std::env::args_os())
}
