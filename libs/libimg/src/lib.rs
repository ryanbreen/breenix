#![no_std]
#[macro_use]
extern crate alloc;

pub mod bmp;
pub mod crc;
pub mod deflate;
pub mod inflate;
pub mod png;
pub mod work;

/// Pixels validated by the image library for the GPU Image upload boundary.
#[derive(Clone)]
pub struct Decoded<'a> {
    width: u32,
    height: u32,
    pixels: alloc::borrow::Cow<'a, [u8]>,
}

impl Decoded<'static> {
    pub fn png(bytes: &[u8]) -> Result<Self, png::PngError> {
        let image = png::decode(bytes)?;
        Ok(Self { width: image.width, height: image.height, pixels: image.pixels.into() })
    }
}

impl<'a> Decoded<'a> {
    /// Decode the suite runner's JDG picture record. The 44-byte header
    /// carries the dimensions and digest of its canonical BGRA body.
    pub fn from_judged_record(header: &[u8; 44], pixels: &'a [u8]) -> Result<Self, &'static str> {
        if !matches!(&header[..4], b"JDG1" | b"JDG2" | b"JDG3") {
            return Err("invalid judged image header");
        }
        let width = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let height = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if width == 0 || height == 0 || width > 16384 || height > 16384
            || u64::from(width) * u64::from(height) * 4 != pixels.len() as u64
        {
            return Err("invalid judged image dimensions");
        }
        if pixels.chunks_exact(4).any(|pixel| pixel[3] != 255)
            || libpixcheck::sha256(pixels) != header[12..44]
        {
            return Err("invalid judged image pixels");
        }
        Ok(Self { width, height, pixels: pixels.into() })
    }

    pub fn width(&self) -> u32 { self.width }
    pub fn height(&self) -> u32 { self.height }
    pub fn pixels(&self) -> &[u8] { &self.pixels }
}
