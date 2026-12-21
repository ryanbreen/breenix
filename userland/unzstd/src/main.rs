#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unzstd::main(std::env::args_os())
}
