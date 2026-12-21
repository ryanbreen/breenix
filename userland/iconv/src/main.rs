#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    iconv::main(std::env::args_os())
}
