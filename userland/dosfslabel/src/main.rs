#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dosfslabel::main(std::env::args_os())
}
