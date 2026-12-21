//! GNU tar manual, Invoking GNU tar and Choosing Files and Names.
//! GNU cpio manual, Copy-in Mode and Copy-out Mode.
use super::*;
use filter::Codec;
use names::Transform;
use std::os::unix::ffi::OsStringExt;
use std::{collections::VecDeque, path::PathBuf, rc::Rc};

const LIST_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub struct Options {
    pub version: &'static str,
    pub xattrs: tar::xattrs::Policy,
    pub tar: bool,
    pub display: display::Display,
    pub progress: progress::Progress,
    pub blocking: tar::blocking::Blocking,
    pub volume: tar::volume::Config,
    pub compression: Option<Codec>,
    pub auto: bool,
    pub op: u8,
    pub archive: Vec<u8>,
    pub format: Option<Format>,
    pub dir: Rc<PathBuf>,
    pub files: Vec<selection::Operand>,
    pub seek: Option<bool>,
    pub restrict: bool,
    pub ordered: bool,
    pub occurrence: u64,
    pub omitted: bool,
    pub backup: extract::backup::Backup,
    pub selection: selection::Selection,
    pub rewrite: Vec<Transform>,
    pub strip: usize,
    pub absolute: bool,
    pub preserve: bool,
    pub extraction: extract::policy::Policy,
    pub numeric: bool,
    pub sparse: bool,
    pub verbose: bool,
    pub incremental: bool,
    pub snapshot: Option<PathBuf>,
    pub metadata: tar::metadata::Settings,
    pub parents: bool,
    pub times: bool,
    pub null: bool,
    pub(super) verbatim: bool,
    pub(super) no_unquote: bool,
    pub(super) has_list: bool,
    pub(super) list_error: Option<io::Error>,
    pub(super) operand_bytes: usize,
    pub dereference: bool,
    pub check_links: bool,
    pub ignore_failed: bool,
    pub no_device: bool,
    pub level: Option<i64>,
    pub warnings: reporting::Warnings,
    pub hard_dereference: bool,
    pub quiet: bool,
    pub verify: bool,
    pub renumber: bool,
    pub ignore_dev: bool,
    /// Write 2 as each directory's link count.
    pub ignore_dirnlink: bool,
    pub no_owner: bool,
    pub unconditional: bool,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}
fn fmt(value: &[u8], tar: bool) -> Result<Format> {
    use Format::*;
    Ok(match (tar, value) {
        (true, b"gnu" | b"oldgnu") => Gnu,
        (true, b"posix" | b"pax") => Pax,
        (true, b"ustar") => Ustar,
        (true, b"v7") => V7,
        (false, b"newc") => Newc,
        (false, b"crc") => Crc,
        (false, b"odc") => Odc,
        (false, b"bin") => Bin,
        _ => return Err(bad("unsupported archive format")),
    })
}
fn help(tar: bool, out: &mut bu_diag::Reports) {
    if tar {
        out.line(format_args!(
            "Usage: tar OPERATION [-f ARCHIVE] [OPTION]... [NAME]...
  -c create   -t list   -x unpack   -d compare with disk
  -r append   -u append newer files   -A append archives
  --delete remove named members   --test-label print or check a volume label
  -g FILE, --listed-incremental=FILE   track changes in FILE
  -G, --incremental   dump or restore directories without a snapshot
  -M, --multi-volume   use successive -f paths, then ask for the next volume
  -L N, --tape-length=N   switch after N KiB (or use a size suffix)
  -F COMMAND, --info-script=COMMAND, --new-volume-script=COMMAND
                       run COMMAND instead of prompting for a volume
  --volno-file=FILE    read and save the current volume number
  -V TEXT, --label=TEXT   write a label or require a matching label pattern
  -z gzip   -j bzip2   -J xz   --lzma   -Z compress
  -a   choose by output suffix. Named inputs are detected automatically.
  -I COMMAND, --use-compress-program=COMMAND   use COMMAND (add -d to read)
  --zstd                   use Zstandard compression
  --lzip, --lzop           run an external filter
  -C DIR   resolve following names under DIR     -v   show members
  -R, --block-number   label archive blocks    -w, --interactive   ask before copying
  --index-file=FILE   save the listing          --show-transformed-names   display rewrites
  --full-time   include seconds and fractions   --utc   list times in UTC
  --checkpoint[=N]   report every N records (default 10)
  --totals[=SIGNAL]   report bytes and speed at completion or on SIGNAL
  -b N, --blocking-factor=N   group N blocks of 512 bytes per record (default 20)
  --record-size=SIZE   set bytes per record, for example 32K
  -B, --read-full-records   combine short reads (automatic on standard input)
  -i, --ignore-zeros   read past zero blocks between archives
  -T LIST  read more names                       -X   read exclusion patterns
  --add-file=NAME   accept a name beginning with a dash
  --[no-]null   switch following lists between NUL and newline separators
  --[no-]verbatim-files-from   read list entries literally or interpret options
  --[no-]unquote   decode backslash escapes or keep them in input names
  --force-local   allow colons in local archive paths
  -K, --starting-file=NAME   begin with this request
  -s, --same-order, --preserve-order   match requests in sequence
  --occurrence[=N]   select copy N (default 1)   --show-omitted-dirs   report skips
  --seek, --no-seek   allow or disable skipping records by file offset
  --restrict   disable the shell at volume prompts
  -h, --dereference   follow input links   -l, --check-links   report missing links
  --ignore-failed-read   continue after source read errors with warnings
  --owner-map=FILE, --group-map=FILE   translate source IDs before applying defaults
  --exclude-ignore=FILE   load directory exclusions   --exclude-ignore-recursive=FILE
  --exclude-vcs-ignores   read Git, CVS, Bazaar, and Mercurial ignore files
  --[no-]check-device   compare or disregard snapshot devices   --level=0   start fresh
  -W, --verify   compare the written archive with files on disk
  --checkpoint-action=ACTION   run an action at each checkpoint
  --quoting-style=STYLE   format names   --[no-]quote-chars=BYTES   adjust escapes
  --warning=CLASS   select warnings   --show-defaults   print archive defaults
  --hard-dereference   store the data for each name of a linked file
  --exclude=GLOB   omit matches                  --transform=EXPR   rewrite names
  --[no-]wildcards   treat names as patterns (on by default for exclusions)
  --[no-]wildcards-match-slash   let patterns span path components
  --[no-]anchored   start at the first component   --[no-]ignore-case   fold case
  --[no-]recursion   include descendants         --one-file-system   stay on device
  -N DATE, --newer=DATE, --after-date=DATE   select changes since DATE
  --newer-mtime=DATE   compare modification times only
  --exclude-backups   omit editor backups and lock files
  --exclude-vcs   skip version control files
  --exclude-caches, --exclude-tag=FILE   keep only the tag in marked directories
  --exclude-caches-under, --exclude-tag-under=FILE   keep just the directory
  --exclude-caches-all, --exclude-tag-all=FILE   skip the directory too
  --strip-components=N   remove N leading parts on extraction
  --format=gnu|ustar|pax|v7   select output layout
  --owner=NAME[:ID], --group=NAME[:ID]   store names or numeric IDs
  --mode=MODE   set archived permissions using octal or symbolic changes
  --mtime=DATE   set member times   --clamp-mtime   only lower later times
  --sort=none|name|inode   order each directory during creation
  --pax-option=KEY=VALUE,...   control extended header records
  --remove-files   remove archived sources after successful output
  --atime-preserve[=replace|system]   restore access times or prevent updates
  -S, --sparse   find holes   --hole-detection=seek|raw   choose the method
  --sparse-version=0.0|0.1|1.0   choose a pax sparse layout
  --xattrs   save extended attributes in pax, restore user.* by default
  --xattrs-include=GLOB   select attribute names    --xattrs-exclude=GLOB   omit matches
  -p   restore permissions                       --numeric-owner   use IDs
  -k, --keep-old-files   report existing files   --skip-old-files   pass them by
  --keep-newer-files   keep files at least as recent as the archived copy
  --overwrite   write in place when safe         -U, --unlink-first   remove first
  --recursive-unlink   remove conflicting directory trees, including their contents
  --backup[=METHOD]   save replaced files (simple, numbered, or existing)
  --suffix=TEXT   set a simple backup ending   --one-top-level[=DIR]   contain extraction
  --keep-directory-symlink   retain safe directory links inside the destination
  --overwrite-dir   apply archived directory attributes
  --no-same-owner   use local ownership   --no-delay-directory-restore   finish subtrees early
  --no-xattrs, --no-acls, --no-selinux   leave these attributes disabled
  --[no-]ignore-command-error   ignore or check the status of each command
  --no-overwrite-dir   keep existing directory attributes
  --same-owner   restore ownership               --no-same-permissions   apply umask
  --delay-directory-restore   finish directory attributes at the end
  -m, --touch   use extraction time
  -O, --to-stdout   concatenate file data        --to-command=COMMAND   pipe each file"
        ))
    } else {
        out.line(format_args!(
            "Usage: cpio -o|-i|-t [OPTION]... [PATTERN]...
Create from a name list, unpack from stdin, or list an archive.
  -H bin|odc|newc|crc   select format     -0   read NUL-delimited names
  -d   make parents   -m   keep times    -v   show processed names
  --no-absolute-filenames   strip roots   -F FILE   use FILE as archive
  --ignore-dirnlink   record 2 links for each directory
  --reproducible   normalize inode and device numbers and directory links"
        ))
    }
}
impl Options {
    fn listed(&mut self, value: &[u8]) {
        self.incremental = true;
        self.snapshot = Some(path(value).to_owned());
    }

    fn compress(&mut self, codec: Codec) -> Result<()> {
        if self.compression.as_ref().is_some_and(|c| *c != codec) {
            return Err(bad("Conflicting compression options"));
        }
        self.compression = Some(codec);
        Ok(())
    }

    fn operation(&mut self, op: u8) -> Result<()> {
        if !self.tar && matches!((self.op, op), (b'x', b't') | (b't', b'x')) {
            self.op = b't'
        } else if self.op != 0 && self.op != op {
            return Err(bad("conflicting archive operations"));
        } else {
            self.op = op
        }
        Ok(())
    }
    fn operand(&mut self, mut name: Vec<u8>, literal: bool) -> Result<()> {
        if self.tar && !literal && !self.no_unquote {
            names::unquote(&mut name);
        }
        if self.tar {
            // Count input bytes and a separator per name. The first operand
            // after -C retains the directory shared by subsequent operands.
            let mut charge = name.capacity() + 1;
            if Rc::strong_count(&self.dir) == 1 {
                charge += self.dir.as_os_str().len();
            }
            self.operand_bytes = self
                .operand_bytes
                .checked_add(charge)
                .filter(|&size| size <= 2 * LIST_LIMIT)
                .ok_or_else(|| bad("file list too large"))?;
        }
        self.files
            .push(self.selection.operand(self.dir.clone(), name));
        Ok(())
    }
    fn list_flag(&mut self, key: &[u8]) -> bool {
        match key {
            b"null" | b"no-null" => {
                self.null = key == b"null";
                self.verbatim = self.null;
            }
            b"verbatim-files-from" => self.verbatim = true,
            b"no-verbatim-files-from" => self.verbatim = false,
            b"unquote" => self.no_unquote = false,
            b"no-unquote" => self.no_unquote = true,
            _ => return false,
        }
        true
    }
    fn names(&mut self, file: &[u8], exclude: bool) -> Result<()> {
        let mut input: Box<dyn Read> = if file == b"-" {
            self.display.stdin_used = true;
            Box::new(io::stdin().lock())
        } else {
            Box::new(std::fs::File::open(path(file))?)
        };
        let mut buf = vec![];
        input
            .by_ref()
            .take(LIST_LIMIT as u64 + 1)
            .read_to_end(&mut buf)?;
        if buf.len() > LIST_LIMIT {
            return Err(bad("file list too large"));
        }
        let delimiter = if self.null && !exclude { 0 } else { b'\n' };
        self.has_list |= !exclude;
        for (index, line) in buf.split(|&b| b == delimiter).enumerate() {
            if line.is_empty() {
                continue;
            }
            if line.len() > PATH_LIMIT {
                return Err(bad("file name too long"));
            }
            if exclude {
                self.selection.add_pattern(line.to_vec())
            } else if self.tar && !self.verbatim && line.starts_with(b"--") {
                let option = &line[2..];
                if let Some(name) = option.strip_prefix(b"add-file=") {
                    self.operand(name.to_vec(), false)?;
                } else if !self.list_flag(option) {
                    self.selection.list_option(option)?
                }
            } else if self.tar && !self.verbatim && line.starts_with(b"-") {
                // Only positional options belong in a list. For example,
                // -v here is an error even though it is valid on argv.
                if let Some(dir) = line
                    .strip_prefix(b"-C")
                    .map(<[u8]>::trim_ascii_start)
                    .filter(|dir| !dir.is_empty())
                {
                    Rc::make_mut(&mut self.dir).push(path(dir));
                } else {
                    let location = [file, b":", (index + 1).to_string().as_bytes()].concat();
                    self.list_error =
                        Some(tar::edit::operand_error(&location, "unrecognized option")?);
                }
            } else {
                self.operand(line.to_vec(), self.verbatim)?
            }
        }
        Ok(())
    }
    fn file(&mut self, name: Vec<u8>) -> Result<()> {
        if self.tar {
            if self.volume.add_file(&name) {
                return Ok(());
            }
        } else {
            tar::volume::local(&name)?;
        }
        self.archive = name;
        Ok(())
    }
    pub fn parse(
        tar: bool,
        version: &'static str,
        argv: impl Iterator<Item = std::ffi::OsString>,
        out: &mut bu_diag::Reports,
    ) -> Result<Option<Self>> {
        let mut o = Self {
            version,
            tar,
            dir: Rc::new(PathBuf::from(".")),
            archive: b"-".to_vec(),
            ..Self::default()
        };
        let mut args: VecDeque<_> = argv.skip(1).map(|s| s.into_vec()).collect();
        let mut start = None;
        let mut first = true;
        let mut literal = false;
        while let Some(word) = args.pop_front() {
            let old = first && tar && !word.starts_with(b"-");
            first = false;
            if literal || word == b"-" || (!old && !word.starts_with(b"-")) {
                o.operand(word, false)?;
                continue;
            }
            if word == b"--" {
                literal = true;
                continue;
            }
            if let Some(long) = word.strip_prefix(b"--") {
                let mut pieces = long.splitn(2, |&b| b == b'=');
                let key = pieces.next().unwrap_or_default();
                let mut inline = pieces.next();
                let mut arg = || {
                    inline
                        .take()
                        .map(<[u8]>::to_vec)
                        .or_else(|| args.pop_front())
                        .ok_or_else(|| bad("option requires an argument"))
                };
                match key {
                    b"help" => {
                        help(tar, out);
                        return Ok(None);
                    }
                    b"version" => {
                        let name = if tar { "tar" } else { "cpio" };
                        out.line(format_args!("{}", bu_diag::version_line(name, version)));
                        return Ok(None);
                    }
                    b"create" => o.operation(b'c')?,
                    b"extract" => o.operation(b'x')?,
                    b"list" => o.operation(b't')?,
                    b"append" if tar => o.operation(b'r')?,
                    b"update" if tar => o.operation(b'u')?,
                    b"concatenate" | b"catenate" if tar => o.operation(b'A')?,
                    b"compare" | b"diff" if tar => o.operation(b'd')?,
                    b"delete" if tar => o.operation(tar::DELETE)?,
                    b"test-label" if tar => o.operation(tar::TEST_LABEL)?,
                    b"verbose" => o.verbose(),
                    b"listed-incremental" if tar => o.listed(&arg()?),
                    b"incremental" if tar => o.incremental = true,
                    b"file" => o.file(arg()?)?,
                    b"seek" | b"no-seek" if tar => o.seek = Some(key == b"seek"),
                    b"restrict" if tar => o.restrict = true,
                    b"starting-file" if tar => start = Some(arg()?),
                    b"same-order" | b"preserve-order" if tar => o.ordered = true,
                    b"show-omitted-dirs" if tar => o.omitted = true,
                    b"occurrence" if tar => {
                        use bu_bytes::ByteSlice;
                        let n = inline.take().unwrap_or(b"1");
                        o.occurrence = digits(n, 10).map_err(|_| {
                            io::Error::other(format!(
                                "{}: Invalid number\ntar: Error is not recoverable: exiting now",
                                n.diagnostic()
                            ))
                        })?;
                    }
                    b"backup" if tar => o.backup.method(inline.take())?,
                    b"suffix" if tar => o.backup.suffix(arg()?)?,
                    b"one-top-level" if tar => {
                        o.extraction.top = Some(inline.take().unwrap_or_default().to_vec())
                    }
                    b"no-xattrs" if tar => o.xattrs.enabled = false,
                    // Neither backend is available. Positive requests
                    // still get the explicit unsupported-backend errors below.
                    b"no-acls" | b"no-selinux" if tar => {}
                    b"same-owner" | b"no-same-owner" if tar => {
                        o.no_owner = key == b"no-same-owner";
                        o.extraction.same_owner = !o.no_owner;
                    }
                    b"force-local" if tar => o.volume.force_local = true,
                    b"dereference" if tar => o.dereference = true,
                    b"check-links" if tar => o.check_links = true,
                    b"ignore-failed-read" if tar => o.ignore_failed = true,
                    b"check-device" | b"no-check-device" if tar => {
                        o.no_device = key == b"no-check-device"
                    }
                    b"level" if tar => {
                        o.level = Some(
                            std::str::from_utf8(&arg()?)
                                .ok()
                                .and_then(|s| s.parse().ok())
                                .ok_or_else(|| {
                                    tar::metadata::usage("Invalid incremental level value")
                                })?,
                        );
                    }
                    b"verify" if tar => o.verify = true,
                    b"checkpoint-action" if tar => o.progress.action(arg()?)?,
                    b"warning" if tar => o.warnings.set(&arg()?)?,
                    b"quoting-style" if tar => o.display.quote.style(&arg()?)?,
                    b"quote-chars" | b"no-quote-chars" if tar => {
                        o.display.quote.chars(&arg()?, key == b"quote-chars")
                    }
                    b"show-defaults" if tar => {
                        // GNU 1.35 defaults capture. Remote program names are
                        // informational only. Remote transport remains disabled.
                        out.line(format_args!(
                            "--format=gnu -f- -b{} --quoting-style=escape \
                             --rmt-command=/usr/sbin/rmt --rsh-command=/usr/bin/rsh",
                            tar::blocking::Blocking::default().size / 512
                        ));
                        return Ok(None);
                    }
                    b"exclude-ignore" | b"exclude-ignore-recursive" if tar => {
                        o.selection.ignore(key, arg()?)?
                    }
                    b"hard-dereference" if tar => o.hard_dereference = true,
                    b"multi-volume" if tar => o.volume.multi = true,
                    b"tape-length" if tar => o.volume.length(&arg()?)?,
                    b"info-script" | b"new-volume-script" if tar => o.volume.script(arg()?),
                    b"volno-file" if tar => o.volume.counter = Some(arg()?),
                    b"label" if tar => o.volume.label = Some(arg()?),
                    b"format" => o.format = Some(fmt(&arg()?, tar)?),
                    b"xattrs" | b"xattrs-include" | b"xattrs-exclude" if tar => {
                        o.xattrs.enabled = true;
                        o.format = Some(Format::Pax);
                        match key {
                            b"xattrs-include" => o.xattrs.include.push(arg()?),
                            b"xattrs-exclude" => o.xattrs.exclude.push(arg()?),
                            _ => {}
                        }
                    }
                    b"directory" => Rc::make_mut(&mut o.dir).push(path(&arg()?)),
                    b"auto-compress" if tar => o.auto = true,
                    b"no-auto-compress" if tar => o.auto = false,
                    b"gzip" | b"gunzip" | b"ungzip" if tar => o.compress(Codec::Gzip)?,
                    b"bzip2" if tar => o.compress(Codec::Bzip)?,
                    b"xz" if tar => o.compress(Codec::Xz)?,
                    b"lzma" if tar => o.compress(Codec::Lzma)?,
                    b"compress" | b"uncompress" if tar => o.compress(Codec::Compress)?,
                    b"zstd" if tar => o.compress(Codec::Zstd)?,
                    b"lzip" | b"lzop" if tar => o.compress(Codec::Program(key.to_vec()))?,
                    b"use-compress-program" if tar => o.compress(Codec::Program(arg()?))?,
                    b"checkpoint" if tar => o.progress.checkpoint(inline.take())?,
                    b"blocking-factor" if tar => o.blocking.factor(&arg()?)?,
                    b"record-size" if tar => o.blocking.record_size(&arg()?)?,
                    b"read-full-records" if tar => o.blocking.full = true,
                    b"ignore-zeros" if tar => o.blocking.ignore_zeros = true,
                    b"totals" if tar => o.progress.totals(inline.take())?,
                    b"index-file" if tar => o.display.index = Some(arg()?),
                    b"block-number" if tar => o.display.blocks = true,
                    b"show-transformed-names" | b"show-stored-names" if tar => {
                        o.display.transformed = true
                    }
                    b"utc" if tar => o.display.utc = true,
                    b"full-time" if tar => o.display.full_time = true,
                    b"interactive" | b"confirmation" if tar => o.display.interactive = true,
                    b"numeric-owner" if tar => o.numeric = true,
                    b"absolute-names" if tar => o.absolute = true,
                    b"same-permissions" | b"preserve-permissions" if tar => o.preserve = true,
                    b"no-same-permissions" if tar => {
                        o.preserve = false;
                        o.extraction.mask = true;
                    }
                    b"to-command" if tar => o.extraction.command = Some(arg()?),
                    _ if tar && o.extraction.flag(key)? => {}
                    b"strip-components" if tar => o.strip = number(digits(&arg()?, 10)?)?,
                    b"exclude" if tar => o.selection.exclude(arg()?),
                    b"exclude-tag" | b"exclude-tag-all" | b"exclude-tag-under" if tar => {
                        o.selection.tag(key, arg()?)?
                    }
                    b"one-file-system" if tar => o.selection.one_fs = true,
                    b"newer" | b"after-date" | b"newer-mtime" if tar => {
                        o.selection.date(arg()?, key == b"newer-mtime")?
                    }
                    _ if tar && o.selection.flag(key) => {}
                    _ if tar && o.list_flag(key) => {}
                    b"add-file" if tar => o.operand(arg()?, false)?,
                    b"files-from" if tar => o.names(&arg()?, false)?,
                    b"exclude-from" if tar => o.names(&arg()?, true)?,
                    b"transform" | b"xform" if tar => o.rewrite.extend(Transform::parse(&arg()?)?),
                    b"sparse" if tar => o.sparse = true,
                    b"owner" | b"group" | b"owner-map" | b"group-map" | b"mode" | b"mtime"
                    | b"sort" | b"pax-option" | b"hole-detection" | b"sparse-version"
                        if tar =>
                    {
                        o.metadata_option(key, arg()?)?
                    }
                    b"clamp-mtime" if tar => o.metadata.clamp(),
                    b"remove-files" if tar => o.metadata.remove_files(),
                    b"atime-preserve" if tar => o.metadata.preserve(inline.take())?,
                    b"acls" => return Err(bad("ACLs are not supported")),
                    b"selinux" => return Err(bad("SELinux are not supported")),
                    b"rmt-command" | b"rsh-command" => {
                        return Err(bad("remote archives (rmt) are not supported"))
                    }
                    b"null" if !tar => o.null = true,
                    b"make-directories" if !tar => o.parents = true,
                    b"preserve-modification-time" if !tar => o.times = true,
                    b"no-absolute-filenames" if !tar => o.absolute = false,
                    b"quiet" if !tar => o.quiet = true,
                    b"only-verify-crc" if !tar => o.verify = true,
                    b"no-preserve-owner" if !tar => o.no_owner = true,
                    b"unconditional" if !tar => o.unconditional = true,
                    b"renumber-inodes" if !tar => o.renumber = true,
                    b"ignore-devno" if !tar => o.ignore_dev = true,
                    b"ignore-dirnlink" if !tar => o.ignore_dirnlink = true,
                    b"reproducible" if !tar => {
                        o.ignore_dev = true;
                        o.ignore_dirnlink = true;
                        o.renumber = true
                    }
                    _ => return Err(bad("unsupported archive option")),
                }
                if inline.is_some() {
                    return Err(bad("unexpected option value"));
                }
                continue;
            }
            let flags = &word[usize::from(!old)..];
            for (i, &c) in flags.iter().enumerate() {
                let takes = if tar {
                    b"fCTXHINgbLFVK".contains(&c)
                } else {
                    b"HDFIOR".contains(&c)
                };
                let mut arg = || {
                    if !old && i + 1 < flags.len() {
                        Ok(flags[i + 1..].to_vec())
                    } else {
                        args.pop_front().ok_or_else(|| bad("missing argument"))
                    }
                };
                match (tar, c) {
                    (true, b'c') | (false, b'o') => o.operation(b'c')?,
                    (true, b'r' | b'u' | b'A' | b'd') => o.operation(c)?,
                    (true, b'x') | (false, b'i') => o.operation(b'x')?,
                    (_, b't') => o.operation(b't')?,
                    (_, b'v') => o.verbose(),
                    (true, b'g') => o.listed(&arg()?),
                    (true, b'h') => o.dereference = true,
                    (true, b'l') => o.check_links = true,
                    (true, b'W') => o.verify = true,
                    (true, b'G') => o.incremental = true,
                    (true, b'M') => o.volume.multi = true,
                    (true, b'L') => o.volume.length(&arg()?)?,
                    (true, b'F') => o.volume.script(arg()?),
                    (true, b'V') => o.volume.label = Some(arg()?),
                    (true, b'f') | (false, b'F' | b'I' | b'O') => o.file(arg()?)?,
                    (true, b'C') | (false, b'D') => Rc::make_mut(&mut o.dir).push(path(&arg()?)),
                    (_, b'H') => o.format = Some(fmt(&arg()?, tar)?),
                    (true, b'a') => o.auto = true,
                    (true, b'z') => o.compress(Codec::Gzip)?,
                    (true, b'j') => o.compress(Codec::Bzip)?,
                    (true, b'J') => o.compress(Codec::Xz)?,
                    (true, b'Z') => o.compress(Codec::Compress)?,
                    (true, b'I') => o.compress(Codec::Program(arg()?))?,
                    (true, b'R') => o.display.blocks = true,
                    (true, b'b') => o.blocking.factor(&arg()?)?,
                    (true, b'B') => o.blocking.full = true,
                    (true, b'i') => o.blocking.ignore_zeros = true,
                    (true, b'w') => o.display.interactive = true,
                    (true, b'p') => o.preserve = true,
                    (true, b'k') => o.extraction.existing("keep-old-files")?,
                    (true, b'U') => o.extraction.existing("unlink-first")?,
                    (true, b'm') => o.extraction.touch = true,
                    (true, b'O') => o.extraction.stdout = true,
                    (true, b'P') => o.absolute = true,
                    (true, b'S') => o.sparse = true,
                    (true, b'T' | b'X') => o.names(&arg()?, c == b'X')?,
                    (true, b'K') => start = Some(arg()?),
                    (true, b's') => o.ordered = true,
                    (true, b'N') => o.selection.date(arg()?, false)?,
                    (false, b'0') => o.null = true,
                    (false, b'd') => o.parents = true,
                    (false, b'm') => o.times = true,
                    (false, b'u') => o.unconditional = true,
                    (false, b'c') => o.format = Some(Format::Odc),
                    (false, b'R') => {
                        let v = arg()?;
                        let mut fields = v.splitn(2, |&c| c == b':');
                        o.uid = Some(number(digits(fields.next().unwrap_or_default(), 10)?)?);
                        if let Some(gid) = fields.next() {
                            o.gid = Some(number(digits(gid, 10)?)?)
                        }
                    }
                    _ => return Err(bad("unsupported archive option")),
                }
                if takes && !old {
                    break;
                }
            }
        }
        if o.op == 0 {
            return Err(bad("choose an archive operation"));
        }
        if tar {
            let incompatible = |key: &str| {
                io::Error::other(format!(
                    "'--{key}' cannot be used with '-{}'\n{}",
                    if o.op == tar::DELETE {
                        'D'
                    } else {
                        o.op as char
                    },
                    tar::blocking::USAGE
                ))
            };
            if o.verify {
                if !matches!(o.op, b'c' | b'r' | b'u' | b'A' | tar::DELETE) {
                    return Err(incompatible("verify"));
                }
                if o.volume.multi {
                    return Err(tar::metadata::usage("Cannot verify multi-volume archives"));
                }
                if o.compression.is_some() || o.auto && filter::suffix(&o.archive).is_some() {
                    return Err(tar::metadata::usage("Cannot verify compressed archives"));
                }
                if o.archive == b"-" {
                    return Err(bad("Cannot verify stdin/stdout archive\ntar: Error is not recoverable: exiting now"));
                }
            }
            if o.level.is_some_and(|n| n >= 0) && o.snapshot.is_none() {
                eprintln!("tar: --level is meaningless without --listed-incremental");
            }
            if let Some(name) = start {
                if !matches!(o.op, b't' | b'x' | b'd') {
                    return Err(incompatible("starting-file"));
                }
                o.files.insert(0, o.selection.operand(o.dir.clone(), name));
                o.ordered = true;
            }
            if o.occurrence != 0 {
                if !matches!(o.op, b't' | b'x' | b'd' | tar::DELETE) {
                    return Err(incompatible("occurrence"));
                }
                if o.files.is_empty() {
                    return Err(io::Error::other(format!(
                        "--occurrence is meaningless without a file list\n{}",
                        tar::blocking::USAGE
                    )));
                }
            }
            o.extraction.resolve_top(&o.archive, o.absolute)?;
        }
        if o.xattrs.enabled && matches!(o.op, b'c' | b'r' | b'u') && o.format != Some(Format::Pax) {
            return Err(bad("--xattrs can be used only on POSIX archives\nTry 'tar --help' or '/usr/bin/tar --usage' for more information."));
        }
        if o.incremental && o.op == b'c' && matches!(o.format, Some(Format::V7 | Format::Ustar)) {
            return Err(bad("GNU features wanted on incompatible archive format\nTry 'tar --help' or '/usr/bin/tar --usage' for more information."));
        }
        if o.op == b'c' {
            if !tar {
                o.names(b"-", false)?
            } else if o.files.is_empty() && !o.has_list {
                return Err(bad("refusing to create an empty archive"));
            }
        }
        if tar {
            if o.blocking.size == 0 {
                return Err(bad(
                    "Invalid value for record_size\ntar: Error is not recoverable: exiting now",
                ));
            }
            o.xattrs.quiet = !o.warn("xattr-write", true);
            o.finish_metadata()?;
            o.volume.validate(&o)?;
            o.selection.finish(o.verbose || o.op == b't')?;
        }
        Ok(Some(o))
    }
}
