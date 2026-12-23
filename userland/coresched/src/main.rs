#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    coresched::main(std::env::args_os())
}
