#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    adjtimex::main(std::env::args_os())
}
