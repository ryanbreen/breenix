use bu_color::When;
use bu_human::{BlockSize, Display, Scale};
use bu_opt::{Arg, OptionValue, Spec};
use bu_quote::Style;
use std::{collections::HashMap, env};

pub const SPECS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("almost-all", Some('A'), Arg::Flag),
    Spec::new("author", None, Arg::Flag),
    Spec::new("escape", Some('b'), Arg::Flag),
    Spec::new("block-size", None, Arg::Required),
    Spec::new("ignore-backups", Some('B'), Arg::Flag),
    Spec::new("-c", Some('c'), Arg::Flag),
    Spec::new("-C", Some('C'), Arg::Flag),
    Spec::new("color", None, Arg::Optional),
    Spec::new("dired", Some('D'), Arg::Flag),
    Spec::new("hyperlink", None, Arg::Optional),
    Spec::new("directory", Some('d'), Arg::Flag),
    Spec::new("-F", Some('F'), Arg::Flag),
    Spec::new("classify", None, Arg::Optional),
    Spec::new("-f", Some('f'), Arg::Flag),
    Spec::new("file-type", None, Arg::Flag),
    Spec::new("format", None, Arg::Required),
    Spec::new("full-time", None, Arg::Flag),
    Spec::new("-g", Some('g'), Arg::Flag),
    Spec::new("group-directories-first", None, Arg::Flag),
    Spec::new("no-group", Some('G'), Arg::Flag),
    Spec::new("human-readable", Some('h'), Arg::Flag),
    Spec::new("si", None, Arg::Flag),
    Spec::new("dereference-command-line", Some('H'), Arg::Flag),
    Spec::new("dereference-command-line-symlink-to-dir", None, Arg::Flag),
    Spec::new("hide", None, Arg::Required),
    Spec::new("indicator-style", None, Arg::Required),
    Spec::new("inode", Some('i'), Arg::Flag),
    Spec::new("ignore", Some('I'), Arg::Required),
    Spec::new("kibibytes", Some('k'), Arg::Flag),
    Spec::new("-l", Some('l'), Arg::Flag),
    Spec::new("dereference", Some('L'), Arg::Flag),
    Spec::new("-m", Some('m'), Arg::Flag),
    Spec::new("numeric-uid-gid", Some('n'), Arg::Flag),
    Spec::new("literal", Some('N'), Arg::Flag),
    Spec::new("-o", Some('o'), Arg::Flag),
    Spec::new("-p", Some('p'), Arg::Flag),
    Spec::new("hide-control-chars", Some('q'), Arg::Flag),
    Spec::new("show-control-chars", None, Arg::Flag),
    Spec::new("quote-name", Some('Q'), Arg::Flag),
    Spec::new("quoting-style", None, Arg::Required),
    Spec::new("reverse", Some('r'), Arg::Flag),
    Spec::new("recursive", Some('R'), Arg::Flag),
    Spec::new("size", Some('s'), Arg::Flag),
    Spec::new("-S", Some('S'), Arg::Flag),
    Spec::new("sort", None, Arg::Required),
    Spec::new("time", None, Arg::Required),
    Spec::new("time-style", None, Arg::Required),
    Spec::new("-t", Some('t'), Arg::Flag),
    Spec::new("tabsize", Some('T'), Arg::Required),
    Spec::new("-u", Some('u'), Arg::Flag),
    Spec::new("-U", Some('U'), Arg::Flag),
    Spec::new("-v", Some('v'), Arg::Flag),
    Spec::new("width", Some('w'), Arg::Required),
    Spec::new("-x", Some('x'), Arg::Flag),
    Spec::new("-X", Some('X'), Arg::Flag),
    Spec::new("context", Some('Z'), Arg::Flag),
    Spec::new("zero", None, Arg::Flag),
    Spec::new("-1", Some('1'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub const HELP: &str = "Usage: NAME [OPTION]... [FILE]...
List files or the contents of directories. The default operand is .
  -a, -A        Include hidden entries, with or without . and ..
  -d, -R        Show directory names only, or recurse into directories
  -B, -I GLOB   Omit backup names or names matching GLOB
  -H, -L        Follow operand links or all links
  -1 -C -x -m   Choose lines, columns, rows or a comma list
  -l -n -g -o   Show details, numeric IDs, omit owner or omit group
  -s -i -h -k   Show blocks, inode numbers, binary units or KiB blocks
  --block-size=UNIT, --si   Select display units
  -t -S -v -X -U   Order by time, size, version, extension or disk order
  -r, --group-directories-first   Reverse order or put directories first
  -u -c --time-style=STYLE    Select access or change time and date format
  -F -p --color[=WHEN]   Mark types, directories or use LS_COLORS
  -b -N -Q -q   Escape, print literally, quote, or mask control characters
  -D, --hyperlink[=WHEN]   Emit editor offsets or terminal file links
  -w COLS -T COLS   Set line width or tab spacing
  --help, --version   Show usage or release information
";

#[derive(PartialEq, Copy, Clone)]
pub enum Format {
    One,
    Long,
    Columns,
    Across,
    Comma,
}
#[derive(PartialEq, Copy, Clone)]
pub enum Order {
    Name,
    Time,
    Size,
    Version,
    Extension,
    Width,
    None,
}
#[derive(PartialEq, Copy, Clone)]
pub enum Time {
    Modified,
    Access,
    Change,
    Birth,
}
#[derive(PartialEq, Copy, Clone)]
pub enum Indicator {
    None,
    Slash,
    Type,
    Classify,
}

pub struct Options {
    pub format: Format,
    pub sort: Order,
    pub time: Time,
    pub mark: Indicator,
    pub all: bool,
    pub almost: bool,
    pub directory: bool,
    pub recurse: bool,
    pub reverse: bool,
    pub group_dirs: bool,
    pub owner: bool,
    pub group: bool,
    pub numeric: bool,
    pub author: bool,
    pub context: bool,
    pub blocks: BlockSize,
    pub size: BlockSize,
    pub show_blocks: bool,
    pub inode: bool,
    pub quote: Style,
    pub mask: bool,
    pub color: bool,
    pub dired: bool,
    pub hyperlink: bool,
    pub zero: bool,
    pub width: usize,
    pub tab: usize,
    pub style: Option<std::ffi::OsString>,
    pub follow: Option<bu_walk::Follow>,
    ignore: Vec<std::ffi::OsString>,
    hide: Vec<std::ffi::OsString>,
}
fn initial_width(terminal: Option<u16>, columns: Option<&str>) -> usize {
    terminal
        .filter(|&w| w != 0)
        .map(usize::from)
        .or_else(|| columns.and_then(|w| w.parse().ok()))
        .unwrap_or(80)
}

#[test]
fn terminal_width_precedes_environment() {
    assert_eq!(initial_width(Some(40), Some("120")), 40);
    assert_eq!(initial_width(Some(0), Some("120")), 120);
    assert_eq!(initial_width(None, None), 80);
}

impl Options {
    pub fn visible(&self, name: &std::ffi::OsStr) -> bool {
        (self.all
            || self.almost
            || (!name.as_encoded_bytes().starts_with(b".")
                && !self.hide.iter().any(|p| bu_walk::matches(p, name))))
            && !self.ignore.iter().any(|p| bu_walk::matches(p, name))
    }
    pub fn parse(name: &str, opts: &[OptionValue<'_>]) -> Result<Self, String> {
        use std::os::fd::AsFd;
        let tty = bu_sys::isatty_fd(1);
        let vars: HashMap<_, _> = env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let get = |key: &str| vars.get(key).map(String::as_str);
        let mut o = Self {
            format: match name {
                "vdir" => Format::Long,
                "dir" => Format::Columns,
                _ if tty => Format::Columns,
                _ => Format::One,
            },
            sort: Order::Name,
            time: Time::Modified,
            mark: Indicator::None,
            all: false,
            almost: false,
            directory: false,
            recurse: false,
            reverse: false,
            group_dirs: false,
            owner: true,
            group: true,
            numeric: false,
            author: false,
            context: false,
            blocks: Display::LsBlocks.resolve(get),
            size: Display::FileSize.resolve(get),
            show_blocks: false,
            inode: false,
            quote: Style::for_ls(
                get("QUOTING_STYLE"),
                (name != "ls").then_some("escape"),
                tty,
            )
            .unwrap_or(Style::Literal),
            mask: tty && name == "ls",
            color: false,
            dired: false,
            hyperlink: false,
            zero: false,
            width: initial_width(
                bu_sys::terminal_columns(std::io::stdout().as_fd()),
                get("COLUMNS"),
            ),
            tab: 8,
            style: env::var_os("TIME_STYLE"),
            follow: None,
            ignore: vec![],
            hide: vec![],
        };
        let mut explicit = false;
        for opt in opts {
            let raw = opt.value.unwrap_or_default();
            if opt.name == "time-style" && raw.as_encoded_bytes().starts_with(b"+") {
                o.style = Some(raw.to_owned());
                continue;
            }
            let word = raw.to_str().ok_or_else(|| {
                format!(
                    "invalid argument {} for '--{}'",
                    bu_quote::diagnostic(raw),
                    opt.name
                )
            });
            let word = if matches!(opt.name, "hide" | "ignore") {
                ""
            } else {
                word?
            };
            let choices: &[&str] = match opt.name {
                "sort" => &[
                    "size",
                    "time",
                    "version",
                    "none",
                    "extension",
                    "width",
                    "name",
                ],
                "time" => &[
                    "atime",
                    "access",
                    "use",
                    "ctime",
                    "status",
                    "birth",
                    "creation",
                    "mtime",
                    "modification",
                ],
                "format" => &[
                    "across",
                    "horizontal",
                    "commas",
                    "long",
                    "verbose",
                    "single-column",
                    "vertical",
                ],
                "color" | "hyperlink" | "classify" => &[
                    "always", "auto", "never", "yes", "no", "force", "none", "tty", "if-tty",
                ],
                "indicator-style" => &["none", "slash", "file-type", "classify"],
                "quoting-style" => &[
                    "literal",
                    "shell",
                    "shell-always",
                    "shell-escape",
                    "c",
                    "escape",
                    "locale",
                ],
                "time-style" => &["full-iso", "long-iso", "iso", "locale"],
                _ => &[],
            };
            let mut matches = choices.iter().copied().filter(|v| v.starts_with(word));
            let v = match (matches.next(), matches.next()) {
                (Some(one), None) => one,
                _ => word,
            };
            let invalid = || {
                let mut message = format!(
                    "invalid argument {} for ‘--{}’",
                    Style::Locale.quote(v),
                    opt.name
                );
                if !choices.is_empty() {
                    message.push_str("\nValid arguments are:");
                    for choice in choices {
                        message.push_str(&format!("\n  - ‘{choice}’"));
                    }
                }
                message
            };
            let when = || match v {
                "" if opt.value.is_none() => Ok(true),
                "yes" | "force" => Ok(true),
                "no" | "none" => Ok(false),
                "tty" | "if-tty" => Ok(tty),
                _ => When::parse(v).map(|w| w.enabled(tty)).ok_or_else(invalid),
            };
            let sort = match opt.name {
                "-S" => Some(Order::Size),
                "-t" => Some(Order::Time),
                "-v" => Some(Order::Version),
                "-U" | "-f" => Some(Order::None),
                "-X" => Some(Order::Extension),
                "sort" => Some(match v {
                    "size" => Order::Size,
                    "time" => Order::Time,
                    "version" => Order::Version,
                    "none" => Order::None,
                    "extension" => Order::Extension,
                    "width" => Order::Width,
                    "name" => Order::Name,
                    _ => return Err(invalid()),
                }),
                _ => None,
            };
            if let Some(order) = sort {
                o.sort = order;
                explicit = true;
                if opt.name != "-f" {
                    continue;
                }
            }
            match opt.name {
                "all" | "-f" => o.all = true,
                "almost-all" => {
                    o.almost = true;
                    o.all = false
                }
                "ignore" => o.ignore.push(opt.value.unwrap_or_default().to_owned()),
                "hide" => o.hide.push(opt.value.unwrap_or_default().to_owned()),
                "ignore-backups" => o.ignore.push("*~".into()),
                "reverse" => o.reverse = true,
                "directory" => o.directory = true,
                "recursive" => o.recurse = true,
                "group-directories-first" => o.group_dirs = true,
                "author" => o.author = true,
                "no-group" => o.group = false,
                "context" => o.context = true,
                "-g" | "-o" | "-l" | "full-time" | "numeric-uid-gid" => {
                    o.format = Format::Long;
                    match opt.name {
                        "-g" => o.owner = false,
                        "-o" => o.group = false,
                        "numeric-uid-gid" => o.numeric = true,
                        "full-time" => o.style = Some("full-iso".into()),
                        _ => {}
                    }
                }
                "-C" => o.format = Format::Columns,
                "-m" => o.format = Format::Comma,
                "-x" => o.format = Format::Across,
                "-1" => {
                    if o.format != Format::Long {
                        o.format = Format::One
                    }
                }
                "format" => {
                    o.format = match v {
                        "across" | "horizontal" => Format::Across,
                        "commas" => Format::Comma,
                        "long" | "verbose" => Format::Long,
                        "single-column" => Format::One,
                        "vertical" => Format::Columns,
                        _ => return Err(invalid()),
                    }
                }
                "time-style" => o.style = Some(v.into()),
                "-u" => o.time = Time::Access,
                "-c" => o.time = Time::Change,
                "time" => {
                    o.time = match v {
                        "atime" | "access" | "use" => Time::Access,
                        "ctime" | "status" => Time::Change,
                        "birth" | "creation" => Time::Birth,
                        "mtime" | "modification" => Time::Modified,
                        _ => return Err(invalid()),
                    }
                }
                "size" => o.show_blocks = true,
                "inode" => o.inode = true,
                "kibibytes" => o.blocks = bu_human::parse("1024").unwrap(),
                "human-readable" | "si" | "block-size" => {
                    o.size = match opt.name {
                        "si" => BlockSize::Human(Scale::Si),
                        "human-readable" => BlockSize::Human(Scale::Iec),
                        _ => bu_human::parse(v).ok_or_else(invalid)?,
                    };
                    o.blocks = o.size.clone()
                }
                "escape" => o.quote = Style::Escape,
                "literal" => o.quote = Style::Literal,
                "quote-name" => o.quote = Style::C,
                "quoting-style" => o.quote = Style::parse(v).ok_or_else(invalid)?,
                "hide-control-chars" => o.mask = true,
                "show-control-chars" => o.mask = false,
                "dired" => {
                    o.dired = true;
                    o.format = Format::Long;
                    o.hyperlink = false
                }
                "hyperlink" => {
                    o.hyperlink = when()?;
                    if o.hyperlink {
                        o.dired = false
                    }
                }
                "color" => o.color = when()?,
                "-F" | "classify" => {
                    o.mark = if when()? {
                        Indicator::Classify
                    } else {
                        Indicator::None
                    }
                }
                "-p" => o.mark = Indicator::Slash,
                "file-type" => o.mark = Indicator::Type,
                "indicator-style" => {
                    o.mark = match v {
                        "none" => Indicator::None,
                        "slash" => Indicator::Slash,
                        "file-type" => Indicator::Type,
                        "classify" => Indicator::Classify,
                        _ => return Err(invalid()),
                    }
                }
                "width" => {
                    o.width = if let Some(hex) = v.strip_prefix("0x") {
                        usize::from_str_radix(hex, 16)
                    } else {
                        v.parse()
                    }
                    .or_else(|e| {
                        if e.kind() == &std::num::IntErrorKind::PosOverflow {
                            Ok(usize::MAX)
                        } else {
                            Err(invalid())
                        }
                    })?
                }
                "tabsize" => o.tab = v.parse().map_err(|_| invalid())?,
                "zero" => {
                    o.zero = true;
                    o.quote = Style::Literal;
                    o.mask = false;
                    o.color = false;
                    if o.format != Format::Long {
                        o.format = Format::One
                    }
                }
                "dereference" => o.follow = Some(bu_walk::Follow::Logical),
                "dereference-command-line" => o.follow = Some(bu_walk::Follow::Arguments),
                "dereference-command-line-symlink-to-dir" => {
                    o.follow = Some(bu_walk::Follow::Physical)
                }
                _ => return Err(invalid()),
            }
        }
        if !explicit && o.format != Format::Long && o.time != Time::Modified {
            o.sort = Order::Time
        }
        o.dired &= o.format == Format::Long && !o.zero;
        if o.color {
            o.tab = 0
        }
        Ok(o)
    }
}
