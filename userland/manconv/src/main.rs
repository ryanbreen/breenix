#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    manconv::main(std::env::args_os())
}
