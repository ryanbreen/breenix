#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    grpck::main(std::env::args_os())
}
