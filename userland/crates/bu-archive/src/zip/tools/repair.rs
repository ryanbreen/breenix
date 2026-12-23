//! Repairs: a stub in front of an archive (-A and -J), and damage (-F and -FF).
use super::update::{Zip, NOT_FOUND};
use super::*;
use std::io::SeekFrom;

fn reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::UnexpectedEof => String::from("unexpected end of file"),
        _ => e.to_string(),
    }
}

impl Zip {
    /// -A and -J: work on a stub in front of the archive.
    pub(super) fn unstub(mut self) -> Result<u8> {
        let source = match Source::open(path(&self.name)) {
            Ok(source) => source,
            Err((_, e)) if e.kind() == io::ErrorKind::NotFound => return Err(self.absent()),
            Err((file, e)) => {
                let file = file.into_os_string().into_vec();
                return Err(self.report.fail_file(&e, NOT_FOUND, &file, 18));
            }
        };
        let (archive, shift, _) = Archive::open_with(source, true).map_err(|e| self.invalid(&e))?;
        self.archive = archive;
        if self.o.has("A") {
            self.offsets(shift)?;
        }
        if self.o.has("J") {
            self.archive.stub = 0;
        } else if shift == 0 {
            return Ok(0);
        }
        self.write(false)
    }
    fn offsets(&mut self, shift: u64) -> Result<()> {
        if shift == 0 {
            self.report
                .say(&[b"Zip entry offsets do not need adjusting\n"])
        } else {
            let text = format!("Zip entry offsets appear off by {shift} bytes - correcting...\n");
            self.report.say(&[text.as_bytes()])
        }
    }

    pub(super) fn repair(mut self) -> Result<u8> {
        if self.o.out.is_none() {
            self.report.warn(&[
                b"fix options -F and -FF require --out:\n                     zip -F indamagedarchive --out outfixedarchive",
            ])?;
            let reason: &[u8] = b"Invalid command arguments (fix options require --out)";
            return Err(self.report.fail(&[reason], 16));
        }
        let salvage = self.o.has("FF");
        self.report.say(&[if salvage {
            b"Fix archive (-FF) - salvage what can\n"
        } else {
            &b"Fix archive (-F) - assume mostly intact archive\n"[..]
        }])?;
        let source = match Source::open(path(&self.name)) {
            Ok(source) => source,
            // The volumes in front are lost. -FF can still read this one.
            Err((file, _)) if salvage && file != path(&self.name) => {
                Source::new(File::open(path(&self.name))?)?
            }
            Err((file, e)) => {
                if file == path(&self.name) {
                    self.report.warn(&[b"No .zip file found"])?;
                }
                let file = file.into_os_string().into_vec();
                return Err(self.report.fail_file(&e, NOT_FOUND, &file, 18));
            }
        };
        if salvage {
            // A second handle, since the archive below keeps the first.
            let again = Source::open(path(&self.name))
                .or_else(|_| File::open(path(&self.name)).and_then(Source::new))?;
            self.salvage(source, again)?;
            return self.write(false);
        }
        let (archive, shift, mismatched) = match Archive::open_with(source, true) {
            Ok(found) => found,
            Err(e) => {
                if e.to_string() == directory::MISSING_END {
                    self.report
                        .warn(&[b"bad archive - missing end signature"])?;
                    self.report
                        .warn(&[b"(If downloaded, was binary mode used?  If not, the"])?;
                    self.report
                        .warn(&[b" archive may be scrambled and not recoverable)"])?;
                } else {
                    self.report.warn(&[e.to_string().as_bytes()])?;
                }
                self.report.warn(&[b"Can't use -F to fix (try -FF)"])?;
                return Err(self
                    .report
                    .fail(&[b"Zip file structure invalid (", &self.name, b")"], 3));
            }
        };
        self.offsets(shift)?;
        self.archive = archive;
        for (i, item) in self.archive.items.iter().enumerate() {
            let name = &item.entry.name;
            self.report.say(&[b" copying: ", name, b"\n"])?;
            if mismatched.contains(&i) {
                self.report
                    .warn(&[b"Local Entry CRC does not match CD: ", name])?;
            }
        }
        self.write(false)
    }

    /// Ask whether volumes belong to an archive that lost its end record. No
    /// answer means that there are none.
    fn single(&mut self) -> Result<bool> {
        self.report
            .say(&[b"Is this a single-disk archive?  (y/n): "])?;
        let single = record::answer()?.is_none_or(|a| a.first().is_some_and(|b| b"yY".contains(b)));
        if single {
            self.report.say(&[b"  Assuming single-disk archive\n"])?;
        }
        Ok(single)
    }

    /// Collect every entry whose local header and data are whole, whatever
    /// the directory says, and take the rest from the directory if it's there.
    fn salvage(&mut self, first: Source, mut source: Source) -> Result<()> {
        let whole = Archive::open_with(first, true);
        let ended = !matches!(&whole, Err(e) if e.to_string() == directory::MISSING_END);
        if ended {
            self.report
                .say(&[b" Found end record (EOCDR) - says expect single disk archive\n"])?;
        } else {
            self.report.warn(&[
                b"Missing end (EOCDR) signature - either this archive\n                     is not readable or the end is damaged",
            ])?;
            if !self.single()? {
                let (volumes, next) = Source::gather(path(&self.name))?;
                if volumes.starts().len() == 1 {
                    let next = next.into_os_string().into_vec();
                    self.report.warn(&[b"could not find split: ", &next])?;
                }
                source = volumes;
            }
        }
        let len = source.len();
        self.report.say(&[b"Scanning for entries...\n"])?;
        let mut items: Vec<Item> = Vec::new();
        let mut directory = false;
        let mut at = 0;
        while let Some((found, kind)) = signature(&mut source, at)? {
            at = found + 4;
            match kind {
                Record::Local => match Member::salvage(&mut source, found, len) {
                    Ok(e) => {
                        at = e.offset + e.compressed;
                        let text = format!("  ({} bytes)\n", e.size);
                        self.report
                            .say(&[b" copying: ", &e.name, text.as_bytes()])?;
                        items.push(Item::original(e));
                    }
                    Err(e) => self
                        .report
                        .warn(&[b"reading local entry: ", reason(&e).as_bytes()])?,
                },
                Record::Central => {
                    if !std::mem::replace(&mut directory, true) {
                        self.report.say(&[b"Central Directory found...\n"])?;
                    }
                    // The directory knows what the local headers don't.
                    source.seek(SeekFrom::Start(found))?;
                    let c = match Member::central(&mut source, len - found) {
                        Ok(c) => c,
                        Err(e) => {
                            self.report
                                .warn(&[b"reading central directory: ", reason(&e).as_bytes()])?;
                            self.report
                                .warn(&[b"bad archive - error reading central directory"])?;
                            self.report.warn(&[b"skipping this entry..."])?;
                            continue;
                        }
                    };
                    let mine = |i: &&mut Item| {
                        i.entry.name == c.name && i.entry.creator == 0 && i.entry.size == c.size
                    };
                    if let Some(item) = items.iter_mut().find(mine) {
                        if item.entry.crc != c.crc {
                            let text = format!(
                                "local ({}) and cen ({}) crc mismatch",
                                item.entry.crc, c.crc
                            );
                            self.report.warn(&[text.as_bytes()])?;
                        }
                        let (offset, local) = (item.entry.offset, item.entry.local_extra);
                        item.entry = c;
                        (item.entry.offset, item.entry.local_extra) = (offset, local);
                    }
                }
                Record::End => {
                    let text = format!("EOCDR found ({:2} {found:6})...\n", 1);
                    self.report.say(&[text.as_bytes()])?;
                }
            }
        }
        self.archive = Archive {
            items,
            comment: whole.map(|w| w.0.comment).unwrap_or_default(),
            source: Some(source),
            ..Default::default()
        };
        Ok(())
    }
}

enum Record {
    Local,
    Central,
    End,
}
/// Find the next record at or after `at`.
fn signature(source: &mut Source, mut at: u64) -> Result<Option<(u64, Record)>> {
    loop {
        source.seek(SeekFrom::Start(at))?;
        let mut data = Vec::new();
        source.take(64 << 10).read_to_end(&mut data)?;
        for (i, w) in data.windows(4).enumerate() {
            let kind = match w {
                b"PK\x03\x04" => Record::Local,
                b"PK\x01\x02" => Record::Central,
                b"PK\x05\x06" => Record::End,
                _ => continue,
            };
            return Ok(Some((at + i as u64, kind)));
        }
        if data.len() < 4 {
            return Ok(None);
        }
        at += data.len() as u64 - 3;
    }
}
