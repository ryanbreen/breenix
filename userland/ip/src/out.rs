//! Output rows. Each row is built once as text and as JSON, and one of the
//! two is printed. ip(8), options -json, -pretty, -oneline, and -color.
use bu_netcfg::Result;
use std::io::Write;

pub enum Json {
    Null,
    True,
    Num(u64),
    Str(Vec<u8>),
    Array(Vec<Json>),
    Object(Fields),
}
pub type Fields = Vec<(&'static str, Json)>;
impl From<&[u8]> for Json {
    fn from(v: &[u8]) -> Self {
        Self::Str(v.into())
    }
}
impl From<&str> for Json {
    fn from(v: &str) -> Self {
        Self::Str(v.into())
    }
}
impl From<String> for Json {
    fn from(v: String) -> Self {
        Self::Str(v.into())
    }
}
impl From<Vec<u8>> for Json {
    fn from(v: Vec<u8>) -> Self {
        Self::Str(v)
    }
}
impl From<u32> for Json {
    fn from(v: u32) -> Self {
        Self::Num(v.into())
    }
}
impl From<u64> for Json {
    fn from(v: u64) -> Self {
        Self::Num(v)
    }
}
impl Json {
    pub fn words<T: Into<Json>>(list: impl IntoIterator<Item = T>) -> Self {
        Self::Array(list.into_iter().map(Into::into).collect())
    }
    /// JSON escapes without decoding or replacing a name's bytes.
    fn quoted(w: &mut dyn Write, s: &[u8]) -> Result<()> {
        write!(w, "\"")?;
        for &b in s {
            match b {
                b'"' | b'\\' => w.write_all(&[b'\\', b])?,
                0..=31 => write!(w, "\\u{b:04x}")?,
                _ => w.write_all(&[b])?,
            }
        }
        write!(w, "\"")
    }
    /// Print a value that starts at `level` levels of indentation, or on one
    /// line when `pretty` is off.
    fn print(&self, w: &mut dyn Write, pretty: bool, level: usize) -> Result<()> {
        match self {
            Self::Null => write!(w, "null"),
            Self::True => write!(w, "true"),
            Self::Num(n) => write!(w, "{n}"),
            Self::Str(s) => Self::quoted(w, s),
            Self::Array(list) => {
                write!(w, "[")?;
                for (i, v) in list.iter().enumerate() {
                    let gap = match i {
                        0 if pretty => " ",
                        0 => "",
                        _ => ",",
                    };
                    write!(w, "{gap}")?;
                    v.print(w, pretty, level + 1)?
                }
                write!(w, "{}]", if pretty { " " } else { "" })
            }
            Self::Object(fields) => {
                write!(w, "{{")?;
                let line = |w: &mut dyn Write, level: usize| {
                    if pretty {
                        write!(w, "\n{:width$}", "", width = 4 * level)
                    } else {
                        Ok(())
                    }
                };
                for (i, (key, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(w, ",")?
                    }
                    line(w, level + 1)?;
                    write!(w, "\"{key}\":{}", if pretty { " " } else { "" })?;
                    v.print(w, pretty, level + 1)?
                }
                line(w, level)?;
                write!(w, "}}")
            }
        }
    }
}

/// ECMA-48 colours of the -color option, by what they mark.
#[derive(Clone, Copy)]
pub enum Paint {
    Down = 31,
    Up = 32,
    Mac = 33,
    Inet6 = 34,
    Inet = 35,
    Name = 36,
}
#[derive(Default)]
pub struct Row {
    pub text: Vec<u8>,
    pub json: Fields,
    pub color: bool,
}
impl Row {
    pub fn put(&mut self, key: &'static str, value: impl Into<Json>) {
        self.json.push((key, value.into()))
    }
    pub fn text(&mut self, text: impl AsRef<[u8]>) {
        self.text.extend(text.as_ref())
    }
    pub fn paint(&mut self, paint: Option<Paint>, text: impl AsRef<[u8]>) {
        match paint.filter(|_| self.color) {
            Some(p) => {
                self.text(format!("\x1b[{}m", p as u8));
                self.text(text);
                self.text("\x1b[0m")
            }
            None => self.text(text),
        }
    }
    /// A word and its value, `key` in JSON.
    pub fn number(&mut self, key: &'static str, word: &str, n: u32) {
        self.put(key, n);
        self.text(format!("{word} {n} "))
    }
    pub fn word(&mut self, key: &'static str, word: &str, value: &[u8]) {
        self.put(key, value);
        self.text(word);
        self.text(" ");
        self.text(value);
        self.text(" ")
    }
}

/// How rows are printed, and the JSON rows not yet printed.
#[derive(Default)]
pub struct Printer {
    pub json: bool,
    pub pretty: bool,
    pub oneline: bool,
    pub color: bool,
    pub rows: Vec<Json>,
}
impl Printer {
    pub fn row(&self) -> Row {
        Row {
            color: self.color && !self.json,
            ..Row::default()
        }
    }
    pub fn emit(&mut self, w: &mut dyn Write, mut row: Row) -> Result<()> {
        if self.json {
            self.rows.push(Json::Object(row.json));
            return Ok(());
        }
        if self.oneline {
            for b in &mut row.text {
                if *b == b'\n' {
                    *b = b'\\'
                }
            }
        }
        row.text.push(b'\n');
        w.write_all(&row.text)
    }
    /// End one command's output.
    pub fn close(&mut self, w: &mut dyn Write) -> Result<()> {
        if self.json {
            Json::Array(std::mem::take(&mut self.rows)).print(w, self.pretty, 0)?;
            writeln!(w)?
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_json_nests_as_the_reference_does() {
        let mut p = Printer {
            json: true,
            pretty: true,
            ..Printer::default()
        };
        let mut row = p.row();
        row.put("flags", Json::words(["A", "B\""]));
        row.put("none", Json::Array(vec![]));
        row.put("flow", Json::Object(vec![("to", "5".into())]));
        row.put(
            "list",
            Json::Array(vec![Json::Object(vec![("n", 1u32.into())])]),
        );
        let mut out = vec![];
        p.emit(&mut out, row).unwrap();
        p.close(&mut out).unwrap();
        let want = "[ {\n        \"flags\": [ \"A\",\"B\\\"\" ],\n        \"none\": [ ],\n        \
                    \"flow\": {\n            \"to\": \"5\"\n        },\n        \"list\": [ {\n                \
                    \"n\": 1\n            } ]\n    } ]\n";
        assert_eq!(String::from_utf8(out).unwrap(), want);
    }
}
