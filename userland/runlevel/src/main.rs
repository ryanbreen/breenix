#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    runlevel::main(std::env::args_os())
}
