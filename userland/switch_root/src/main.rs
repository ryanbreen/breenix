#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    switch_root::main(std::env::args_os())
}
