//! A drawing as a picture file, and back.
//!
//! The picture is the smallest one with everything that is drawn (`Drawing::used`), one still frame of what moves
//! (`Canvas::still`). Of paper that was colored and has nothing on it, it is a piece (`SWATCH`). It is made and written
//! `STRIP` rows at a time, so that a picture of any size takes little memory. A PNG has the drawing itself in a chunk of its
//! own, `THINGS`, which every other program passes over:
//!
//! | bytes | what |
//! | --- | --- |
//! | 1 | the layout's version, 2 |
//! | 1 | how much smaller the picture is than the drawing: 2 to the power of this |
//! | 4 | the sum of the picture (`Sum`) |
//! | 4, 4, 4 | the place in the middle of the view, and its zoom in 256ths of true size |
//! | the rest | the drawing (`Drawing::to_bytes`), whose paper leaves out what a picture of its own size shows |
//!
//! Files of before are 4096 pixels on a side at most and show all of the paper that a window had. In their `THINGS`,
//! version 1, the CRC-32 of the still picture's RGB bytes comes before the drawing. Older ones have what moves in
//! `MOVES`:
//!
//! | bytes | what |
//! | --- | --- |
//! | 1 | the layout's version, 1 |
//! | 4, 4 | the image's width and height |
//! | 4 | the CRC-32 of the still picture's RGB bytes |
//! | 5 or 8 each | runs that cover the image row by row: a material's number or 0, the pixels, and for a material the RGB color it was painted with |
//!
//! A copy of unsaved work that Gus Kit wrote by itself has an empty chunk `COPY` as well. A save over it has none, so the
//! next run knows a copy that somebody opened and saved from one that is still what it was.
//!
//! Integers are big-endian, as elsewhere in a PNG. A chunk that says anything else, or belongs to another picture, is left
//! out, and the still picture opens.
use super::{scene::{pack::{FIRST, LAYOUT}, Drawing}, Canvas};
use libimg::crc::{crc32, crc32_parts};
use libcollab::wire::Area;
use std::cell::RefCell;

/// Ancillary, private, and not safe to copy into a picture that another program changed.
const MOVES: &[u8; 4] = b"gkMT";
const THINGS: &[u8; 4] = b"gkOB";
const COPY: &[u8; 4] = b"gkCP";
/// The bytes of a chunk without any data, as a PNG's last one is.
const BARE: usize = 12;
const SIGNATURE: usize = 8;
/// The rows of a picture that are in memory at once.
const STRIP: i32 = 64;
/// The longest side of a picture, and the most pixels of one: what our own reader takes, and other programs open.
const LONGEST: u32 = 16_384;
const LARGEST: u64 = 16_777_216;
/// The longest side of the picture in a copy of unsaved work.
const SMALL: i32 = 1024;
/// The picture of paper with nothing on it.
const SWATCH: (i32, i32) = (640, 400);

/// The picture beside a drawing in its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    /// As large as the drawing. One that is too large for that is refused.
    Whole,
    /// As much smaller as it must be.
    Smaller,
    /// Small, for a file that Gus Kit alone opens: a large drawing's own is most of what a file takes, in time and in room.
    Small,
}

/// Where somebody looks on a drawing: the place in the middle, and the zoom in 256ths of true size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look { pub at: (i32, i32), pub zoom: u32 }

impl Default for Look { fn default() -> Self { Self { at: (0, 0), zoom: 256 } } }

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Nothing is drawn.
    Empty,
    /// No picture can be that large. A smaller one can carry the drawing.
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

fn format(name: &str) -> Result<&str, String> {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "bmp" => Ok("bmp"),
        "png" => Ok("png"),
        _ => Err("unsupported image extension".into()),
    }
}
/// Whether a picture can have that size.
fn is_picture(w: i32, h: i32) -> bool { w as u32 <= LONGEST && h as u32 <= LONGEST && i64::from(w) * i64::from(h) <= LARGEST as i64 }

/// What a chunk says to belong to a picture: the CRC-32 of those of its strips.
#[derive(Default)]
struct Sum(Vec<u8>);
impl Sum {
    fn add(&mut self, strip: &[u8]) { self.0.extend_from_slice(&crc32(strip).to_be_bytes()); }
    fn of(rgb: &[u8], width: u32) -> u32 {
        let mut sum = Self::default();
        for strip in rgb.chunks((width as usize * 3 * STRIP as usize).max(1)) { sum.add(strip); }
        crc32(&sum.0)
    }
}

/// The bytes of the file `name` that holds a drawing. Whatever its picture is, the drawing in it is whole.
pub(super) fn encode(name: &str, drawing: &Drawing, look: Look, picture: Picture) -> Result<Vec<u8>, Error> {
    let format = format(name).map_err(Error::Other)?;
    if drawing.is_bare() { return Err(Error::Empty); }
    let used = drawing.used().unwrap_or(Area::new(look.at.0 - SWATCH.0 / 2, look.at.1 - SWATCH.1 / 2, SWATCH.0, SWATCH.1));
    // From the square that has the first pixel to the one that has the last, wherever these begin on the drawing.
    let size = |far: u8| ((used.x + used.w - 1 >> far) - (used.x >> far) + 1, (used.y + used.h - 1 >> far) - (used.y >> far) + 1);
    let fits = |far: u8| { let (w, h) = size(far); is_picture(w, h) && (picture != Picture::Small || w.max(h) <= SMALL) };
    let far = if fits(0) { 0 } else if picture != Picture::Whole && format == "png" { (1..31).find(|&far| fits(far)).unwrap_or(30) } else { return Err(Error::TooLarge(used.w, used.h)) };
    if format == "bmp" { return Ok(libimg::bmp::encode_bmp_24(used.w as u32, used.h as u32, &drawing.part(used).still())); }
    let (w, h) = size(far);
    let sum = RefCell::new(Sum::default());
    let strips = (0..h).step_by(STRIP as usize).map(|y| {
        let rgb = drawing.part_from(Area::new(used.x >> far, (used.y >> far) + y, w, STRIP.min(h - y)), far).still();
        sum.borrow_mut().add(&rgb);
        rgb
    });
    let things = || {
        let mut body = vec![LAYOUT, far];
        for n in [crc32(&sum.borrow().0), look.at.0 as u32, look.at.1 as u32, look.zoom] { body.extend_from_slice(&n.to_be_bytes()); }
        body.extend_from_slice(&drawing.to_bytes((far == 0).then_some(used)));
        vec![(*THINGS, body)]
    };
    libimg_encode::encode((w as u32, h as u32, strips, things)).map_err(|e| Error::Other(format!("PNG encode: {e:?}")))
}
/// The same for the copy that Gus Kit makes of unsaved work, a PNG.
pub(super) fn encode_copy(name: &str, drawing: &Drawing, look: Look) -> Result<Vec<u8>, Error> {
    let mut png = encode(name, drawing, look, Picture::Small)?;
    let end = png.len() - BARE;
    png.splice(end..end, [&[0; 4][..], COPY, &crc32(COPY).to_be_bytes()].concat());
    Ok(png)
}
/// Whether a file is such a copy, and nobody wrote over it since.
pub(super) fn is_copy(png: &[u8]) -> bool { take(COPY, png).1.is_some() }
/// Whether a file of that name keeps what moves.
pub fn keeps_movement(name: &str) -> bool { format(name) == Ok("png") }

/// A PNG without its first chunk of that name, and what that holds if it is whole. The picture's own
/// decoder refuses a file with any damaged chunk.
fn take<'a>(name: &[u8; 4], png: &'a [u8]) -> (std::borrow::Cow<'a, [u8]>, Option<&'a [u8]>) {
    let mut at = SIGNATURE;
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
            if word(&head[2..6])? != Sum::of(still, width) { return None; }
            let (drawing, _) = Drawing::from_bytes(LAYOUT, bytes, (head[1] == 0).then_some(shown))?;
            Some(Opened { drawing, look: Some(Look { at: (word(&head[6..10])? as i32, word(&head[10..14])? as i32), zoom: word(&head[14..18])? }) })
        }
        _ => None,
    }
}
fn middle((x, y): (i32, i32), width: u32, height: u32) -> Look { Look { at: (x + width as i32 / 2, y + height as i32 / 2), zoom: 256 } }

/// A drawing from a file, and where to look on it if the file says so.
pub struct Opened { pub drawing: Drawing, pub look: Option<Look> }

pub fn decode(name: &str, bytes: &[u8]) -> Result<Opened, String> {
    // Inspect dimensions before the decoder allocates its native-size buffers: an image that is too large is refused
    // without replacing the drawing.
    let native = match format(name)? {
        "bmp" if bytes.len() >= 26 && &bytes[..2] == b"BM" => {
            if u32::from_le_bytes(bytes[14..18].try_into().unwrap()) == 12 {
                Some((u64::from(u16::from_le_bytes(bytes[18..20].try_into().unwrap())),
                      u64::from(u16::from_le_bytes(bytes[20..22].try_into().unwrap()))))
            } else {
                let w = u32::from_le_bytes(bytes[18..22].try_into().unwrap());
                let h = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
                Some((u64::from(w), u64::from(h.unsigned_abs())))
            }
        }
        "png" if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR" =>
            Some((u64::from(u32::from_be_bytes(bytes[16..20].try_into().unwrap())),
                  u64::from(u32::from_be_bytes(bytes[20..24].try_into().unwrap())))),
        _ => None,
    };
    if let Some((w, h)) = native {
        if w > LONGEST.into() || h > LONGEST.into() || w * h > LARGEST { return Err(format!("Image {w}x{h} is too large ({LONGEST} per side, 16 megapixels); drawing unchanged")); }
    }
    let (w, h, rgb) = match format(name)? {
        "bmp" => { let image = libimg::bmp::decode_bmp(bytes).map_err(|e| format!("BMP decode: {e:?}"))?; (image.width, image.height, image.rgb) },
        _ => {
            let (rest, drawn) = take(THINGS, bytes);
            let (picture, chunk) = take(MOVES, &rest);
            let image = libimg::png::decode(&picture).map_err(|e| format!("PNG decode: {e:?}"))?;
            // Decoded PNG is premultiplied BGRA; composite transparent pixels on white.
            let rgb: Vec<u8> = image.pixels.chunks_exact(4).flat_map(|p| [p[2].saturating_add(255-p[3]), p[1].saturating_add(255-p[3]), p[0].saturating_add(255-p[3])]).collect();
            let (w, h) = (image.width, image.height);
            drop(image);
            if let Some(opened) = drawn.and_then(|body| things(body, w, h, &rgb)) { return Ok(opened); }
            if let Some((cells, rgb)) = chunk.and_then(|body| moves(body, w, h, &rgb)) {
                let mut canvas = Canvas::from_pixels(w as usize, h as usize, &rgb).ok_or("PNG decode: size")?;
                canvas.set_materials(cells);
                return Ok(Opened { drawing: Drawing::on_paper(&canvas), look: Some(middle((0, 0), w, h)) });
            }
            (w, h, rgb)
        }
    };
    let drawing = Canvas::from_pixels(w as usize, h as usize, &rgb).and_then(|canvas| Drawing::of_picture(canvas.into())).ok_or("the image has no pixels")?;
    Ok(Opened { drawing, look: None })
}
