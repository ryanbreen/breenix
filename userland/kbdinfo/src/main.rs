#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    kbdinfo::main(std::env::args_os())
}
