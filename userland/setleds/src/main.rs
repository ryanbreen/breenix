#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setleds::main(std::env::args_os())
}
