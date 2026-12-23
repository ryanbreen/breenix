#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ping6::main(std::env::args_os())
}
