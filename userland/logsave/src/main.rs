#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    logsave::main(std::env::args_os())
}
