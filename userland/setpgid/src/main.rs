#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setpgid::main(std::env::args_os())
}
