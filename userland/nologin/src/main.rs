#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nologin::main(std::env::args_os())
}
