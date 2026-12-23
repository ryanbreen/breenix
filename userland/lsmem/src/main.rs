#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lsmem::main(std::env::args_os())
}
