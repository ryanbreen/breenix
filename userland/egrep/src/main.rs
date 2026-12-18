#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    egrep::main(std::env::args_os())
}
