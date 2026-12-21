#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    vmstat::main(std::env::args_os())
}
