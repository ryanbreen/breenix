#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mandb::main(std::env::args_os())
}
