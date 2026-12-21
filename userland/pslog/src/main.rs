#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pslog::main(std::env::args_os())
}
