//! Little-endian BXTEST disk format shared with xtask.

pub const MAGIC: &[u8; 8] = b"BXTEST\0\0";
pub const VERSION: u32 = 2;
pub const SECTOR_SIZE: usize = 512;
pub const ENTRY_SIZE: usize = 64;
pub const MAX_BINARIES: usize = 1024;
pub const TABLE_SECTORS: usize = (MAX_BINARIES * ENTRY_SIZE).div_ceil(SECTOR_SIZE);
pub const DATA_START_SECTOR: u64 = 1 + TABLE_SECTORS as u64;

#[derive(Clone, Copy, Debug)]
pub struct TestDiskHeader {
    pub version: u32,
    pub binary_count: u32,
}

impl TestDiskHeader {
    pub fn parse(sector: &[u8; SECTOR_SIZE]) -> Result<Self, &'static str> {
        if &sector[..8] != MAGIC {
            return Err("Invalid BXTEST magic");
        }
        let version = u32::from_le_bytes(sector[8..12].try_into().unwrap());
        if version != VERSION {
            return Err("Unsupported BXTEST version (expected version 2)");
        }
        let binary_count = u32::from_le_bytes(sector[12..16].try_into().unwrap());
        if binary_count == 0 || binary_count as usize > MAX_BINARIES {
            return Err("Invalid BXTEST binary count");
        }
        Ok(Self {
            version,
            binary_count,
        })
    }

    pub fn table_sectors(&self) -> usize {
        (self.binary_count as usize * ENTRY_SIZE).div_ceil(SECTOR_SIZE)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BinaryEntry {
    pub name: [u8; 32],
    pub sector_offset: u64,
    pub size_bytes: u64,
}

impl BinaryEntry {
    pub fn parse(bytes: &[u8; ENTRY_SIZE]) -> Result<Self, &'static str> {
        let sector_offset = u64::from_le_bytes(bytes[32..40].try_into().unwrap());
        if sector_offset < DATA_START_SECTOR {
            return Err("BXTEST binary overlaps header or entry table");
        }
        Ok(Self {
            name: bytes[..32].try_into().unwrap(),
            sector_offset,
            size_bytes: u64::from_le_bytes(bytes[40..48].try_into().unwrap()),
        })
    }

    pub fn name_str(&self) -> &str {
        let end = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..end]).unwrap_or("")
    }
}
