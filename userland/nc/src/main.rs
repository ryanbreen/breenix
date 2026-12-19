#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nc::main(std::env::args_os())
}
