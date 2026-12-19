#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    rename::main(std::env::args_os())
}
