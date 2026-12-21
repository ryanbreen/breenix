#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsipc::main(std::env::args_os())
}
