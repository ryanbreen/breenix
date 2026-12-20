#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    funzip::main(std::env::args_os())
}
