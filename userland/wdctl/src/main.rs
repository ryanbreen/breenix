#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    wdctl::main(std::env::args_os())
}
