#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    script::main(std::env::args_os())
}
