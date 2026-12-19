#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    useradd::main(std::env::args_os())
}
