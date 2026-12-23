//! Virtual consoles and keyboards: the requests of ioctl_vt(2) and
//! ioctl_console(2), fb(4)'s screen query, and Breenix's display modes.
//!
//! Each public function names one request and builds its record here, at
//! the exact size the request reads or writes, so the kernel stays inside
//! the buffer. Where a record carries a pointer (a font's glyphs or a
//! Unicode map), this module sets it to a buffer it keeps alive through the
//! call.
//!
//! Breenix and Linux take the same numbers for the console switching and
//! routing requests, the keyboard mode, and the screen query, and for the
//! lights, repeat, colour map, screen map, resize, and blanking requests
//! (Breenix's K56 to K60 and K71), and for reading the scancode table and
//! reading and loading the Unicode map. The keymap, function string,
//! compose, and font tables, and the keycodes setkeycodes assigns, hold
//! Breenix's own encodings (docs/console/contract.md sections 1.5 and 9.3),
//! so other hosts refuse those as unsupported. macOS has no virtual consoles and no frame
//! buffer device, so no descriptor there takes any of these requests.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
mod macos;

#[cfg(target_os = "breenix")]
use breenix as backend;
#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
use macos as backend;

use std::{
    fs::File,
    io::{self, ErrorKind, Result},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// One request's argument: a number, or the record the request reads or
/// writes. The macOS backend refuses each request unread.
#[cfg_attr(not(any(target_os = "linux", target_os = "breenix")), allow(dead_code))]
enum Arg<'a> {
    Value(u64),
    Record(&'a mut [u8]),
}

// ioctl_vt(2).
const VT_OPENQRY: u64 = 0x5600;
const VT_GETSTATE: u64 = 0x5603;
const VT_ACTIVATE: u64 = 0x5606;
const VT_WAITACTIVE: u64 = 0x5607;
const VT_DISALLOCATE: u64 = 0x5608;
const VT_LOCKSWITCH: u64 = 0x560b;
const VT_UNLOCKSWITCH: u64 = 0x560c;
// TIOCLINUX(2const) and TIOCCONS(2const).
const TIOCLINUX: u64 = 0x541c;
const TIOCCONS: u64 = 0x541d;
// ioctl_console(2).
const KDGETMODE: u64 = 0x4b3b;
const KDGKBMODE: u64 = 0x4b44;
const KDSKBMODE: u64 = 0x4b45;
const KDGKBENT: u64 = 0x4b46;
const KDSKBENT: u64 = 0x4b47;
const KDGKBSENT: u64 = 0x4b48;
const KDSKBSENT: u64 = 0x4b49;
const KDGKBDIACR: u64 = 0x4b4a;
const KDSKBDIACR: u64 = 0x4b4b;
const KDGETKEYCODE: u64 = 0x4b4c;
const KDSETKEYCODE: u64 = 0x4b4d;
const GIO_UNIMAP: u64 = 0x4b66;
const PIO_UNIMAP: u64 = 0x4b67;
const PIO_UNIMAPCLR: u64 = 0x4b68;
const GIO_FONTX: u64 = 0x4b6b;
const PIO_FONTX: u64 = 0x4b6c;
const KDGKBMETA: u64 = 0x4b62;
/// ioctl_console(2) names KDFONTOP without its record. The number, the
/// record's fields, and the values KD_FONT_OP_GET takes come from tracing
/// kbd's showconsolefont's system calls against a stand-in console.
const KDFONTOP: u64 = 0x4b72;
const KD_FONT_OP_GET: u32 = 1;
/// Breenix's built-in typeface (contract section 1.5).
const VT_FONTRESET: u64 = 0x56b1;
// ioctl_list(2) (Debian buster) numbers. The LED bits, the 48-byte colour
// map, and the E_TABSZ screen maps are ioctl_kd(2)'s; struct vt_sizes is
// ioctl_vt(2)'s.
const KDGETLED: u64 = 0x4b31;
const KDSETLED: u64 = 0x4b32;
const KDGKBLED: u64 = 0x4b64;
const KDSKBLED: u64 = 0x4b65;
const GIO_SCRNMAP: u64 = 0x4b40;
const PIO_SCRNMAP: u64 = 0x4b41;
const GIO_UNISCRNMAP: u64 = 0x4b69;
const PIO_UNISCRNMAP: u64 = 0x4b6a;
const GIO_CMAP: u64 = 0x4b70;
const PIO_CMAP: u64 = 0x4b71;
const VT_RESIZE: u64 = 0x5609;
/// kbdrate(8) names KDKBDREP, but no manual page gives its number or
/// struct kbd_repeat (two ints, the delay then the period, in
/// milliseconds; a negative field asks without changing it). Both come from
/// the black-box capture of kbd's kbdrate that Breenix records in
/// docs/console/requests-capture.txt.
const KDKBDREP: u64 = 0x4b52;
/// E_TABSZ, the entries in a screen map (ioctl_kd(2)).
pub const SCREEN_MAP: usize = 256;
/// The colour map: red, green, and blue for each of 16 colours.
pub const PALETTE: usize = 48;
/// fb(4): struct fb_var_screeninfo, 160 bytes.
const FBIOGET_VSCREENINFO: u64 = 0x4600;
const SCREENINFO: usize = 160;

/// Requests whose records hold Breenix's own encodings.
const BREENIX_TABLES: [u64; 10] = [
    KDGKBENT,
    KDSKBENT,
    KDGKBSENT,
    KDSKBSENT,
    KDGKBDIACR,
    KDSKBDIACR,
    KDSETKEYCODE,
    GIO_FONTX,
    PIO_FONTX,
    VT_FONTRESET,
];

/// Requests Breenix's kernel does not serve yet. A VT refuses a request it
/// does not know with ENOTTY, as any other descriptor does, so a refusal on
/// a descriptor that answers KDGETLED is reported as the missing request.
/// A descriptor that is not a console keeps its ENOTTY. Once the kernel
/// serves one, its answer passes through unchanged.
const BREENIX_PENDING: [(u64, &str); 5] = [
    (KDGKBMETA, "KDGKBMETA"),
    (KDGKBLED, "KDGKBLED"),
    (KDSKBLED, "KDSKBLED"),
    (GIO_UNISCRNMAP, "GIO_UNISCRNMAP"),
    (PIO_UNISCRNMAP, "PIO_UNISCRNMAP"),
];

fn request(fd: &File, op: u64, arg: Arg<'_>) -> Result<i32> {
    if !cfg!(target_os = "breenix") && BREENIX_TABLES.contains(&op) {
        return Err(ErrorKind::Unsupported.into());
    }
    let result = backend::ioctl(fd, op, arg);
    match result {
        Err(e) if cfg!(target_os = "breenix") && e.raw_os_error() == Some(crate::errno::ENOTTY) => {
            Err(pending(fd, op).unwrap_or(e))
        }
        result => result,
    }
}

/// The error for a request Breenix does not serve yet, when `fd` is a VT.
fn pending(fd: &File, op: u64) -> Option<io::Error> {
    let (_, name) = BREENIX_PENDING.iter().find(|(n, _)| *n == op)?;
    let mut probe = [0u8; 4];
    backend::ioctl(fd, KDGETLED, Arg::Record(&mut probe)).ok()?;
    Some(io::Error::new(
        ErrorKind::Unsupported,
        format!("Breenix does not provide {name} yet"),
    ))
}

fn value(fd: &File, op: u64, n: u64) -> Result<()> {
    request(fd, op, Arg::Value(n)).map(drop)
}

/// How a console is opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Read,
    Write,
    ReadWrite,
}

/// Open a console without making it the controlling terminal.
/// `nonblocking` opens it with O_NONBLOCK.
pub fn open(path: &Path, access: Access, nonblocking: bool) -> Result<File> {
    let mut flags = backend::O_NOCTTY;
    if nonblocking {
        flags |= crate::OpenFlags::NONBLOCK as i32;
    }
    File::options()
        .read(access != Access::Write)
        .write(access != Access::Read)
        .custom_flags(flags)
        .open(path)
}

/// VT_GETSTATE: the shown console, the console sent a signal, and the bit
/// mask of consoles in use.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct State {
    pub active: u16,
    pub signal: u16,
    pub mask: u16,
}

/// Read VT_GETSTATE. Only a console answers it, so this is also the check
/// that a descriptor is one.
pub fn state(fd: &File) -> Result<State> {
    let mut record = [0u8; 6];
    request(fd, VT_GETSTATE, Arg::Record(&mut record))?;
    let field = |i: usize| u16::from_ne_bytes([record[i], record[i + 1]]);
    Ok(State {
        active: field(0),
        signal: field(2),
        mask: field(4),
    })
}

/// VT_OPENQRY: the first console nobody has open, or -1 if there is no such console.
pub fn free(fd: &File) -> Result<i32> {
    let mut record = (-1i32).to_ne_bytes();
    request(fd, VT_OPENQRY, Arg::Record(&mut record))?;
    Ok(i32::from_ne_bytes(record))
}

/// VT_ACTIVATE: start switching to console `n`.
pub fn activate(fd: &File, n: u64) -> Result<()> {
    value(fd, VT_ACTIVATE, n)
}

/// VT_WAITACTIVE: wait until console `n` is shown.
pub fn wait_active(fd: &File, n: u64) -> Result<()> {
    value(fd, VT_WAITACTIVE, n)
}

/// VT_DISALLOCATE: free console `n`, or, for 0, each unused console.
pub fn release(fd: &File, n: u16) -> Result<()> {
    value(fd, VT_DISALLOCATE, n.into())
}

/// VT_LOCKSWITCH or VT_UNLOCKSWITCH: turn console switching off or on.
pub fn lock_switch(fd: &File, lock: bool) -> Result<()> {
    value(fd, if lock { VT_LOCKSWITCH } else { VT_UNLOCKSWITCH }, 0)
}

/// TIOCCONS: send console output to this terminal.
pub fn redirect(fd: &File) -> Result<()> {
    value(fd, TIOCCONS, 0)
}

/// TIOCLINUX subcode 11: send kernel messages to console `n` (0 follows
/// the shown console).
pub fn set_log(fd: &File, n: u8) -> Result<()> {
    let mut record = [11, n];
    request(fd, TIOCLINUX, Arg::Record(&mut record)).map(drop)
}

/// TIOCLINUX subcode 17: the console that receives kernel messages.
pub fn log(fd: &File) -> Result<u8> {
    let mut record = [17, 0];
    request(fd, TIOCLINUX, Arg::Record(&mut record)).map(|n| n as u8)
}

/// KDGETMODE: whether the console shows text (KD_TEXT, 0) or graphics
/// (KD_GRAPHICS, 1).
pub fn display_mode(fd: &File) -> Result<i32> {
    let mut record = [0u8; 4];
    request(fd, KDGETMODE, Arg::Record(&mut record))?;
    Ok(i32::from_ne_bytes(record))
}

/// KDGKBMETA: how the Meta key is sent, as the high bit (K_METABIT, 3) or as
/// an escape before the character (K_ESCPREFIX, 4).
pub fn meta_mode(fd: &File) -> Result<i32> {
    let mut record = [0u8; 4];
    request(fd, KDGKBMETA, Arg::Record(&mut record))?;
    Ok(i32::from_ne_bytes(record))
}

/// KDGKBMODE: the keyboard mode (K_RAW 0 to K_OFF 4).
pub fn keyboard_mode(fd: &File) -> Result<u8> {
    let mut record = [0u8; 4];
    request(fd, KDGKBMODE, Arg::Record(&mut record))?;
    Ok(i32::from_ne_bytes(record) as u8)
}

/// KDSKBMODE: set the keyboard mode.
pub fn set_keyboard_mode(fd: &File, mode: u8) -> Result<()> {
    value(fd, KDSKBMODE, mode.into())
}

/// KDGKBENT: the action at `index` of modifier table `table`.
pub fn key(fd: &File, table: u8, index: u8) -> Result<u16> {
    let mut record = [table, index, 0, 0];
    request(fd, KDGKBENT, Arg::Record(&mut record))?;
    Ok(u16::from_ne_bytes([record[2], record[3]]))
}

/// KDSKBENT: bind `value` at `index` of modifier table `table`.
pub fn set_key(fd: &File, table: u8, index: u8, value: u16) -> Result<()> {
    let [low, high] = value.to_ne_bytes();
    let mut record = [table, index, low, high];
    request(fd, KDSKBENT, Arg::Record(&mut record)).map(drop)
}

/// The longest function key string, not counting its terminating NUL.
pub const STRING_MAX: usize = 511;

/// KDGKBSENT: the string of function key `function`.
pub fn key_string(fd: &File, function: u8) -> Result<Vec<u8>> {
    let mut record = [0u8; 513];
    record[0] = function;
    request(fd, KDGKBSENT, Arg::Record(&mut record))?;
    Ok(record[1..]
        .iter()
        .copied()
        .take_while(|b| *b != 0)
        .collect())
}

/// KDSKBSENT: set the string of function key `function`. The text may not
/// contain NUL, and its length is at most STRING_MAX bytes.
pub fn set_key_string(fd: &File, function: u8, text: &[u8]) -> Result<()> {
    if text.len() > STRING_MAX || text.contains(&0) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut record = [0u8; 513];
    record[0] = function;
    record[1..=text.len()].copy_from_slice(text);
    request(fd, KDSKBSENT, Arg::Record(&mut record)).map(drop)
}

/// The most compose entries a keyboard holds.
pub const ACCENTS_MAX: usize = 256;

/// KDGKBDIACR: the compose table, as (accent, base, result) triples.
pub fn accents(fd: &File) -> Result<Vec<[u8; 3]>> {
    let mut record = vec![0u8; 4 + 3 * ACCENTS_MAX];
    request(fd, KDGKBDIACR, Arg::Record(&mut record))?;
    let count = u32::from_ne_bytes([record[0], record[1], record[2], record[3]]) as usize;
    Ok(record[4..]
        .chunks_exact(3)
        .take(count.min(ACCENTS_MAX))
        .map(|t| [t[0], t[1], t[2]])
        .collect())
}

/// KDSKBDIACR: replace the compose table.
pub fn set_accents(fd: &File, items: &[[u8; 3]]) -> Result<()> {
    if items.len() > ACCENTS_MAX {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut record = vec![0u8; 4 + 3 * ACCENTS_MAX];
    record[..4].copy_from_slice(&(items.len() as u32).to_ne_bytes());
    for (slot, item) in record[4..].chunks_exact_mut(3).zip(items) {
        slot.copy_from_slice(item);
    }
    request(fd, KDSKBDIACR, Arg::Record(&mut record)).map(drop)
}

fn keycode_record(scan: u32, code: u32) -> [u8; 8] {
    let mut record = [0u8; 8];
    record[..4].copy_from_slice(&scan.to_ne_bytes());
    record[4..].copy_from_slice(&code.to_ne_bytes());
    record
}

/// KDGETKEYCODE: the keycode assigned to scancode `scan`.
pub fn keycode(fd: &File, scan: u32) -> Result<u32> {
    let mut record = keycode_record(scan, 0);
    request(fd, KDGETKEYCODE, Arg::Record(&mut record))?;
    Ok(u32::from_ne_bytes([
        record[4], record[5], record[6], record[7],
    ]))
}

/// KDSETKEYCODE: assign keycode `code` to scancode `scan`.
pub fn set_keycode(fd: &File, scan: u32, code: u32) -> Result<()> {
    let mut record = keycode_record(scan, code);
    request(fd, KDSETKEYCODE, Arg::Record(&mut record)).map(drop)
}

/// One glyph slot: 32 rows, the visible ones first.
pub type Glyph = [u8; 32];
/// The most glyphs a console font holds.
pub const GLYPHS_MAX: usize = 512;

// struct consolefontdesc on LP64: count, height, padding, glyph pointer.
fn font_record(count: u16, height: u16, glyphs: u64) -> [u8; 16] {
    let mut record = [0u8; 16];
    record[..2].copy_from_slice(&count.to_ne_bytes());
    record[2..4].copy_from_slice(&height.to_ne_bytes());
    record[8..].copy_from_slice(&glyphs.to_ne_bytes());
    record
}

/// GIO_FONTX: the console font's cell height and glyphs. An empty list
/// denotes the built-in typeface.
pub fn font(fd: &File) -> Result<(u16, Vec<Glyph>)> {
    let mut glyphs = vec![[0u8; 32]; GLYPHS_MAX];
    let mut record = font_record(GLYPHS_MAX as u16, 0, glyphs.as_mut_ptr() as u64);
    request(fd, GIO_FONTX, Arg::Record(&mut record))?;
    let count = u16::from_ne_bytes([record[0], record[1]]);
    let height = u16::from_ne_bytes([record[2], record[3]]);
    glyphs.truncate(usize::from(count).min(GLYPHS_MAX));
    Ok((height, glyphs))
}

/// The console font's glyph width, height, and count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FontSize {
    pub width: u32,
    pub height: u32,
    pub count: u32,
}

// struct console_font_op on LP64: the operation, flags, width, height, glyph
// count, padding, and glyph pointer.
fn font_op_record(op: u32, width: u32, height: u32, count: u32) -> [u8; 32] {
    let mut record = [0u8; 32];
    for (bytes, field) in record
        .chunks_exact_mut(4)
        .zip([op, 0, width, height, count])
    {
        bytes.copy_from_slice(&field.to_ne_bytes());
    }
    record
}

/// The size of the console font, without its glyphs. Breenix answers from
/// GIO_FONTX, whose glyphs are 8 pixels wide; a count of 0 is its built-in
/// typeface. Elsewhere KDFONTOP answers, given room for the largest font.
pub fn font_size(fd: &File) -> Result<FontSize> {
    if cfg!(target_os = "breenix") {
        let (height, glyphs) = font(fd)?;
        return Ok(FontSize {
            width: 8,
            height: height.into(),
            count: glyphs.len() as u32,
        });
    }
    let mut record = font_op_record(KD_FONT_OP_GET, 32, 32, 4096);
    request(fd, KDFONTOP, Arg::Record(&mut record))?;
    let field = |i: usize| u32::from_ne_bytes(record[4 * i..4 * i + 4].try_into().unwrap());
    Ok(FontSize {
        width: field(2),
        height: field(3),
        count: field(4),
    })
}

/// PIO_FONTX: install `glyphs` (at most GLYPHS_MAX) with cell `height`.
pub fn set_font(fd: &File, height: u16, glyphs: &[Glyph]) -> Result<()> {
    if glyphs.len() > GLYPHS_MAX {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut copy = glyphs.to_vec();
    let mut record = font_record(copy.len() as u16, height, copy.as_mut_ptr() as u64);
    request(fd, PIO_FONTX, Arg::Record(&mut record)).map(drop)
}

/// VT_FONTRESET: return to the built-in typeface.
pub fn reset_font(fd: &File) -> Result<()> {
    value(fd, VT_FONTRESET, 0)
}

/// The most entries a Unicode map holds.
pub const MAP_MAX: usize = u16::MAX as usize;

// struct unimapdesc on LP64: count, padding, entry pointer.
fn map_record(count: u16, entries: u64) -> [u8; 16] {
    let mut record = [0u8; 16];
    record[..2].copy_from_slice(&count.to_ne_bytes());
    record[8..].copy_from_slice(&entries.to_ne_bytes());
    record
}

/// GIO_UNIMAP: the Unicode map, as (code point, glyph) pairs.
pub fn unicode_map(fd: &File) -> Result<Vec<[u16; 2]>> {
    let mut entries = vec![[0u16; 2]; MAP_MAX];
    let mut record = map_record(MAP_MAX as u16, entries.as_mut_ptr() as u64);
    request(fd, GIO_UNIMAP, Arg::Record(&mut record))?;
    let count = u16::from_ne_bytes([record[0], record[1]]);
    entries.truncate(usize::from(count));
    Ok(entries)
}

/// PIO_UNIMAP: replace the Unicode map. Breenix's request replaces the map
/// whole; Linux's adds to it, so there PIO_UNIMAPCLR clears it first
/// (ioctl_console(2)). Its record, struct unimapinit, is three shorts of hash
/// table advice, and zeros leave the sizes to the kernel.
pub fn set_unicode_map(fd: &File, pairs: &[[u16; 2]]) -> Result<()> {
    let count = u16::try_from(pairs.len()).map_err(|_| ErrorKind::InvalidInput)?;
    if !cfg!(target_os = "breenix") {
        request(fd, PIO_UNIMAPCLR, Arg::Record(&mut [0u8; 6]))?;
    }
    let mut copy = pairs.to_vec();
    let mut record = map_record(count, copy.as_mut_ptr() as u64);
    request(fd, PIO_UNIMAP, Arg::Record(&mut record)).map(drop)
}

/// The keyboard lights and lock flags of ioctl_kd(2).
pub const LED_SCROLL: u8 = 0x01;
pub const LED_NUM: u8 = 0x02;
pub const LED_CAPS: u8 = 0x04;

/// KDGETLED: the lights the console shows.
pub fn lights(fd: &File) -> Result<u8> {
    // ioctl_kd(2) writes one byte; the record is wider so a kernel that
    // writes an int stays inside it.
    let mut record = [0u8; 4];
    request(fd, KDGETLED, Arg::Record(&mut record))?;
    Ok(record[0] & 0x07)
}

/// KDSETLED: show `lights` (the low three bits), or, for None, return the
/// lights to the lock flags (ioctl_kd(2): any higher bit does).
pub fn set_lights(fd: &File, lights: Option<u8>) -> Result<()> {
    value(fd, KDSETLED, lights.map_or(0xff, |l| l & 0x07).into())
}

/// KDGKBLED: the lock flags, current in bits 0 to 2 and default in bits 4
/// to 6.
pub fn lock_flags(fd: &File) -> Result<u8> {
    let mut record = [0u8; 4];
    request(fd, KDGKBLED, Arg::Record(&mut record))?;
    Ok(record[0] & 0x77)
}

/// KDSKBLED: set the current and default lock flags, laid out as
/// lock_flags() reports them.
pub fn set_lock_flags(fd: &File, flags: u8) -> Result<()> {
    value(fd, KDSKBLED, (flags & 0x77).into())
}

/// KDKBDREP: set the keyboard's repeat delay and period, in milliseconds;
/// a negative field leaves that setting as it is. Returns the record the
/// kernel writes back.
pub fn repeat(fd: &File, delay: i32, period: i32) -> Result<(i32, i32)> {
    let mut record = [0u8; 8];
    record[..4].copy_from_slice(&delay.to_ne_bytes());
    record[4..].copy_from_slice(&period.to_ne_bytes());
    request(fd, KDKBDREP, Arg::Record(&mut record))?;
    let field = |i: usize| i32::from_ne_bytes(record[i..i + 4].try_into().unwrap());
    Ok((field(0), field(4)))
}

/// GIO_CMAP: the 16 colours, as red, green, and blue bytes in turn.
pub fn palette(fd: &File) -> Result<[u8; PALETTE]> {
    let mut record = [0u8; PALETTE];
    request(fd, GIO_CMAP, Arg::Record(&mut record))?;
    Ok(record)
}

/// PIO_CMAP: load the 16 colours.
pub fn set_palette(fd: &File, colours: &[u8; PALETTE]) -> Result<()> {
    let mut record = *colours;
    request(fd, PIO_CMAP, Arg::Record(&mut record)).map(drop)
}

/// GIO_SCRNMAP: the user-defined screen map, a font position per byte.
pub fn screen_map(fd: &File) -> Result<[u8; SCREEN_MAP]> {
    let mut record = [0u8; SCREEN_MAP];
    request(fd, GIO_SCRNMAP, Arg::Record(&mut record))?;
    Ok(record)
}

/// PIO_SCRNMAP: load the user-defined screen map.
pub fn set_screen_map(fd: &File, map: &[u8; SCREEN_MAP]) -> Result<()> {
    let mut record = *map;
    request(fd, PIO_SCRNMAP, Arg::Record(&mut record)).map(drop)
}

/// GIO_UNISCRNMAP: the user-defined screen map, a Unicode value per byte
/// (U+F000 to U+F0FF address the font directly).
pub fn unicode_screen_map(fd: &File) -> Result<[u16; SCREEN_MAP]> {
    let mut record = [0u8; 2 * SCREEN_MAP];
    request(fd, GIO_UNISCRNMAP, Arg::Record(&mut record))?;
    let mut map = [0u16; SCREEN_MAP];
    for (entry, bytes) in map.iter_mut().zip(record.chunks_exact(2)) {
        *entry = u16::from_ne_bytes([bytes[0], bytes[1]]);
    }
    Ok(map)
}

/// PIO_UNISCRNMAP: load the user-defined screen map as Unicode values.
pub fn set_unicode_screen_map(fd: &File, map: &[u16; SCREEN_MAP]) -> Result<()> {
    let mut record = [0u8; 2 * SCREEN_MAP];
    for (bytes, entry) in record.chunks_exact_mut(2).zip(map) {
        bytes.copy_from_slice(&entry.to_ne_bytes());
    }
    request(fd, PIO_UNISCRNMAP, Arg::Record(&mut record)).map(drop)
}

/// Whether VT_RESIZE alone resizes what the consoles show. Breenix draws its
/// text consoles on a frame buffer itself, so its VT_RESIZE lays them out
/// again; elsewhere VT_RESIZE changes only the kernel's idea of the size, and
/// the video card has to be programmed to match first (resizecons(8)).
pub const RESIZE_REDRAWS: bool = cfg!(target_os = "breenix");

/// VT_RESIZE: set the consoles' rows and columns (struct vt_sizes, whose
/// third field is no longer used).
pub fn resize(fd: &File, rows: u16, columns: u16) -> Result<()> {
    let mut record = [0u8; 6];
    record[..2].copy_from_slice(&rows.to_ne_bytes());
    record[2..4].copy_from_slice(&columns.to_ne_bytes());
    request(fd, VT_RESIZE, Arg::Record(&mut record)).map(drop)
}

/// The TIOCLINUX blanking requests: TIOCLINUX(2const) and console_ioctl(4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Blank {
    /// Subcode 14, TIOCL_BLANKSCREEN.
    Force,
    /// Subcode 4, TIOCL_UNBLANKSCREEN.
    Poke,
    /// Subcode 15, TIOCL_BLANKEDSCREEN: the blanked console, or 0.
    Query,
}

/// Blank or unblank the shown console, or ask which one is blanked.
pub fn blank(fd: &File, action: Blank) -> Result<i32> {
    let subcode = match action {
        Blank::Force => 14,
        Blank::Poke => 4,
        Blank::Query => 15,
    };
    let mut record = [subcode, 0];
    request(fd, TIOCLINUX, Arg::Record(&mut record))
}

/// The visible and virtual sizes and the depth that fb(4) reports.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub virtual_width: u32,
    pub virtual_height: u32,
    pub depth: u32,
}

/// FBIOGET_VSCREENINFO on a frame buffer device.
pub fn screen(fd: &File) -> Result<Screen> {
    let mut record = [0u8; SCREENINFO];
    request(fd, FBIOGET_VSCREENINFO, Arg::Record(&mut record))?;
    let field = |i: usize| u32::from_ne_bytes(record[4 * i..4 * i + 4].try_into().unwrap());
    Ok(Screen {
        width: field(0),
        height: field(1),
        virtual_width: field(2),
        virtual_height: field(3),
        depth: field(6),
    })
}

/// One display mode, with its scale in percent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}

/// The display's modes, the one in use, and the largest size it takes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Display {
    pub modes: Vec<Mode>,
    pub current: usize,
    pub max_width: u32,
    pub max_height: u32,
}

impl Display {
    pub fn current_mode(&self) -> &Mode {
        &self.modes[self.current]
    }
}

/// Breenix's GPU display modes (docs/gui/gpu-abi.md). Other hosts have no
/// such interface and refuse.
pub fn display() -> Result<Display> {
    let display = backend::display()?;
    if display.current >= display.modes.len() {
        return Err(io::Error::other("cannot read display modes"));
    }
    Ok(display)
}

/// Select display mode `index` of display().
pub fn set_display_mode(index: usize) -> Result<()> {
    backend::set_display_mode(u32::try_from(index).map_err(|_| ErrorKind::InvalidInput)?)
}

/// Whether this host has virtual consoles.
pub fn supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "breenix"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_have_the_documented_layout() {
        let record = font_record(256, 16, 0x1122_3344_5566_7788);
        assert_eq!(record[..4], [0, 1, 16, 0]);
        assert_eq!(record[4..8], [0; 4]);
        assert_eq!(record[8..], 0x1122_3344_5566_7788u64.to_ne_bytes());
        let record = map_record(3, 9);
        assert_eq!(record[..2], 3u16.to_ne_bytes());
        assert_eq!(record[8..], 9u64.to_ne_bytes());
        assert_eq!(keycode_record(0xef, 112)[..4], 0xefu32.to_ne_bytes());
        let record = font_op_record(1, 8, 16, 256);
        assert_eq!(record[..4], 1u32.to_ne_bytes());
        assert_eq!(record[8..12], 8u32.to_ne_bytes());
        assert_eq!(record[12..16], 16u32.to_ne_bytes());
        assert_eq!(record[16..20], 256u32.to_ne_bytes());
        assert_eq!(record[20..], [0; 12]);
    }

    #[test]
    fn the_wave_requests_refuse_a_non_console() {
        let null = open(Path::new("/dev/null"), Access::ReadWrite, false).unwrap();
        let enotty = Some(crate::errno::ENOTTY);
        assert_eq!(lights(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(lock_flags(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(repeat(&null, -1, -1).unwrap_err().raw_os_error(), enotty);
        assert_eq!(palette(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(screen_map(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(
            unicode_screen_map(&null).unwrap_err().raw_os_error(),
            enotty
        );
        assert_eq!(resize(&null, 25, 80).unwrap_err().raw_os_error(), enotty);
        assert_eq!(display_mode(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(meta_mode(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(font_size(&null).unwrap_err().raw_os_error(), enotty);
        assert_eq!(keycode(&null, 1).unwrap_err().raw_os_error(), enotty);
        assert_eq!(unicode_map(&null).unwrap_err().raw_os_error(), enotty);
        let e = set_unicode_map(&null, &[[0x41, 1]]).unwrap_err();
        assert_eq!(e.raw_os_error(), enotty);
        let e = blank(&null, Blank::Query).unwrap_err();
        assert_eq!(e.raw_os_error(), enotty);
    }

    #[test]
    fn a_non_console_is_refused() {
        let null = open(Path::new("/dev/null"), Access::ReadWrite, false).unwrap();
        let e = state(&null).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(crate::errno::ENOTTY));
        let e = screen(&null).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(crate::errno::ENOTTY));
    }

    #[cfg(not(target_os = "breenix"))]
    #[test]
    fn breenix_tables_stay_on_breenix() {
        let null = open(Path::new("/dev/null"), Access::ReadWrite, false).unwrap();
        assert_eq!(
            key(&null, 0, 30).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(font(&null).unwrap_err().kind(), ErrorKind::Unsupported);
        assert_eq!(display().unwrap_err().kind(), ErrorKind::Unsupported);
    }
}
