#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    gawk::main(std::env::args_os())
}
