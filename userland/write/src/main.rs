#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    write::main(std::env::args_os())
}
