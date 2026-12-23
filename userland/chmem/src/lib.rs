//! chmem(8): set memory blocks online or offline through sysfs's
//! `devices/system/memory` (the kernel's memory-hotplug guide, as Breenix PR
//! #4412 lays it out): each `memoryN/state` takes `online`, `online_kernel`,
//! `online_movable`, or `offline`, and `valid_zones` names the zones a block
//! can join.
//!
//! Breenix has no memory hotplug and refuses each write with EOPNOTSUPP,
//! which is reported block by block, or as a size that could not be reached.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use lsmem::{human, MEMORY};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "chmem";
const HELP: &str = "Usage: chmem [OPTION]... {-e | -d} {SIZE | RANGE | -b BLOCKRANGE}
Set memory online or offline.

  -e, --enable     set the memory online
  -d, --disable    set the memory offline
  -b, --blocks     the operand is a block number or a range of them
  -z, --zone ZONE  only blocks that can be in ZONE: DMA, DMA32, Normal,
                     Highmem, Movable, or Device
  -v, --verbose    report each block
  -h, --help       show this help and exit
  -V, --version    show the version and exit

SIZE is in MiB, or takes a suffix such as m, g, or t. It enables from the
lowest block up, and disables from the highest down. RANGE is
0xSTART-0xEND, and BLOCKRANGE is N or N-M; lsmem lists both.

Exit status: 0 for all of the memory, 64 for part of it, and 1 for none.
";
/// The exit status when only part of the memory changed.
const PARTIAL: u8 = 64;

/// One memory block.
struct Block {
    index: u64,
    dir: PathBuf,
    /// The words of `valid_zones`, where the block has it.
    zones: Option<Vec<&'static [u8]>>,
}

/// The memory named by the operand.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// So many blocks, wherever they are.
    Count(u64),
    /// The blocks from the first to the last.
    Blocks(u64, u64),
}

struct Request {
    enable: bool,
    verbose: bool,
    zone: Option<&'static [u8]>,
}

/// The blocks under `root`, in order; an error when it has none.
fn read_blocks(root: &Path) -> io::Result<Vec<Block>> {
    let mut blocks = Vec::new();
    for entry in fs::read_dir(root.join(MEMORY.trim_start_matches('/')))?.flatten() {
        let name = entry.file_name();
        let Some(index) = name.as_bytes().strip_prefix(b"memory").and_then(lsmem::decimal) else {
            continue;
        };
        let dir = entry.path();
        let zones = fs::read(dir.join("valid_zones")).ok().map(|text| {
            text.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()).map(lsmem::zone_name).collect()
        });
        blocks.push(Block { index, dir, zones });
    }
    if blocks.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    blocks.sort_by_key(|b| b.index);
    Ok(blocks)
}

impl Block {
    /// Whether the block is already in the state asked for.
    fn settled(&self, enable: bool) -> bool {
        let mut state = fs::read(self.dir.join("state")).unwrap_or_default();
        lsmem::trim(&mut state);
        state == if enable { b"online".as_slice() } else { b"offline" }
    }

    fn matches(&self, zone: Option<&'static [u8]>) -> bool {
        zone.is_none_or(|zone| self.has(zone))
    }

    fn has(&self, zone: &[u8]) -> bool {
        self.zones.as_ref().is_some_and(|zones| zones.contains(&zone))
    }

    /// Ask the kernel for the change: to the zone given, or without one to
    /// the Movable zone where the block can join it, so that it can be taken
    /// offline again.
    fn set(&self, enable: bool, zone: Option<&'static [u8]>) -> io::Result<()> {
        let state: &[u8] = match (enable, zone) {
            (false, _) => b"offline",
            (true, Some(b"Movable")) => b"online_movable",
            (true, Some(_)) => b"online_kernel",
            (true, None) if self.has(b"Movable") => b"online_movable",
            (true, None) => b"online",
        };
        fs::OpenOptions::new().write(true).open(self.dir.join("state"))?.write_all(state)
    }

    /// `Memory Block N (FIRST-LAST)`, with its addresses.
    fn label(&self, size: u64) -> String {
        let start = self.index.wrapping_mul(size);
        format!("Memory Block {} (0x{start:016x}-0x{:016x})", self.index, start.wrapping_add(size).wrapping_sub(1))
    }
}

/// strtosize's form of a size, with a bare number in MiB.
fn size(text: &str) -> Result<u64, String> {
    let failed = |why: &str| format!("Failed to parse size: '{text}': {why}");
    let bytes = match bu_intarg::size(OsStr::new(text)) {
        Ok(n) => n,
        Err(bu_intarg::Bad::Invalid) => return Err(failed("Invalid argument")),
        Err(bu_intarg::Bad::Range) => return Err(failed(bu_intarg::RANGE_TEXT)),
    };
    // A suffix ends in a letter, which a hexadecimal number may too.
    let digits = text.trim_start().trim_start_matches('+');
    let bare = match digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        Some(hex) => hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => digits.bytes().all(|b| b.is_ascii_digit()),
    };
    if bare {
        bytes.checked_mul(1 << 20).ok_or_else(|| failed(bu_intarg::RANGE_TEXT))
    } else {
        Ok(bytes)
    }
}

fn address(text: &str, end: &str) -> Result<u64, String> {
    let Some(digits) = text.strip_prefix("0x") else {
        return Err(format!("Invalid {end} address format: {text}"));
    };
    let failed = |why: &str| format!("Failed to parse {end} address: '{text}'{why}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(failed(""));
    }
    u64::from_str_radix(digits, 16).map_err(|_| failed(&format!(": {}", bu_intarg::RANGE_TEXT)))
}

fn block_number(text: &str, what: &str) -> Result<u64, String> {
    bu_intarg::decimal(OsStr::new(text), 0, i64::MAX)
        .map(|n| n as u64)
        .map_err(|bad| bu_intarg::message(&format!("Failed to parse {what}"), OsStr::new(text), bad))
}

/// Read the operand: one word is a size or a block number, and two joined by
/// a hyphen are a range, which needs both its ends: half of one is not a size.
fn target(operand: &OsStr, by_block: bool, block_size: u64) -> Result<Target, String> {
    let text = operand.to_string_lossy();
    let (first, second) = match text.split_once('-') {
        None => (&*text, None),
        Some((first, last)) if first.is_empty() || last.is_empty() || last.contains('-') => {
            return Err(format!("Invalid parameter: {text}"));
        }
        Some((first, last)) => (first, Some(last)),
    };
    let unaligned = |what: &str| Err(format!("{what} must be aligned to memory block size ({})", human(block_size)));
    let aligned = |n: u64| n.checked_rem(block_size) == Some(0);
    let (start, end) = match (second, by_block) {
        (None, true) => {
            let block = block_number(first, "block number")?;
            (block, block)
        }
        (None, false) => {
            let bytes = size(first)?;
            if !aligned(bytes) {
                return unaligned("Size");
            }
            return Ok(Target::Count(bytes / block_size));
        }
        (Some(last), true) => (block_number(first, "start")?, block_number(last, "end")?),
        (Some(last), false) => {
            let (start, end) = (address(first, "start")?, address(last, "end")?);
            if !aligned(start) || !aligned(end.wrapping_add(1)) {
                return unaligned("Start address and (end address + 1)");
            }
            (start, end)
        }
    };
    if start > end {
        return Err(format!("Invalid range: {text}"));
    }
    Ok(if by_block { Target::Blocks(start, end) } else { Target::Blocks(start / block_size, end / block_size) })
}

/// Change `wanted` blocks, passing over those that are settled, in another
/// zone, or refused, and return the exit status.
fn change_count(wanted: u64, size: u64, blocks: &[Block], r: &Request, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let verb = if r.enable { "enable" } else { "disable" };
    let mut done = 0;
    let order: Box<dyn Iterator<Item = &Block>> =
        if r.enable { Box::new(blocks.iter()) } else { Box::new(blocks.iter().rev()) };
    for block in order {
        if done == wanted {
            break;
        }
        if block.settled(r.enable) || !block.matches(r.zone) {
            continue;
        }
        let changed = block.set(r.enable, r.zone).is_ok();
        done += u64::from(changed);
        if r.verbose {
            writeln!(out, "{} {verb}{}", block.label(size), if changed { "d" } else { " failed" })?;
        }
    }
    if done == wanted {
        return Ok(0);
    }
    let _ = writeln!(err, "{NAME}: Could only {verb} {} of memory", human(done.wrapping_mul(size)));
    Ok(if done == 0 { 1 } else { PARTIAL })
}

/// Change the blocks from `first` to `last` and return the exit status. A
/// block that does not exist is left out without a message.
fn change_range(first: u64, last: u64, size: u64, blocks: &[Block], r: &Request, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let verb = if r.enable { "enable" } else { "disable" };
    let mut done = 0;
    for block in blocks.iter().filter(|b| (first..=last).contains(&b.index)) {
        let label = block.label(size);
        let already = block.settled(r.enable);
        let result = if already {
            Ok(())
        } else if !block.matches(r.zone) {
            Err("Zone mismatch".into())
        } else {
            block.set(r.enable, r.zone).map_err(|e| bu_diag::file_error(&e))
        };
        match result {
            Ok(()) => {
                done += 1;
                if r.verbose {
                    writeln!(out, "{label} {}{verb}d", if already { "already " } else { "" })?;
                }
            }
            Err(reason) => {
                let _ = writeln!(err, "{NAME}: {label} {verb} failed: {reason}");
            }
        }
    }
    Ok(match done {
        0 => 1,
        n if n - 1 == last - first => 0,
        _ => PARTIAL,
    })
}

fn fail(err: &mut dyn Write, message: impl Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}");
    1
}

fn usage(err: &mut dyn Write, message: impl Display) -> u8 {
    fail(err, format_args!("{message}\nTry '{NAME} --help' for more information."))
}

/// Run over the sysfs tree under `root`, `/` but for tests.
pub fn run(args: &[OsString], root: &Path, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("blocks", Some('b'), Flag),
        Spec::new("disable", Some('d'), Flag),
        Spec::new("enable", Some('e'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("version", Some('V'), Flag),
        Spec::new("zone", Some('z'), Required),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let blocks = read_blocks(root);
    let (mut by_block, mut enable, mut verbose, mut zone) = (false, None, false, None);
    for option in &parsed.options {
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            // Without memory blocks nothing else can be done, a usage error
            // included.
            _ if blocks.is_err() => break,
            "blocks" => by_block = true,
            "verbose" => verbose = true,
            "zone" => zone = option.value,
            name => {
                let wanted = name == "enable";
                if enable.is_some_and(|e| e != wanted) {
                    return fail(err, "mutually exclusive arguments: --disable --enable");
                }
                enable = Some(wanted);
            }
        }
    }
    let blocks = match blocks {
        Ok(blocks) => blocks,
        Err(e) => return fail(err, format_args!("Failed to read {MEMORY}: {}", bu_diag::file_error(&e))),
    };
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    let (Some(enable), [operand]) = (enable, parsed.operands.as_slice()) else {
        return usage(err, "bad usage");
    };
    let size = fs::read(root.join(MEMORY.trim_start_matches('/')).join("block_size_bytes")).map_or(0, |text| lsmem::hex(&text));
    let target = match target(operand, by_block, size) {
        Ok(target) => target,
        Err(message) => return fail(err, message),
    };
    let mut request = Request { enable, verbose, zone: None };
    if let Some(word) = zone {
        match lsmem::zone_name(word.as_bytes()) {
            b"Unknown" | b"None" => return usage(err, format_args!("unknown memory zone: {}", word.to_string_lossy())),
            // Memory goes offline only where the zone is known to match.
            zone if !enable || blocks[0].zones.is_some() => request.zone = Some(zone),
            _ => {
                let _ = fail(err, "zone ignored, no valid_zones sysfs attribute present");
            }
        }
    }
    let result = match target {
        Target::Count(count) => change_count(count, size, &blocks, &request, out, err),
        Target::Blocks(first, last) => change_range(first, last, size, &blocks, &request, out, err),
    };
    match result.and_then(|status| out.flush().map(|()| status)) {
        Ok(status) => status,
        Err(e) => fail(err, format_args!("write error: {}", bu_diag::file_error(&e))),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, Path::new("/"), &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
