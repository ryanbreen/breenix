//! filefrag(8): report how a file's blocks are laid out, from FIEMAP, or from
//! FIBMAP when FIEMAP is unsupported or -B asks for it (Breenix need K36).
//!
//! Breenix answers FIEMAP on BreenFS only, with FIEMAP_FLAG_SYNC as its one
//! request flag; any other flag (-x, -P) gets EBADR. Its FIBMAP is root's
//! alone, as on Linux. The ext4 extent status cache (-E) and its pre-load
//! (-P) exist only on Linux's ext4; elsewhere they report the refusal.
//! The output layout follows e2fsprogs 1.47.2's filefrag as observed in the
//! pinned capture image on loop-mounted ext4 and btrfs images.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::storage::{self, fiemap, Extent};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::ExitCode,
};

const USAGE: &str = "Usage: filefrag [-b[SIZE]] [-BeEkPsvVxX] FILE...\n";
const ENOTTY: i32 = 25;
const EPERM: i32 = 1;
// Linux and Breenix; the other hosts answer these requests with ENOTTY.
const EOPNOTSUPP: i32 = 95;

const OPTIONS: &[Spec] = &[
    Spec::new("", Some('b'), Arg::Optional),
    Spec::short_only("bmap", 'B'),
    Spec::short_only("extents", 'e'),
    Spec::short_only("cache", 'E'),
    Spec::short_only("kilobytes", 'k'),
    Spec::short_only("preload", 'P'),
    Spec::short_only("sync", 's'),
    Spec::short_only("verbose", 'v'),
    Spec::short_only("program-version", 'V'),
    Spec::short_only("xattr", 'x'),
    Spec::short_only("hex", 'X'),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const HELP: &str = "Usage: filefrag [-b[SIZE]] [-BeEkPsvVxX] FILE...
Report how each FILE's blocks are laid out on its filesystem.
  -bSIZE  count in SIZE-byte blocks (K, M, or G suffix, at most 1G);
          -b alone means 1024
  -B      use FIBMAP rather than FIEMAP
  -e      print each extent (as -v does for FIEMAP)
  -E      print ext4's extent status cache
  -k      count in 1024-byte blocks
  -P      pre-load ext4's extent status cache
  -s      sync the file first
  -v      print the filesystem, the size, and each extent
  -V      print the version; twice, also the extent flags understood
  -x      map extended attributes rather than data
  -X      print block numbers in hexadecimal
      --help     display this help
      --version  display the version
";

/// Extent flag names in bit order, as -VV lists them and rows print them.
const FLAG_NAMES: [(u32, &str); 11] = [
    (0x1, "last"),
    (0x2, "unknown_loc"),
    (0x4, "delalloc"),
    (0x8, "encoded"),
    (0x80, "encrypted"),
    (0x100, "not_aligned"),
    (0x200, "inline"),
    (0x400, "tail_packed"),
    (0x800, "unwritten"),
    (0x1000, "merged"),
    (0x2000, "shared"),
];

/// The bit ext4's extent status cache (-E) sets on a hole, read back from
/// the request in the observation image (fe_flags 0x8000001 on the last
/// entry, which the reference prints as `last,hole,eof`).
const STATUS_HOLE: u32 = 0x0800_0000;

#[derive(Default, Clone, Copy)]
pub struct Settings {
    /// Output block size; 0 means the filesystem's.
    pub block: u64,
    pub bmap: bool,
    pub extents: bool,
    pub cache: bool,
    pub preload: bool,
    pub sync: bool,
    pub verbose: bool,
    pub xattr: bool,
    pub hex: bool,
}

/// `-bSIZE`: a count with an optional K, M, or G (either case). Like the
/// reference, text that is not a number counts as 0, the filesystem's size.
pub fn block_size(text: &[u8]) -> u64 {
    let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
    let mut value: u64 = std::str::from_utf8(&text[..digits])
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let shift = match text.get(digits).map(u8::to_ascii_uppercase) {
        Some(b'K') => 10,
        Some(b'M') => 20,
        Some(b'G') => 30,
        _ => 0,
    };
    value = value.saturating_mul(1 << shift);
    value
}

/// The layout of the extent rows: block units and column widths.
pub struct Table {
    pub size: u64,
    /// Bytes per printed block.
    pub block: u64,
    pub logical_width: usize,
    pub physical_width: usize,
    pub hex: bool,
}

/// What the rows have counted so far.
#[derive(Default)]
pub struct Tally {
    pub printed: u32,
    pub extents: u32,
    last_logical: Option<u64>,
    last_physical: Option<u64>,
}

impl Table {
    fn number(&self, n: u64, width: usize) -> String {
        if self.hex {
            format!("{n:>width$x}")
        } else {
            format!("{n:>width$}")
        }
    }

    pub fn header(&self) -> String {
        format!(
            " ext:{:>lw$}{:>pw$} length:   expected: flags:\n",
            "logical_offset:",
            "physical_offset:",
            lw = 2 * self.logical_width + 4,
            pw = 2 * self.physical_width + 4,
        )
    }

    /// One row, and whether it starts a new run on the device.
    pub fn row(&self, e: &Extent, tally: &mut Tally) -> String {
        let block = if e.flags & fiemap::NOT_ALIGNED != 0 { 1 } else { self.block };
        let start = e.logical / block;
        let end = (e.logical + e.length).saturating_sub(1) / block;
        // A hole from the status cache has no place on the device either.
        let placeless = e.flags & (fiemap::UNKNOWN | STATUS_HOLE) != 0;
        let (pstart, pend, length) = if placeless {
            (0, 0, 0)
        } else {
            (
                e.physical / block,
                (e.physical + e.length).saturating_sub(1) / block,
                e.length / block,
            )
        };
        let next_logical = tally.last_logical.map_or(0, |l| l + 1);
        let next_physical = tally.last_physical.map_or(0, |p| p + 1);
        let expected = (next_physical + start).saturating_sub(next_logical);
        if tally.printed == 0 || (e.flags & fiemap::UNKNOWN == 0 && expected != pstart) {
            tally.extents += 1;
        }
        let mut line = format!(
            "{:4}: {}..{}: {}..{}: {:6}:",
            tally.printed,
            self.number(start, self.logical_width),
            self.number(end, self.logical_width),
            self.number(pstart, self.physical_width),
            self.number(pend, self.physical_width),
            length,
        );
        if expected != 0 && expected != pstart && !placeless {
            line.push(' ');
            line.push_str(&self.number(expected, 10));
            line.push(':');
        } else {
            line.push_str(&" ".repeat(12));
        }
        let mut names: Vec<&str> = FLAG_NAMES
            .iter()
            .filter(|&&(bit, _)| e.flags & bit != 0)
            .map(|&(_, name)| name)
            .collect();
        if e.flags & STATUS_HOLE != 0 {
            names.push("hole");
        }
        if !names.is_empty() {
            line.push(' ');
            line.push_str(&names.join(","));
        }
        // The reference appends ",eof" as is, so with no other flag the
        // column reads ",eof" with no space before it (observed with -E).
        if e.logical + e.length >= self.size {
            line.push_str(",eof");
        }
        line.push('\n');
        tally.printed += 1;
        tally.last_logical = Some(end);
        tally.last_physical = Some(pend);
        line
    }
}

fn digits(n: u64, hex: bool) -> usize {
    if hex {
        format!("{n:x}").len()
    } else {
        n.to_string().len()
    }
}

/// `File size of NAME is N (B blocks of S bytes)`.
pub fn size_line(name: &[u8], size: u64, fs_block: u64, block: u64) -> Vec<u8> {
    let blocks = size.div_ceil(fs_block.max(1)) * fs_block / block.max(1);
    let mut line = b"File size of ".to_vec();
    line.extend_from_slice(name);
    line.extend_from_slice(
        format!(
            " is {size} ({blocks} block{} of {block} bytes)\n",
            if blocks == 1 { "" } else { "s" }
        )
        .as_bytes(),
    );
    line
}

pub fn count_line(name: &[u8], extents: u32) -> Vec<u8> {
    let mut line = name.to_vec();
    line.extend_from_slice(
        format!(": {extents} extent{} found\n", if extents == 1 { "" } else { "s" }).as_bytes(),
    );
    line
}

/// A failure for one file: the message and the exit status it leaves.
struct Failure(Vec<u8>, u8);

fn failure(name: &[u8], text: &str, status: u8) -> Failure {
    let mut line = name.to_vec();
    line.extend_from_slice(b": ");
    line.extend_from_slice(text.as_bytes());
    line.push(b'\n');
    Failure(line, status)
}

fn errno(e: &io::Error) -> u8 {
    e.raw_os_error().map_or(1, |n| n.clamp(1, 255) as u8)
}

struct Reporter<W> {
    out: W,
    settings: Settings,
}

impl<W: Write> Reporter<W> {
    fn file(&mut self, path: &OsStr) -> io::Result<Result<(), Failure>> {
        let name = path.as_bytes();
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) => {
                let text = format!("open: {}\n", bu_diag::file_error(&e));
                return Ok(Err(Failure(text.into_bytes(), errno(&e))));
            }
        };
        let fs = match bu_sys::fstatfs(file.as_fd()) {
            Ok(s) => s,
            Err(e) => {
                let text = format!("fstatfs: {}\n", bu_diag::file_error(&e));
                return Ok(Err(Failure(text.into_bytes(), errno(&e))));
            }
        };
        let size = file.metadata()?.len();
        let fs_block = match storage::block_size(&file) {
            Ok(b) if b > 0 => u64::from(b),
            _ => fs.f_bsize.max(1) as u64,
        };
        let block = if self.settings.block == 0 { fs_block } else { self.settings.block };
        // -e and -E print the same opening lines as -v (observed).
        let verbose = self.settings.verbose || self.settings.extents || self.settings.cache;
        if self.settings.sync {
            // FIEMAP also asks for a sync; FIBMAP has no flag for it.
            if let Err(e) = file.sync_all() {
                let text = format!("fsync: {}\n", bu_diag::file_error(&e));
                return Ok(Err(Failure(text.into_bytes(), errno(&e))));
            }
        }
        if verbose {
            writeln!(self.out, "Filesystem type is: {:x}", fs.f_type as u64)?;
            self.out.write_all(&size_line(name, size, fs_block, block))?;
        }
        let total_blocks = fs.f_blocks.saturating_mul(fs.f_frsize.max(fs.f_bsize).max(1) as u64);
        let table = Table {
            size,
            block,
            // The status cache ends with a hole to block 4294967294, and
            // the reference sizes the column for it (observed).
            logical_width: if self.settings.cache {
                10
            } else {
                digits(size / block, self.settings.hex).max(8)
            },
            physical_width: digits(total_blocks / block, self.settings.hex).max(10),
            hex: self.settings.hex,
        };
        if !self.settings.bmap {
            match self.extents(&file, &table) {
                Ok(extents) => {
                    self.out.write_all(&count_line(name, extents))?;
                    return Ok(Ok(()));
                }
                // FIBMAP maps only data, so it cannot answer for the
                // attributes; the refusal stands. Observed: `filefrag -x`
                // on tmpfs prints this line, then a lone space with no
                // newline, and exits 95.
                Err(e) if self.settings.xattr => {
                    let text = format!("FS_IOC_FIEMAP: {}", bu_diag::file_error(&e));
                    let Failure(mut line, status) = failure(name, &text, errno(&e));
                    line.push(b' ');
                    return Ok(Err(Failure(line, status)));
                }
                Err(e) if matches!(e.raw_os_error(), Some(ENOTTY) | Some(EOPNOTSUPP)) => {}
                Err(e) => {
                    let text = format!("FIEMAP failed: {}", bu_diag::file_error(&e));
                    return Ok(Err(failure(name, &text, errno(&e))));
                }
            }
        }
        match self.blocks(&file, size, fs_block, &table) {
            Ok(extents) => {
                self.out.write_all(&count_line(name, extents))?;
                Ok(Ok(()))
            }
            Err(e) if e.raw_os_error() == Some(EPERM) => {
                Ok(Err(failure(name, "FIBMAP requires root privileges", 1)))
            }
            Err(e) => {
                let what = if self.settings.bmap { "FIBMAP unsupported" } else { "FIBMAP/FIEMAP unsupported" };
                Ok(Err(failure(name, what, errno(&e))))
            }
        }
    }

    /// Print and count the extents from FIEMAP (or the status cache).
    fn extents(&mut self, file: &File, table: &Table) -> io::Result<u32> {
        let mut flags = 0;
        if self.settings.sync {
            flags |= fiemap::FLAG_SYNC;
        }
        if self.settings.xattr {
            flags |= fiemap::FLAG_XATTR;
        }
        if self.settings.preload {
            flags |= fiemap::FLAG_CACHE;
        }
        let show = self.settings.verbose || self.settings.extents || self.settings.cache;
        let mut tally = Tally::default();
        let mut start = 0;
        loop {
            let (_, _, batch) = if self.settings.cache {
                storage::map_status_cache(file, start, 64)?
            } else {
                storage::map_extents(file, start, flags, 64)?
            };
            let Some(last) = batch.last().copied() else { break };
            for e in &batch {
                if show && tally.printed == 0 {
                    self.out.write_all(table.header().as_bytes())?;
                }
                let row = table.row(e, &mut tally);
                if show {
                    self.out.write_all(row.as_bytes())?;
                }
            }
            if last.flags & fiemap::LAST != 0 || last.length == 0 {
                break;
            }
            start = last.logical + last.length;
        }
        Ok(tally.extents)
    }

    /// Count the runs FIBMAP reports, one file block at a time. With -e each
    /// run is a row flagged merged; with -v or -e a run that began at a
    /// discontinuity is noted once the next one closes it, as the reference
    /// prints them (observed: the last run's note never appears).
    fn blocks(&mut self, file: &File, size: u64, fs_block: u64, table: &Table) -> io::Result<u32> {
        let count = size.div_ceil(fs_block);
        let mut extents = 0;
        let mut tally = Tally::default();
        let mut run: Option<Run> = None;
        // The last mapped block, logical and physical. A run goes on only
        // while both advance by one, so a hole always ends it. A block is
        // expected as far past the last one on the device as it is in the
        // file; only a block found elsewhere is a discontinuity (observed:
        // blocks 0 and 2 at 8717 and 8718 note "was 8719", and blocks 0 and
        // 8 at 8481 and 8489 note nothing, though each starts an extent).
        let mut last: Option<(u64, u32)> = None;
        for block in 0..count.min(u64::from(u32::MAX)) {
            let physical = storage::block_map(file, block as u32)?;
            if physical == 0 {
                continue;
            }
            if last.is_none_or(|(b, p)| block != b + 1 || physical != p.wrapping_add(1)) {
                extents += 1;
                if let Some(closed) = run.take() {
                    self.close_run(&closed, false, fs_block, table, &mut tally)?;
                }
                let expected = last.map(|(b, p)| p.wrapping_add((block - b) as u32));
                run = Some(Run {
                    block,
                    physical,
                    blocks: 0,
                    was: expected.filter(|&e| e != physical),
                });
            }
            if let Some(open) = run.as_mut() {
                open.blocks += 1;
            }
            last = Some((block, physical));
        }
        if let Some(closed) = run {
            self.close_run(&closed, true, fs_block, table, &mut tally)?;
        }
        Ok(extents)
    }

    fn close_run(&mut self, run: &Run, at_end: bool, fs_block: u64, table: &Table, tally: &mut Tally) -> io::Result<()> {
        if self.settings.extents {
            if tally.printed == 0 {
                self.out.write_all(table.header().as_bytes())?;
            }
            let extent = Extent {
                logical: run.block * fs_block,
                physical: u64::from(run.physical) * fs_block,
                length: run.blocks * fs_block,
                flags: fiemap::MERGED,
            };
            let row = table.row(&extent, tally);
            self.out.write_all(row.as_bytes())?;
        }
        if let (Some(was), false) = (run.was, at_end) {
            if self.settings.verbose || self.settings.extents {
                writeln!(self.out, "Discontinuity: Block {} is at {} (was {was})", run.block, run.physical)?;
            }
        }
        Ok(())
    }
}

/// A run of consecutive blocks FIBMAP placed one after another.
struct Run {
    block: u64,
    physical: u32,
    blocks: u64,
    /// Where the block was expected, when it lies elsewhere.
    was: Option<u32>,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("filefrag");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"filefrag: ");
            let _ = err.write_all(e.as_bytes());
            let _ = write!(err, "\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let mut settings = Settings::default();
    let mut versions = 0;
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "" => match o.value {
                Some(v) => {
                    let size = block_size(v.as_bytes());
                    if size > 1 << 30 {
                        let _ = write!(io::stderr(), "filefrag: blocksize {size} over 1GB\n{USAGE}");
                        return ExitCode::FAILURE;
                    }
                    settings.block = size;
                }
                None => {
                    let _ = writeln!(
                        io::stderr(),
                        "filefrag: -b needs a blocksize option, assuming 1024-byte blocks."
                    );
                    settings.block = 1024;
                }
            },
            "bmap" => settings.bmap = true,
            "extents" => settings.extents = true,
            "cache" => settings.cache = true,
            "kilobytes" => settings.block = 1024,
            "preload" => settings.preload = true,
            "sync" => settings.sync = true,
            "verbose" => settings.verbose = true,
            "program-version" => versions += 1,
            "xattr" => settings.xattr = true,
            _ => settings.hex = true,
        }
    }
    if versions > 0 {
        let mut out = bu_sys::Stdout;
        let _ = writeln!(out, "{}", bu_diag::version_line("filefrag", env!("CARGO_PKG_VERSION")));
        if versions > 1 {
            let names: Vec<_> = FLAG_NAMES.iter().map(|&(_, n)| n).collect();
            let _ = writeln!(out, "supported: {}", names.join(","));
        }
        return ExitCode::SUCCESS;
    }
    if parsed.operands.is_empty() {
        let _ = io::stderr().write_all(USAGE.as_bytes());
        return ExitCode::FAILURE;
    }
    let mut reporter = Reporter {
        out: io::BufWriter::new(bu_sys::Stdout),
        settings,
    };
    let mut status = 0;
    for path in &parsed.operands {
        match reporter.file(path) {
            Ok(Ok(())) => {}
            Ok(Err(Failure(text, code))) => {
                let _ = reporter.out.flush();
                let _ = io::stderr().write_all(&text);
                // The first failing file decides the exit status.
                if status == 0 {
                    status = code;
                }
            }
            Err(e) => return diag.finish(Err(e), 1),
        }
    }
    match reporter.out.flush() {
        Ok(()) => ExitCode::from(status),
        Err(e) => diag.finish(Err(e), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(logical: u64, physical: u64, length: u64, flags: u32) -> Extent {
        Extent { logical, physical, length, flags }
    }

    fn table(size: u64, block: u64, hex: bool) -> Table {
        Table { size, block, logical_width: 8, physical_width: 10, hex }
    }

    fn rows(t: &Table, extents: &[Extent]) -> (String, u32) {
        let mut tally = Tally::default();
        let mut out = t.header();
        for e in extents {
            out.push_str(&t.row(e, &mut tally));
        }
        (out, tally.extents)
    }

    // The reference's rows for a six-extent ext4 file (1024-byte blocks),
    // read from FIEMAP's answer in the capture image.
    const FRAG: [(u64, u64, u64, u32); 6] = [
        (0, 8913920, 3072, 0),
        (3072, 9440256, 1024, 0),
        (4096, 9438208, 2048, 0),
        (6144, 9441280, 6144, 0),
        (12288, 9968640, 3072, 0),
        (15360, 8705024, 3072, 1),
    ];

    #[test]
    fn rows_match_the_reference() {
        let extents: Vec<_> = FRAG.iter().map(|&(l, p, n, f)| extent(l, p, n, f)).collect();
        let (text, count) = rows(&table(18000, 1024, false), &extents);
        assert_eq!(
            text,
            format!(" ext:     logical_offset:        physical_offset: length:   expected: flags:
   0:        0..       2:       8705..      8707:      3:{:12}
   1:        3..       3:       9219..      9219:      1:       8708:
   2:        4..       5:       9217..      9218:      2:       9220:
   3:        6..      11:       9220..      9225:      6:       9219:
   4:       12..      14:       9735..      9737:      3:       9226:
   5:       15..      17:       8501..      8503:      3:       9738: last,eof
", "")
        );
        assert_eq!(count, 6);
        let (text, _) = rows(&table(18000, 1024, true), &extents);
        assert!(text.contains("   3:        6..       b:       2404..      2409:      6:       2403:\n"));
        assert!(text.contains("   5:        f..      11:       2135..      2137:      3:       260a: last,eof\n"));
    }

    #[test]
    fn special_extents_match_the_reference() {
        let t = table(1048576, 1024, false);
        let (text, count) = rows(&t, &[extent(40960, 9479168, 4096, 1)]);
        assert!(text.ends_with("   0:       40..      43:       9257..      9260:      4:         40: last\n"));
        assert_eq!(count, 1);
        let t = table(50000, 1024, false);
        let (text, _) = rows(&t, &[extent(0, 0, 50176, 7)]);
        assert!(text.ends_with(
            "   0:        0..      48:          0..         0:      0:             last,unknown_loc,delalloc,eof\n"
        ));
        let t = table(50000, 4096, false);
        let (text, _) = rows(&t, &[extent(0, 0, 50176, 7)]);
        assert!(text.contains("   0:        0..      12:          0..         0:"));
        let t = table(6, 4096, false);
        let (text, _) = rows(&t, &[extent(0, 0, 4096, 0x301)]);
        assert!(text.ends_with(
            "   0:        0..    4095:          0..      4095:   4096:             last,not_aligned,inline,eof\n"
        ));
        let t = table(30000, 1024, false);
        let (text, count) =
            rows(&t, &[extent(0, 804864, 16384, 0x1000), extent(16384, 1360896, 14336, 0x1001)]);
        assert!(text.contains("   0:        0..      15:        786..       801:     16:             merged\n"));
        assert!(text.contains("   1:       16..      29:       1329..      1342:     14:        802: last,merged,eof\n"));
        assert_eq!(count, 2);
    }

    // -E rows for a 20000-byte ext4 file (1024-byte blocks): the status
    // cache answered with a data extent and a trailing hole, and the
    // reference printed these two rows.
    #[test]
    fn status_cache_rows_match_the_reference() {
        let t = Table { size: 20000, block: 1024, logical_width: 10, physical_width: 10, hex: false };
        let (text, count) =
            rows(&t, &[extent(0, 33555456, 20480, 0), extent(20480, 0, 4398046489600, 0x8000001)]);
        assert!(text.contains("   0:          0..        19:      32769..     32788:     20:            ,eof\n"));
        assert!(text.ends_with(
            "   1:         20..4294967294:          0..         0:      0:             last,hole,eof\n"
        ));
        assert_eq!(count, 2);
    }

    #[test]
    fn sizes_and_counts() {
        assert_eq!(size_line(b"f", 50000, 1024, 4096), b"File size of f is 50000 (12 blocks of 4096 bytes)\n");
        assert_eq!(size_line(b"f", 5, 1024, 1024), b"File size of f is 5 (1 block of 1024 bytes)\n");
        assert_eq!(size_line(b"f", 0, 1024, 1024), b"File size of f is 0 (0 blocks of 1024 bytes)\n");
        assert_eq!(count_line(b"f", 1), b"f: 1 extent found\n");
        assert_eq!(count_line(b"f", 0), b"f: 0 extents found\n");
        assert_eq!(block_size(b"4096"), 4096);
        assert_eq!(block_size(b"1k"), 1024);
        assert_eq!(block_size(b"2G"), 2 << 30);
        assert_eq!(block_size(b"x"), 0);
    }
}
