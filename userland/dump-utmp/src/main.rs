#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    dump_utmp::main(std::env::args_os())
}
