//! Searching the index: apropos(1), whatis(1), and man(1)'s -k and -f.
use crate::{
    command::{self, Command, Values},
    config::{self, Combined, Config},
    index::{self, Entry, Index, Kind},
    name,
};
use bu_regex::{Error, Regex};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, IsTerminal, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// man(1): the status when nothing matched.
pub const NOTHING: u8 = 16;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Search summaries as well as names.
    pub summaries: bool,
    pub exact: bool,
    pub regex: bool,
    pub wildcard: bool,
    /// An entry must match every keyword.
    pub all: bool,
    /// Do not shorten lines to the width.
    pub long: bool,
    pub sections: Vec<String>,
}

/// Sections separated by commas or colons.
pub fn sections(list: &OsStr) -> Vec<String> {
    list.to_string_lossy()
        .split([',', ':'])
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Each entry with its key, in key order. A name with one entry is keyed by
/// its lower-case form, and one of several by its own name and extension.
pub fn keyed(index: &Index) -> Vec<(String, &Entry)> {
    let mut names: BTreeMap<String, Vec<&Entry>> = BTreeMap::new();
    for entry in &index.entries {
        names
            .entry(entry.name.to_lowercase())
            .or_default()
            .push(entry);
    }
    let mut out = Vec::new();
    for (name, entries) in names {
        if let [entry] = entries[..] {
            out.push((name, entry));
        } else {
            out.extend(
                entries
                    .into_iter()
                    .map(|e| (format!("{}~{}", e.name, e.extension), e)),
            );
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The image builder's index: a name, a section, and a summary on each line.
fn from_lines(text: &str) -> io::Result<Index> {
    let mut index = Index::default();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, section, summary] = fields[..] else {
            return Err(io::Error::other("invalid whatis index"));
        };
        index.entries.push(Entry {
            name: name.to_owned(),
            extension: section.to_owned(),
            section: section.to_owned(),
            modified: (0, 0),
            kind: Kind::Page,
            pointer: String::new(),
            filters: String::new(),
            compression: String::new(),
            summary: summary.to_owned(),
        });
    }
    Ok(index)
}

/// The index of a hierarchy: mandb's, or the one an image was built with. A
/// hierarchy without a readable index has no entries.
pub fn load(config: &Config, pages: &Path) -> io::Result<Index> {
    let cache = config.cache(pages);
    for directory in [cache.as_path(), pages] {
        if let Ok(index) = Index::read(&directory.join(index::FILE)) {
            return Ok(index);
        }
    }
    match fs::read(pages.join("whatis")) {
        Ok(text) => from_lines(&name::decode(&text)),
        Err(_) => Ok(Index::default()),
    }
}

/// The message regcomp(3) has for a bad expression.
fn reason(pattern: &[u8], error: Error) -> &'static str {
    match error {
        Error::Parenthesis => "Unmatched ( or \\(",
        Error::Bracket if pattern.ends_with(b"[") => "Invalid regular expression",
        Error::Bracket => "Unmatched [, [^, [:, [., or [=",
        Error::Escape => "Trailing backslash",
        Error::Repetition => "Invalid preceding regular expression",
        Error::Brace => "Unmatched \\{",
        Error::Bounds if !pattern.contains(&b'}') => "Unmatched \\{",
        Error::Bounds => "Invalid content of \\{\\}",
        Error::Class => "Invalid character class name",
        Error::Range => "Invalid range end",
        Error::Reference => "Invalid back reference",
        Error::Collation => "Invalid collation character",
        Error::Limit => "Regular expression too big",
        Error::Pattern | Error::Offset => "Invalid regular expression",
    }
}

/// Whether a repetition has nothing before it to repeat, which regcomp(3)
/// refuses in an extended expression.
fn dangling(pattern: &[u8]) -> bool {
    let mut empty = true;
    let mut bytes = pattern.iter();
    while let Some(b) = bytes.next() {
        match b {
            b'*' | b'+' | b'?' if empty => return true,
            b'(' | b'|' => empty = true,
            b'\\' => {
                bytes.next();
                empty = false;
            }
            // A bracket expression may hold any of these.
            b'[' => return false,
            _ => empty = false,
        }
    }
    false
}

struct Keyword<'a> {
    text: &'a OsStr,
    lower: String,
    regex: Option<Regex>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Keyword<'_> {
    fn matches(&self, entry: &Entry, options: &Options) -> bool {
        let name = entry.name.to_lowercase();
        let found = |text: &str| {
            self.regex
                .as_ref()
                .is_some_and(|r| r.is_match_bytes(&name::encode(text)).unwrap_or(false))
        };
        if !options.summaries {
            return found(&entry.name)
                || (options.wildcard && glob(&self.lower, &name))
                || (!options.wildcard && !options.regex && name == self.lower);
        }
        let summary = entry.summary.to_lowercase();
        found(&entry.name)
            || found(&entry.summary)
            || (options.wildcard
                && (glob(&self.lower, &name)
                    || if options.exact {
                        glob(&self.lower, &summary)
                    } else {
                        summary
                            .split(|c| !is_word(c))
                            .any(|word| !word.is_empty() && glob(&self.lower, word))
                    }))
            || (options.exact
                && !options.wildcard
                && (name == self.lower || has_phrase(&summary, &self.lower)))
    }
}

/// Whether `phrase` stands in `text` between word boundaries.
fn has_phrase(text: &str, phrase: &str) -> bool {
    !phrase.is_empty()
        && text.match_indices(phrase).any(|(i, _)| {
            !text[..i].ends_with(is_word) && !text[i + phrase.len()..].starts_with(is_word)
        })
}

/// Match a whole string against a glob(7) pattern.
pub fn glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // Where to resume when a later part fails: after the last star, with one
    // more character given to it.
    let mut star = None;
    loop {
        if pattern.get(p) == Some(&'*') {
            star = Some((p + 1, t));
            p += 1;
            continue;
        }
        let step = match (pattern.get(p), text.get(t)) {
            (None, None) => return true,
            (Some(_), Some(&c)) => one(&pattern[p..], c),
            _ => None,
        };
        if let Some(width) = step {
            p += width;
            t += 1;
        } else {
            let Some((next, from)) = star.filter(|&(_, from)| from < text.len()) else {
                return false;
            };
            star = Some((next, from + 1));
            (p, t) = (next, from + 1);
        }
    }
}

/// The length of the pattern element at the start of `p`, if it accepts `c`.
fn one(p: &[char], c: char) -> Option<usize> {
    match p[0] {
        '?' => Some(1),
        '\\' if p.len() > 1 => (p[1] == c).then_some(2),
        '[' => {
            let negated = matches!(p.get(1), Some('!' | '^'));
            let start = 1 + usize::from(negated);
            let Some(end) = (start + 1..p.len()).find(|&i| p[i] == ']') else {
                return (c == '[').then_some(1);
            };
            let mut found = false;
            let mut i = start;
            while i < end {
                if i + 2 < end && p[i + 1] == '-' {
                    found |= (p[i]..=p[i + 2]).contains(&c);
                    i += 3;
                } else {
                    found |= p[i] == c;
                    i += 1;
                }
            }
            (found != negated).then_some(end + 1)
        }
        other => (other == c).then_some(1),
    }
}

fn in_section(entry: &Entry, section: &str) -> bool {
    entry.extension == section
        || entry.section == section
        || (section.len() == 1 && entry.extension.starts_with(section))
}

/// MANWIDTH, then COLUMNS, then the terminal's width, then 80 columns.
pub fn width() -> usize {
    ["MANWIDTH", "COLUMNS"]
        .iter()
        .find_map(|name| {
            env::var(name)
                .ok()?
                .parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
        })
        .or_else(|| {
            let out = io::stdout();
            out.is_terminal()
                .then(|| bu_sys::terminal_columns(out.as_fd()))
                .flatten()
                .map(usize::from)
                .filter(|&n| n > 0)
        })
        .unwrap_or(80)
}

/// At most `width` columns of `text`, the last three of them dots when it
/// does not fit.
fn shorten(text: &str, width: usize) -> String {
    if bu_roff::columns(&name::encode(text)) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += bu_locale::wcwidth(c).max(0) as usize;
        if used > width.saturating_sub(3) {
            break;
        }
        out.push(c);
    }
    out + "..."
}

/// `name (section)`, padded to a column of its own, and the summary.
pub fn line(entry: &Entry, width: usize, long: bool) -> String {
    let name = if long {
        entry.name.clone()
    } else {
        shorten(&entry.name, width / 2)
    };
    let mut label = format!("{name} ({})", entry.extension);
    // bcapture: the dash stands in column 22, or after a longer name.
    let columns = bu_roff::columns(&name::encode(&label));
    let start = (columns + 1).max(21);
    label.extend(std::iter::repeat_n(' ', start - columns));
    let rest = width.saturating_sub(start + 2);
    if long || rest == 0 {
        format!("{label}- {}", entry.summary)
    } else {
        format!("{label}- {}", shorten(&entry.summary, rest))
    }
}

/// Print each match once, however many keywords or hierarchies have it, and
/// name the keywords without any. The status is `NOTHING` when all lack one.
pub fn run(
    command: &str,
    config: &Config,
    paths: &[PathBuf],
    words: &[&OsStr],
    options: &Options,
) -> io::Result<u8> {
    let compile = options.regex || (options.summaries && !options.exact && !options.wildcard);
    let mut keywords = Vec::new();
    for &text in words {
        let regex = if compile {
            let options = bu_regex::Options {
                icase: true,
                sed: true,
                ..Default::default()
            };
            let regex = if dangling(text.as_bytes()) {
                Err(Error::Repetition)
            } else {
                Regex::new_bytes(text.as_bytes(), options)
            };
            match regex {
                Ok(regex) => Some(regex),
                Err(e) => {
                    let reason = reason(text.as_bytes(), e);
                    command::report(
                        command,
                        &command::message(&[
                            b"fatal: regex `",
                            text.as_bytes(),
                            b"': ",
                            reason.as_bytes(),
                        ]),
                    );
                    return Ok(bu_diag::TROUBLE);
                }
            }
        } else {
            None
        };
        keywords.push(Keyword {
            text,
            lower: name::decode(text.as_bytes()).to_lowercase(),
            regex,
        });
    }
    let width = width();
    let mut found = vec![false; keywords.len()];
    let mut seen = HashSet::new();
    let indexes = paths
        .iter()
        .map(|path| load(config, path))
        .collect::<io::Result<Vec<_>>>()?;
    let mut out = String::new();
    let mut print = |files: &HashMap<(&str, &str), &Entry>,
                     entry: &Entry,
                     label: Option<String>| {
        // A name from a NAME section stands for the page it was in.
        let entry = files
            .get(&(entry.pointer.as_str(), entry.extension.as_str()))
            .filter(|_| !entry.kind.is_file())
            .copied()
            .unwrap_or(entry);
        if seen.insert((entry.name.clone(), entry.extension.clone())) {
            let mut entry = entry.clone();
            if let Some(label) = label.filter(|l| l.to_lowercase() == entry.name.to_lowercase()) {
                entry.name = label;
            }
            out += &line(&entry, width, options.long);
            out.push('\n');
        }
    };
    let views: Vec<_> = indexes
        .iter()
        .map(|index| {
            let files = index
                .entries
                .iter()
                .filter(|e| e.kind.is_file())
                .map(|e| ((e.name.as_str(), e.extension.as_str()), e))
                .collect::<HashMap<_, _>>();
            (keyed(index), files)
        })
        .collect();
    let wanted = |entry: &Entry| {
        options.sections.is_empty() || options.sections.iter().any(|s| in_section(entry, s))
    };
    if options.summaries {
        for (entries, files) in &views {
            for (_, entry) in entries.iter().filter(|(_, e)| wanted(e)) {
                let hits: Vec<bool> = keywords.iter().map(|k| k.matches(entry, options)).collect();
                for (found, hit) in found.iter_mut().zip(&hits) {
                    *found |= hit;
                }
                if hits.contains(&true) && !(options.all && hits.contains(&false)) {
                    print(files, entry, None);
                }
            }
        }
    } else {
        // One hierarchy at a time, one keyword at a time in it, and then one
        // section at a time when listed.
        let every = [String::new()];
        let sections = if options.sections.is_empty() {
            &every[..]
        } else {
            &options.sections
        };
        for (entries, files) in &views {
            for (keyword, found) in keywords.iter().zip(&mut found) {
                for section in sections {
                    for (key, entry) in entries {
                        if (section.is_empty() || in_section(entry, section))
                            && keyword.matches(entry, options)
                        {
                            *found = true;
                            // A lower-case name with one entry is shown as it was
                            // asked for.
                            let label = (*key == keyword.lower && *key == entry.name)
                                .then(|| name::decode(keyword.text.as_bytes()));
                            print(files, entry, label);
                        }
                    }
                }
            }
        }
    }
    let result = io::stdout().write_all(&name::encode(&out));
    for (keyword, _) in keywords.iter().zip(&found).filter(|(_, &hit)| !hit) {
        io::stderr().write_all(&command::message(&[
            keyword.text.as_bytes(),
            b": nothing appropriate.\n",
        ]))?;
    }
    result?;
    Ok(if found.contains(&true) { 0 } else { NOTHING })
}

/// Where these commands look: -M, else MANPATH and the configured path with
/// the locale's translations first, in the systems of -m.
pub fn paths(config: &Config, parsed: &bu_opt::Parsed<'_>) -> (Vec<PathBuf>, Option<Combined>) {
    if let Some(list) = parsed.last("manpath") {
        return (config::split(list), None);
    }
    let (paths, how) = {
        let (paths, how) = config::search_path(
            config,
            env::var_os("MANPATH").as_deref(),
            env::var_os("PATH").as_deref(),
        );
        let locales = parsed
            .last("locale")
            .map_or_else(config::locales, |l| vec![l.to_string_lossy().into_owned()]);
        (config::localized(paths, &locales), how)
    };
    match parsed.last("systems") {
        Some(systems) => (config::systems(&paths, systems), how),
        None => (paths, how),
    }
}

/// The whole of apropos and whatis, which differ in what they search.
pub fn main(command: &Command, summaries: bool, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics(command.name);
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match command.parse(&args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if parsed.operands.is_empty() {
        let _ = writeln!(io::stderr(), "{} what?", command.name);
        return ExitCode::FAILURE;
    }
    let config = match Config::read(command.name, parsed.last("config-file")) {
        Ok(config) => config,
        Err(status) => return status,
    };
    let (paths, how) = paths(&config, &parsed);
    if parsed.has("debug") {
        let _ = io::stderr().write_all(config.trace.as_bytes());
    }
    if let Some(how) = how.filter(|_| parsed.has("verbose") || parsed.has("debug")) {
        command::report(command.name, how.warning().as_bytes());
    }
    let options = Options {
        summaries,
        exact: parsed.has("exact"),
        regex: parsed.has("regex"),
        wildcard: parsed.has("wildcard"),
        all: parsed.has("and"),
        long: parsed.has("long"),
        sections: parsed
            .options
            .iter()
            .rev()
            .find(|o| matches!(o.name, "sections" | "section"))
            .and_then(|o| o.value)
            .map(sections)
            .unwrap_or_default(),
    };
    match run(command.name, &config, &paths, &parsed.operands, &options) {
        Ok(status) => status.into(),
        Err(e) => diag.error(bu_diag::file_error(&e), 1),
    }
}
