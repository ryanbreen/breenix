#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pstree::main(std::env::args_os())
}
