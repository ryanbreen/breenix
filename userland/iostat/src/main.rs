#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    iostat::main(std::env::args_os())
}
