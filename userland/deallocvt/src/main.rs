#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    deallocvt::main(std::env::args_os())
}
