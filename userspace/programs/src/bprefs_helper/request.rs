//! Parsing the helper's standard input (`wire` gives the framing). The
//! operation fixes the fields and what each may hold; anything else is refused
//! whole, before anything privileged runs.
use crate::wire::{Op, MAX_FULL_NAME, MAX_LOGIN, MAX_SECRET, MIN_NEW_SECRET};

/// The five operations, for the argument and the usage line.
pub const OPS: [Op; 5] = [Op::Password, Op::SetPassword, Op::AddUser, Op::RemoveUser, Op::SetAdmin];
/// The largest request: five fields at their limits.
pub const MAX_REQUEST: usize = 5 * 4 + 2 * MAX_SECRET + MAX_LOGIN + MAX_FULL_NAME + 1;

/// The operation the helper's argument names.
pub fn op(name: &[u8]) -> Option<Op> {
    OPS.into_iter().find(|op| op.name().as_bytes() == name)
}

/// A request that passed the syntax rules. Each slice borrows the input.
#[derive(Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub op: Op,
    pub password: &'a [u8],
    /// The account acted on; empty for `Password`, which acts on the caller.
    pub login: &'a [u8],
    pub full_name: &'a [u8],
    /// The new password, for `Password`, `SetPassword`, and `AddUser`.
    pub new_password: &'a [u8],
    /// For `AddUser` and `SetAdmin`.
    pub admin: bool,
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
    let mut request = Request { op, password, login: b"", full_name: b"", new_password: b"", admin: false };
    match op {
        Op::Password => request.new_password = secret(f[1], MIN_NEW_SECRET)?,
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
    }
    Ok(request)
}
