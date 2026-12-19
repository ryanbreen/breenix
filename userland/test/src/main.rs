#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    test_expr::main(std::env::args_os())
}
