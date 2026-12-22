//! bgreet's end of the login screen's socket (`protocol.rs`): it writes requests to bdm and
//! reads bdm's replies.
use crate::protocol::*;

/// The longest bdm frame body.
pub const MAX_REPLY: usize = 16 * 1024;

/// A greeter frame. Its secret is copied once into a vector of the frame's exact size,
/// which the caller wipes after writing it.
pub fn encode_request(request: &Request<'_>) -> Vec<u8> {
    let (kind, fields, used): (u8, [&[u8]; 2], usize) = match *request {
        Request::Login { name, secret } => (LOGIN, [name, secret], 2),
        Request::Setup { secret } => (SETUP, [secret, &[]], 1),
        Request::Renew { secret } => (RENEW, [secret, &[]], 1),
        Request::Cancel => (CANCEL, [&[], &[]], 0),
    };
    let length = 1 + fields[..used].iter().map(|f| 2 + f.len()).sum::<usize>();
    let mut out = Vec::with_capacity(2 + length);
    out.extend_from_slice(&(length as u16).to_le_bytes());
    out.push(kind);
    for f in &fields[..used] {
        field(&mut out, f);
    }
    out
}

fn text(bytes: &[u8]) -> Result<String, &'static str> {
    std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| "a name is not UTF-8")
}

/// A bdm frame body (after its length), as bgreet reads it.
pub fn parse_reply(body: &[u8]) -> Result<Reply, &'static str> {
    let (&kind, mut rest) = body.split_first().ok_or("an empty frame")?;
    let reply = match kind {
        HELLO => {
            let (&mode, tail) = rest.split_first().ok_or("no mode")?;
            rest = tail;
            let mode = match mode {
                0 => Mode::Login,
                1 => Mode::Setup,
                2 => Mode::Locked,
                _ => return Err("an unknown mode"),
            };
            let box_login = text(take(&mut rest, MAX_NAME)?)?;
            let box_name = text(take(&mut rest, MAX_FULL_NAME)?)?;
            let [a, b, tail @ ..] = rest else { return Err("no account count") };
            rest = tail;
            let count = usize::from(u16::from_le_bytes([*a, *b]));
            if count > MAX_ACCOUNTS {
                return Err("too many accounts");
            }
            let mut accounts = Vec::with_capacity(count);
            for _ in 0..count {
                let login = text(take(&mut rest, MAX_NAME)?)?;
                let full_name = text(take(&mut rest, MAX_FULL_NAME)?)?;
                let [a, b, c, d, tail @ ..] = rest else { return Err("no uid") };
                rest = tail;
                accounts.push(Listed { login, full_name, uid: u32::from_le_bytes([*a, *b, *c, *d]) });
            }
            Reply::Hello { mode, box_login, box_name, accounts }
        }
        REFUSED => {
            let (&why, tail) = rest.split_first().ok_or("no reason")?;
            rest = tail;
            Reply::Refused(match why {
                1 => Refusal::Incorrect,
                2 => Refusal::Length,
                3 => Refusal::NotSet,
                4 => Refusal::Same,
                _ => return Err("an unknown reason"),
            })
        }
        ACCEPTED => Reply::Accepted,
        CHANGE => Reply::Change,
        _ => return Err("an unknown reply"),
    };
    if !rest.is_empty() {
        return Err("bytes after the last field");
    }
    Ok(reply)
}
