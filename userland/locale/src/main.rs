#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    locale::main(std::env::args_os())
}
