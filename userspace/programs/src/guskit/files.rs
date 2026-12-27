//! The files that Gus Kit opens and writes. A drawing is one of its own (`gus`), and a PNG is a picture of one for other
//! programs, with nothing else in it.
//!
//! The picture is the smallest one with everything that is drawn (`Drawing::used`), one still frame of what moves
//! (`Canvas::still`). Of paper that was colored and has nothing on it, it is a piece (`SWATCH`). It is made and written
//! `STRIP` rows at a time, so that a picture of any size takes little memory.
//!
//! Before Gus Kit had files of its own it saved a PNG that had the drawing itself beside the picture, in a chunk `THINGS`,
//! which every other program passes over. These open as drawings for good:
//!
//! | bytes | what |
//! | --- | --- |
//! | 1 | the layout's version, 2 |
//! | 1 | how much smaller the picture is than the drawing: 2 to the power of this |
//! | 4 | the sum of the picture (`Sum`) |
//! | 4, 4, 4 | the place in the middle of the view, and its zoom in 256ths of true size |
//! | the rest | the drawing (`Drawing::from_bytes`), which leaves out what a picture of its own size shows |
//!
//! Older ones are 4096 pixels on a side at most and show all of the paper that a window had. In their `THINGS`,
//! version 1, the CRC-32 of the still picture's RGB bytes comes before the drawing. The oldest have what moves in
//! `MOVES`:
//!
//! | bytes | what |
//! | --- | --- |
//! | 1 | the layout's version, 1 |
//! | 4, 4 | the image's width and height |
//! | 4 | the CRC-32 of the still picture's RGB bytes |
//! | 5 or 8 each | runs that cover the image row by row: a material's number or 0, the pixels, and for a material the RGB color it was painted with |
//!
//! A copy of unsaved work that Gus Kit wrote by itself has an empty chunk `COPY` as well.
//!
//! Integers are big-endian, as elsewhere in a PNG. A chunk that says anything else, or belongs to another picture, is left
//! out, and the still picture opens.
use super::{scene::{pack::{FIRST, LAYOUT}, Drawing}, Canvas};
use libimg::crc::{crc32, crc32_parts};
use libcollab::wire::Area;
use std::{io::Read, path::Path};

#[path = "gus.rs"]
mod gus;
pub use gus::Trouble;

/// Ancillary, private, and not safe to copy into a picture that another program changed.
const MOVES: &[u8; 4] = b"gkMT";
const THINGS: &[u8; 4] = b"gkOB";
const COPY: &[u8; 4] = b"gkCP";
const PNG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// The rows of a picture that are in memory at once.
const STRIP: i32 = 64;
/// The longest side of a picture, and the most pixels of one: what our own reader takes, and other programs open.
const LONGEST: u32 = 16_384;
const LARGEST: u64 = 16_777_216;
/// The longest side of the small picture in a drawing's file.
const TINY: i32 = 480;
/// The picture of paper with nothing on it.
const SWATCH: (i32, i32) = (640, 400);

/// What a picture of a drawing is like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    /// As large as the drawing. One that is too large for that is refused.
    Whole,
    /// As much smaller as it must be.
    Smaller,
}

/// Where somebody looks on a drawing: the place in the middle, and the zoom in 256ths of true size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look { pub at: (i32, i32), pub zoom: u32 }

impl Default for Look { fn default() -> Self { Self { at: (0, 0), zoom: 256 } } }

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Nothing is drawn.
    Empty,
    /// No picture can be that large.
    TooLarge(i32, i32),
    Other(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("There is nothing to save yet. Draw something first"),
            Self::TooLarge(w, h) => write!(f, "The drawing is {w} by {h} pixels, too large for a picture"),
            Self::Other(why) => f.write_str(why),
        }
    }
}

/// The ending of a drawing's file.
pub const ENDING: &str = "gus";
/// Whether a file of that name is a drawing's.
pub fn is_drawing(path: &Path) -> bool { path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ENDING)) }
/// Whether these are the first bytes of a file that Gus Kit opens.
pub fn begins(file: &[u8]) -> bool { gus::is_ours(file) || file.starts_with(PNG) || file.starts_with(b"BM") }
/// Whether a picture can have that size.
fn is_picture(w: i32, h: i32) -> bool { w as u32 <= LONGEST && h as u32 <= LONGEST && i64::from(w) * i64::from(h) <= LARGEST as i64 }

/// What a picture shows of a drawing on which somebody looks there: everything, or of paper without anything on it a piece.
fn shown(drawing: &Drawing, look: Look) -> Area {
    drawing.used().unwrap_or(Area::new(look.at.0.saturating_sub(SWATCH.0 / 2), look.at.1.saturating_sub(SWATCH.1 / 2), SWATCH.0, SWATCH.1))
}
/// An area from so far off that a pixel stands for 2 to the power of `far` on each side: from the one that has its first
/// pixel to the one that has the last, wherever these begin on the drawing.
fn from_afar(a: Area, far: u8) -> Area {
    let (x, y) = (a.x >> far, a.y >> far);
    Area::new(x, y, (a.x + a.w - 1 >> far) - x + 1, (a.y + a.h - 1 >> far) - y + 1)
}

/// The bytes of a drawing's file, with all of it.
pub fn pack(drawing: &Drawing, look: Look) -> Result<Vec<u8>, Error> { gus::write(drawing, look, false) }
/// The same for a copy that Gus Kit makes of unsaved work.
pub fn pack_copy(drawing: &Drawing, look: Look) -> Result<Vec<u8>, Error> { gus::write(drawing, look, true) }
/// The bytes of a PNG with these strips of RGB pixels, one below the other. All that Gus Kit makes PNGs of comes here.
pub(super) fn encode((w, h): (u32, u32), strips: impl Iterator<Item = Vec<u8>>) -> Result<Vec<u8>, libimg::png::PngError> {
    libimg_encode::encode((w, h, strips, Vec::new))
}
/// The bytes of a PNG with a picture of a drawing, and nothing else.
pub fn export(drawing: &Drawing, look: Look, picture: Picture) -> Result<Vec<u8>, Error> {
    if drawing.is_bare() { return Err(Error::Empty); }
    let used = shown(drawing, look);
    let fits = |far: &u8| { let a = from_afar(used, *far); is_picture(a.w, a.h) };
    let far = if fits(&0) { 0 } else if picture == Picture::Smaller { (1..31).find(fits).unwrap_or(30) } else { return Err(Error::TooLarge(used.w, used.h)) };
    let Area { x, y, w, h } = from_afar(used, far);
    let strips = (0..h).step_by(STRIP as usize).map(|row| drawing.part_from(Area::new(x, y + row, w, STRIP.min(h - row)), far).still());
    encode((w as u32, h as u32), strips).map_err(|e| Error::Other(format!("PNG encode: {e:?}")))
}
/// RGB pixels as a PNG.
pub fn png(rgb: Vec<u8>, (w, h): (usize, usize)) -> Option<Vec<u8>> { encode((w as u32, h as u32), std::iter::once(rgb)).ok() }
/// RGB pixels in a smaller size, or a larger one, each the mean of the ones it stands for.
pub fn shrink(rgb: &[u8], (from_w, from_h): (usize, usize), (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let span = |i: usize, from: usize, to: usize| { let start = i * from / to; start..((i + 1) * from / to).max(start + 1) };
    let mut small = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let (rows, columns) = (span(y, from_h, h), span(x, from_w, w));
            let mut sums = [0; 3];
            for j in rows.clone() { for pixel in rgb.get((j * from_w + columns.start) * 3..(j * from_w + columns.end) * 3)?.as_chunks::<3>().0 { for part in 0..3 { sums[part] += usize::from(pixel[part]); } } }
            small.extend(sums.map(|sum| (sum / (rows.len() * columns.len())) as u8));
        }
    }
    Some(small)
}
/// The size of a picture as large as it fits into another size.
pub fn fit((from_w, from_h): (usize, usize), (w, h): (usize, usize)) -> (usize, usize) {
    if from_w * h > from_h * w { (w, (from_h * w / from_w).max(1)) } else { ((from_w * h / from_h).max(1), h) }
}
/// The small picture of a drawing, a PNG: drawn up to twice as large, and then each pixel the mean of the ones it stands for.
fn tiny(drawing: &Drawing, look: Look) -> Option<Vec<u8>> {
    let used = shown(drawing, look);
    let seen = (0..31).map(|far| (from_afar(used, far), far)).find(|(a, _)| a.w.max(a.h) <= 2 * TINY);
    let (area, far) = seen?;
    let (still, from) = (drawing.part_from(area, far).still(), (area.w as usize, area.h as usize));
    let most = TINY as usize;
    if from.0.max(from.1) <= most { return png(still, from); }
    let to = fit(from, (most, most));
    png(shrink(&still, from, to)?, to)
}
/// The pixels and the size of the small picture in a drawing's file, from its first `TINY_WITHIN` bytes alone.
fn small(file: &[u8]) -> Option<(Vec<u8>, (usize, usize))> {
    let png = gus::small(file)?;
    let side = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?) as usize);
    let size = (side(16)?, side(20)?);
    if size.0.max(size.1) > TINY as usize { return None; }
    let image = libimg::png::decode(png).ok()?;
    Some((image.pixels.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect(), size))
}
const TINY_WITHIN: u64 = 1 << 20;
/// The longest file of a picture that is read only to show it small.
const GLIMPSED: u64 = 32 << 20;
/// What a file shows before anybody opens it, as pixels and their size. Nobody chose the file, so it takes little memory
/// whatever it is: of a drawing only the small picture in it is read, and of a picture for other programs its pixels, but
/// no drawing beside them. `None` for a drawing without a small picture, for a picture in a longer file than `GLIMPSED`,
/// and for what Gus Kit cannot open.
pub fn glimpse(mut file: impl Read) -> Option<(Vec<u8>, (usize, usize))> {
    let mut bytes = Vec::new();
    file.by_ref().take(TINY_WITHIN).read_to_end(&mut bytes).ok()?;
    if !begins(&bytes) || gus::is_ours(&bytes) { return small(&bytes); }
    file.take(GLIMPSED + 1 - bytes.len() as u64).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > GLIMPSED { return None; }
    let (rest, drawn) = take(THINGS, &bytes);
    let (plain, moving) = take(MOVES, &rest);
    let (w, h, rgb) = pixels(&plain).ok()?;
    let (w, h) = (w as usize, h as usize);
    if w == 0 || rgb.len() != w * h * 3 { return None; }
    // One of before can have much white paper round what is drawn.
    let ends = |row: &[u8]| { let is = |p: &[u8]| p != [255; 3]; Some((row.chunks_exact(3).position(is)?, row.chunks_exact(3).rposition(is)?)) };
    let used = rgb.chunks_exact(w * 3).enumerate().filter_map(|(y, row)| ends(row).map(|(first, last)| (first, y, last, y))).reduce(|a, b| (a.0.min(b.0), a.1, a.2.max(b.2), b.3));
    let Some((left, top, right, foot)) = used.filter(|_| drawn.is_some() || moving.is_some()) else { return Some((rgb, (w, h))) };
    let rows = rgb.chunks_exact(w * 3).take(foot + 1).skip(top);
    Some((rows.flat_map(|row| &row[left * 3..(right + 1) * 3]).copied().collect(), (right + 1 - left, foot + 1 - top)))
}
/// Whether a file is a copy that Gus Kit made of unsaved work, and nobody wrote over it since.
pub fn is_copy(file: &[u8]) -> bool { gus::is_copy(file) || take(COPY, file).1.is_some() }

/// The CRC-32 of those of a picture's strips, by which a chunk says that it belongs to it.
fn sum(rgb: &[u8], width: u32) -> u32 {
    crc32(&rgb.chunks((width as usize * 3 * STRIP as usize).max(1)).flat_map(|strip| crc32(strip).to_be_bytes()).collect::<Vec<_>>())
}
/// A PNG without its first chunk of that name, and what that holds if it is whole. The picture's own
/// decoder refuses a file with any damaged chunk. A file of another kind stays as it is.
fn take<'a>(name: &[u8; 4], png: &'a [u8]) -> (std::borrow::Cow<'a, [u8]>, Option<&'a [u8]>) {
    if !png.starts_with(PNG) { return (png.into(), None); }
    let mut at = PNG.len();
    while let Some(head) = png.get(at..at + 8) {
        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(end) = at.checked_add(length).and_then(|n| n.checked_add(12)).filter(|&end| end <= png.len()) else { break };
        if &head[4..] == name {
            let body = &png[at + 8..end - 4];
            let whole = crc32_parts(name, body).to_be_bytes() == png[end - 4..end];
            return ([&png[..at], &png[end..]].concat().into(), whole.then_some(body));
        }
        at = end;
    }
    (png.into(), None)
}
fn word(b: &[u8]) -> Option<u32> { Some(u32::from_be_bytes(b.try_into().ok()?)) }
/// The materials that a `MOVES` chunk gives the pixels of `still`, and those pixels with the colors
/// the materials were painted with; `None` unless it was made for that picture.
fn moves(body: &[u8], width: u32, height: u32, still: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (head, mut runs) = body.split_at_checked(13)?;
    if head[0] != 1 || word(&head[1..5])? != width || word(&head[5..9])? != height || word(&head[9..13])? != crc32(still) { return None; }
    let (mut cells, mut rgb) = (Vec::with_capacity(still.len() / 3), still.to_vec());
    while !runs.is_empty() {
        let (run, rest) = runs.split_at_checked(5)?;
        let (material, count) = (run[0], word(&run[1..])? as usize);
        let start = cells.len();
        if count == 0 || count > rgb.len() / 3 - start { return None; }
        runs = rest;
        if material != 0 {
            if !Canvas::knows(material) { return None; }
            let (color, rest) = runs.split_at_checked(3)?;
            for p in rgb[start * 3..(start + count) * 3].chunks_exact_mut(3) { p.copy_from_slice(color); }
            runs = rest;
        }
        cells.resize(start + count, material);
    }
    (cells.len() * 3 == rgb.len()).then_some((cells, rgb))
}

/// The drawing in a `THINGS` chunk, and where its maker looked, if it was made for that picture.
fn things(body: &[u8], width: u32, height: u32, still: &[u8]) -> Option<Opened> {
    let shown = ((width as i32, height as i32), still);
    match *body.first()? {
        FIRST => {
            let (head, bytes) = body.split_at_checked(5)?;
            if head[1..] != crc32(still).to_be_bytes() { return None; }
            let (drawing, corner) = Drawing::from_bytes(FIRST, bytes, Some(shown))?;
            Some(Opened { drawing, look: Some(middle(corner, width, height)) })
        }
        LAYOUT => {
            let (head, bytes) = body.split_at_checked(18)?;
            if word(&head[2..6])? != sum(still, width) { return None; }
            let (drawing, _) = Drawing::from_bytes(LAYOUT, bytes, (head[1] == 0).then_some(shown))?;
            Some(Opened { drawing, look: Some(Look { at: (word(&head[6..10])? as i32, word(&head[10..14])? as i32), zoom: word(&head[14..18])? }) })
        }
        _ => None,
    }
}
fn middle((x, y): (i32, i32), width: u32, height: u32) -> Look { Look { at: (x + width as i32 / 2, y + height as i32 / 2), zoom: 256 } }

/// A drawing from a file, and where to look on it if the file says so.
pub struct Opened { pub drawing: Drawing, pub look: Option<Look> }

/// A drawing from any file that Gus Kit opens, by what is in it and not by its name.
pub fn decode(bytes: &[u8]) -> Result<Opened, Trouble> {
    if gus::is_ours(bytes) { gus::read(bytes) } else { picture(bytes).map_err(Trouble::Other) }
}
/// The size and the RGB pixels of a picture that any program can have made, on white where it is transparent.
fn pixels(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let bmp = bytes.starts_with(b"BM");
    if !bmp && !bytes.starts_with(PNG) { return Err("This is no drawing and no picture that Gus Kit opens".into()); }
    // Inspect dimensions before the decoder allocates its native-size buffers: an image that is too large is refused
    // without replacing the drawing.
    let native = match bmp {
        true if bytes.len() >= 26 => {
            if u32::from_le_bytes(bytes[14..18].try_into().unwrap()) == 12 {
                Some((u64::from(u16::from_le_bytes(bytes[18..20].try_into().unwrap())),
                      u64::from(u16::from_le_bytes(bytes[20..22].try_into().unwrap()))))
            } else {
                let w = u32::from_le_bytes(bytes[18..22].try_into().unwrap());
                let h = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
                Some((u64::from(w), u64::from(h.unsigned_abs())))
            }
        }
        false if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" =>
            Some((u64::from(u32::from_be_bytes(bytes[16..20].try_into().unwrap())),
                  u64::from(u32::from_be_bytes(bytes[20..24].try_into().unwrap())))),
        _ => None,
    };
    if let Some((w, h)) = native {
        if w > LONGEST.into() || h > LONGEST.into() || w * h > LARGEST { return Err(format!("Image {w}x{h} is too large ({LONGEST} per side, 16 megapixels); drawing unchanged")); }
    }
    if bmp { return libimg::bmp::decode_bmp(bytes).map(|image| (image.width, image.height, image.rgb)).map_err(|e| format!("BMP decode: {e:?}")); }
    let image = libimg::png::decode(bytes).map_err(|e| format!("PNG decode: {e:?}"))?;
    // Decoded PNG is premultiplied BGRA; composite transparent pixels on white.
    let rgb = image.pixels.chunks_exact(4).flat_map(|p| [p[2].saturating_add(255-p[3]), p[1].saturating_add(255-p[3]), p[0].saturating_add(255-p[3])]).collect();
    Ok((image.width, image.height, rgb))
}
/// What a picture shows, and the drawing that one of before has beside that.
fn picture(bytes: &[u8]) -> Result<Opened, String> {
    let (rest, drawn) = take(THINGS, bytes);
    let (plain, chunk) = take(MOVES, &rest);
    let (w, h, rgb) = pixels(&plain)?;
    if let Some(opened) = drawn.and_then(|body| things(body, w, h, &rgb)) { return Ok(opened); }
    if let Some((cells, rgb)) = chunk.and_then(|body| moves(body, w, h, &rgb)) {
        let mut canvas = Canvas::from_pixels(w as usize, h as usize, &rgb).ok_or("PNG decode: size")?;
        canvas.set_materials(cells);
        return Ok(Opened { drawing: Drawing::on_paper(&canvas), look: Some(middle((0, 0), w, h)) });
    }
    let drawing = Canvas::from_pixels(w as usize, h as usize, &rgb).and_then(|canvas| Drawing::of_picture(canvas.into())).ok_or("the image has no pixels")?;
    Ok(Opened { drawing, look: None })
}
