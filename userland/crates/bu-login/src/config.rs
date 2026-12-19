//! login.defs(5) items beyond the ones the accounts library reads. Values
//! are bytes. A missing file or item keeps the documented default.
use std::{collections::BTreeMap, fs::File, io::Read};

const LIMIT: u64 = 64 * 1024;

#[derive(Default)]
pub struct Config(BTreeMap<Vec<u8>, Vec<u8>>);
impl Config {
    /// Later files override earlier ones.
    pub fn load(files: &[&str]) -> Self {
        let mut config = Self::default();
        for file in files {
            let mut data = Vec::new();
            let read = File::open(super::root().join(file))
                .and_then(|f| f.take(LIMIT).read_to_end(&mut data));
            if read.is_ok() {
                config.merge(&data);
            }
        }
        config
    }
    fn merge(&mut self, data: &[u8]) {
        for line in data.split(|&b| b == b'\n') {
            let line = line.trim_ascii();
            if line.starts_with(b"#") {
                continue;
            }
            let Some(end) = line
                .iter()
                .position(|b| b.is_ascii_whitespace() || *b == b'=')
            else {
                // An item without a value is set and empty.
                if !line.is_empty() {
                    self.0.insert(line.to_vec(), Vec::new());
                }
                continue;
            };
            let value = line[end + 1..].trim_ascii();
            let value = value
                .strip_prefix(b"\"")
                .and_then(|v| v.strip_suffix(b"\""))
                .unwrap_or(value);
            self.0.insert(line[..end].to_vec(), value.to_vec());
        }
    }
    pub fn value(&self, key: &str) -> Option<&[u8]> {
        self.0.get(key.as_bytes()).map(Vec::as_slice)
    }
    pub fn yes(&self, key: &str, default: bool) -> bool {
        self.value(key)
            .map_or(default, |v| v.eq_ignore_ascii_case(b"yes"))
    }
    pub fn number(&self, key: &str, default: u64) -> u64 {
        self.value(key)
            .and_then(|v| std::str::from_utf8(v).ok()?.parse().ok())
            .unwrap_or(default)
    }
    /// The PATH items may carry login.defs(5)'s `PATH=` prefix.
    pub fn path(&self, keys: &[&str]) -> Option<&[u8]> {
        let value = keys.iter().find_map(|key| self.value(key))?;
        Some(value.strip_prefix(b"PATH=").unwrap_or(value)).filter(|v| !v.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_keep_bytes_and_the_last_value() {
        let mut c = Config::default();
        c.merge(
            b"# LOGIN_RETRIES 9\nLOGIN_RETRIES\t4\nMOTD_FILE\nENV_PATH PATH=/a\xff:/b\nA=\"x y\"\n",
        );
        c.merge(b"LOGIN_RETRIES 2\nLOGIN_TIMEOUT soon\nK Yes\n");
        assert_eq!(c.number("LOGIN_RETRIES", 3), 2);
        assert_eq!(c.number("LOGIN_TIMEOUT", 60), 60);
        assert_eq!(c.value("MOTD_FILE"), Some(&b""[..]));
        assert_eq!(c.path(&["ENV_SUPATH", "ENV_PATH"]), Some(&b"/a\xff:/b"[..]));
        assert_eq!(c.value("A"), Some(&b"x y"[..]));
        assert!(c.yes("K", false) && c.yes("MISSING", true) && !c.yes("A", true));
    }
}
