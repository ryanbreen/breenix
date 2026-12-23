#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chacl::main(std::env::args_os())
}
