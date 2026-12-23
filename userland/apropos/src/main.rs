#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    apropos::main(std::env::args_os())
}
