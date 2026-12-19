#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bunzip2::main(std::env::args_os())
}
