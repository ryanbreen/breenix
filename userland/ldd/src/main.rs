#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ldd::main(std::env::args_os())
}
