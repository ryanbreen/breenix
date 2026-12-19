#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ifup::main(std::env::args_os())
}
