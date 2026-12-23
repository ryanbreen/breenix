#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    man_recode::main(std::env::args_os())
}
