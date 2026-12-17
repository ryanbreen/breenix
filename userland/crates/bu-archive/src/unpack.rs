use super::*;
use extract::{clean, Root};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};

struct Body<'a, R> {
    inner: io::Take<&'a mut R>,
    check: Option<u32>,
}
impl<R: Read> Read for Body<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let n = self.inner.read(b)?;
        if let Some(sum) = &mut self.check {
            *sum = cpio::add(*sum, &b[..n])
        }
        Ok(n)
    }
}
#[derive(Default)]
struct Group {
    aliases: Vec<Vec<u8>>,
    source: Option<Vec<u8>>,
    empty: Option<Entry>,
}
fn link_group(
    root: &mut Root,
    o: &Options,
    e: &mut Entry,
    group: &mut Group,
    r: &mut impl Read,
) -> Result<()> {
    if let Some(source) = &group.source {
        e.hard = true;
        e.link = source.clone();
        return root.add(o, e, r);
    }
    if e.stored == 0 && (group.aliases.len() as u64 + 1) < e.nlink {
        group.aliases.push(std::mem::take(&mut e.name));
        group.empty = Some(Entry {
            mode: e.mode,
            uid: e.uid,
            gid: e.gid,
            mtime: e.mtime,
            ..Entry::default()
        });
        return Ok(());
    }
    root.add(o, e, r)?;
    group.empty = None;
    group.source = Some(e.name.clone());
    e.hard = true;
    e.link = e.name.clone();
    for alias in group.aliases.drain(..) {
        e.name = alias;
        root.add(o, e, r)?
    }
    Ok(())
}
pub(super) const METADATA_LIMIT: usize = 16 * 1024 * 1024;
fn charge(e: &Entry) -> usize {
    // A plain member retains only a name in the ordered set. Include
    // node slack and allocation overhead. Deferred groups also keep
    // attributes, a source name, and zero-sized aliases.
    if e.kind() == FILE && e.nlink <= 1 {
        96 + e.name.len()
    } else {
        768 + 2 * e.name.len() + e.link.len()
    }
}

#[test]
fn ordinary_files_fit_without_unbounding_long_paths() {
    let mut file = Entry {
        mode: FILE,
        name: b"f00000".to_vec(),
        ..Entry::default()
    };
    assert!(50_000 * charge(&file) <= METADATA_LIMIT);
    file.name.resize(PATH_LIMIT, b'a');
    assert!(50_000 * charge(&file) > METADATA_LIMIT);
}

pub fn run<R: Read>(o: &Options, r: &mut Input<BufReader<R>>, file: Option<&File>) -> Result<()> {
    let mut root = if o.op == b'x' && !o.verify && !o.extraction.streaming() {
        Some(Root::new(&o.dir, o)?)
    } else {
        None
    };
    let mut failure = None;
    let stream = members(o, r, file, &mut root, &mut failure);
    // Finalize completed members even if the next header or body was short.
    let finish = root.map_or(Ok(()), Root::finish);
    if stream.is_ok() && finish.is_ok() && !o.tar && !o.quiet {
        cpio::blocks(r.pos)
    }
    failure.map_or(Ok(()), Err).and(stream).and(finish)
}

fn skip_payload(
    o: &Options,
    r: &mut Input<BufReader<impl Read>>,
    file: Option<&File>,
    stored: u64,
) -> Result<()> {
    // Only complete payload records qualify. Padding a short member
    // to a block does not make it seekable (seek and seek-long captures).
    let size = stored + pad(stored, 512);
    // The descriptor is ahead of the parser by the unread buffer.
    // Seek only over complete records known to exist. A short archive
    // must still fail the exact read.
    let buffered = r.inner.buffer().len();
    let record = o.blocking.size as u64;
    let jump = stored.saturating_sub(buffered as u64) / record * record;
    let Some(mut file) = file.filter(|_| o.seek != Some(false) && jump != 0) else {
        return skip(r, size);
    };
    let meta = file.metadata()?;
    if !meta.is_file() || size > meta.len().saturating_sub(r.pos) {
        return skip(r, size);
    }
    file.seek(SeekFrom::Current(jump as i64))?;
    r.inner.consume(buffered);
    r.pos += buffered as u64 + jump;
    let skipped = &o.progress.skipped;
    skipped.set(skipped.get() + jump);
    skip(r, size - buffered as u64 - jump)
}

fn members<R: Read>(
    o: &Options,
    r: &mut Input<BufReader<R>>,
    file: Option<&File>,
    root: &mut Option<Root>,
    failure: &mut Option<io::Error>,
) -> Result<()> {
    let mut fmt = o.format;
    let mut global = tar::Pax::default();
    let mut links = BTreeMap::<Identity, Group>::new();
    // Charge retained names, link targets, and ordered-map overhead per
    // member. This bounds deferred metadata even on streams of tiny files.
    let mut budget = METADATA_LIMIT;
    let mut requests = selection::Requests::new(o);
    let mut pending_top = o.extraction.top.as_deref();
    while !requests.complete() {
        let next = if o.tar {
            tar::next(r, &mut global, failure, o)?
        } else {
            cpio::next(r, &mut fmt)?
        };
        let Some(mut e) = next else { break };
        e.validate()?;
        let selected = if o.tar {
            requests.select(&e)?.is_some()
        } else {
            o.files.is_empty()
                || o.files
                    .iter()
                    .any(|p| bu_walk::matches_bytes(p.name(), &e.name, false))
        };
        if o.op == b't' && selected {
            o.preview(&mut e)?;
            if o.incremental && o.display.detailed {
                if let Some(data) = &e.dumpdir {
                    tar::dumpdir::list(data, &mut o.messages())?;
                }
            }
        }
        if o.tar && (o.op == b't' || !selected) {
            skip_payload(o, r, file, e.stored)?;
            continue;
        }
        let mut body = Body {
            inner: r.take(e.stored),
            check: e.check.map(|_| 0),
        };
        // In newc the data may be carried by an unselected final alias.
        // Only publish a previously selected name in that case.
        let pending = if !selected && !o.tar && e.stored != 0 && e.nlink > 1 {
            links.get_mut(&e.id).and_then(|group| group.aliases.pop())
        } else {
            None
        };
        if o.op == b'x' && !o.verify && (selected || pending.is_some()) {
            let result = (|| -> Result<()> {
                let original =
                    (o.tar && o.verbose && !o.display.transformed).then(|| e.name.clone());
                let root_dir = e.kind() == DIR
                    && (o.incremental && e.dumpdir.is_some() || !e.xattrs.is_empty())
                    && o.strip == 0
                    && e.name
                        .split(|&c| c == b'/')
                        .all(|part| part.is_empty() || part == b".")
                    && e.name.contains(&b'.');
                e.name = match pending {
                    Some(alias) => alias,
                    None => clean(
                        &o.rewrite(std::mem::take(&mut e.name), 0)?,
                        o.strip,
                        o.absolute,
                    )?,
                };
                if e.hard {
                    e.link = clean(
                        &o.rewrite(std::mem::take(&mut e.link), 2)?,
                        o.strip,
                        o.absolute,
                    )?;
                    if e.link.is_empty() {
                        return Ok(());
                    }
                } else if e.kind() == SYM {
                    e.link = o.rewrite(std::mem::take(&mut e.link), 1)?
                }
                if let Some(dest) = root.as_mut() {
                    // An exact non-directory match is the leaf itself. Only
                    // a directory or a child needs the top directory opened.
                    if let Some(top) = pending_top {
                        if root_dir || !e.name.is_empty() && (e.name != top || e.kind() == DIR) {
                            dest.enter_top(top)?;
                            pending_top = None;
                        }
                    }
                    if !e.name.is_empty() && pending_top.is_none() {
                        o.extraction.relative(&mut e.name);
                        if e.name.is_empty() {
                            if e.kind() != DIR {
                                return Err(bad("member would replace extraction directory"));
                            }
                            e.name.push(b'.');
                        } else if o.extraction.keep_link {
                            let is_dir = e.kind() == DIR;
                            dest.resolve_links(&mut e.name, is_dir)?;
                        }
                    }
                    if e.hard {
                        o.extraction.relative(&mut e.link);
                        if o.extraction.keep_link {
                            dest.resolve_links(&mut e.link, false)?;
                        }
                    }
                }
                if root_dir && e.name.is_empty() {
                    if let Some(dest) = root {
                        if o.confirm("extract", b".")? {
                            if o.incremental {
                                dest.restore(o, &e)?;
                            }
                            dest.root_xattrs(o, &e);
                        }
                    }
                }
                if !e.name.is_empty() && o.confirm("extract", &e.name)? {
                    if o.verbose {
                        display::listing(
                            o,
                            &e,
                            e.header_block + 1,
                            original.as_deref().unwrap_or(&e.name),
                        )?;
                    }
                    let Some(dest) = root else {
                        return o.extraction.stream(o, &e, &mut body);
                    };
                    budget = budget
                        .checked_sub(charge(&e))
                        .ok_or_else(|| bad("extraction metadata limit exceeded"))?;
                    if !o.tar && e.nlink > 1 && e.kind() == FILE {
                        let group = links.entry(e.id).or_default();
                        link_group(dest, o, &mut e, group, &mut body)?
                    } else {
                        if o.tar {
                            // A previous directory's failure must not reject this member.
                            dest.restore_before(&e.name, failure);
                        }
                        dest.add(o, &e, &mut body)?
                    }
                }
                Ok(())
            })();
            // POSIX pax, Consequences of Errors. Drain rejected members
            // and complete the remaining directory and link work.
            if let Err(err) = result {
                failure.get_or_insert(err);
            }
        }
        io::copy(&mut body, &mut io::sink())?;
        if body.inner.limit() != 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if body.check != e.check {
            return Err(bad("cpio checksum mismatch"));
        }
        skip(r, pad(e.stored, fmt.unwrap_or(Format::Gnu).align()))?
    }
    if o.tar {
        requests.finish()?;
    }
    if let Some(dest) = root {
        // nlink includes names outside the archived subset. At the
        // trailer, a group with no data represents an empty inode.
        for mut group in links.into_values() {
            if let Some(mut e) = group.empty.take() {
                e.name = group
                    .aliases
                    .pop()
                    .ok_or_else(|| bad("missing cpio name"))?;
                e.nlink = 1;
                if let Err(err) = link_group(dest, o, &mut e, &mut group, &mut io::empty()) {
                    failure.get_or_insert(err);
                }
            }
        }
    }
    Ok(())
}
