#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    setfattr::main(std::env::args_os())
}
