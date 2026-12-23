#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    whatis::main(std::env::args_os())
}
