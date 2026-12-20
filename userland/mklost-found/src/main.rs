#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mklost_found::main(std::env::args_os())
}
