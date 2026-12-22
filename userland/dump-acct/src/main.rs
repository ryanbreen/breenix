#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dump_acct::main(std::env::args_os())
}
