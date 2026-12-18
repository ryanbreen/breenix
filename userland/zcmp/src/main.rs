#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zcmp::main(std::env::args_os())
}
