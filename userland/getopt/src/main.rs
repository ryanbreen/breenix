#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getopt::main(std::env::args_os())
}
