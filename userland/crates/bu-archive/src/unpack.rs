use super::*;
use extract::{clean, Root};
use std::collections::BTreeMap;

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

pub fn run<R: Read>(o: &Options, r: &mut Input<R>) -> Result<()> {
    let mut root = if o.op == b'x' && !o.verify {
        Some(Root::new(&o.dir, o)?)
    } else {
        None
    };
    let mut failure = None;
    let stream = members(o, r, &mut root, &mut failure);
    // Finalize completed members even if the next header or body was short.
    let finish = root.map_or(Ok(()), Root::finish);
    if stream.is_ok() && finish.is_ok() && !o.tar && !o.quiet {
        cpio::blocks(r.pos)
    }
    failure.map_or(Ok(()), Err).and(stream).and(finish)
}

fn members<R: Read>(
    o: &Options,
    r: &mut Input<R>,
    root: &mut Option<Root>,
    failure: &mut Option<io::Error>,
) -> Result<()> {
    let mut fmt = o.format;
    let mut global = tar::Pax::default();
    let mut links = BTreeMap::<Identity, Group>::new();
    // Charge retained names, link targets, and ordered-map overhead per
    // member. This bounds deferred metadata even on streams of tiny files.
    let mut budget = METADATA_LIMIT;
    loop {
        let next = if o.tar {
            tar::next(r, &mut global, failure, o)?
        } else {
            cpio::next(r, &mut fmt)?
        };
        let Some(mut e) = next else { break };
        e.validate()?;
        let selected = (o.files.is_empty()
            || o.files.iter().any(|(_, p)| {
                if o.tar {
                    e.name == *p
                        || e.name
                            .strip_prefix(&p[..])
                            .is_some_and(|rest| rest.starts_with(b"/"))
                } else {
                    bu_walk::matches_bytes(p, &e.name, false)
                }
            }))
            && !o.excluded(&e.name);
        let data_block = r.pos / 512;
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
        if selected || pending.is_some() {
            if o.op == b't' {
                o.preview(&mut e)?
            }
            if let Some(dest) = root {
                let result = (|| -> Result<()> {
                    let original =
                        (o.tar && o.verbose && !o.display.transformed).then(|| e.name.clone());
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
                    if !e.name.is_empty() && o.confirm("extract", &e.name)? {
                        budget = budget
                            .checked_sub(charge(&e))
                            .ok_or_else(|| bad("extraction metadata limit exceeded"))?;
                        if o.verbose {
                            display::listing(
                                o,
                                &e,
                                data_block,
                                original.as_deref().unwrap_or(&e.name),
                            )?;
                        }
                        if !o.tar && e.nlink > 1 && e.kind() == FILE {
                            let group = links.entry(e.id).or_default();
                            link_group(dest, o, &mut e, group, &mut body)?
                        } else {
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
