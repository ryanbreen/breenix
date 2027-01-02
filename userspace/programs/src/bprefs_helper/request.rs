//! Parsing the helper's standard input (`wire` gives the framing). The
//! operation fixes the fields and what each may hold; anything else is refused
//! whole, before anything privileged runs.
use crate::netchange::{self, Change};
use crate::netconf;
use crate::timechange::TimeChange;
use crate::timeconf::{self, MAX_SERVERS_TEXT};
use crate::wire::{Op, MAX_FULL_NAME, MAX_LOGIN, MAX_SECRET, MIN_NEW_SECRET};

/// The operations, for the argument and the usage line.
pub const OPS: [Op; 13] =
    [Op::Password, Op::SetPassword, Op::AddUser, Op::RemoveUser, Op::SetAdmin, Op::Interface, Op::Dns, Op::Hostname, Op::Zone, Op::NetworkTime, Op::Time, Op::Hours, Op::Appearance];
/// The largest request: add-user's five fields at their limits. The network,
/// date, and time operations' fields are shorter (an interface request is at
/// most 24 bytes of lengths, a password, and 66 bytes of values; a
/// network-time request 12 bytes of lengths, a password, 3, and the servers).
pub const MAX_REQUEST: usize = 5 * 4 + 2 * MAX_SECRET + MAX_LOGIN + MAX_FULL_NAME + 1;
const _: () = assert!(3 * 4 + MAX_SECRET + 3 + MAX_SERVERS_TEXT <= MAX_REQUEST);

/// The operation the helper's argument names.
pub fn op(name: &[u8]) -> Option<Op> {
    OPS.into_iter().find(|op| op.name().as_bytes() == name)
}

impl Op {
    /// Whether a caller other than root gives their password. How times are
    /// written and how the desktop looks do no harm, so an administrator
    /// changes them with one press.
    pub fn needs_password(self) -> bool {
        !matches!(self, Op::Hours | Op::Appearance)
    }
}

/// A request that passed the syntax rules. Each slice borrows the input.
#[derive(Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub op: Op,
    pub password: &'a [u8],
    /// The account acted on; for `Password`, one of the caller's own logins.
    pub login: &'a [u8],
    pub full_name: &'a [u8],
    /// The new password, for `Password`, `SetPassword`, and `AddUser`.
    pub new_password: &'a [u8],
    /// For `AddUser` and `SetAdmin`.
    pub admin: bool,
    /// For `Interface`, `Dns`, and `Hostname`: the checked values.
    pub network: Option<Change>,
    /// For `Zone`, `NetworkTime`, `Time`, `Hours`, and `Appearance`: the checked values.
    pub time: Option<TimeChange>,
}

impl Request<'_> {
    /// What the authentication log names as the target: the account acted
    /// on, the network or time setting, or (empty) the caller.
    pub fn target(&self) -> Vec<u8> {
        match (&self.network, &self.time) {
            (Some(change), _) => change.target().into_bytes(),
            (None, Some(change)) => change.target().into_bytes(),
            (None, None) => self.login.to_vec(),
        }
    }
}

/// Split `input` into exactly `count` fields.
fn fields(input: &[u8], count: usize) -> Result<Vec<&[u8]>, &'static str> {
    if input.len() > MAX_REQUEST {
        return Err("request too large");
    }
    let mut rest = input;
    let mut out = Vec::with_capacity(count);
    while !rest.is_empty() {
        if out.len() == count {
            return Err("too many fields");
        }
        let Some((len, tail)) = rest.split_first_chunk::<4>() else {
            return Err("truncated field length");
        };
        let len = u32::from_le_bytes(*len) as usize;
        if len > tail.len() {
            return Err("truncated field");
        }
        let (field, tail) = tail.split_at(len);
        out.push(field);
        rest = tail;
    }
    if out.len() != count {
        return Err("too few fields");
    }
    Ok(out)
}

fn secret(field: &[u8], min: usize) -> Result<&[u8], &'static str> {
    if field.len() > MAX_SECRET {
        return Err("password too long");
    }
    if field.len() < min {
        return Err("new password too short");
    }
    // chpasswd reads one `login:password` line, and crypt(3) ends at NUL.
    if field.iter().any(|&b| b == 0 || b == b'\n' || b == b'\r') {
        return Err("password holds a line break or NUL");
    }
    Ok(field)
}

/// An account name the account tools accept as an operand: not empty, not an
/// option (no leading `-`), and made of portable name characters.
fn login(field: &[u8]) -> Result<&[u8], &'static str> {
    let portable = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    if field.is_empty() || field.len() > MAX_LOGIN || field[0] == b'-' || !field.iter().all(|&b| portable(b)) {
        return Err("malformed account name");
    }
    Ok(field)
}

/// A full name for the GECOS field: text without control characters or the
/// field separator `:`.
fn full_name(field: &[u8]) -> Result<&[u8], &'static str> {
    let text = std::str::from_utf8(field).map_err(|_| "full name is not UTF-8")?;
    if field.len() > MAX_FULL_NAME || text.chars().any(|c| c.is_control() || c == ':') {
        return Err("malformed full name");
    }
    Ok(field)
}

fn flag(field: &[u8]) -> Result<bool, &'static str> {
    match field {
        b"0" => Ok(false),
        b"1" => Ok(true),
        _ => Err("malformed administrator flag"),
    }
}

/// Parse the whole of standard input for `op`.
pub fn parse(op: Op, input: &[u8]) -> Result<Request<'_>, &'static str> {
    let f = fields(input, op.fields())?;
    let password = secret(f[0], 0)?;
    let mut request = Request { op, password, login: b"", full_name: b"", new_password: b"", admin: false, network: None, time: None };
    match op {
        Op::Password => {
            request.login = login(f[1])?;
            request.new_password = secret(f[2], MIN_NEW_SECRET)?;
        }
        Op::SetPassword => {
            request.login = login(f[1])?;
            request.new_password = secret(f[2], MIN_NEW_SECRET)?;
        }
        Op::AddUser => {
            request.login = login(f[1])?;
            request.full_name = full_name(f[2])?;
            request.new_password = secret(f[3], MIN_NEW_SECRET)?;
            request.admin = flag(f[4])?;
        }
        Op::RemoveUser => request.login = login(f[1])?,
        Op::SetAdmin => {
            request.login = login(f[1])?;
            request.admin = flag(f[2])?;
        }
        Op::Interface => {
            let iface = netchange::interface_name(f[1])?.to_string();
            let method = netconf::method(f[2], f[3], f[4], f[5])?;
            request.network = Some(Change::Interface { iface, method });
        }
        Op::Dns => request.network = Some(Change::Nameservers(netconf::nameservers(f[1])?)),
        Op::Hostname => request.network = Some(Change::Hostname(netconf::hostname(f[1])?.to_string())),
        Op::Zone => request.time = Some(TimeChange::Zone(timeconf::zone_name(f[1])?.to_string())),
        Op::NetworkTime => {
            let on = match f[1] {
                b"on" => true,
                b"off" => false,
                _ => return Err("network time is on or off"),
            };
            let servers = timeconf::servers(f[2])?;
            if !on && !servers.is_empty() {
                return Err("turning network time off takes no servers");
            }
            request.time = Some(TimeChange::NetworkTime { on, servers });
        }
        Op::Time => request.time = Some(TimeChange::Time(timeconf::local_time(f[1])?)),
        Op::Hours => {
            let on = match f[1] {
                b"24" => true,
                b"12" => false,
                _ => return Err("times have 12 or 24 hours"),
            };
            request.time = Some(TimeChange::Hours24(on));
        }
        Op::Appearance => {
            let light = match f[1] {
                b"light" => true,
                b"dark" => false,
                _ => return Err("the desktop is light or dark"),
            };
            request.time = Some(TimeChange::Light(light));
        }
    }
    Ok(request)
}
