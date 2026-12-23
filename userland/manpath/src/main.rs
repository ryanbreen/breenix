#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    manpath::main(std::env::args_os())
}
