#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zipnote::main(std::env::args_os())
}
