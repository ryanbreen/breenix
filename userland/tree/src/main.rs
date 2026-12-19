#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tree::main(std::env::args_os())
}
