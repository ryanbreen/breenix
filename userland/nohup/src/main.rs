#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nohup::main(std::env::args_os())
}
