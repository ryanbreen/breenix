#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lzmadec::main(std::env::args_os())
}
