#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getfacl::main(std::env::args_os())
}
