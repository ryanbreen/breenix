#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    awk::main(std::env::args_os())
}
