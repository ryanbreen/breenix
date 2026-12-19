#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mv::main(std::env::args_os())
}
