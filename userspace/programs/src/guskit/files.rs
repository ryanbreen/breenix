//! Image conversion for Gus Kit's RGB canvas.
//!
//! A file shows one still frame of what moves on the canvas (`Canvas::still`). A PNG has the rest
//! in a chunk of its own, `MOVES`, which every other program passes over:
//!
//! | bytes | what |
//! | --- | --- |
//! | 1 | the layout's version, 1 |
//! | 4, 4 | the image's width and height |
//! | 4 | the CRC-32 of the still picture's RGB bytes |
//! | 5 or 8 each | runs that cover the image row by row: a material's number or 0, the pixels, and for a material the RGB color it was painted with |
//!
//! Integers are big-endian, as elsewhere in a PNG. A chunk that says anything else, or belongs to
//! another picture, is left out, and the still picture opens.
use super::Canvas;
use libimg::crc::{crc32, crc32_parts};

/// Ancillary, private, and not safe to copy into a picture that another program changed.
const MOVES: &[u8; 4] = b"gkMT";
const SIGNATURE: usize = 8;

fn format(name: &str) -> Result<&str, String> {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "bmp" => Ok("bmp"),
        "png" => Ok("png"),
        _ => Err("unsupported image extension".into()),
    }
}

pub(super) fn encode(name: &str, canvas: &Canvas, width: usize, height: usize) -> Result<Vec<u8>, String> {
    let (w, h) = (u32::try_from(width).map_err(|e| e.to_string())?, u32::try_from(height).map_err(|e| e.to_string())?);
    match format(name)? {
        "bmp" => Ok(libimg::bmp::encode_bmp_24(w, h, &canvas.still())),
        _ => {
            let still = canvas.still();
            let pixels = still.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
            let mut png = libimg_encode::encode(&libimg::png::Image { width: w, height: h, pixels }).map_err(|e| format!("PNG encode: {e:?}"))?;
            if canvas.materials().is_some() {
                let mut body = MOVES.to_vec();
                body.push(1);
                for n in [w, h, crc32(&still)] { body.extend_from_slice(&n.to_be_bytes()); }
                let mut run: Option<(u8, [u8; 3], u32)> = None;
                let mut put = |run: Option<(u8, [u8; 3], u32)>| {
                    let Some((material, color, count)) = run else { return };
                    body.push(material);
                    body.extend_from_slice(&count.to_be_bytes());
                    if material != 0 { body.extend_from_slice(&color); }
                };
                for (&material, p) in canvas.materials().unwrap_or(&[]).iter().zip(canvas.pixels().chunks_exact(3)) {
                    let color = if material == 0 { [0; 3] } else { [p[0], p[1], p[2]] };
                    match &mut run {
                        Some((m, c, count)) if (*m, *c) == (material, color) => *count += 1,
                        _ => { put(run); run = Some((material, color, 1)); }
                    }
                }
                put(run);
                let mut chunk = (body.len() as u32 - 4).to_be_bytes().to_vec();
                chunk.extend_from_slice(&body);
                chunk.extend_from_slice(&crc32(&body).to_be_bytes());
                // Before the last chunk, IEND, which is empty.
                png.splice(png.len() - 12..png.len() - 12, chunk);
            }
            Ok(png)
        }
    }
}
/// Whether a file of that name keeps what moves.
pub fn keeps_movement(name: &str) -> bool { format(name) == Ok("png") }

/// A PNG without its `MOVES` chunk, and what that holds if it is whole. The picture's own decoder
/// refuses a file with any damaged chunk.
fn take_moves(png: &[u8]) -> (std::borrow::Cow<'_, [u8]>, Option<&[u8]>) {
    let mut at = SIGNATURE;
    while let Some(head) = png.get(at..at + 8) {
        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(end) = at.checked_add(length).and_then(|n| n.checked_add(12)).filter(|&end| end <= png.len()) else { break };
        if &head[4..] == MOVES {
            let body = &png[at + 8..end - 4];
            let whole = crc32_parts(MOVES, body).to_be_bytes() == png[end - 4..end];
            return ([&png[..at], &png[end..]].concat().into(), whole.then_some(body));
        }
        at = end;
    }
    (png.into(), None)
}
/// The materials that a `MOVES` chunk gives the pixels of `still`, and those pixels with the colors
/// the materials were painted with; `None` unless it was made for that picture.
fn moves(body: &[u8], width: u32, height: u32, still: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (head, mut runs) = body.split_at_checked(13)?;
    let word = |b: &[u8]| Some(u32::from_be_bytes(b.try_into().ok()?));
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

/// Passing 0 for width or height selects the native image dimension.
pub fn decode(name: &str, bytes: &[u8], width: usize, height: usize) -> Result<(Canvas, Option<String>), String> {
    // Inspect dimensions before the decoder allocates its native-size buffers.
    // Four megapixels keeps an imported RGB state within 12 MiB. History has
    // its own byte budget; a phone photo is refused without replacing the drawing.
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
    if let Some((w,h)) = native {
        if w > 4096 || h > 4096 || w * h > 4 * 1024 * 1024 {
            return Err(format!("Image {w}x{h} exceeds document memory limit (4096 per side, 4 megapixels); drawing unchanged"));
        }
    }
    let (w, h, rgb, cells) = match format(name)? {
        "bmp" => { let image = libimg::bmp::decode_bmp(bytes).map_err(|e| format!("BMP decode: {e:?}"))?; (image.width, image.height, image.rgb, None) },
        _ => {
            let (picture, chunk) = take_moves(bytes);
            let image = libimg::png::decode(&picture).map_err(|e| format!("PNG decode: {e:?}"))?;
            // Decoded PNG is premultiplied BGRA; composite transparent pixels on white.
            let rgb: Vec<u8> = image.pixels.chunks_exact(4).flat_map(|p| [p[2].saturating_add(255-p[3]), p[1].saturating_add(255-p[3]), p[0].saturating_add(255-p[3])]).collect();
            match chunk.and_then(|body| moves(body, image.width, image.height, &rgb)) {
                Some((cells, rgb)) => (image.width, image.height, rgb, Some(cells)),
                None => (image.width, image.height, rgb, None),
            }
        }
    };
    let width = if width == 0 { w as usize } else { width };
    let height = if height == 0 { h as usize } else { height };
    let mut canvas = Canvas::new(width, height);
    let copy_width = width.min(w as usize) * 3;
    for y in 0..height.min(h as usize) {
        canvas.pixels_mut()[y * width * 3..y * width * 3 + copy_width].copy_from_slice(&rgb[y * w as usize * 3..y * w as usize * 3 + copy_width]);
    }
    if let Some(cells) = cells {
        let mut there = vec![0; width * height];
        for (to, from) in there.chunks_exact_mut(width).zip(cells.chunks_exact(w as usize)) {
            to[..copy_width / 3].copy_from_slice(&from[..copy_width / 3]);
        }
        canvas.set_materials(there);
    }
    let message = (w as usize > width || h as usize > height).then(|| format!("cropped from {w}x{h}"));
    Ok((canvas, message))
}
