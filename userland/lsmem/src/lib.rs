//! lsmem(1): list the ranges of memory blocks and their state, from sysfs's
//! `devices/system/memory` (the kernel's memory-hotplug guide, as Breenix PR
//! #4412 lays it out): `block_size_bytes` in bare hexadecimal, and one
//! `memoryN` directory per block with `state`, `removable`, `valid_zones`,
//! and a `nodeM` link to its NUMA node.
//!
//! The table's layout (widths, alignment, the summary's columns, and the
//! JSON, pairs, and raw forms) is util-linux 2.41.5's lsmem's, observed as a
//! black box on sysfs trees built for the purpose.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "lsmem";
const MEMORY: &str = "/sys/devices/system/memory";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Range,
    Size,
    State,
    Removable,
    Block,
    Node,
    Zones,
}

const COLUMNS: [(Column, &str, &str); 7] = [
    (Column::Range, "RANGE", "start and end address of the memory range"),
    (Column::Size, "SIZE", "size of the memory range"),
    (Column::State, "STATE", "online status of the memory range"),
    (Column::Removable, "REMOVABLE", "memory is removable"),
    (Column::Block, "BLOCK", "memory block number or blocks range"),
    (Column::Node, "NODE", "numa node of memory"),
    (Column::Zones, "ZONES", "valid zones for the memory range"),
];
const DEFAULT: [Column; 5] = [Column::Range, Column::Size, Column::State, Column::Removable, Column::Block];

fn header(column: Column) -> &'static str {
    COLUMNS.iter().find(|(c, ..)| *c == column).unwrap().1
}

/// One memory block, as sysfs describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub index: u64,
    pub state: Vec<u8>,
    pub removable: bool,
    pub node: Option<u64>,
    pub zones: Option<Vec<u8>>,
}

/// The blocks under `root`'s `devices/system/memory`, and its block size.
fn read_blocks(root: &Path) -> Result<(u64, Vec<Block>), String> {
    let memory = root.join(MEMORY.trim_start_matches('/'));
    let entries = fs::read_dir(&memory).map_err(|e| format!("cannot open {MEMORY}: {}", bu_diag::file_error(&e)))?;
    let size = match fs::read(memory.join("block_size_bytes")) {
        Ok(text) => hex(&text),
        Err(_) => return Err("This system does not support memory blocks".into()),
    };
    let mut blocks = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(index) = name.as_bytes().strip_prefix(b"memory").and_then(decimal) else {
            continue;
        };
        let dir = entry.path();
        let mut state = fs::read(dir.join("state")).unwrap_or_default();
        trim(&mut state);
        let removable = fs::read(dir.join("removable")).ok().and_then(|mut t| {
            trim(&mut t);
            decimal(&t)
        });
        let node = fs::read_dir(&dir).ok().and_then(|links| {
            links.flatten().find_map(|link| link.file_name().as_bytes().strip_prefix(b"node").and_then(decimal))
        });
        let zones = fs::read(dir.join("valid_zones")).ok().map(|text| {
            text.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).map(zone_name).collect::<Vec<_>>().join(&b'/')
        });
        blocks.push(Block { index, state, removable: removable.unwrap_or(0) != 0, node, zones });
    }
    if blocks.is_empty() {
        return Err(format!("Failed to read {}: no memory blocks", memory.display()));
    }
    blocks.sort_by_key(|b| b.index);
    Ok((size, blocks))
}

fn trim(text: &mut Vec<u8>) {
    while text.last().is_some_and(u8::is_ascii_whitespace) {
        text.pop();
    }
}

fn decimal(text: &[u8]) -> Option<u64> {
    (!text.is_empty() && text.iter().all(u8::is_ascii_digit)).then(|| std::str::from_utf8(text).ok()?.parse().ok())?
}

/// strtoull(3) in base 16: the leading hexadecimal digits, 0 for none.
fn hex(text: &[u8]) -> u64 {
    let text = text.trim_ascii_start();
    let text = text.strip_prefix(b"0x").or_else(|| text.strip_prefix(b"0X")).unwrap_or(text);
    text.iter().map_while(|b| (*b as char).to_digit(16)).fold(0u64, |v, d| v.wrapping_mul(16).wrapping_add(d.into()))
}

/// A size in the largest power-of-1024 unit it reaches, with one decimal when
/// the fraction rounds to one: the thousandths, truncated, rounded to tenths.
pub fn human(bytes: u64) -> String {
    const UNITS: &[u8] = b"BKMGTPE";
    let mut exponent = 0;
    while exponent + 1 < UNITS.len() && bytes >> (10 * (exponent + 1)) > 0 {
        exponent += 1;
    }
    let unit = UNITS[exponent] as char;
    if exponent == 0 {
        return format!("{bytes}{unit}");
    }
    let shift = 10 * exponent as u32;
    let mut whole = bytes >> shift;
    let fraction = bytes & ((1u64 << shift) - 1);
    let thousandths = ((u128::from(fraction) * 1000) >> shift) as u64;
    let mut tenths = (thousandths + 50) / 100;
    if tenths == 10 {
        whole += 1;
        tenths = 0;
    }
    if tenths == 0 {
        format!("{whole}{unit}")
    } else {
        format!("{whole}.{tenths}{unit}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Table,
    Json,
    Pairs,
    Raw,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Summary {
    Default,
    Never,
    Always,
    Only,
}

struct Options {
    all: bool,
    bytes: bool,
    format: Format,
    headings: bool,
    columns: Vec<Column>,
    split: Option<Vec<Column>>,
    root: PathBuf,
    summary: Summary,
}

/// A range of blocks: the first block's attributes and the count.
struct Range<'a> {
    first: &'a Block,
    last: u64,
    count: u64,
}

fn state_text(state: &[u8]) -> &[u8] {
    match state {
        b"online" => b"online",
        b"offline" => b"offline",
        b"going-offline" => b"on->off",
        _ => b"?",
    }
}

fn ranges<'a>(blocks: &'a [Block], o: &Options) -> Vec<Range<'a>> {
    let split = o.split.clone().unwrap_or_else(|| o.columns.clone());
    let same = |a: &Block, b: &Block| {
        split.iter().all(|column| match column {
            Column::State => a.state == b.state,
            Column::Removable => a.removable == b.removable,
            Column::Node => a.node == b.node,
            Column::Zones => a.zones == b.zones,
            _ => true,
        })
    };
    let mut out: Vec<Range<'a>> = Vec::new();
    for block in blocks {
        if let Some(range) = out.last_mut() {
            if !o.all && block.index == range.last + 1 && same(range.first, block) {
                range.last = block.index;
                range.count += 1;
                continue;
            }
        }
        out.push(Range { first: block, last: block.index, count: 1 });
    }
    out
}

/// A cell's text, or None for an empty one.
fn cell(range: &Range<'_>, column: Column, block_size: u64, bytes: bool) -> Option<String> {
    let first = range.first;
    match column {
        Column::Range => {
            let start = first.index.wrapping_mul(block_size);
            let end = start.wrapping_add(range.count.wrapping_mul(block_size)).wrapping_sub(1);
            Some(format!("0x{start:016x}-0x{end:016x}"))
        }
        Column::Size => {
            let size = range.count.wrapping_mul(block_size);
            Some(if bytes { size.to_string() } else { human(size) })
        }
        Column::State => Some(String::from_utf8_lossy(state_text(&first.state)).into_owned()),
        Column::Removable => (first.state == b"online").then(|| if first.removable { "yes" } else { "no" }.to_owned()),
        Column::Block => Some(if range.count == 1 {
            first.index.to_string()
        } else {
            format!("{}-{}", first.index, range.last)
        }),
        Column::Node => first.node.map(|n| n.to_string()),
        Column::Zones => first.zones.as_ref().map(|z| String::from_utf8_lossy(z).into_owned()),
    }
}

/// libsmartcols's escape for raw and pairs output: a byte that is not
/// printable becomes `\xHH`, and so do the separators of each form.
fn escape(text: &str, raw: bool) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let special = if raw { matches!(byte, b' ' | b'\\' | b'"') } else { matches!(byte, b'\\' | b'"') };
        if special || !(0x20..0x7f).contains(&byte) {
            out += &format!("\\x{byte:02x}");
        } else {
            out.push(byte as char);
        }
    }
    out
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out += "\\\"",
            '\\' => out += "\\\\",
            c if (c as u32) < 0x20 => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

fn render(out: &mut dyn Write, o: &Options, block_size: u64, blocks: &[Block]) -> io::Result<()> {
    let ranges = ranges(blocks, o);
    let rows: Vec<Vec<Option<String>>> = ranges
        .iter()
        .map(|r| o.columns.iter().map(|&c| cell(r, c, block_size, o.bytes)).collect())
        .collect();
    match o.format {
        Format::Json => {
            out.write_all(b"{\n   \"memory\": [\n")?;
            for (i, row) in rows.iter().enumerate() {
                out.write_all(if i == 0 { b"      {\n" } else { b"},{\n" })?;
                for (j, (&column, value)) in o.columns.iter().zip(row).enumerate() {
                    let value = match (column, value) {
                        (Column::Removable, value) => (value.as_deref() == Some("yes")).to_string(),
                        (_, None) => "null".into(),
                        (Column::Node, Some(v)) => v.clone(),
                        (Column::Size, Some(v)) if o.bytes => v.clone(),
                        (_, Some(v)) => json_string(v),
                    };
                    let comma = if j + 1 < row.len() { "," } else { "" };
                    writeln!(out, "         \"{}\": {value}{comma}", header(column).to_ascii_lowercase())?;
                }
                out.write_all(b"      ")?;
            }
            out.write_all(b"}\n   ]\n}\n")?;
        }
        Format::Pairs => {
            for row in &rows {
                let line: Vec<String> = o
                    .columns
                    .iter()
                    .zip(row)
                    .map(|(&c, v)| format!("{}=\"{}\"", header(c), escape(v.as_deref().unwrap_or(""), false)))
                    .collect();
                writeln!(out, "{}", line.join(" "))?;
            }
        }
        Format::Raw => {
            if o.headings {
                let names: Vec<&str> = o.columns.iter().map(|&c| header(c)).collect();
                writeln!(out, "{}", names.join(" "))?;
            }
            for row in &rows {
                let line: Vec<String> = row.iter().map(|v| escape(v.as_deref().unwrap_or(""), true)).collect();
                writeln!(out, "{}", line.join(" "))?;
            }
        }
        Format::Table => {
            let widths: Vec<usize> = o
                .columns
                .iter()
                .enumerate()
                .map(|(j, &column)| {
                    let data = rows.iter().map(|r| r[j].as_deref().map_or(0, str::len)).max().unwrap_or(0);
                    let head = if o.headings { header(column).len() } else { 0 };
                    // SIZE is at least 5 wide, unless its heading alone is
                    // wider than every cell.
                    if column == Column::Size && head <= data.max(1) {
                        data.max(5)
                    } else {
                        data.max(head)
                    }
                })
                .collect();
            let mut line = |cells: Vec<Option<&str>>| -> io::Result<()> {
                let mut text = String::new();
                let last = cells.len() - 1;
                for (j, value) in cells.into_iter().enumerate() {
                    if j > 0 {
                        text.push(' ');
                    }
                    let value = value.unwrap_or("");
                    if o.columns[j] == Column::Range {
                        if j == last {
                            text += value;
                        } else {
                            text += &format!("{value:<width$}", width = widths[j]);
                        }
                    } else if !(j == last && value.is_empty()) {
                        text += &format!("{value:>width$}", width = widths[j]);
                    }
                }
                writeln!(out, "{text}")
            };
            if o.headings {
                line(o.columns.iter().map(|&c| Some(header(c))).collect())?;
            }
            for row in &rows {
                line(row.iter().map(|v| v.as_deref()).collect())?;
            }
        }
    }
    Ok(())
}

fn summary(out: &mut dyn Write, o: &Options, block_size: u64, blocks: &[Block]) -> io::Result<()> {
    let (mut online, mut offline) = (0u64, 0u64);
    for block in blocks {
        if block.state == b"online" {
            online = online.wrapping_add(block_size);
        } else {
            offline = offline.wrapping_add(block_size);
        }
    }
    let width = if o.bytes { 25 } else { 15 };
    for (label, value) in [
        ("Memory block size:", block_size),
        ("Total online memory:", online),
        ("Total offline memory:", offline),
    ] {
        let value = if o.bytes { value.to_string() } else { human(value) };
        writeln!(out, "{label:<23}{value:>width$}")?;
    }
    Ok(())
}

fn help(out: &mut dyn Write) -> io::Result<()> {
    out.write_all(
        b"
Usage:
 lsmem [options]

List the ranges of memory blocks and whether each is online.

Options:
 -J, --json           use JSON output format
 -P, --pairs          use key=\"value\" output format
 -a, --all            list each memory block on its own
 -b, --bytes          print sizes in bytes rather than in units of 1024
 -n, --noheadings     don't print headings
 -o, --output <list>  output columns (+list adds to the default)
     --output-all     output all columns
 -r, --raw            use raw output format
 -S, --split <list>   split ranges only by these columns, or none
 -s, --sysroot <dir>  use the specified directory as system root
     --summary[=when] print the summary: never, always, or only

 -h, --help           show this help and exit
 -V, --version        show the version and exit

Available output columns:
",
    )?;
    for (_, name, about) in COLUMNS {
        writeln!(out, " {name:>10}  {about}")?;
    }
    out.write_all(b"\nSee lsmem(1).\n")
}

fn column_list(text: &OsStr) -> Result<Vec<Column>, Option<String>> {
    let text = text.as_bytes();
    if text.is_empty() {
        return Err(None);
    }
    let mut columns = Vec::new();
    let mut start = 0;
    for word in text.split(|&b| b == b',') {
        match COLUMNS.iter().find(|(_, name, _)| name.as_bytes().eq_ignore_ascii_case(word)) {
            Some((column, ..)) => columns.push(*column),
            // The message names the rest of the list from the bad word on.
            None => return Err(Some(format!("unknown column: {}", String::from_utf8_lossy(&text[start..])))),
        }
        start += word.len() + 1;
    }
    Ok(columns)
}

/// A `valid_zones` word as lsmem names it: a known zone in its usual
/// spelling, whatever its case, and `Unknown` for anything else.
fn zone_name(word: &[u8]) -> &'static [u8] {
    const ZONES: [&str; 7] = ["DMA", "DMA32", "Normal", "Highmem", "Movable", "Device", "None"];
    ZONES.iter().find(|zone| zone.as_bytes().eq_ignore_ascii_case(word)).map_or(b"Unknown", |zone| zone.as_bytes())
}

fn fail(err: &mut dyn Write, message: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}");
    1
}

pub fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("all", Some('a'), Flag),
        Spec::new("bytes", Some('b'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("json", Some('J'), Flag),
        Spec::new("noheadings", Some('n'), Flag),
        Spec::new("output", Some('o'), Required),
        Spec::new("output-all", None, Flag),
        Spec::new("pairs", Some('P'), Flag),
        Spec::new("raw", Some('r'), Flag),
        Spec::new("sysroot", Some('s'), Required),
        Spec::new("split", Some('S'), Required),
        Spec::new("version", Some('V'), Flag),
        Spec::new("summary", None, Optional),
    ];
    let parsed = match bu_opt::parse_native(&table, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => {
            let _ = writeln!(err, "{NAME}: {}\nTry '{NAME} --help' for more information.", reason.to_string_lossy());
            return 1;
        }
    };
    let mut o = Options {
        all: false,
        bytes: false,
        format: Format::Table,
        headings: true,
        columns: DEFAULT.to_vec(),
        split: None,
        root: PathBuf::from("/"),
        summary: Summary::Default,
    };
    let (mut format_option, mut split_or_all) = (None, None);
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = help(out);
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "json" | "pairs" | "raw" => {
                if format_option.is_some_and(|f| f != option.name) {
                    return fail(err, "mutually exclusive arguments: --json --pairs --raw");
                }
                format_option = Some(option.name);
                o.format = match option.name {
                    "json" => Format::Json,
                    "pairs" => Format::Pairs,
                    _ => Format::Raw,
                };
            }
            "all" | "split" => {
                if split_or_all.is_some_and(|f| f != option.name) {
                    return fail(err, "mutually exclusive arguments: --split --all");
                }
                split_or_all = Some(option.name);
                if option.name == "all" {
                    o.all = true;
                } else if value.as_bytes() == b"none" {
                    o.split = Some(Vec::new());
                } else {
                    match column_list(value) {
                        Ok(columns) => o.split = Some(columns),
                        Err(None) => return 1,
                        Err(Some(message)) => return fail(err, message),
                    }
                }
            }
            "bytes" => o.bytes = true,
            "noheadings" => o.headings = false,
            "output" => {
                let (extend, list) = match value.as_bytes().strip_prefix(b"+") {
                    Some(rest) => (true, OsStr::from_bytes(rest)),
                    None => (false, value),
                };
                match column_list(list) {
                    Ok(columns) if extend => o.columns = DEFAULT.iter().copied().chain(columns).collect(),
                    Ok(columns) => o.columns = columns,
                    Err(None) => return 1,
                    Err(Some(message)) => return fail(err, message),
                }
            }
            "output-all" => o.columns = COLUMNS.iter().map(|(c, ..)| *c).collect(),
            "sysroot" => o.root = PathBuf::from(value),
            "summary" => {
                o.summary = match option.value.map(OsStr::as_bytes) {
                    None | Some(b"only") => Summary::Only,
                    Some(b"never") => Summary::Never,
                    Some(b"always") => Summary::Always,
                    Some(_) => return fail(err, "unsupported --summary argument"),
                }
            }
            _ => unreachable!(),
        }
    }
    if !parsed.operands.is_empty() {
        let _ = writeln!(err, "{NAME}: bad usage\nTry '{NAME} --help' for more information.");
        return 1;
    }
    if o.summary == Summary::Only && o.format != Format::Table {
        return fail(err, "options --{raw,json,pairs} and --summary=only are mutually exclusive");
    }
    let (block_size, blocks) = match read_blocks(&o.root) {
        Ok(found) => found,
        Err(message) => return fail(err, message),
    };
    let result = (|| {
        if o.summary != Summary::Only {
            render(out, &o, block_size, &blocks)?;
        }
        // Only the table form has a summary.
        if o.format == Format::Table && o.summary != Summary::Never {
            if o.summary != Summary::Only {
                out.write_all(b"\n")?;
            }
            summary(out, &o, block_size, &blocks)?;
        }
        out.flush()
    })();
    match result {
        Ok(()) => 0,
        Err(e) => fail(err, format!("write error: {}", bu_diag::file_error(&e))),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = io::BufWriter::new(bu_sys::Stdout);
    run(&args, &mut out, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
