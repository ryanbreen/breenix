#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zip::main(std::env::args_os())
}
