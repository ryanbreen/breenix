//! Console contract §1.5. An empty bitmap denotes the built-in typeface.
//! Each FONTX slot has 32 rows, including padding after the visible rows.
use bu_sys::console;
use std::{fs::File, io};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Font {
    pub height: u16,
    pub rows: Vec<[u8; 32]>,
    pub map: Vec<[u16; 2]>,
}

impl Font {
    pub fn read(fd: &File) -> io::Result<Self> {
        let (height, rows) = console::font(fd)?;
        let map = console::unicode_map(fd)?;
        Ok(Self { height, rows, map })
    }

    pub fn install(&self, fd: &File) -> io::Result<()> {
        let count = self.rows.len();
        if self.map.len() > u16::MAX as usize
            || self
                .map
                .iter()
                .any(|p| p[1] as usize >= if count == 0 { 512 } else { count })
            || self.map.windows(2).any(|p| p[0][0] >= p[1][0])
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        match (count, self.height) {
            (0, 0) => console::reset_font(fd)?,
            (256 | 512, 1..=32) => console::set_font(fd, self.height, &self.rows)?,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
        // Both font requests clear any previous explicit mapping.
        if !self.map.is_empty() {
            Self::set_map(fd, &self.map)?;
        }
        Ok(())
    }

    /// Replace only this VT's Unicode map without selecting a shared cell size.
    pub fn set_map(fd: &File, pairs: &[[u16; 2]]) -> io::Result<()> {
        console::set_unicode_map(fd, pairs)
    }
}
