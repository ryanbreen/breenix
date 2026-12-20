#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    captoinfo::main(std::env::args_os())
}
