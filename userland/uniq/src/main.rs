#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uniq::main(std::env::args_os())
}
