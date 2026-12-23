#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uclampset::main(std::env::args_os())
}
