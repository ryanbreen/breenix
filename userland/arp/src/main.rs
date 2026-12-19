#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    arp::main(std::env::args_os())
}
