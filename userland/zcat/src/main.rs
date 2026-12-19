#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zcat::main(std::env::args_os())
}
