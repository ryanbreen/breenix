#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fatlabel::main(std::env::args_os())
}
