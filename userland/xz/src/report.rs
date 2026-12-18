//! xz(1) robot records and human-readable tables. Column widths and
//! version encoding follow the details and robot-details captures.
use super::*;
pub(super) fn ratio(c: u64, u: u64) -> String {
    let r = c as f64 / u as f64;
    if u == 0 || r > 9.999 {
        "---".into()
    } else {
        format!("{r:.3}")
    }
}
const SCALE_AT: u64 = 10_000;
pub(super) fn size(n: u64) -> String {
    let mut v = n as f64;
    for suffix in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        // xz(1) listing uses bytes through four digits (see listing.out).
        if v < SCALE_AT as f64 {
            return if suffix == "B" {
                format!("{n} B")
            } else {
                format!("{v:.1} {suffix}")
            };
        }
        v /= 1024.0
    }
    unreachable!()
}
fn row(out: &mut impl Write, info: &Listing, name: &[u8]) -> io::Result<()> {
    let ratio = ratio(info.compressed, info.unpacked);
    write!(
        out,
        "{:5} {:7} {:>12} {:>12} {:>6}  {:7} ",
        info.streams,
        info.blocks,
        size(info.compressed),
        size(info.unpacked),
        ratio,
        info.check_names()
    )?;
    out.write_all(name)?;
    writeln!(out)
}
#[derive(Default)]
pub(super) struct Totals {
    files: usize,
    info: Listing,
    memory: usize,
    missing: bool,
}
fn fields(s: &Listing) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
        s.streams,
        s.blocks,
        s.compressed,
        s.unpacked,
        ratio(s.compressed, s.unpacked),
        s.check_names(),
        s.padding
    )
}
fn summary(m: usize, missing: bool) -> String {
    format!("{m}\t{}\t50000002", if missing { "no" } else { "yes" })
}
fn check(id: u8) -> String {
    Listing {
        checks: 1 << id,
        ..Listing::default()
    }
    .check_names()
}
fn verbose_size(n: u64) -> String {
    if n < SCALE_AT {
        size(n)
    } else {
        format!("{} ({n} B)", size(n))
    }
}
fn human(out: &mut impl Write, s: &Listing) -> io::Result<()> {
    writeln!(out, "  Streams:           {}", s.streams)?;
    writeln!(out, "  Blocks:            {}", s.blocks)?;
    writeln!(out, "  Compressed size:   {}", verbose_size(s.compressed))?;
    writeln!(out, "  Uncompressed size: {}", verbose_size(s.unpacked))?;
    writeln!(
        out,
        "  Ratio:             {}",
        ratio(s.compressed, s.unpacked)
    )?;
    writeln!(out, "  Check:             {}", s.check_names())?;
    writeln!(out, "  Stream Padding:    {}", size(s.padding))
}
#[test]
fn verbose_sizes_include_exact_bytes() {
    let listing = Listing {
        compressed: 10_000,
        unpacked: 20_000,
        ..Listing::default()
    };
    let mut out = vec![];
    human(&mut out, &listing).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("Compressed size:   9.8 KiB (10000 B)\n"));
    assert!(text.contains("Uncompressed size: 19.5 KiB (20000 B)\n"));
}
impl Totals {
    pub(super) fn add(&mut self, path: &OsStr, c: &Command) -> io::Result<()> {
        let mut file = File::open(path)?;
        let s = bu_xz::inspect(&mut file, c.verbose.max(0) as u8)?;
        let mut out = io::stdout().lock();
        if c.robot {
            out.write_all(b"name\t")?;
            out.write_all(path.as_bytes())?;
            writeln!(out, "\nfile\t{}", fields(&s))?;
        } else if c.verbose > 0 {
            if self.files != 0 {
                writeln!(out)?
            }
            out.write_all(path.as_bytes())?;
            writeln!(out, " ({}/{})", self.files + 1, c.files.len())?;
            human(&mut out, &s)?;
        } else {
            if self.files == 0 {
                writeln!(
                    out,
                    "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename"
                )?
            }
            row(&mut out, &s, path.as_bytes())?;
        }
        if c.verbose > 0 {
            self.details(&mut out, &s, c, &mut file)?
        }
        self.files += 1;
        let t = &mut self.info;
        t.streams += s.streams;
        t.blocks += s.blocks;
        t.compressed = t.compressed.saturating_add(s.compressed);
        t.unpacked = t.unpacked.saturating_add(s.unpacked);
        t.padding += s.padding;
        t.checks |= s.checks;
        Ok(())
    }
    fn details(
        &mut self,
        out: &mut impl Write,
        s: &Listing,
        c: &Command,
        file: &mut File,
    ) -> io::Result<()> {
        if !c.robot {
            writeln!(out,"  Streams:\n    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding")?
        }
        let mut un = 0;
        for (i, st) in s.details.iter().enumerate() {
            let n = i + 1;
            let blocks = st.blocks;
            let off = st.offset;
            let (p, u, pad) = (st.compressed, st.unpacked, st.padding);
            let r = ratio(p, u);
            let id = check(st.check);
            if c.robot {
                writeln!(
                    out,
                    "stream\t{n}\t{blocks}\t{off}\t{un}\t{p}\t{u}\t{r}\t{id}\t{pad}"
                )?
            } else {
                writeln!(
                    out,
                    "{n:10}{blocks:10}{off:16}{un:16}{p:16}{u:16}{r:>7}  {id:9}{pad:9}"
                )?
            }
            un += u;
        }
        let extra = c.verbose >= 2;
        if !c.robot && s.blocks != 0 {
            write!(out,"  Blocks:\n    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check")?;
            if extra {
                write!(
                    out,
                    "      CheckVal          Header  Flags        CompSize    MemUsage  Filters"
                )?
            }
            writeln!(out)?;
        }
        let (mut total, mut un, mut memory, mut missing) = (0, 0, 0, false);
        for (i, st) in s.details.iter().enumerate() {
            let n = i + 1;
            let id = check(st.check);
            let mut off = st.offset + 12;
            for (j, b) in st.block_details(file).enumerate() {
                let b = b?;
                total += 1;
                let k = j + 1;
                let (p, u) = (b.size, b.unpacked);
                let r = ratio(p, u);
                if c.robot {
                    write!(
                        out,
                        "block\t{n}\t{k}\t{total}\t{off}\t{un}\t{p}\t{u}\t{r}\t{id}"
                    )?;
                    if extra {
                        write!(
                            out,
                            "\t{}\t{}\t{}\t{}\t{}\t{}",
                            b.check, b.header, b.flags, b.packed, b.memory, b.filters
                        )?
                    }
                } else {
                    write!(out, "{n:10}{k:10}{off:16}{un:16}{p:16}{u:16}{r:>7}  {id}")?;
                    if extra {
                        write!(
                            out,
                            "{:width$}{:16}{:8}  {:5}{:16}{:8} MiB  {}",
                            "",
                            b.check,
                            b.header,
                            b.flags,
                            b.packed,
                            b.memory.div_ceil(MIB),
                            b.filters,
                            width = 11usize.saturating_sub(id.len())
                        )?
                    }
                }
                writeln!(out)?;
                memory = memory.max(b.memory);
                missing |= b.flags != "cu";
                off += p;
                un += u;
            }
        }
        if extra {
            self.memory = self.memory.max(memory);
            self.missing |= missing;
            if c.robot {
                writeln!(out, "summary\t{}", summary(memory, missing))?
            } else {
                writeln!(out,"  Memory needed:     {} MiB\n  Sizes in headers:  {}\n  Minimum XZ Utils version: 5.0.0",memory.div_ceil(MIB),if missing{"No"}else{"Yes"})?
            }
        }
        Ok(())
    }
    pub(super) fn finish(&self, c: &Command) -> io::Result<()> {
        let mut out = io::stdout().lock();
        if c.robot && c.mode == Mode::List {
            write!(out, "totals\t{}\t{}", fields(&self.info), self.files)?;
            if c.verbose >= 2 {
                write!(out, "\t{}", summary(self.memory, self.missing))?
            }
            writeln!(out)?;
        } else if self.files > 1 {
            if c.verbose > 0 {
                writeln!(out, "\nTotals:\n  Number of files:   {}", self.files)?;
                human(&mut out, &self.info)?
            } else {
                writeln!(out,"-------------------------------------------------------------------------------")?;
                row(
                    &mut out,
                    &self.info,
                    format!("{} files", self.files).as_bytes(),
                )?
            }
        }
        Ok(())
    }
}

pub(super) fn info(name: &str, c: &Command) -> ExitCode {
    let mut out = bu_diag::Reports::default();
    match c.info {
        b'V' => {
            if c.robot {
                // xz(1), Robot mode, Version. Use our release number.
                let major = env!("CARGO_PKG_VERSION_MAJOR").parse::<u64>().unwrap();
                let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u64>().unwrap();
                let patch = env!("CARGO_PKG_VERSION_PATCH").parse::<u64>().unwrap();
                let n = ((major * 1000 + minor) * 1000 + patch) * 10 + 2;
                out.line(format_args!("XZ_VERSION={n}\nLIBLZMA_VERSION={n}"))
            } else {
                out.line(format_args!(
                    "{name} (Breenix Wonderland) {}\nbu-xz {}",
                    env!("CARGO_PKG_VERSION"),
                    env!("CARGO_PKG_VERSION")
                ))
            }
        }
        b'M' => {
            let ram = options::ram();
            let soft = 256 * MIB;
            let mt = if c.opt.mt_memory == 0 {
                soft
            } else {
                c.opt.mt_memory
            };
            let mt = if c.decode == 0 { mt } else { mt.min(c.decode) };
            let cpus = std::thread::available_parallelism().map_or(1, usize::from);
            if c.robot {
                out.line(format_args!(
                    "{ram}\t{}\t{}\t{mt}\t{soft}\t{cpus}",
                    c.compress, c.decode
                ))
            } else {
                let bound = |n: usize| {
                    if n == 0 {
                        "Disabled".into()
                    } else {
                        format!("{} MiB", n.div_ceil(MIB))
                    }
                };
                out.line(format_args!("Hardware information:\n  Amount of physical memory (RAM): {}\n  Number of processor threads: {cpus}\nMemory usage limits:\n  Compression: {}\n  Decompression: {}\n  Multi-threaded decompression: {}",bound(ram),bound(c.compress),bound(c.decode),bound(mt)))
            }
        }
        _ => {
            out.line(format_args!(
                "Usage: {name} [OPTION]... [FILE]...
Read a dash or no files from standard input.
  -z, -d, -t, -l       Compress, decode, verify, or list XZ indexes
  -c, --stdout         Send output to standard output
  -k, --keep           Leave the original file in place
  -f, --force          Replace existing destinations
  -S, --suffix=SUF     Choose a filename ending
  -F, --format=TYPE    auto, xz, lzma, raw, or lzip (decode only)
  -C, --check=TYPE     none, crc32, crc64, or sha256
  -0 to -9, -e         Choose a preset and optionally search longer
  -T, --threads=N      Set workers (0 selects automatically)
  -M, --memlimit=SIZE  Limit memory for coding
  -q, -v, -Q           Reduce messages, show details, or clear warning status
  -h, -H, -V           Print help, longer help, or the version"
            ));
            if c.info == b'H' {
                out.line(format_args!(
                    "  --files[=FILE]       Read newline-terminated names
  --files0[=FILE]      Read NUL-terminated names
  --single-stream      Stop at the first stream boundary
  --ignore-check       Skip the payload checksum
  --no-sparse          Write zero runs in full
  --block-size=SIZE    Bound the size of each XZ block
  --block-list=LIST    Set successive block lengths
  --flush-timeout=MS   Flush pending LZMA2 data on idle input
  --lzma1, --lzma2     Set preset, dict, lc, lp, pb, mode, nice, mf, or depth
  --delta[=dist=N]     Difference bytes N positions apart
  --memlimit-compress, --memlimit-decompress, --memlimit-mt-decompress
                       Set individual memory budgets in bytes or percent
  --no-adjust          Preserve compression settings under memory pressure
  --robot              Write machine-readable reports
  --info-memory        Display processor and memory limits"
                ))
            }
        }
    }
    out.finish(&bu_diag::Diagnostics(name), ExitCode::SUCCESS)
}
