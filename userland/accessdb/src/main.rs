#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    accessdb::main(std::env::args_os())
}
