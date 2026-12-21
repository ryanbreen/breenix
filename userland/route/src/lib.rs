#![forbid(unsafe_code)]
use bu_netcfg::*;
use std::io::Write;
const HELP: &str = "Usage: route [-n] [-e] [-4]
       route add|del DEST [netmask MASK] [gw ADDRESS] [metric N] [dev IFACE]
Display IPv4 routes, or change one path. DEST can be default or a prefix.
Use -n for numbers and -e for the netstat columns.";
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    entry("route", env!("CARGO_PKG_VERSION"), HELP, args, run)
}
fn run(n: &mut Net, mut a: Args, w: &mut dyn Write) -> Result<()> {
    let (mut numeric, mut extended) = (false, false);
    while let Some((&arg, rest)) = a.split_first() {
        match arg {
            b"add" | b"del" => return route_change(n, arg == b"add", false, rest),
            b"-n" => numeric = true,
            b"-e" => extended = true,
            b"-4" | b"-F" => (),
            b"-A" => {
                let (&word, tail) = rest.split_first().ok_or_else(invalid)?;
                family(word)?;
                a = tail;
                continue;
            }
            _ if arg.len() > 2 && arg.starts_with(b"-A") => family(&arg[2..])?,
            _ => return Err(invalid()),
        }
        a = rest;
    }
    routes(n, numeric, extended, w)
}
