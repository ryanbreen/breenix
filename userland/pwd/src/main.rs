#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pwd::main(std::env::args_os())
}
