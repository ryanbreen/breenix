#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    taskset::main(std::env::args_os())
}
