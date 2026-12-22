#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    readprofile::main(std::env::args_os())
}
