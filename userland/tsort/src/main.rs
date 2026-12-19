#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tsort::main(std::env::args_os())
}
