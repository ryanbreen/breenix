#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    unzip::main(std::env::args_os())
}
