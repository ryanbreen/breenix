//! The options of the IPv6 form.
use super::Stop;
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    net::{IpAddr, Ipv6Addr},
    time::Duration,
};

/// The help text, after its usage line.
pub const HELP: &str = "Measure IPv6 echo delivery and round-trip times.

  -4                    use IPv4 (ping only)
  -6                    use IPv6
  -c, --count=N         stop after N replies
  -i, --interval=SEC    seconds between requests (default 1)
  -W, --linger=SEC      with no reply at all, wait this long after the last
                          request (default 10; 0 for no limit)
  -w DEADLINE           stop after this many seconds, and keep sending until then
  -s, --size=N          data bytes per request (default 56)
  -I INTERFACE          send from this interface, or from this address
  -t HOPS               the hop limit of the requests
  -n                    print addresses only, without names
  -H                    print names, even for a numeric HOST
  -q, --quiet           print the heading and the summary only
  -v                    mark duplicate replies to multicast, and the identifier
  -3                    always print three decimals of a time
  -a                    ring the bell for each reply
  -A                    send the next request when a reply arrives
  -B                    keep the source address chosen at the start
  -C                    connect the socket to HOST
  -d                    set SO_DEBUG on the socket
  -D                    print the time of day before each line
  -e ID                 the echo identifier; 0 picks one and uses a raw socket
  -f                    flood: print a dot per request and take one back per reply
  -l N                  send the first N requests without waiting
  -L                    do not receive multicast requests on this host
  -m MARK               mark the packets for the kernel's routing rules
  -M WAY                path MTU discovery: do, want, probe, or dont
  -O                    say which reply is missing before the next request
  -p PATTERN            fill the data with these hexadecimal bytes, at most 16
  -Q CLASS              the traffic class, 0 to 255, decimal or 0x hexadecimal
  -r                    send only to hosts on an attached network
  -S BYTES              the size of the socket's send buffer
  -U                    time a reply when it is read, not when it arrives
      --help            show this help and exit
      --version         show the version and exit

-b, -R, and -T OPTION are for IPv4 and do nothing here.
Interrupt to print the totals and stop. The quit signal prints them so far.
";

const OPTIONS: [Spec; 40] = [
    Spec::short_only("3", '3'),
    Spec::short_only("4", '4'),
    Spec::short_only("6", '6'),
    Spec::short_only("a", 'a'),
    Spec::short_only("A", 'A'),
    Spec::short_only("b", 'b'),
    Spec::short_only("B", 'B'),
    Spec::new("count", Some('c'), Required),
    Spec::short_only("C", 'C'),
    Spec::short_only("d", 'd'),
    Spec::short_only("D", 'D'),
    Spec::short_value("e", 'e'),
    Spec::short_only("f", 'f'),
    Spec::short_value("F", 'F'),
    Spec::short_only("H", 'H'),
    Spec::new("help", Some('h'), Flag),
    Spec::new("interval", Some('i'), Required),
    Spec::short_value("I", 'I'),
    Spec::short_value("l", 'l'),
    Spec::short_only("L", 'L'),
    Spec::short_value("m", 'm'),
    Spec::short_value("M", 'M'),
    Spec::short_only("n", 'n'),
    Spec::short_value("N", 'N'),
    Spec::short_only("O", 'O'),
    Spec::short_value("p", 'p'),
    Spec::new("quiet", Some('q'), Flag),
    Spec::short_value("Q", 'Q'),
    Spec::short_only("r", 'r'),
    Spec::short_only("R", 'R'),
    Spec::new("size", Some('s'), Required),
    Spec::short_value("S", 'S'),
    Spec::short_value("t", 't'),
    Spec::short_value("T", 'T'),
    Spec::short_only("U", 'U'),
    Spec::short_only("v", 'v'),
    Spec::new("version", Some('V'), Flag),
    Spec::short_value("w", 'w'),
    Spec::new("linger", Some('W'), Required),
    Spec::new("ipv6", None, Flag),
];

/// The largest payload of an IPv6 packet without extension headers, less the
/// ICMPv6 header.
const SIZE_MAX: i64 = 65527;
/// Requests a user who is not root may send without waiting.
const USER_PRELOAD: i64 = 3;

#[derive(Default)]
pub struct Options {
    pub host: OsString,
    pub count: Option<u64>,
    pub interval: Option<Duration>,
    /// None waits for a reply without a limit.
    pub linger: Option<Duration>,
    pub deadline: Option<Duration>,
    pub size: usize,
    pub preload: u64,
    pub adaptive: bool,
    pub flood: bool,
    pub audible: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub precise: bool,
    pub stamps: bool,
    pub missing: bool,
    pub user_time: bool,
    /// Whether to look names up, where an option says so.
    pub names: Option<bool>,
    pub pattern: Option<Vec<u8>>,
    /// Some(0) asks for a raw socket and any identifier.
    pub identifier: Option<u16>,
    pub device: Option<OsString>,
    pub source: Option<Ipv6Addr>,
    /// Bind the source address.
    pub sticky: bool,
    pub connect: bool,
    pub debug: bool,
    pub direct: bool,
    pub no_loop: bool,
    pub hops: Option<i32>,
    pub class: Option<i32>,
    pub mark: Option<u32>,
    pub discovery: Option<i32>,
    pub send_buffer: Option<i32>,
    /// Lines to warn with before starting.
    pub warnings: Vec<String>,
}

pub enum Parsed {
    Run(Box<Options>),
    Help,
    Version,
}

fn show(value: &OsStr) -> impl Display + '_ {
    bu_diag::option_value(value)
}

/// A decimal number within a range, as strtoll(3) takes one: with blanks and
/// a sign before it.
fn number(value: &OsStr, min: i64, max: i64) -> Result<i64, Stop> {
    let invalid = |reason: &str| Stop::new(1, format!("invalid argument: '{}'{reason}", show(value)));
    let text = value.to_str().unwrap_or("").trim_ascii_start();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(""));
    }
    let Ok(number) = text.parse::<i64>() else {
        return Err(invalid(": Numerical result out of range"));
    };
    if !(min..=max).contains(&number) {
        return Err(invalid(&format!(": out of range: {min} <= value <= {max}")));
    }
    Ok(number)
}

/// The length of the decimal number a text starts with.
fn decimal(text: &str) -> usize {
    let digits = |at: usize| text.as_bytes()[at..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut end = usize::from(text.starts_with(['+', '-']));
    let whole = digits(end);
    end += whole;
    let mut fraction = 0;
    if text[end..].starts_with('.') {
        fraction = digits(end + 1);
        if whole + fraction > 0 {
            end += 1 + fraction;
        }
    }
    if whole + fraction == 0 {
        return 0;
    }
    if text[end..].starts_with(['e', 'E']) {
        let sign = usize::from(text[end + 1..].starts_with(['+', '-']));
        let exponent = digits(end + 1 + sign);
        if exponent > 0 {
            end += 1 + sign + exponent;
        }
    }
    end
}

/// Seconds with a fraction. What follows the number is ignored with a
/// warning, as the reference does.
fn seconds(value: &OsStr, what: &str, warnings: &mut Vec<String>) -> Result<Duration, Stop> {
    let bad = || Stop::new(2, format!("bad {what}: {}", show(value)));
    let text = value.to_str().ok_or_else(bad)?.trim_ascii_start();
    if text.is_empty() || ["nan", "inf"].iter().any(|word| text.to_ascii_lowercase().contains(word)) {
        return Err(bad());
    }
    let (digits, rest) = text.split_at(decimal(text));
    let number: f64 = if digits.is_empty() { 0.0 } else { digits.parse().map_err(|_| bad())? };
    // The limit is INT_MAX in milliseconds.
    if !(0.0..2_147_483.648).contains(&number) {
        return Err(bad());
    }
    if !rest.is_empty() {
        warnings.push(format!("option argument contains garbage: {}", show(OsStr::new(rest))));
        warnings.push("this will become fatal error in the future".into());
    }
    Ok(Duration::from_secs_f64(number))
}

/// Pairs of hexadecimal digits, with a last digit that may stand alone.
fn pattern(value: &OsStr) -> Result<Vec<u8>, Stop> {
    let text = value.as_encoded_bytes();
    if !text.iter().all(u8::is_ascii_hexdigit) {
        return Err(Stop::new(2, format!("patterns must be specified as hex digits: {}", show(value))));
    }
    let digit = |b: &u8| char::from(*b).to_digit(16).unwrap_or(0) as u8;
    Ok(text.chunks(2).take(16).map(|pair| pair.iter().fold(0, |byte, b| byte << 4 | digit(b))).collect())
}

fn class(value: &OsStr) -> Result<i32, Stop> {
    let text = value.to_str().unwrap_or("");
    let hexadecimal = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let number = match hexadecimal {
        Some(digits) if digits.bytes().all(|b| b.is_ascii_hexdigit()) => i64::from_str_radix(digits, 16).ok(),
        Some(_) => None,
        None => text.parse().ok(),
    };
    let number = number.ok_or_else(|| Stop::new(2, format!("bad TOS value: {}", show(value))))?;
    if !(0..=255).contains(&number) {
        return Err(Stop::new(2, format!("the decimal value of TOS bits must be in range 0-255: {number}")));
    }
    Ok(number as i32)
}

impl Options {
    /// The `-I` operand: an address to send from, or an interface. An IPv4
    /// address only asks for a fixed source, as the reference has it.
    fn interface(&mut self, value: &OsStr) {
        match bu_inet::parse_ip(value.as_encoded_bytes()) {
            Some(IpAddr::V6(address)) => {
                self.source = Some(address);
                self.sticky = true;
            }
            Some(IpAddr::V4(_)) => self.sticky = true,
            None => self.device = Some(value.into()),
        }
    }
}

/// Whether the arguments of ping ask for IPv6.
pub fn selected(args: &[OsString]) -> bool {
    bu_opt::getopt_partial(&OPTIONS, args).0.options.iter().any(|option| ["6", "ipv6"].contains(&option.name))
}

/// The destination in arguments of ping that do not ask for IPv4. The options
/// here include those of the IPv4 form, so either form's operand is found.
pub fn operand(args: &[OsString]) -> Option<&OsStr> {
    let parsed = bu_opt::getopt_partial(&OPTIONS, args).0;
    match parsed.operands.as_slice() {
        [host] if !parsed.options.iter().any(|option| option.name == "4") => Some(host),
        _ => None,
    }
}

/// Read the arguments. `root` is whether the caller is root.
pub fn parse(args: &[OsString], root: bool) -> Result<Parsed, Stop> {
    let parsed = bu_opt::getopt_native(&OPTIONS, args).map_err(Stop::usage)?;
    let mut o =
        Options { size: 56, preload: 1, linger: Some(Duration::from_secs(10)), ..Options::default() };
    // Neither does anything for IPv6, but a command line may not have both.
    let (mut routed, mut stamped) = (false, false);
    let both = || Stop::new(2, "only one of -T or -R may be used");
    for option in parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => return Ok(Parsed::Help),
            "version" => return Ok(Parsed::Version),
            "3" => o.precise = true,
            "4" => return Err(Stop::new(2, "only one -4 or -6 option may be specified")),
            "6" | "ipv6" | "b" => {}
            "a" => o.audible = true,
            "A" => o.adaptive = true,
            "B" => o.sticky = true,
            "C" => o.connect = true,
            "count" => o.count = Some(number(value, 1, i64::MAX)? as u64),
            "d" => o.debug = true,
            "D" => o.stamps = true,
            "e" => o.identifier = Some(number(value, 0, 65535)? as u16),
            "f" => o.flood = true,
            "H" => o.names = Some(true),
            "interval" => o.interval = Some(seconds(value, "timing interval", &mut o.warnings)?),
            "I" => o.interface(value),
            "l" => {
                let preload = number(value, 1, 65536)?;
                if preload > USER_PRELOAD && !root {
                    let reason = format!("cannot set preload to value greater than {USER_PRELOAD}: {preload}");
                    return Err(Stop::new(2, reason));
                }
                o.preload = preload as u64;
            }
            "L" => o.no_loop = true,
            "linger" => {
                o.linger = Some(seconds(value, "linger time", &mut o.warnings)?).filter(|time| !time.is_zero());
            }
            "m" => o.mark = Some(number(value, 0, u32::MAX.into())? as u32),
            "M" => {
                let ways = ["dont", "want", "do", "probe"];
                let way = ways.iter().position(|way| *way == value);
                let way = way.ok_or_else(|| Stop::new(2, format!("invalid -M argument: {}", show(value))))?;
                o.discovery = Some(way as i32);
            }
            "n" => o.names = Some(false),
            "O" => o.missing = true,
            "p" => o.pattern = Some(pattern(value)?),
            "quiet" => o.quiet = true,
            "Q" => o.class = Some(class(value)?),
            "r" => o.direct = true,
            "size" => {
                let size = number(value, 0, i32::MAX.into())?;
                if size > SIZE_MAX {
                    let range = format!("out of range: 0 <= value <= {SIZE_MAX}");
                    return Err(Stop::new(1, format!("invalid -s value: '{size}': {range}")));
                }
                o.size = size as usize;
            }
            "S" => o.send_buffer = Some(number(value, 1, i32::MAX.into())? as i32),
            "t" => o.hops = Some(number(value, 0, 255)? as i32),
            "R" if stamped => return Err(both()),
            "R" => routed = true,
            "T" if routed => return Err(both()),
            "T" if ["tsonly", "tsandaddr", "tsprespec"].iter().any(|kind| *kind == value) => stamped = true,
            "T" => return Err(Stop::new(2, format!("invalid timestamp type: {}", show(value)))),
            "U" => o.user_time = true,
            "v" => o.verbose = true,
            "w" => {
                let time = number(value, 0, i32::MAX.into())? as u64;
                o.deadline = (time > 0).then(|| Duration::from_secs(time));
            }
            name => return Err(Stop::usage(format!("option -{name} is not supported").into())),
        }
    }
    match parsed.operands.as_slice() {
        [host] => o.host = host.into(),
        [] => return Err(Stop::usage("usage error: Destination address required".into())),
        [_, extra, ..] => {
            let mut reason = OsString::from("extra operand '");
            reason.push(extra);
            reason.push("'");
            return Err(Stop::usage(reason));
        }
    }
    Ok(Parsed::Run(Box::new(o)))
}
