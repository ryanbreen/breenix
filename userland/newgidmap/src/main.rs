#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    newgidmap::main(std::env::args_os())
}
