#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    join::main(std::env::args_os())
}
