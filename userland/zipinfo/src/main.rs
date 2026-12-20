#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zipinfo::main(std::env::args_os())
}
