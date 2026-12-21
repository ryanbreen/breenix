#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    anacron::main(std::env::args_os())
}
