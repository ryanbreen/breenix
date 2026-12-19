#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    stat::main(std::env::args_os())
}
