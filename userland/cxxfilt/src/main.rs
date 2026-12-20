#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    cxxfilt::main(std::env::args_os())
}
