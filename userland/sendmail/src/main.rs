#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sendmail::main(std::env::args_os())
}
