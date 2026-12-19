#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hexedit::main(std::env::args_os())
}
