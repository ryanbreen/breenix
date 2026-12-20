#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_dns::cli::lookup(bu_dns::cli::Tool::Nslookup, env!("CARGO_PKG_VERSION"), argv)
}
