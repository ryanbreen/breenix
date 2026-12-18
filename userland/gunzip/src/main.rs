#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    gunzip::main(std::env::args_os())
}
