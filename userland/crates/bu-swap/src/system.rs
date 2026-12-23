//! What swapon(8) and swapoff(8) share: the areas in use (proc_swaps(5)), the
//! swap entries of fstab(5), and areas named by a tag. Each takes the system's
//! root directory, which is `/` but in tests.
use bu_mount::Mount;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// The system's page size in bytes.
pub fn page_size() -> u64 {
    // sysconf(3) _SC_PAGESIZE, by Linux's number on every host.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    if let Ok(Some(size @ 1..)) = bu_sys::configuration::system(30) {
        return size as u64;
    }
    // Breenix's user page size on both architectures.
    4096
}

/// One line of /proc/swaps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Active {
    /// The path as listed. The kernel adds ` (deleted)` for a file whose name
    /// is gone, but a file's own name can end in that too, so it stays.
    pub name: OsString,
    /// `file` or `partition`.
    pub kind: OsString,
    /// Both sizes are in KiB.
    pub size: u64,
    pub used: u64,
    pub priority: i64,
}

fn parse(text: &[u8]) -> Vec<Active> {
    let number = |word: &[u8]| std::str::from_utf8(word).ok()?.parse::<i64>().ok();
    let line = |line: &[u8]| {
        let mut words = line.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty());
        let name = bu_mount::unescape(words.next()?);
        let kind = OsStr::from_bytes(words.next()?).to_owned();
        let mut size = || number(words.next()?)?.try_into().ok();
        let (size, used) = (size()?, size()?);
        Some(Active { name, kind, size, used, priority: number(words.next()?)? })
    };
    // The first line holds the headings.
    text.split(|&b| b == b'\n').skip(1).filter_map(line).collect()
}

/// The areas in use, in the kernel's order.
pub fn active(root: &Path) -> io::Result<Vec<Active>> {
    let mut text = Vec::new();
    fs::File::open(root.join("proc/swaps"))?.take(1 << 20).read_to_end(&mut text)?;
    Ok(parse(&text))
}

/// The swap entries of an fstab file. `ignored` gets the number of each line
/// that does not parse.
pub fn configured(path: &Path, ignored: &mut dyn FnMut(usize)) -> io::Result<Vec<Mount>> {
    let mut entries = bu_mount::read_fstab_with(path.as_os_str(), ignored)?;
    entries.retain(|entry| entry.kind == "swap");
    Ok(entries)
}

/// Whether a comma-separated option list has this option. The value of
/// `NAME=VALUE` is what the first such option gives, and a bare name has none.
pub fn option<'a>(list: &'a OsStr, name: &str) -> Option<Option<&'a [u8]>> {
    list.as_bytes().split(|&b| b == b',').find_map(|word| {
        let rest = word.strip_prefix(name.as_bytes())?;
        if rest.is_empty() { Some(None) } else { rest.strip_prefix(b"=").map(Some) }
    })
}

/// The device tags, with the directories of links under /dev/disk.
const TAGS: [(&str, &str); 5] = [
    ("LABEL", "by-label"),
    ("UUID", "by-uuid"),
    ("PARTLABEL", "by-partlabel"),
    ("PARTUUID", "by-partuuid"),
    ("ID", "by-id"),
];

/// An area by tag: its name in `TAGS`, and the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tag<'a> {
    pub name: &'static str,
    pub value: &'a OsStr,
}

impl<'a> Tag<'a> {
    /// `NAME=VALUE`, where the value may be quoted. Anything else is a path,
    /// and so is a tag without a value.
    pub fn parse(spec: &'a OsStr) -> Option<Self> {
        let (name, value) = TAGS.iter().find_map(|(name, _)| {
            let rest = spec.as_bytes().strip_prefix(name.as_bytes())?;
            Some((*name, rest.strip_prefix(b"=")?))
        })?;
        let quoted = |quote: &[u8]| value.strip_prefix(quote)?.strip_suffix(quote);
        let value = quoted(b"\"").or_else(|| quoted(b"'")).unwrap_or(value);
        (!value.is_empty()).then_some(Self { name, value: OsStr::from_bytes(value) })
    }

    /// The device this tag names: the one a link under /dev/disk leads to, or
    /// for a label or UUID the first partition that holds it.
    pub fn device(&self, root: &Path) -> Option<PathBuf> {
        let value = self.value.as_bytes();
        if value.is_empty() {
            return None;
        }
        let (_, links) = TAGS.iter().find(|(name, _)| *name == self.name)?;
        // A value is one name in the directory, never a path out of it.
        if !value.contains(&b'/') && !matches!(value, b"." | b"..") {
            if let Ok(device) = fs::canonicalize(root.join("dev/disk").join(links).join(self.value)) {
                return Some(device);
            }
        }
        let mut tag = OsString::from(self.name);
        tag.push("=");
        tag.push(self.value);
        bu_probe::devices::resolve(root, &tag).ok().flatten()
    }

    /// Whether an area with this UUID and label is the one.
    pub fn names(&self, uuid: &[u8; 16], label: &[u8]) -> bool {
        match self.name {
            "LABEL" => !label.is_empty() && label == self.value.as_bytes(),
            "UUID" => bu_uuid::Uuid::parse(self.value.as_bytes()).is_some_and(|value| value.0 == *uuid),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_areas_have_their_names_decoded() {
        let text = b"Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n\
            /tmp/used\\040name                       partition\t2097148\t\t0\t\t5\n\
            /tmp/old\\040(deleted)                   file\t\t100\t\t99\t\t-2\nshort line\n";
        let area = |name: &str, kind: &str, size, used, priority| Active { name: name.into(), kind: kind.into(), size, used, priority };
        assert_eq!(
            parse(text),
            [area("/tmp/used name", "partition", 2097148, 0, 5), area("/tmp/old (deleted)", "file", 100, 99, -2)]
        );
        assert!(parse(b"").is_empty());
    }

    #[test]
    fn options_are_whole_words_and_the_first_wins() {
        let list = OsStr::new("noauto,pri=5,discard,pri=3,nofails");
        assert_eq!(option(list, "pri"), Some(Some(&b"5"[..])));
        assert_eq!(option(list, "discard"), Some(None));
        assert_eq!(option(list, "auto"), None);
        assert_eq!(option(list, "nofail"), None);
    }

    #[test]
    fn tags_need_a_known_name_and_a_value() {
        let tag = |spec: &'static str| Tag::parse(OsStr::new(spec)).map(|tag| (tag.name, tag.value.to_str().unwrap()));
        assert_eq!(tag("LABEL=two words"), Some(("LABEL", "two words")));
        assert_eq!(tag("PARTUUID=\"a-1\""), Some(("PARTUUID", "a-1")));
        assert_eq!(tag("LABEL="), None);
        assert_eq!(tag("/tmp/LABEL=x"), None);
        assert_eq!(tag("label=x"), None);
    }
}
