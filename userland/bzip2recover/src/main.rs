#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzip2recover::main(std::env::args_os())
}
