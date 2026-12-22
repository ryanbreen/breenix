//! bdm's end of the login screen's socket (`protocol.rs`): it reads bgreet's requests and
//! writes its replies.
use crate::protocol::*;

/// The longest greeter frame body: a kind byte, a name field, and a secret field.
pub const MAX_REQUEST: usize = 1 + 2 + MAX_NAME + 2 + MAX_SECRET;

fn frame(body: Vec<u8>) -> Vec<u8> {
    let mut out = (body.len() as u16).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

/// A greeter frame body (after its length), as bdm reads it.
pub fn parse_request(body: &[u8]) -> Result<Request<'_>, &'static str> {
    let (&kind, mut rest) = body.split_first().ok_or("an empty frame")?;
    let request = match kind {
        LOGIN => {
            let name = take(&mut rest, MAX_NAME)?;
            let secret = take(&mut rest, MAX_SECRET)?;
            Request::Login { name, secret }
        }
        SETUP => Request::Setup { secret: take(&mut rest, MAX_SECRET)? },
        RENEW => Request::Renew { secret: take(&mut rest, MAX_SECRET)? },
        CANCEL => Request::Cancel,
        _ => return Err("an unknown request"),
    };
    if !rest.is_empty() {
        return Err("bytes after the last field");
    }
    Ok(request)
}

/// The longest prefix of `text` of at most `limit` bytes that ends on a character boundary.
fn cut(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub fn encode_reply(reply: &Reply) -> Vec<u8> {
    let mut body = Vec::new();
    match reply {
        Reply::Hello { mode, box_login, box_name, accounts } => {
            body.push(HELLO);
            body.push(match mode {
                Mode::Login => 0,
                Mode::Setup => 1,
                Mode::Locked => 2,
            });
            field(&mut body, cut(box_login, MAX_NAME).as_bytes());
            field(&mut body, cut(box_name, MAX_FULL_NAME).as_bytes());
            let shown = &accounts[..accounts.len().min(MAX_ACCOUNTS)];
            body.extend_from_slice(&(shown.len() as u16).to_le_bytes());
            for account in shown {
                field(&mut body, cut(&account.login, MAX_NAME).as_bytes());
                field(&mut body, cut(&account.full_name, MAX_FULL_NAME).as_bytes());
                body.extend_from_slice(&account.uid.to_le_bytes());
            }
        }
        Reply::Refused(why) => {
            body.push(REFUSED);
            body.push(match why {
                Refusal::Incorrect => 1,
                Refusal::Length => 2,
                Refusal::NotSet => 3,
                Refusal::Same => 4,
            });
        }
        Reply::Accepted => body.push(ACCEPTED),
        Reply::Change => body.push(CHANGE),
    }
    frame(body)
}
