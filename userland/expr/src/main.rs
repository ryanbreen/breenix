#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    expr::main(std::env::args_os())
}
