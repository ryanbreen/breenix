#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    watch::main(std::env::args_os())
}
