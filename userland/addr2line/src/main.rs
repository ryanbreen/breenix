#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    addr2line::main(std::env::args_os())
}
