//! Read-only hostname(1) domain alias.
#![forbid(unsafe_code)]
use std::{ffi::OsString, process::ExitCode};
const HELP: &str = "Usage: dnsdomainname [-d|-f|-s|-I]
Show the DNS suffix of the canonical name. Use -f for the whole name,
-s for the first label, or -I for configured interface addresses.";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = vec![OsString::from("dnsdomainname"), OsString::from("-d")];
    for arg in argv.skip(1) {
        match arg.as_encoded_bytes() {
            b"--help" | b"-h" => {
                println!("{HELP}");
                return ExitCode::SUCCESS;
            }
            b"--short"
            | b"--fqdn"
            | b"--long"
            | b"--domain"
            | b"--ip-address"
            | b"--all-ip-addresses"
            | b"--alias"
            | b"--verbose"
            | b"--version" => {}
            [b'-', flags @ ..]
                if !flags.is_empty() && flags.iter().all(|b| b"sfdIiavV".contains(b)) => {}
            _ => {
                // The reference exits 255 after its usage text.
                eprintln!("{HELP}");
                return ExitCode::from(255);
            }
        }
        args.push(arg)
    }
    hostname::run_with_args("dnsdomainname", env!("CARGO_PKG_VERSION"), args.into_iter())
}
