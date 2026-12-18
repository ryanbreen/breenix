#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    realpath::main(std::env::args_os())
}
