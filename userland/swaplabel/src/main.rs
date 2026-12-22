#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    swaplabel::main(std::env::args_os())
}
