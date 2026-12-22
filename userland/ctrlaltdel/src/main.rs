#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ctrlaltdel::main(std::env::args_os())
}
