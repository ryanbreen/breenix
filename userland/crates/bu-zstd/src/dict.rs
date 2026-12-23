//! Dictionaries, RFC 8878 section 5, and plain files used as one.
use super::*;
use crate::entropy::Tree;

const DICTIONARY: u32 = 0xec30_a437;

/// Data that the encoder and the decoder both have before a frame starts.
#[derive(Default)]
pub struct Dictionary {
    /// Zero for a plain file.
    pub id: u32,
    pub(crate) content: Vec<u8>,
    pub(crate) tables: [Table; 3],
    pub(crate) tree: Tree,
    pub(crate) offsets: [usize; 3],
}

impl Dictionary {
    /// A trained dictionary starts with a magic number. Anything else is
    /// used whole, as content.
    pub fn new(data: Vec<u8>) -> Result<Self> {
        if data.len() < 8 || !data.starts_with(&DICTIONARY.to_le_bytes()) {
            return Ok(Self::plain(data));
        }
        let mut b = &data[4..];
        let id = num(&mut b, 4)? as u32;
        let tree = Tree::parse(&mut b)?;
        let offset = Table::parse(&mut b, 8, 31)?;
        let length = Table::parse(&mut b, 9, 52)?;
        let literal = Table::parse(&mut b, 9, 35)?;
        let offsets = [num(&mut b, 4)?, num(&mut b, 4)?, num(&mut b, 4)?];
        check(offsets.iter().all(|&n| n != 0 && n <= b.len()))?;
        Ok(Self {
            id,
            content: b.to_vec(),
            tables: [literal, offset, length],
            tree,
            offsets,
        })
    }

    /// Use every byte as content, whatever it starts with.
    pub fn plain(content: Vec<u8>) -> Self {
        Self {
            content,
            offsets: [1, 4, 8],
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }
    pub fn len(&self) -> usize {
        self.content.len()
    }
}
