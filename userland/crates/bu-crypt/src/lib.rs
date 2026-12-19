//! SHA-crypt from Drepper, Unix crypt using SHA-256 and SHA-512, steps 1–22.
//! Settings and cost bounds follow crypt(5). Passwords are limited to 1024 bytes.
#![forbid(unsafe_code)]
const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub const MAX_PASSWORD: usize = 1024;
pub fn salt() -> Result<String, &'static str> {
    let mut bytes = [0; 16];
    if bu_sys::random_bytes(&mut bytes).ok() != Some(bytes.len()) {
        return Err("cannot obtain 96 random salt bits");
    }
    Ok(bytes
        .iter()
        .map(|b| ALPHABET[(b & 63) as usize] as char)
        .collect())
}

pub fn crypt(password: &[u8], setting: &str) -> Result<String, &'static str> {
    if password.len() > MAX_PASSWORD || password.contains(&0) {
        return Err("invalid password length or NUL");
    }
    let (bits, tail) = if let Some(t) = setting.strip_prefix("$5$") {
        (256, t)
    } else if let Some(t) = setting.strip_prefix("$6$") {
        (512, t)
    } else {
        return Err("unsupported method");
    };
    let (rounds, salt) = if let Some(cost) = tail.strip_prefix("rounds=") {
        let (n, s) = cost.split_once('$').ok_or("missing salt")?;
        let rounds = n
            .parse::<u32>()
            .ok()
            .filter(|v| (1000..=999_999_999).contains(v) && v.to_string() == n)
            .ok_or("invalid rounds")?;
        (rounds, s)
    } else {
        (5000, tail)
    };
    if !(1..=16).contains(&salt.len()) || !salt.as_bytes().iter().all(|b| ALPHABET.contains(b)) {
        return Err("invalid salt");
    }
    let salt = salt.as_bytes();
    let start = || bu_hash::new("sha2", Some(bits)).expect("fixed SHA-2 size");
    let mut a = start();
    a.update(password);
    a.update(salt);
    let mut b = start();
    for bytes in [password, salt, password] {
        b.update(bytes)
    }
    let alternate = b.finish();
    let expand = |v: &[u8], n| v.iter().copied().cycle().take(n).collect::<Vec<u8>>();
    a.update(&expand(&alternate, password.len()));
    let mut length = password.len();
    while length != 0 {
        a.update(if length & 1 == 1 {
            &alternate
        } else {
            password
        });
        length >>= 1;
    }
    let mut digest = a.finish();
    let sequence = |bytes: &[u8], times: usize| {
        let mut d = start();
        for _ in 0..times {
            d.update(bytes)
        }
        expand(&d.finish(), bytes.len())
    };
    let p = sequence(password, password.len());
    let s = sequence(salt, 16 + usize::from(digest[0]));
    for i in 0..rounds {
        let mut c = start();
        c.update(if i & 1 == 1 { &p } else { &digest });
        if i % 3 != 0 {
            c.update(&s)
        }
        if i % 7 != 0 {
            c.update(&p)
        }
        c.update(if i & 1 == 1 { &digest } else { &p });
        digest = c.finish();
    }
    let mut result = format!("{setting}$");
    // Step 22 uses three columns. Successive rows rotate in opposite
    // directions for the two sizes. Emit the low six bits first.
    let mut emit = |mut v: u32, n| {
        for _ in 0..n {
            result.push(ALPHABET[(v & 63) as usize] as char);
            v >>= 6
        }
    };
    let rows = digest.len() / 3;
    for row in 0..rows {
        let mut triple = [digest[row], digest[row + rows], digest[row + 2 * rows]];
        if bits == 256 {
            triple.rotate_right(row % 3)
        } else {
            triple.rotate_left(row % 3)
        }
        emit(u32::from_be_bytes([0, triple[0], triple[1], triple[2]]), 4);
    }
    if bits == 256 {
        emit(u16::from_le_bytes([digest[30], digest[31]]) as u32, 3)
    } else {
        emit(u32::from(digest[63]), 2)
    }
    Ok(result)
}
