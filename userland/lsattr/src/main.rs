#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsattr::main(std::env::args_os())
}
