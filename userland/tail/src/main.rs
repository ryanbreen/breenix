#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tail::main(std::env::args_os())
}
