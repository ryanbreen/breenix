#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dir::main(std::env::args_os())
}
