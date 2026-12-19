#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    od::main(std::env::args_os())
}
