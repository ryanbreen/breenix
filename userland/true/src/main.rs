#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    r#true::main(std::env::args_os())
}
