#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dd::main(std::env::args_os())
}
