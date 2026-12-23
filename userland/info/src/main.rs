#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    info::main(std::env::args_os())
}
