#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    gzexe::main(std::env::args_os())
}
