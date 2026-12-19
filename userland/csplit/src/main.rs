#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    csplit::main(std::env::args_os())
}
