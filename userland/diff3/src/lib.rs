#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: diff3 [OPTION]... MINE BASE THEIRS
Compare three versions of a file.
  -m, --merge               Write merged text instead of a script.
  -e, --ed                  Apply their changes, preferring them on conflict.
  -A, --show-all            Include the base text in marked conflicts.
  -E, --show-overlap        Mark conflicts with just the two alternatives.
  -3, --easy-only           Apply only nonoverlapping changes.
  -x, --overlap-only        Apply only conflicting changes.
  -L, --label NAME          Set a marker label in operand order.
  -T, --initial-tab         Indent report lines with a tab.
  -a, --text                Compare binary input as lines.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("merge", Some('m'), Arg::Flag),
    Spec::new("ed", Some('e'), Arg::Flag),
    Spec::new("show-all", Some('A'), Arg::Flag),
    Spec::new("show-overlap", Some('E'), Arg::Flag),
    Spec::new("easy-only", Some('3'), Arg::Flag),
    Spec::new("overlap-only", Some('x'), Arg::Flag),
    Spec::new("label", Some('L'), Arg::Required),
    Spec::new("initial-tab", Some('T'), Arg::Flag),
    Spec::new("text", Some('a'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("diff3");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 2),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        Err(e) => diag.error(e, 2),
    }
}

use std::{ffi::OsStr, io::Read, ops::Range, os::unix::ffi::OsStrExt};

type Lines<'a> = Vec<&'a [u8]>;
type Hunk = [Range<usize>; 3];

// Align reports on theirs, but merge and script edits on the base. Edits sharing even
// an endpoint have no unchanged line between them and form one hunk.

fn hunks(files: &[Vec<u8>; 3], anchor: usize) -> Vec<Hunk> {
    let mut edits = Vec::new();
    for (i, data) in files.iter().enumerate() {
        if i == anchor {
            continue;
        }
        let diff = bu_diff::compare(&files[anchor], data, &Default::default());
        edits.extend(diff.edits().map(|(a, b)| (a, b, i)));
    }
    edits.sort_by_key(|(a, _, _)| a.start);
    let mut result = Vec::new();
    let mut cursor = [0; 3];
    let mut iter = edits.into_iter().peekable();
    while let Some((first, _, _)) = iter.peek() {
        let start = cursor.map(|n| n + (first.start - cursor[anchor]));
        let mut end = start;
        while let Some((a, b, i)) = iter.next_if(|(a, _, _)| a.start <= end[anchor]) {
            let extra = a.end.saturating_sub(end[anchor]);
            end = end.map(|n| n + extra);
            end[i] = end[i] - a.len() + b.len();
        }
        result.push(std::array::from_fn(|i| start[i]..end[i]));
        cursor = end;
    }
    result
}

fn address(r: &Range<usize>) -> String {
    match r.len() {
        0 => format!("{}a", r.start),
        1 => format!("{}c", r.end),
        _ => format!("{},{}c", r.start + 1, r.end),
    }
}

fn marker(out: &mut impl Write, mark: &[u8], label: &OsStr) -> io::Result<()> {
    out.write_all(mark)?;
    out.write_all(label.as_bytes())?;
    writeln!(out)
}

fn copy(out: &mut impl Write, lines: &[&[u8]]) -> io::Result<()> {
    for line in lines {
        out.write_all(line)?
    }
    Ok(())
}

fn conflict_text(block: &mut Vec<u8>, lines: &[&[u8]], script: bool) -> io::Result<()> {
    copy(block, lines)?;
    if script && !block.ends_with(b"\n") {
        block.push(b'\n');
    }
    Ok(())
}

fn report(
    out: &mut impl Write,
    h: &Hunk,
    parts: [&[&[u8]]; 3],
    odd: usize,
    tab: bool,
) -> io::Result<()> {
    write!(out, "====")?;
    if odd != 0 {
        write!(out, "{odd}")?
    }
    writeln!(out)?;
    for i in if odd == 2 { [0, 2, 1] } else { [0, 1, 2] } {
        writeln!(out, "{}:{}", i + 1, address(&h[i]))?;
        if (odd == 1 && i == 1) || (odd >= 2 && i == 0) {
            continue;
        }
        for line in parts[i] {
            out.write_all(if tab { b"\t" } else { b"  " })?;
            out.write_all(line)?;
            if !line.ends_with(b"\n") {
                out.write_all(b"\n\\ No newline at end of file\n")?
            }
        }
    }
    Ok(())
}

// An ed input block ends at a lone dot. Quote every leading dot
// and remove one layer after the block has been inserted.
fn ed_block(out: &mut impl Write, start: usize, bytes: &[u8]) -> io::Result<()> {
    let mut quoted = false;
    let mut count = 0;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b".") {
            out.write_all(b".")?;
            quoted = true
        }
        out.write_all(line)?;
        count += 1;
    }
    if !bytes.ends_with(b"\n") {
        writeln!(out)?
    }
    writeln!(out, ".")?;
    if quoted {
        writeln!(out, "{},{}s/^\\.//", start + 1, start + count)?
    }
    Ok(())
}

fn operand_usage(reason: &str, operand: &OsStr) -> io::Error {
    io::Error::other(format!(
        "{reason} '{}'\ndiff3: Try 'diff3 --help' for more information.",
        operand.to_string_lossy()
    ))
}

// The reference compares BASE with THEIRS before MINE with BASE, and a
// comparison names the files it cannot read before diff3 gives up.
fn read_inputs(operands: &[&OsStr]) -> io::Result<Option<[Vec<u8>; 3]>> {
    let mut files: [Vec<u8>; 3] = Default::default();
    for group in [&[1, 2][..], &[0]] {
        let mut failed = false;
        for &i in group {
            let result = if operands[i] == "-" {
                bu_sys::stdin().and_then(|mut input| input.read_to_end(&mut files[i]).map(drop))
            } else {
                std::fs::read(operands[i]).map(|data| files[i] = data)
            };
            if let Err(e) = result {
                failed = true;
                let mut err = io::stderr().lock();
                let _ = err
                    .write_all(b"diff: ")
                    .and_then(|_| err.write_all(operands[i].as_bytes()))
                    .and_then(|_| writeln!(err, ": {}", bu_diag::file_error(&e)));
            }
        }
        if failed {
            let _ = writeln!(
                io::stderr().lock(),
                "diff3: subsidiary program 'diff' failed (exit status 2)"
            );
            return Ok(None);
        }
    }
    Ok(Some(files))
}

fn run(p: Parsed) -> io::Result<u8> {
    match p.operands.len() {
        0 => return Err(operand_usage("missing operand after", OsStr::new("diff3"))),
        1 | 2 => {
            return Err(operand_usage(
                "missing operand after",
                p.operands[p.operands.len() - 1],
            ))
        }
        3 => {}
        _ => return Err(operand_usage("extra operand", p.operands[3])),
    }
    if p.operands.iter().filter(|&&v| v == "-").count() > 1 {
        return Err(io::Error::other(
            "'-' specified for more than one input file",
        ));
    }
    let mut labels = p.operands.clone();
    let mut count = 0;
    let mut mode = None;
    let (mut merge, mut tab, mut text) = (false, false, false);
    for o in p.options {
        match o.name {
            "merge" => merge = true,
            "initial-tab" => tab = true,
            "text" => text = true,
            "label" if count < 3 => {
                labels[count] = o.value.unwrap();
                count += 1
            }
            "label" => return Err(io::Error::other("too many labels")),
            key => {
                if mode.replace(key).is_some_and(|old| old != key) {
                    return Err(io::Error::other("incompatible options"));
                }
            }
        }
    }
    let mode = mode.unwrap_or(if merge { "show-all" } else { "report" });
    let Some(files) = read_inputs(&p.operands)? else {
        return Ok(2);
    };
    if !text && files.iter().any(|data| data.contains(&0)) {
        return Err(io::Error::other("binary files differ"));
    }
    let lines: [Lines; 3] = files
        .each_ref()
        .map(|d| d.split_inclusive(|&c| c == b'\n').collect());
    let mut changes = hunks(&files, if mode == "report" { 2 } else { 1 });
    let script = !merge && mode != "report";
    if script {
        changes.reverse()
    }
    let mut out = io::stdout().lock();
    let mut status = 0;
    let mut cursor = 0;
    for h in changes {
        let parts: [&[&[u8]]; 3] = std::array::from_fn(|i| &lines[i][h[i].clone()]);
        let odd = if parts[1] == parts[2] {
            1
        } else if parts[0] == parts[2] {
            2
        } else if parts[0] == parts[1] {
            3
        } else {
            0
        };
        if mode == "report" {
            report(&mut out, &h, parts, odd, tab)?;
            continue;
        }
        if odd == 1
            || odd == 2 && mode != "show-all"
            || mode == "easy-only" && odd != 3
            || mode == "overlap-only" && odd != 0
        {
            continue;
        }
        let r = &h[0];
        if merge {
            copy(&mut out, &lines[0][cursor..r.start])?;
            cursor = r.end
        }
        if odd == 3 || !matches!(mode, "show-all" | "show-overlap") {
            if script {
                let mut cmd = address(r);
                if parts[2].is_empty() {
                    cmd.pop();
                    cmd.push('d')
                }
                writeln!(out, "{cmd}")?;
                if parts[2].is_empty() {
                    continue;
                }
            }
            if script {
                ed_block(&mut out, r.start, &parts[2].concat())?
            } else {
                copy(&mut out, parts[2])?;
            }
            continue;
        }
        status = 1;
        // Keep the local block in place in an ed script. Append the suffix
        // first so that all subsequent addresses still refer to original lines.
        let mut before = Vec::new();
        let mut after = Vec::new();
        if odd == 2 {
            marker(&mut before, b"<<<<<<< ", labels[1])?;
            conflict_text(&mut before, parts[1], script)?;
            before.extend(b"=======\n");
        } else {
            marker(&mut before, b"<<<<<<< ", labels[0])?;
            if mode == "show-all" {
                marker(&mut after, b"||||||| ", labels[1])?;
                conflict_text(&mut after, parts[1], script)?
            }
            after.extend(b"=======\n");
            conflict_text(&mut after, parts[2], script)?;
        }
        marker(&mut after, b">>>>>>> ", labels[2])?;
        if merge {
            out.write_all(&before)?;
            copy(&mut out, parts[0])?;
            out.write_all(&after)?
        } else {
            for (at, block) in [(r.end, after), (r.start, before)] {
                writeln!(out, "{at}a")?;
                ed_block(&mut out, at, &block)?
            }
        }
    }
    if merge {
        copy(&mut out, &lines[0][cursor..])?
    }
    Ok(status)
}
