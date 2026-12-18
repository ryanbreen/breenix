mod options;
use bu_diag::Diagnostics;
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("patch");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(options::OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(s) => ExitCode::from(s),
        Err(e) => diag.error(format!("**** {e}"), 2),
    }
}

use bu_diff::{apply_partial, PatchOptions};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};
const HELP: &str = "Usage: patch [OPTION]... [ORIGINAL [PATCH]]
Apply text edits from a file or standard input.
  -p N -d DIR -i FILE    strip N components, change directory, read FILE
  -R -N -t -f            reverse, skip applied changes, batch or force
  -u -c -n -e            unified, context, normal or ed input
  -F N -l                limit fuzz or relax horizontal spacing
  -b -B PREFIX -V METHOD -z SUFFIX    configure backup names
  -o FILE -r FILE -E     output, rejects and removal of empty files
  --merge                mark conflicting unified edits in the output
  --dry-run -s           check without writing or suppress progress
  --help                 display usage    -v, --version  show release
";
const GARBAGE: &str = "Only garbage was found in the patch input.";
fn invalid(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.into())
}
fn run(p: bu_opt::Parsed) -> io::Result<u8> {
    let has = |key: &str| p.options.iter().any(|o| o.name == key);
    let raw = |key: &str| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };
    let diff3 = match raw("merge").map(OsStrExt::as_bytes) {
        None | Some(b"merge") => false,
        Some(b"diff3") => true,
        _ => return Err(invalid("invalid merge style")),
    };
    let number = |key: &str| {
        raw(key)
            .map(|v| {
                v.to_str()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or_else(|| invalid(format!("invalid {key}")))
            })
            .transpose()
    };
    let control = std::env::var_os("VERSION_CONTROL");
    let suffix = std::env::var_os("SIMPLE_BACKUP_SUFFIX");
    let backup = match bu_copy::Backup::from_env(
        raw("version-control"),
        Some(
            raw("suffix")
                .or(suffix.as_deref())
                .unwrap_or_else(|| std::ffi::OsStr::new(".orig")),
        ),
    ) {
        Ok(value) => value,
        Err(_) => {
            let (v, option) = if let Some(v) = raw("version-control") {
                (v, "--version-control or -V option")
            } else {
                (control.as_deref().unwrap_or_default(), "$VERSION_CONTROL")
            };
            let mut err = io::stderr().lock();
            write!(err, "patch: invalid argument '")?;
            for &c in v.as_bytes() {
                if c.is_ascii_graphic() && !matches!(c, b'\\' | b'\'') {
                    err.write_all(&[c])?;
                } else {
                    write!(err, "\\{c:03o}")?;
                }
            }
            writeln!(err,"' for '{option}'\nValid arguments are:\n  - 'none', 'off'\n  - 'simple', 'never'\n  - 'existing', 'nil'\n  - 'numbered', 't'")?;
            return Ok(2);
        }
    };
    if p.operands.len() > 2 || p.operands.len() == 2 && has("input") {
        return Err(invalid("extra operand"));
    }
    if let Some(dir) = raw("directory") {
        std::env::set_current_dir(dir)?;
    }
    let file = p.operands.first().map(PathBuf::from);
    let input = raw("input")
        .or_else(|| p.operands.get(1).copied())
        .unwrap_or_else(|| "-".as_ref());
    let mut data = vec![];
    bu_io::input(input)?.read_to_end(&mut data)?;
    if data.is_empty() {
        return Ok(0);
    }
    let dry = has("dry-run");
    let output = raw("output");
    let quiet = has("quiet") || has("silent");
    let say = |parts: &[&[u8]]| -> io::Result<()> {
        let mut line = parts.concat();
        line.push(b'\n');
        if output.is_some_and(|o| o == "-") {
            io::stderr().write_all(&line)
        } else {
            io::stdout().write_all(&line)
        }
    };
    let progress = |parts: &[&[u8]]| if quiet { Ok(()) } else { say(parts) };
    let message = |s: String| progress(&[s.as_bytes()]);
    let strip = number("strip")?;
    let mut status = 0;
    let mut combined = vec![];
    let mut pending_rejects = vec![];
    let chunks = if has("ed") {
        vec![data.as_slice()]
    } else {
        sections(&data)?
    };
    for chunk in chunks {
        let mut delta = chunk;
        let mut mode = None;
        let mut git_target = None;
        let mut file_change = None;
        if chunk.starts_with(b"diff --git ") {
            let mut prefix = 0;
            for row in chunk.split_inclusive(|&c| c == b'\n') {
                if row.starts_with(b"--- ") {
                    break;
                }
                if let Some(names) = row.strip_prefix(b"diff --git ") {
                    let name = names
                        .trim_ascii_end()
                        .split(|&c| c == b' ')
                        .next()
                        .unwrap_or_default();
                    git_target = relative(Path::new(std::ffi::OsStr::from_bytes(name)), strip);
                }
                if let Some((bits, reverse)) = git_mode(row)? {
                    if reverse == has("reverse") {
                        mode = Some(bits);
                    }
                    if row.starts_with(b"new file mode ") || row.starts_with(b"deleted file mode ")
                    {
                        file_change = Some(reverse);
                    }
                }
                prefix += row.len();
            }
            delta = &chunk[prefix..];
            if delta.is_empty() && file_change.is_none() {
                let target = file
                    .as_ref()
                    .or(git_target.as_ref())
                    .ok_or_else(|| invalid(GARBAGE))?;
                let bits = mode.ok_or_else(|| invalid(GARBAGE))?;
                if !fs::symlink_metadata(target)?.is_file() {
                    return Err(invalid("not a regular file"));
                }
                progress(&[
                    if dry {
                        b"checking file "
                    } else {
                        b"patching file "
                    },
                    target.as_os_str().as_bytes(),
                ])?;
                if !dry && output.is_none() {
                    fs::set_permissions(target, fs::Permissions::from_mode(bits))?;
                }
                continue;
            }
        }
        // An empty Git creation or deletion has no file headers or hunks.
        // Use the ordinary target checks, backup and publication path.
        let empty_change = delta.is_empty() && file_change.is_some();
        let mut lines = delta.split_inclusive(|&c| c == b'\n');
        let first = lines.next().unwrap_or_default();
        let second = lines.next().unwrap_or_default();
        let context = first.starts_with(b"*** ") && second.starts_with(b"--- ");
        let unified = first.starts_with(b"--- ") && second.starts_with(b"+++ ");
        let opt = PatchOptions {
            reverse: has("reverse"),
            fuzz: number("fuzz")?.unwrap_or(2),
        };
        let index = first.strip_prefix(b"Index: ");
        let mut names = if context || unified {
            [Some(header(first)?), Some(header(second)?)]
        } else if let Some(path) = index {
            [
                Some(PathBuf::from(std::ffi::OsStr::from_bytes(
                    path.trim_ascii_end(),
                ))),
                None,
            ]
        } else {
            [None, None]
        };
        // diff -N dates the missing side at the Unix epoch. Require
        // an empty range too, since real files may have that mtime.
        let mut absent = [false; 2];
        if unified || context {
            let range = lines.find(|l| l.starts_with(b"@@ ") || l.starts_with(b"*** "));
            if let Some(row) = range {
                let mut fields = row.split(|&b| b == b' ').skip(1);
                let empty = if unified {
                    [
                        fields.next() == Some(b"-0,0"),
                        fields.next() == Some(b"+0,0"),
                    ]
                } else {
                    [
                        row.starts_with(b"*** 0 "),
                        lines.any(|l| l.starts_with(b"--- 0 ")),
                    ]
                };
                for (i, header) in [first, second].into_iter().enumerate() {
                    absent[i] = empty[i] && epoch_header(header);
                }
            }
        }
        if opt.reverse {
            absent.swap(0, 1);
            names.swap(0, 1)
        }
        if empty_change {
            let deleting = file_change == Some(!opt.reverse);
            absent = [!deleting, deleting];
        }
        let mut dest_null = absent[1] || names[1].as_deref() == Some(Path::new("/dev/null"));
        let creating = absent[0] || names[0].as_deref() == Some(Path::new("/dev/null"));
        let target = if let Some(f) = &file {
            f.clone()
        } else if empty_change {
            git_target.ok_or_else(|| invalid(GARBAGE))?
        } else {
            let candidates = names
                .into_iter()
                .zip(absent)
                .filter_map(|(name, missing)| if missing { None } else { name })
                .filter(|n| n != Path::new("/dev/null"))
                .filter_map(|s| relative(&s, strip))
                .collect::<Vec<_>>();
            if candidates.is_empty() && (context || unified || index.is_some()) {
                message("Skipping patch with no usable file name.".into())?;
                status = 1;
                continue;
            }
            candidates
                .iter()
                .filter(|f| f.exists())
                .min_by_key(|f| {
                    (
                        f.components().count(),
                        f.file_name().unwrap_or_default().len(),
                        f.as_os_str().len(),
                    )
                })
                .or_else(|| candidates.first())
                .cloned()
                .ok_or_else(|| invalid(GARBAGE))?
        };
        let name = target.as_os_str().as_bytes();
        if fs::symlink_metadata(&target).is_ok_and(|m| !m.is_file()) {
            progress(&[b"Skipping non-regular file ", name, b"."])?;
            status = 1;
            continue;
        }
        let mut exists = true;
        let source = match fs::read(&target) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound && creating => {
                exists = false;
                vec![]
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                progress(&[b"Skipping missing file ", name, b"."])?;
                status = 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        let ed = has("ed")
            || file.is_some()
                && first
                    .trim_ascii_end()
                    .last()
                    .is_some_and(|b| b"acd".contains(b))
                && first.first().is_some_and(u8::is_ascii_digit);
        let offsets = hunks(delta);
        if !ed && !empty_change && offsets.is_empty() {
            return Err(invalid(GARBAGE));
        }
        if !ed {
            let start = &delta[offsets.first().copied().unwrap_or(0)..];
            if !empty_change && has("unified") && !start.starts_with(b"@@ ")
                || has("context") && !start.starts_with(b"***************")
                || has("normal") && !start.first().is_some_and(u8::is_ascii_digit)
            {
                return Err(invalid(GARBAGE));
            }
            let verb = if dry { "checking" } else { "patching" };
            if let Some(o) = output {
                progress(&[
                    verb.as_bytes(),
                    b" file ",
                    o.as_bytes(),
                    b" (read from ",
                    name,
                    b")",
                ])?;
            } else {
                progress(&[verb.as_bytes(), b" file ", name])?;
            }
        }
        let mut mismatch = false;
        let mut failed = false;
        let mut skipped = false;
        let bytes = if empty_change {
            if creating && exists {
                progress(&[b"Skipping existing file ", name, b"."])?;
                status = 1;
                continue;
            }
            source.clone()
        } else if ed {
            if opt.reverse {
                return Err(invalid("cannot reverse an ed script"));
            }
            bu_diff::apply_ed(&source, delta).map_err(|_| invalid(GARBAGE))?
        } else {
            let apply = |opts| {
                apply_partial(&source, delta, opts, has("ignore-whitespace"))
                    .map_err(|_| invalid(GARBAGE))
            };
            let mut result = apply(opt)?;
            // A creation's empty old range matches any file. Never treat it
            // as permission to insert another copy into an existing target.
            if creating && exists && !source.is_empty() && !has("force") {
                progress(&[
                    b"The next patch would create the file ",
                    name,
                    b", which already exists!  Skipping patch.",
                ])?;
                skipped = true;
                result.rejected = (1..=result.ranges.len()).collect();
                result.applied.bytes = source.clone();
            } else if result.rejected.first() == Some(&1) && !has("force") {
                let reverse = PatchOptions {
                    reverse: !opt.reverse,
                    ..opt
                };
                let other = apply(reverse)?;
                if other.rejected.first() != Some(&1) {
                    if has("forward") {
                        message(
                            "Reversed (or previously applied) patch detected!  Skipping patch."
                                .into(),
                        )?;
                        skipped = true;
                        result.rejected = (1..=result.ranges.len()).collect();
                        result.applied.bytes = source.clone();
                    } else if has("batch") {
                        message(
                            "Reversed (or previously applied) patch detected!  Assuming -R.".into(),
                        )?;
                        mismatch = true;
                        result = other;
                        dest_null = creating;
                    } else if !has("merge") {
                        if ask(
                            "Reversed (or previously applied) patch detected!  Assume -R? [n] ",
                            output,
                        )? {
                            result = other;
                            dest_null = creating;
                            mismatch = true;
                        } else if !ask("Apply anyway? [n] ", output)? {
                            message("Skipping patch.".into())?;
                            skipped = true;
                            result.rejected = (1..=result.ranges.len()).collect();
                            result.applied.bytes = source.clone();
                        }
                    }
                }
            }
            if has("merge") && !skipped && !result.rejected.is_empty() {
                if result.ranges.len() != 1 || !delta[offsets[0]..].starts_with(b"@@ ") {
                    return Err(invalid("merging requires one conflicting unified hunk"));
                }
                let range = &result.ranges[0];
                let mut rows = delta[offsets[0]..]
                    .split_inclusive(|&c| c == b'\n')
                    .skip(1)
                    .collect::<Vec<_>>();
                let leading = rows.iter().take_while(|r| r[0] == b' ').count();
                let trailing = rows[leading..]
                    .iter()
                    .rev()
                    .take_while(|r| r[0] == b' ')
                    .count();
                let mut src = source.split_inclusive(|&c| c == b'\n');
                let mut marked = Vec::new();
                for line in src.by_ref().take(range.start) {
                    marked.extend_from_slice(line);
                }
                // Only claim local lines bounded by matching context. Without
                // anchors keep the existing insertion and leave the file intact.
                let mut local = Vec::new();
                if leading + trailing > 0 {
                    for row in &rows[..leading] {
                        if src.next() != Some(&row[1..]) {
                            return Err(invalid("merge context mismatch"));
                        }
                        marked.extend(&row[1..]);
                    }
                    for line in src
                        .by_ref()
                        .take(range.len().saturating_sub(leading + trailing))
                    {
                        local.extend_from_slice(line);
                    }
                    let mut tail = src.clone();
                    if rows[rows.len() - trailing..]
                        .iter()
                        .any(|r| tail.next() != Some(&r[1..]))
                    {
                        return Err(invalid("merge context mismatch"));
                    }
                    rows.truncate(rows.len() - trailing);
                }
                let begin = marked.iter().filter(|&&c| c == b'\n').count() + 1;
                marked.extend(b"<<<<<<<\n");
                marked.extend(local);
                let sign = if opt.reverse { b'-' } else { b'+' };
                if diff3 {
                    marked.extend(b"|||||||\n");
                    for row in &rows[leading..] {
                        if row[0] != sign && row[0] != b'\\' {
                            marked.extend(&row[1..]);
                        }
                    }
                }
                marked.extend(b"=======\n");
                for row in &rows[leading..] {
                    if row[0] == sign || row[0] == b' ' {
                        marked.extend(&row[1..]);
                    }
                }
                marked.extend(b">>>>>>>\n");
                let end = marked.iter().filter(|&&c| c == b'\n').count();
                for line in src {
                    marked.extend_from_slice(line);
                }
                say(&[format!("Hunk #1 NOT MERGED at {begin}-{end}.").as_bytes()])?;
                status = 1;
                mismatch = true;
                marked
            } else {
                let total = result.ranges.len();
                let mut placements = result.applied.hunks.iter();
                let mut rejects = vec![];
                for (i, range) in result.ranges.iter().enumerate() {
                    let n = i + 1;
                    if result.rejected.binary_search(&n).is_ok() {
                        failed = true;
                        if !skipped {
                            message(format!("Hunk #{n} FAILED at {}.", range.start + 1))?;
                        }
                        let start = *offsets.get(i).ok_or_else(|| invalid(GARBAGE))?;
                        let end = offsets.get(n).copied().unwrap_or(delta.len());
                        let block = &delta[start..end];
                        if block[0].is_ascii_digit() {
                            normal_reject(block, &mut rejects)?
                        } else {
                            rejects.extend_from_slice(block)
                        }
                    } else {
                        let placement = placements.next().ok_or_else(|| invalid(GARBAGE))?;
                        if placement.fuzz > 0 || placement.offset != 0 {
                            mismatch = true;
                            let mut info =
                                format!("Hunk #{n} succeeded at {}", placement.start + 1);
                            if placement.fuzz > 0 {
                                info.push_str(&format!(" with fuzz {}", placement.fuzz))
                            }
                            if placement.offset != 0 {
                                info.push_str(&format!(
                                    " (offset {} line{})",
                                    placement.offset,
                                    if placement.offset == 1 { "" } else { "s" }
                                ))
                            }
                            message(format!("{info}."))?;
                        }
                    }
                }
                if failed {
                    status = 1;
                    let path = raw("reject-file").map(PathBuf::from).unwrap_or_else(|| {
                        let mut path = target.clone().into_os_string();
                        path.push(".rej");
                        path.into()
                    });
                    let text = format!(
                        "{} out of {total} hunk{} {}",
                        result.rejected.len(),
                        if total == 1 { "" } else { "s" },
                        if skipped { "ignored" } else { "FAILED" }
                    );
                    if !dry && path != Path::new("-") {
                        if path == target {
                            return Err(invalid("reject file is the input file"));
                        }
                        let mut content = if context || delta[offsets[0]].is_ascii_digit() {
                            [b"*** ".as_slice(), name, b"\n--- ", name, b"\n"].concat()
                        } else {
                            [b"--- ".as_slice(), name, b"\n+++ ", name, b"\n"].concat()
                        };
                        content.extend(rejects);
                        say(&[
                            text.as_bytes(),
                            b" -- saving rejects to file ",
                            path.as_os_str().as_bytes(),
                        ])?;
                        pending_rejects.push((path, content));
                    } else {
                        say(&[text.as_bytes()])?;
                    }
                }
                result.applied.bytes
            }
        };
        if dest_null && !bytes.is_empty() && !failed {
            say(&[
                b"Not deleting file ",
                name,
                b" as content differs from patch",
            ])?;
            status = 1;
        }
        if dry {
            continue;
        }
        if output.is_some() {
            combined.extend(bytes);
            continue;
        }
        if (exists || creating && !failed)
            && (has("backup")
                || has("basename-prefix")
                || has("prefix")
                || has("suffix")
                || (mismatch || failed && !skipped)
                    && (has("backup-if-mismatch")
                        || !has("no-backup-if-mismatch")
                            && !has("posix")
                            && std::env::var_os("POSIXLY_CORRECT").is_none()))
        {
            let backup = if let Some(prefix) = raw("prefix") {
                let mut path = prefix.to_owned();
                path.push(&target);
                Some(path.into())
            } else if let Some(prefix) = raw("basename-prefix") {
                let mut name = prefix.to_owned();
                name.push(target.file_name().ok_or_else(|| invalid(GARBAGE))?);
                Some(target.with_file_name(name))
            } else {
                backup.name(&target)?
            };
            if let Some(path) = backup {
                if path == target {
                    return Err(invalid("backup file is the input file"));
                }
                if has("prefix") {
                    if let Some(dir) = path.parent() {
                        fs::create_dir_all(dir)?;
                    }
                }
                publish(&path, &source, exists.then_some(&target))?;
            }
        }
        if bytes.is_empty() && (has("remove-empty-files") || dest_null) && !failed {
            if exists {
                fs::remove_file(&target)?;
            }
        } else if bytes != source || !exists && !failed {
            if !exists {
                if let Some(dir) = target.parent() {
                    fs::create_dir_all(dir)?
                }
            }
            publish(&target, &bytes, exists.then_some(&target))?;
        }
        if let Some(bits) = mode.filter(|_| !failed && !dest_null) {
            fs::set_permissions(&target, fs::Permissions::from_mode(bits))?;
        }
    }
    if !dry {
        match output {
            Some(path) if path == "-" => bu_io::stdout(|out| out.write_all(&combined))?,
            Some(path) => write_output(Path::new(path), &combined)?,
            None => {}
        }
        for (path, content) in pending_rejects {
            if has("reject-file") {
                write_output(&path, &content)?;
            } else {
                publish(&path, &content, None)?;
            }
        }
    }
    Ok(status)
}
// Explicit output streams must keep their directory entries.
fn ask(prompt: &str, output: Option<&std::ffi::OsStr>) -> io::Result<bool> {
    use std::io::BufRead;
    let mut dest: Box<dyn Write> = if output.is_some_and(|o| o == "-") {
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    };
    dest.write_all(prompt.as_bytes())?;
    dest.flush()?;
    let mut answer = Vec::new();
    if let Ok(tty) = fs::File::open("/dev/tty") {
        io::BufReader::new(tty).read_until(b'\n', &mut answer)?;
    }
    if answer.is_empty() {
        dest.write_all(b"\n")?;
    }
    Ok(matches!(answer.first(), Some(b'y' | b'Y')))
}
fn write_output(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?
            .write_all(bytes);
    }
    publish(path, bytes, None)
}
// Write beside the destination. A short write must leave the old file intact.
fn publish(path: &Path, bytes: &[u8], original: Option<&Path>) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(invalid("not a regular file"));
    }
    let tmp = path.with_file_name(format!(".patch-{}", std::process::id()));
    use std::os::unix::fs::OpenOptionsExt;
    // Keep even new outputs and rejects private while writing.
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        f.write_all(bytes)?;
        if let Some(old) = original.or_else(|| path.is_file().then_some(path)) {
            use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};
            let src = fs::metadata(old)?;
            let staged = f.metadata()?;
            if (src.uid(), src.gid()) != (staged.uid(), staged.gid()) {
                fchown(&f, Some(src.uid()), Some(src.gid()))?;
            }
            // Never reinstate set-id bits on edited contents.
            f.set_permissions(fs::Permissions::from_mode(src.mode() & 0o777))?
        }
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
// Normal diffs have no context header. Write both affected ranges
// explicitly so a reject can itself be consumed as a context patch.
fn normal_reject(block: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    let mut rows = block.split_inclusive(|&c| c == b'\n');
    let head = std::str::from_utf8(rows.next().ok_or_else(|| invalid(GARBAGE))?)
        .map_err(|_| invalid(GARBAGE))?
        .trim_end();
    let i = head.find(['a', 'c', 'd']).ok_or_else(|| invalid(GARBAGE))?;
    let op = head.as_bytes()[i];
    writeln!(out, "***************\n*** {} ****", &head[..i])?;
    let mut new = vec![];
    for row in rows {
        if let Some(s) = row.strip_prefix(b"< ") {
            out.extend(if op == b'c' { b"! " } else { b"- " });
            out.extend(s)
        } else if let Some(s) = row.strip_prefix(b"> ") {
            new.extend_from_slice(if op == b'c' { b"! " } else { b"+ " });
            new.extend_from_slice(s)
        } else if row.starts_with(b"\\ ") {
            if new.is_empty() {
                out.extend(row)
            } else {
                new.extend_from_slice(row)
            }
        }
    }
    writeln!(out, "--- {} ----", &head[i + 1..])?;
    out.extend(new);
    Ok(())
}
fn epoch_header(row: &[u8]) -> bool {
    let Some(stamp) = row
        .split(|&b| b == b'\t')
        .nth(1)
        .and_then(|s| std::str::from_utf8(s).ok())
    else {
        return false;
    };
    let epoch = bu_time::Timestamp::new(0, 0).unwrap();
    stamp.trim_end() == "Thu Jan  1 00:00:00 1970"
        || (stamp.starts_with("1970-01-01 ") || stamp.starts_with("1969-12-31 "))
            && bu_time::Zone::utc().parse(stamp, epoch) == Ok(epoch)
}
fn header(row: &[u8]) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let name = row[4..]
        .split(|b| matches!(b, b'\t' | b'\r' | b'\n'))
        .next()
        .unwrap_or_default();
    if !name.starts_with(b"\"") {
        let name = if row.contains(&b'\t') {
            name
        } else {
            let end = name
                .windows(6)
                .position(|w| {
                    w[0] == b' ' && w[1..5].iter().all(u8::is_ascii_digit) && w[5] == b'-'
                })
                .unwrap_or(name.len());
            name[..end].trim_ascii_end()
        };
        return Ok(std::ffi::OsStr::from_bytes(name).into());
    }
    let mut bytes = name[1..]
        .strip_suffix(b"\"")
        .ok_or_else(|| invalid(GARBAGE))?
        .iter()
        .copied();
    let mut decoded = Vec::new();
    while let Some(c) = bytes.next() {
        if c != b'\\' {
            decoded.push(c);
            continue;
        }
        decoded.push(match bytes.next().ok_or_else(|| invalid(GARBAGE))? {
            c @ (b'"' | b'\\') => c,
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            c @ b'0'..=b'3' => {
                let mut v = c - b'0';
                for _ in 0..2 {
                    let Some(d @ b'0'..=b'7') = bytes.next() else {
                        return Err(invalid(GARBAGE));
                    };
                    v = v * 8 + (d - b'0');
                }
                v
            }
            _ => return Err(invalid(GARBAGE)),
        });
    }
    Ok(std::ffi::OsStr::from_bytes(&decoded).into())
}
// Never let a path taken from the patch traverse a link or escape its root.
fn relative(p: &Path, strip: Option<usize>) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    let parts = if let Some(n) = strip {
        p.components().skip(n).collect()
    } else {
        vec![Component::Normal(p.file_name()?)]
    };
    for part in parts {
        match part {
            Component::Normal(s) => path.push(s),
            Component::CurDir => continue,
            _ => return None,
        }
        if path.is_symlink() {
            return None;
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}
fn hunks(data: &[u8]) -> Vec<usize> {
    let mut offsets = vec![];
    let mut pos = 0;
    for line in data.split_inclusive(|&c| c == b'\n') {
        if line.starts_with(b"@@ ")
            || line.starts_with(b"***************")
            || line[0].is_ascii_digit() && line.iter().all(|b| b"0123456789,acd\n\r".contains(b))
        {
            offsets.push(pos)
        }
        pos += line.len();
    }
    offsets
}
fn git_mode(row: &[u8]) -> io::Result<Option<(u32, bool)>> {
    for (tag, reverse) in [
        (b"old mode ".as_slice(), true),
        (b"new mode ", false),
        (b"new file mode ", false),
        (b"deleted file mode ", true),
    ] {
        if let Some(bits) = row.strip_prefix(tag) {
            let bits = match bits.trim_ascii_end() {
                b"100644" => 0o644,
                b"100755" => 0o755,
                _ => return Err(invalid("unsupported Git file type or mode")),
            };
            return Ok(Some((bits, reverse)));
        }
    }
    Ok(None)
}

// A removed line beginning "-- " followed by an insertion beginning "++ "
// resembles file headers. Only recognize headers outside counted hunks.
fn sections(data: &[u8]) -> io::Result<Vec<&[u8]>> {
    let mut git_header = false;
    let mut rows = data.split_inclusive(|&c| c == b'\n').peekable();
    let (mut old, mut new, mut pos) = (0usize, 0usize, 0);
    let mut start = None;
    let mut parts = vec![];
    let mut after_separator = false;
    let mut unified = false;
    while let Some(line) = rows.next() {
        if git_header {
            // Validate all modes before any section writes a file.
            git_mode(line)?;
        }
        if old > 0 || new > 0 {
            if line[0] != b'+' && line[0] != b'\\' {
                old = old.saturating_sub(1)
            }
            if line[0] != b'-' && line[0] != b'\\' {
                new = new.saturating_sub(1)
            }
        } else if line.starts_with(b"@@ ") {
            unified = true;
            let mut counts = line.split(|&c| c == b' ').skip(1).map(|s| {
                std::str::from_utf8(s)
                    .ok()
                    .and_then(|s| s.split_once(',')?.1.parse().ok())
                    .unwrap_or(1)
            });
            old = counts.next().unwrap_or(0);
            new = counts.next().unwrap_or(0);
        } else if line.starts_with(b"diff ")
            || line.starts_with(b"Index: ")
            || unified
                && (line == b"\n"
                    || line == b"\r\n"
                    || line == b"-- \n"
                    || line.starts_with(b"commit ")
                    || line.starts_with(b"From "))
        {
            git_header = line.starts_with(b"diff --git ");
            unified = false;
            if let Some(begin) = start.take() {
                parts.push(&data[begin..pos]);
            }
            if git_header || line.starts_with(b"Index: ") {
                start = Some(pos);
            }
        } else if git_header
            && [
                "rename from ",
                "rename to ",
                "copy from ",
                "copy to ",
                "GIT binary patch",
                "Binary files ",
            ]
            .iter()
            .any(|s| line.starts_with(s.as_bytes()))
        {
            return Err(invalid("unsupported Git metadata or binary patch"));
        } else if rows.peek().is_some_and(|next| {
            line.starts_with(b"--- ") && next.starts_with(b"+++ ")
                || !after_separator && line.starts_with(b"*** ") && next.starts_with(b"--- ")
        }) {
            unified = false;
            if git_header {
                git_header = false;
            } else if let Some(begin) = start.replace(pos) {
                if !data[begin..pos].starts_with(b"Index: ") || !hunks(&data[begin..pos]).is_empty()
                {
                    parts.push(&data[begin..pos]);
                }
            }
        }
        after_separator = line.starts_with(b"***************");
        pos += line.len();
    }
    if let Some(begin) = start {
        parts.push(&data[begin..])
    }
    if parts.is_empty() {
        parts.push(data)
    }
    Ok(parts)
}
