//! Console contract §1.5. An empty bitmap denotes the built-in typeface.
//! Each FONTX slot has 32 rows, including padding after the visible rows.
use super::request;
use libbreenix::console_font::*;
use std::{fs::File, io};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Font {
    pub height: u16,
    pub rows: Vec<[u8; 32]>,
    pub map: Vec<[u16; 2]>,
}

impl Font {
    pub fn read(fd: &File) -> io::Result<Self> {
        let mut rows = vec![[0; 32]; 512];
        let mut font = ConsoleFontDesc {
            charcount: 512,
            chardata: rows.as_mut_ptr() as u64,
            ..Default::default()
        };
        request(fd, GIO_FONTX, (&raw mut font) as u64)?;
        rows.truncate(font.charcount.into());
        let mut map = vec![[0; 2]; u16::MAX as usize];
        let mut desc = UnimapDesc {
            entry_ct: u16::MAX,
            entries: map.as_mut_ptr() as u64,
            ..Default::default()
        };
        request(fd, GIO_UNIMAP, (&raw mut desc) as u64)?;
        map.truncate(desc.entry_ct.into());
        Ok(Self {
            height: font.charheight,
            rows,
            map,
        })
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
            (0, 0) => {
                request(fd, VT_FONTRESET, 0)?;
            }
            (256 | 512, 1..=32) => {
                let font = ConsoleFontDesc {
                    charcount: count as u16,
                    charheight: self.height,
                    chardata: self.rows.as_ptr() as u64,
                    padding: 0,
                };
                request(fd, PIO_FONTX, (&raw const font) as u64)?;
            }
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
        let desc = UnimapDesc {
            entry_ct: pairs
                .len()
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidInput)?,
            entries: pairs.as_ptr() as u64,
            ..Default::default()
        };
        request(fd, PIO_UNIMAP, (&raw const desc) as u64).map(drop)
    }
}
