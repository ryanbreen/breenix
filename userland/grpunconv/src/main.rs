#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    grpunconv::main(std::env::args_os())
}
