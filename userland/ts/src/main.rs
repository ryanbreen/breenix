#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ts::main(std::env::args_os())
}
