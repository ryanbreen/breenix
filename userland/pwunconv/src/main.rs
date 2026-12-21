#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pwunconv::main(std::env::args_os())
}
