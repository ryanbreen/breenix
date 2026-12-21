//! The Defaults settings. sudoers(5) has many more, and each of those is an
//! error here.

/// The variables that a reset environment keeps without an `env_keep`.
const KEEP: &[&str] = &[
    "COLORTERM",
    "DISPLAY",
    "LANG",
    "LANGUAGE",
    "LC_*",
    "LS_COLORS",
    "PATH",
    "TERM",
    "TZ",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Defaults {
    pub env_reset: bool,
    pub env_keep: Vec<Vec<u8>>,
    pub env_editor: bool,
    pub setenv: bool,
    pub secure_path: Option<Vec<u8>>,
    /// The absolute paths that visudo may run.
    pub editor: Vec<u8>,
    /// Minutes. At 0 sudo asks each time, and a negative number has no end.
    pub timestamp_timeout: f64,
    pub passwd_tries: u32,
    /// From a terminal, run the command on a pseudoterminal of its own.
    pub use_pty: bool,
    /// Accepted for the sudoers files distributions ship. This sudo sends no
    /// mail; a wrong password goes to the auth log either way.
    pub mail_badpass: bool,
    /// The global entries as a listing shows them, in order.
    pub shown: Vec<Vec<u8>>,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            env_reset: true,
            env_keep: KEEP.iter().map(|name| name.as_bytes().to_vec()).collect(),
            env_editor: true,
            setenv: false,
            secure_path: None,
            editor: b"/bin/vi".to_vec(),
            timestamp_timeout: 5.0,
            passwd_tries: 3,
            use_pty: false,
            mail_badpass: false,
            shown: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Set,
    Add,
    Remove,
}

impl Defaults {
    /// Apply one parameter. `on` is false after an odd number of `!`.
    pub fn apply(
        &mut self,
        name: &str,
        on: bool,
        value: Option<(Operator, Vec<u8>)>,
    ) -> Result<(), String> {
        let flag = match name {
            "env_reset" => Some(&mut self.env_reset),
            "env_editor" => Some(&mut self.env_editor),
            "setenv" => Some(&mut self.setenv),
            "use_pty" => Some(&mut self.use_pty),
            "mail_badpass" => Some(&mut self.mail_badpass),
            _ => None,
        };
        let shown = show(name, on, value.as_ref());
        if let Some(flag) = flag {
            if value.is_some() {
                return Err(format!("\"{name}\" takes no value"));
            }
            *flag = on;
        } else if name == "env_keep" {
            self.keep(on, value)?;
        } else {
            self.scalar(name, on, value)?;
        }
        self.shown.push(shown);
        Ok(())
    }

    fn keep(&mut self, on: bool, value: Option<(Operator, Vec<u8>)>) -> Result<(), String> {
        let Some((operator, value)) = value else {
            if on {
                return Err("\"env_keep\" needs a value".into());
            }
            self.env_keep.clear();
            return Ok(());
        };
        if !on {
            return Err("\"env_keep\" with ! takes no value".into());
        }
        let names = value
            .split(|b| b.is_ascii_whitespace())
            .filter(|name| !name.is_empty())
            .map(<[u8]>::to_vec);
        match operator {
            Operator::Set => self.env_keep = names.collect(),
            Operator::Add => self.env_keep.extend(names),
            Operator::Remove => {
                let gone: Vec<_> = names.collect();
                self.env_keep.retain(|name| !gone.contains(name));
            }
        }
        Ok(())
    }

    fn scalar(
        &mut self,
        name: &str,
        on: bool,
        value: Option<(Operator, Vec<u8>)>,
    ) -> Result<(), String> {
        if !matches!(
            name,
            "secure_path" | "editor" | "timestamp_timeout" | "passwd_tries"
        ) {
            return Err(format!("unknown defaults entry \"{name}\""));
        }
        let value = match (on, value) {
            (true, Some((Operator::Set, value))) => value,
            (true, Some(_)) => return Err(format!("\"{name}\" is not a list")),
            (true, None) => return Err(format!("\"{name}\" needs a value")),
            (false, Some(_)) => return Err(format!("\"{name}\" with ! takes no value")),
            (false, None) => match name {
                "secure_path" => {
                    self.secure_path = None;
                    return Ok(());
                }
                "timestamp_timeout" => {
                    self.timestamp_timeout = 0.0;
                    return Ok(());
                }
                _ => return Err(format!("\"{name}\" cannot be turned off")),
            },
        };
        let absolute = |value: &[u8]| value.split(|&b| b == b':').all(|d| d.starts_with(b"/"));
        let text = std::str::from_utf8(&value).unwrap_or("");
        match name {
            "secure_path" | "editor" if !absolute(&value) => {
                return Err(format!("\"{name}\" needs absolute paths"));
            }
            "secure_path" => self.secure_path = Some(value),
            "editor" => self.editor = value,
            "passwd_tries" => {
                self.passwd_tries = text
                    .parse()
                    .ok()
                    .filter(|n| (1..=100).contains(n))
                    .ok_or("\"passwd_tries\" needs a number from 1 to 100")?;
            }
            _ => {
                let number = text.strip_prefix('-').unwrap_or(text);
                let decimal = number.bytes().all(|b| b.is_ascii_digit() || b == b'.');
                self.timestamp_timeout = text
                    .parse()
                    .ok()
                    .filter(|_| decimal)
                    .ok_or("\"timestamp_timeout\" needs a number of minutes")?;
            }
        }
        Ok(())
    }

    /// Whether `env_keep` selects this variable. A pattern with `=` also
    /// covers the value.
    pub fn keeps(&self, name: &[u8], value: &[u8]) -> bool {
        listed(self.env_keep.iter().map(Vec::as_slice), name, value)
    }
}

fn show(name: &str, on: bool, value: Option<&(Operator, Vec<u8>)>) -> Vec<u8> {
    let mut shown = if on { Vec::new() } else { b"!".to_vec() };
    shown.extend(name.bytes());
    if let Some((operator, value)) = value {
        shown.extend(match operator {
            Operator::Set => &b"="[..],
            Operator::Add => b"+=",
            Operator::Remove => b"-=",
        });
        // Quotes are needed where the parser would end or misread the value.
        let plain = |b: &u8| !b.is_ascii_whitespace() && !b",:=#\"\\".contains(b);
        if !value.is_empty() && value.iter().all(|b| plain(b) || *b == b':') {
            shown.extend(value);
        } else {
            shown.push(b'"');
            for &byte in value {
                if b"\"\\".contains(&byte) {
                    shown.push(b'\\');
                }
                shown.push(byte);
            }
            shown.push(b'"');
        }
    }
    shown
}

/// Whether one of the patterns, whose only wildcard is `*`, matches the
/// variable's name, or `NAME=VALUE` for a pattern that has an `=`.
pub fn listed<'a>(patterns: impl IntoIterator<Item = &'a [u8]>, name: &[u8], value: &[u8]) -> bool {
    let whole = [name, b"=", value].concat();
    patterns.into_iter().any(|pattern| {
        if pattern.contains(&b'=') {
            stars(pattern, &whole)
        } else {
            // A function that a shell would import needs its value named too.
            !value.starts_with(b"()") && stars(pattern, name)
        }
    })
}

fn stars(pattern: &[u8], text: &[u8]) -> bool {
    let mut parts = pattern.split(|&b| b == b'*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        return rest.is_empty();
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        if part.is_empty() {
            continue;
        }
        let Some(at) = rest.windows(part.len()).position(|w| w == part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    true
}
