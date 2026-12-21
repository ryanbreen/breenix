#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dumpkeys::main(std::env::args_os())
}
