#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    printf::main(std::env::args_os())
}
