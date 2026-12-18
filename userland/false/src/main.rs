#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    r#false::main(std::env::args_os())
}
