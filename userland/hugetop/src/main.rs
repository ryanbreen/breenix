#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    hugetop::main(std::env::args_os())
}
