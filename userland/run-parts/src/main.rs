#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    run_parts::main(std::env::args_os())
}
