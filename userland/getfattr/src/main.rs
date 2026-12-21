#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    getfattr::main(std::env::args_os())
}
