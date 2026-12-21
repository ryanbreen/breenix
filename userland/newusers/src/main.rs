#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    newusers::main(std::env::args_os())
}
