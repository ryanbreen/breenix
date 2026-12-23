#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    psfaddtable::main(std::env::args_os())
}
