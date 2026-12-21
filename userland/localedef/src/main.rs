#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    localedef::main(std::env::args_os())
}
