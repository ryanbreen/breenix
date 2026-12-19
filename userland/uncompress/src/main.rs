#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uncompress::main(std::env::args_os())
}
