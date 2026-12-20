#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    file::main(std::env::args_os())
}
